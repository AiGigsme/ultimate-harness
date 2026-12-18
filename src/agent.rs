//! Agent loop: OpenAI-compatible chat completions, durable sessions, guarded
//! tool pipeline, hooks, context compaction, and forced final answers.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

use crate::config::{Config, HarnessPaths};
use crate::context;
use crate::detect::ProjectInfo;
use crate::hooks;
use crate::http;
use crate::memory;
use crate::tools::{self, ApprovalMode, TodoItem};
use crate::ui;
use crate::util::{truncate_chars, unix_millis};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    #[serde(default)]
    pub arguments: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolCall {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "type", default = "default_tool_type")]
    pub kind: String,
    pub function: FunctionCall,
}

fn default_tool_type() -> String {
    "function".to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Message {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    fn user(text: &str) -> Self {
        Self {
            role: "user".into(),
            content: Some(text.to_string()),
            ..Default::default()
        }
    }

    fn assistant(content: Option<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: "assistant".into(),
            content,
            tool_calls: if tool_calls.is_empty() {
                None
            } else {
                Some(tool_calls)
            },
            tool_call_id: None,
        }
    }

    fn tool(tool_call_id: &str, content: &str) -> Self {
        Self {
            role: "tool".into(),
            content: Some(content.to_string()),
            tool_calls: None,
            tool_call_id: Some(tool_call_id.to_string()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct AgentOptions {
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub max_steps: Option<usize>,
    pub approval: ApprovalMode,
    pub session_id: Option<String>,
    pub resume: bool,
    pub quiet: bool,
    pub timeout_secs: Option<u64>,
    pub project: Option<ProjectInfo>,
}

impl Default for AgentOptions {
    fn default() -> Self {
        Self {
            model: None,
            base_url: None,
            api_key: None,
            max_steps: None,
            approval: ApprovalMode::Ask,
            session_id: None,
            resume: false,
            quiet: false,
            timeout_secs: None,
            project: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct SendOutcome {
    pub text: String,
    pub steps: usize,
    pub tool_calls: usize,
    pub budget_exhausted: bool,
}

#[derive(Clone, Debug)]
pub struct ModelReply {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: String,
}

#[derive(Clone, Debug)]
pub struct ModelEndpoint {
    pub base_url: String,
    pub api_key: Option<String>,
}

pub fn normalize_base_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        crate::config::DEFAULT_BASE_URL.to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn resolve_base_url(options: &AgentOptions, config: &Config) -> String {
    if let Some(u) = options.base_url.as_deref() {
        if !u.trim().is_empty() {
            return normalize_base_url(u);
        }
    }
    if let Ok(u) = std::env::var("HARNESS_BASE_URL") {
        if !u.trim().is_empty() {
            return normalize_base_url(&u);
        }
    }
    normalize_base_url(&config.base_url)
}

pub fn resolve_api_key(options: &AgentOptions) -> Option<String> {
    if let Some(k) = options.api_key.as_ref() {
        let k = k.trim();
        return if k.is_empty() {
            None
        } else {
            Some(k.to_string())
        };
    }
    for var in ["HARNESS_API_KEY", "OPENAI_API_KEY"] {
        if let Ok(k) = std::env::var(var) {
            if !k.trim().is_empty() {
                return Some(k.trim().to_string());
            }
        }
    }
    None
}

fn auth_headers(api_key: Option<&str>) -> Vec<(String, String)> {
    let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    if let Some(k) = api_key {
        headers.push(("Authorization".to_string(), format!("Bearer {k}")));
    }
    headers
}

/// List models exposed by an OpenAI-compatible endpoint, with an Ollama
/// `/api/tags` fallback for local servers.
pub fn list_remote_models(
    base_url: &str,
    api_key: Option<&str>,
    timeout_secs: u64,
) -> Result<Vec<String>, String> {
    let base = normalize_base_url(base_url);
    let timeout = Duration::from_secs(timeout_secs.clamp(1, 30));
    let headers = auth_headers(api_key);
    let first_err = match http::get_json(&format!("{base}/models"), &headers, timeout) {
        Ok(resp) if (200..300).contains(&resp.status) => {
            if let Ok(v) = serde_json::from_str::<Value>(&resp.body) {
                if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
                    let mut models: Vec<String> = arr
                        .iter()
                        .filter_map(|m| m.get("id").and_then(|i| i.as_str()).map(|s| s.to_string()))
                        .collect();
                    models.sort();
                    models.dedup();
                    if !models.is_empty() {
                        return Ok(models);
                    }
                }
            }
            format!("endpoint {} returned no model list", base)
        }
        Ok(resp) => format!(
            "HTTP {} from {}/models: {}",
            resp.status,
            base,
            truncate_chars(resp.body.trim(), 300)
        ),
        Err(e) => e,
    };
    // Ollama native tags fallback.
    let root = base
        .strip_suffix("/v1")
        .unwrap_or(&base)
        .trim_end_matches('/');
    if let Ok(resp) = http::get_json(&format!("{root}/api/tags"), &[], timeout) {
        if (200..300).contains(&resp.status) {
            if let Ok(v) = serde_json::from_str::<Value>(&resp.body) {
                if let Some(arr) = v.get("models").and_then(|m| m.as_array()) {
                    let mut models: Vec<String> = arr
                        .iter()
                        .filter_map(|m| {
                            m.get("name")
                                .and_then(|n| n.as_str())
                                .map(|s| s.to_string())
                        })
                        .collect();
                    models.sort();
                    models.dedup();
                    if !models.is_empty() {
                        return Ok(models);
                    }
                }
            }
        }
    }
    Err(if first_err.is_empty() {
        "no model endpoint reachable".into()
    } else {
        first_err
    })
}

fn model_score(name: &str) -> i32 {
    let lower = name.to_ascii_lowercase();
    if [
        "embed",
        "bge-",
        "minilm",
        "nomic-",
        "whisper",
        "tts",
        "dall-e",
        "stable-diffusion",
        "rerank",
    ]
    .iter()
    .any(|m| lower.contains(m))
    {
        return -100;
    }
    let mut score = 0;
    if lower.contains("coder") {
        score += 6;
    } else if lower.contains("code") {
        score += 4;
    }
    if lower.contains("devstral") {
        score += 5;
    }
    for (kw, pts) in [
        ("gpt-oss", 3),
        ("qwen", 3),
        ("deepseek", 2),
        ("llama", 2),
        ("mistral", 2),
        ("claude", 2),
        ("gpt-4", 2),
        ("gpt-5", 2),
    ] {
        if lower.contains(kw) {
            score += pts;
        }
    }
    if lower.contains(":0.5b") || lower.contains(":1b") || lower.contains(":1.5b") {
        score -= 2;
    }
    score
}

pub fn pick_model(models: &[String]) -> Option<String> {
    let mut scored: Vec<(i32, String)> = models
        .iter()
        .map(|m| (model_score(m), m.clone()))
        .filter(|(s, _)| *s > -100)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.into_iter().next().map(|(_, m)| m)
}

/// Resolve the model name using explicit option > env > config > auto-detect.
pub fn resolve_model(
    base_url: &str,
    api_key: Option<&str>,
    option_model: Option<&str>,
    config_model: &str,
) -> Result<String, String> {
    if let Some(m) = option_model {
        if !m.trim().is_empty() {
            return Ok(m.trim().to_string());
        }
    }
    if let Ok(m) = std::env::var("HARNESS_MODEL") {
        if !m.trim().is_empty() {
            return Ok(m.trim().to_string());
        }
    }
    if !config_model.trim().is_empty() {
        return Ok(config_model.trim().to_string());
    }
    let models = list_remote_models(base_url, api_key, 10).map_err(|e| {
        format!(
            "No model configured and auto-detection failed ({e}). Start Ollama at {base_url} or set HARNESS_MODEL / --model (and HARNESS_BASE_URL for a hosted endpoint)."
        )
    })?;
    pick_model(&models).ok_or_else(|| {
        format!(
            "No chat model found at {base_url} (found: {}). Pull a model or set HARNESS_MODEL.",
            models.join(", ")
        )
    })
}

pub fn load_messages_from_events(events: &[Value]) -> Vec<Message> {
    events
        .iter()
        .filter(|e| e.get("type").and_then(|t| t.as_str()) == Some("message"))
        .filter_map(|e| serde_json::from_value::<Message>(e.clone()).ok())
        .filter(|m| m.role == "user" || m.role == "assistant" || m.role == "tool")
        .collect()
}

fn load_todos_from_events(events: &[Value]) -> Vec<TodoItem> {
    let mut todos = Vec::new();
    for e in events {
        if e.get("type").and_then(|t| t.as_str()) == Some("todo") {
            if let Some(items) = e.get("items") {
                if let Ok(parsed) = serde_json::from_value::<Vec<TodoItem>>(items.clone()) {
                    todos = parsed;
                }
            }
        }
    }
    todos
}

fn content_from_value(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

pub fn parse_chat_response(body: &str) -> Result<ModelReply, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| {
        format!(
            "model response was not JSON ({e}): {}",
            truncate_chars(body.trim(), 400)
        )
    })?;
    if let Some(err) = v.get("error") {
        let msg = err
            .get("message")
            .and_then(|m| m.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| err.to_string());
        return Err(format!("model error: {}", truncate_chars(&msg, 1000)));
    }
    let choice = v.pointer("/choices/0").ok_or_else(|| {
        format!(
            "model response missing choices: {}",
            truncate_chars(body.trim(), 600)
        )
    })?;
    let msg = choice.get("message").unwrap_or(&Value::Null);
    let content = content_from_value(msg.get("content"));
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    if let Some(arr) = msg.get("tool_calls").and_then(|t| t.as_array()) {
        for (idx, tc) in arr.iter().enumerate() {
            let name = tc
                .pointer("/function/name")
                .and_then(|n| n.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if name.is_empty() {
                continue;
            }
            let id = tc
                .get("id")
                .and_then(|i| i.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("call_{}_{idx}", unix_millis()));
            let args_val = tc
                .pointer("/function/arguments")
                .cloned()
                .unwrap_or(Value::Null);
            let arguments = match args_val {
                Value::String(s) => s,
                Value::Null => "{}".to_string(),
                other => other.to_string(),
            };
            tool_calls.push(ToolCall {
                id,
                kind: "function".into(),
                function: FunctionCall { name, arguments },
            });
        }
    }
    let finish_reason = choice
        .get("finish_reason")
        .and_then(|f| f.as_str())
        .unwrap_or("")
        .to_string();
    Ok(ModelReply {
        content,
        tool_calls,
        finish_reason,
    })
}

pub fn tools_json() -> Value {
    Value::Array(
        tools::tool_definitions()
            .into_iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.input_schema,
                    }
                })
            })
            .collect(),
    )
}

pub struct AgentSession {
    pub paths: HarnessPaths,
    pub config: Config,
    pub session_id: String,
    pub model: String,
    pub base_url: String,
    api_key: Option<String>,
    pub approval: ApprovalMode,
    pub trusted: bool,
    pub max_steps: usize,
    pub timeout_secs: u64,
    pub quiet: bool,
    pub system_prompt: String,
    pub messages: Vec<Message>,
    pub todos: Vec<TodoItem>,
    pub project: ProjectInfo,
    pub resumed: bool,
    pub ended: bool,
    pub skipped_hook_note: bool,
    pub tool_call_counter: u64,
}

impl AgentSession {
    pub fn new(
        root: &std::path::Path,
        config: Config,
        options: AgentOptions,
    ) -> Result<Self, String> {
        let paths = HarnessPaths::new(root);
        let trusted = crate::config::is_trusted(&paths.root);
        let (config, config_warnings) = config.effective_for_trust(trusted);
        for warning in &config_warnings {
            if options.quiet {
                eprintln!("uh: warning: {warning}");
            } else {
                ui::warn(warning);
            }
        }
        let base_url = resolve_base_url(&options, &config);
        let api_key = resolve_api_key(&options);
        let model = resolve_model(
            &base_url,
            api_key.as_deref(),
            options.model.as_deref(),
            &config.model,
        )?;
        let max_steps = options.max_steps.unwrap_or(config.max_steps).clamp(1, 64);
        let env_timeout = std::env::var("HARNESS_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok());
        let timeout_secs = options
            .timeout_secs
            .or(env_timeout)
            .unwrap_or(180)
            .clamp(10, 1800);
        let project = options
            .project
            .clone()
            .unwrap_or_else(|| context::load_context_project(&paths));
        let system_prompt = context::build_system_prompt(
            &paths,
            &config,
            &project,
            options.approval.label(),
            trusted,
        );

        let existing: Option<String> = if options.resume {
            match &options.session_id {
                Some(id) => {
                    if memory::session_exists(&paths, id) {
                        Some(id.clone())
                    } else {
                        return Err(format!("session not found: {id}"));
                    }
                }
                None => memory::latest_session_id(&paths),
            }
        } else {
            None
        };

        let (session_id, resumed, messages, todos) = if let Some(id) = existing {
            let events = memory::read_session_events(&paths, &id);
            let msgs = load_messages_from_events(&events);
            let td = load_todos_from_events(&events);
            let _ = memory::log_event(
                &paths,
                &id,
                json!({"type": "session_resume", "model": model, "workspace": paths.root.to_string_lossy()}),
            );
            (id, true, msgs, td)
        } else {
            let id = memory::new_session_id(&paths);
            memory::log_session_start(&paths, &id, &model, false)?;
            (id, false, Vec::new(), Vec::new())
        };

        let mut session = Self {
            paths,
            config,
            session_id,
            model,
            base_url,
            api_key,
            approval: options.approval,
            trusted,
            max_steps,
            timeout_secs,
            quiet: options.quiet,
            system_prompt,
            messages,
            todos,
            project,
            resumed,
            ended: false,
            skipped_hook_note: false,
            tool_call_counter: 0,
        };
        if !config_warnings.is_empty() {
            let _ = memory::log_event(
                &session.paths,
                &session.session_id,
                json!({"type": "config_warning", "warnings": &config_warnings}),
            );
        }
        if !session.resumed {
            session.run_session_start_hook();
        }
        Ok(session)
    }

    fn run_session_start_hook(&mut self) {
        let out = hooks::run_event(
            &self.paths,
            "session_start",
            &json!({"session": self.session_id, "model": self.model}),
            self.trusted,
        );
        if let Some(err) = &out.error {
            let _ = memory::log_event(
                &self.paths,
                &self.session_id,
                json!({"type": "hook_error", "event": "session_start", "error": err}),
            );
        }
        if out.ran() {
            let _ = memory::log_event(
                &self.paths,
                &self.session_id,
                json!({"type": "hook", "event": "session_start", "results": out.results}),
            );
            if !self.quiet {
                ui::info(&format!("hook session_start:\n{}", out.format_results()));
            }
        }
        if let Some(note) = hooks::untrusted_note(&out) {
            self.skipped_hook_note = true;
            let _ = memory::log_event(
                &self.paths,
                &self.session_id,
                json!({"type": "hooks_skipped", "note": note}),
            );
            if !self.quiet {
                ui::warn(&note);
            }
        }
    }

    /// End the session durably (idempotent).
    pub fn finish(&mut self, reason: &str) {
        if self.ended {
            return;
        }
        if self.trusted {
            let out = hooks::run_event(
                &self.paths,
                "session_end",
                &json!({"session": self.session_id, "reason": reason}),
                self.trusted,
            );
            if out.ran() {
                let _ = memory::log_event(
                    &self.paths,
                    &self.session_id,
                    json!({"type": "hook", "event": "session_end", "results": out.results}),
                );
            }
        }
        memory::log_session_end(&self.paths, &self.session_id, reason);
        self.ended = true;
    }

    pub fn refresh_system_prompt(&mut self) {
        self.project = context::load_context_project(&self.paths);
        self.system_prompt = context::build_system_prompt(
            &self.paths,
            &self.config,
            &self.project,
            self.approval.label(),
            self.trusted,
        );
    }

    pub fn set_approval(&mut self, mode: ApprovalMode) {
        self.approval = mode;
        self.refresh_system_prompt();
    }

    pub fn set_model(&mut self, model: &str) {
        if !model.trim().is_empty() {
            self.model = model.trim().to_string();
        }
    }

    fn log_message(&self, msg: &Message) {
        let mut val = serde_json::to_value(msg).unwrap_or_else(|_| json!({}));
        if let Value::Object(ref mut map) = val {
            map.insert("type".into(), Value::String("message".into()));
        }
        let _ = memory::log_event(&self.paths, &self.session_id, val);
    }

    fn log_internal(&self, event: Value) {
        let _ = memory::log_event(&self.paths, &self.session_id, event);
    }

    fn context_chars(&self) -> usize {
        self.system_prompt.chars().count()
            + self
                .messages
                .iter()
                .map(|m| {
                    m.content.as_deref().unwrap_or("").chars().count()
                        + m.tool_calls
                            .as_ref()
                            .map(|calls| {
                                calls
                                    .iter()
                                    .map(|c| {
                                        c.function.name.len() + c.function.arguments.len() + 16
                                    })
                                    .sum::<usize>()
                            })
                            .unwrap_or(0)
                        + 16
                })
                .sum::<usize>()
    }

    /// Drop the oldest whole turns (starting at user messages) when context exceeds budget.
    pub fn compact_if_needed(&mut self) -> usize {
        let budget = self.config.max_context_chars.max(8_000);
        if self.context_chars() <= budget {
            return 0;
        }
        let Some(last_user) = self.messages.iter().rposition(|m| m.role == "user") else {
            return 0;
        };
        if last_user == 0 {
            return 0;
        }
        let system_len = self.system_prompt.chars().count();
        let available = budget.saturating_sub(system_len + 1500).max(3000);
        let msg_len = |m: &Message| {
            m.content.as_deref().unwrap_or("").chars().count()
                + m.tool_calls
                    .as_ref()
                    .map(|cs| {
                        cs.iter()
                            .map(|c| c.function.name.len() + c.function.arguments.len() + 16)
                            .sum::<usize>()
                    })
                    .unwrap_or(0)
                + 16
        };
        let mut cut = 0usize;
        loop {
            let remaining: usize = self.messages[cut..].iter().map(msg_len).sum();
            if remaining <= available || cut >= last_user {
                break;
            }
            cut += 1;
            while cut < last_user && self.messages[cut].role != "user" {
                cut += 1;
            }
        }
        if cut == 0 {
            return 0;
        }
        self.drop_prefix(cut, "context budget exceeded")
    }

    /// Explicit `/compact`: drop all turns before the latest user turn.
    pub fn compact_now(&mut self) -> usize {
        let Some(last_user) = self.messages.iter().rposition(|m| m.role == "user") else {
            return 0;
        };
        if last_user == 0 {
            return 0;
        }
        self.drop_prefix(last_user, "manual compact")
    }

    fn drop_prefix(&mut self, cut: usize, reason: &str) -> usize {
        let dropped = cut.min(self.messages.len());
        if dropped == 0 {
            return 0;
        }
        self.messages.drain(0..dropped);
        self.log_internal(json!({
            "type": "compaction",
            "dropped_messages": dropped,
            "remaining_messages": self.messages.len(),
            "reason": reason,
            "note": "full transcript remains in the session log",
        }));
        if !self.quiet {
            println!(
                "{}",
                ui::dim(&format!(
                    "  context compacted: dropped {dropped} older message(s); full transcript kept in session log"
                ))
            );
        }
        dropped
    }

    fn complete(
        &self,
        include_tools: bool,
        budget_note: Option<&str>,
    ) -> Result<ModelReply, String> {
        let mut request_messages: Vec<Value> = Vec::with_capacity(self.messages.len() + 2);
        request_messages.push(json!({"role": "system", "content": self.system_prompt}));
        for m in &self.messages {
            let mut val = serde_json::to_value(m).map_err(|e| e.to_string())?;
            if m.role == "assistant" && m.content.is_none() && m.tool_calls.is_some() {
                if let Value::Object(ref mut map) = val {
                    map.insert("content".into(), Value::Null);
                }
            }
            request_messages.push(val);
        }
        if let Some(note) = budget_note {
            request_messages.push(json!({"role": "user", "content": note}));
        }
        let mut body = json!({
            "model": self.model,
            "messages": request_messages,
            "temperature": 0.2,
            "stream": false,
        });
        if include_tools {
            body["tools"] = tools_json();
        }
        let url = format!("{}/chat/completions", self.base_url);
        let headers = auth_headers(self.api_key.as_deref());
        let timeout = Duration::from_secs(self.timeout_secs);
        let resp = http::post_json(&url, &headers, &body.to_string(), timeout)
            .map_err(|e| format!("model request failed ({url}): {e}"))?;
        if !(200..300).contains(&resp.status) {
            return Err(format!(
                "model endpoint returned HTTP {}: {}",
                resp.status,
                truncate_chars(resp.body.trim(), 1500)
            ));
        }
        parse_chat_response(&resp.body)
    }
}

fn summarize_args(name: &str, args: &Value) -> String {
    let show = |key: &str| -> Option<String> {
        args.get(key)
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    };
    let text = match name {
        "write_file" | "edit_file" => {
            let path = show("path").unwrap_or_default();
            match name {
                "write_file" => format!(
                    "path={path}, {} bytes",
                    args.get("content")
                        .and_then(|c| c.as_str())
                        .map(|c| c.len())
                        .unwrap_or(0)
                ),
                _ => format!(
                    "path={path}, replace_all={}",
                    args.get("replace_all")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                ),
            }
        }
        "read_file" => show("path").unwrap_or_default(),
        "run_command" => show("command").unwrap_or_default(),
        "search_files" => format!(
            "query={}{}",
            show("query").unwrap_or_default(),
            show("path")
                .map(|p| format!(", path={p}"))
                .unwrap_or_default()
        ),
        "list_files" => show("path").unwrap_or_else(|| ".".into()),
        "remember" => show("text").unwrap_or_default(),
        "recall" => show("query").unwrap_or_default(),
        "load_skill" => show("name").unwrap_or_default(),
        _ => serde_json::to_string(args).unwrap_or_default(),
    };
    truncate_chars(&text.replace('\n', " "), 110)
}

fn print_tool_status(name: &str, content: &str, is_error: bool, quiet: bool) {
    if quiet {
        return;
    }
    let first = content
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or(if is_error { "failed" } else { "ok" })
        .trim();
    let summary = truncate_chars(first, 150).replace('\n', " ");
    if is_error {
        println!("  {} {}: {}", ui::red("✗"), ui::bold(name), summary);
    } else {
        println!("  {} {}: {}", ui::green("✓"), ui::bold(name), summary);
    }
}

/// Public wrapper used by tests and MCP-adjacent examples to inspect a tool schema.
pub fn tool_names() -> Vec<String> {
    tools::tool_definitions()
        .into_iter()
        .map(|t| t.name)
        .collect()
}

impl AgentSession {
    fn run_tool_call(&mut self, call: &ToolCall) -> (String, bool) {
        let name = call.function.name.as_str();
        let args: Value = if call.function.arguments.trim().is_empty() {
            json!({})
        } else {
            match serde_json::from_str::<Value>(&call.function.arguments) {
                Ok(v) => v,
                Err(e) => {
                    let msg = format!("Invalid JSON arguments for tool `{name}`: {e}");
                    if !self.quiet {
                        println!("  {} {}", ui::red("✗"), ui::bold(name));
                    }
                    return (msg, true);
                }
            }
        };
        if !self.quiet {
            println!(
                "  {} {}({})",
                ui::dim("⚙"),
                ui::cyan(name),
                ui::dim(&summarize_args(name, &args))
            );
        }
        if self.trusted {
            let pre = hooks::run_event(
                &self.paths,
                "pre_tool",
                &json!({"tool": name, "arguments": args, "session": self.session_id}),
                self.trusted,
            );
            if pre.error.is_none() && pre.ran() {
                self.log_internal(
                    json!({"type": "hook", "event": "pre_tool", "results": &pre.results}),
                );
            }
            if let Some(err) = &pre.error {
                self.log_internal(json!({"type": "hook_error", "event": "pre_tool", "error": err}));
            }
            if pre.blocked() {
                let msg = format!("Tool blocked by pre_tool hook:\n{}", pre.format_results());
                print_tool_status(name, &msg, true, self.quiet);
                return (msg, true);
            }
        }
        let ctx = tools::ToolContext {
            paths: self.paths.clone(),
            approval: self.approval,
            trusted: self.trusted,
            session_id: self.session_id.clone(),
        };
        let mut result = tools::execute_tool(&ctx, name, &args);
        if let Some(items) = result.todo_items.take() {
            self.todos = items;
        }
        if result.mutated {
            self.log_internal(
                json!({"type": "file_mutated", "tool": name, "session": self.session_id}),
            );
        }
        if self.trusted {
            let post = hooks::run_event(
                &self.paths,
                "post_tool",
                &json!({"tool": name, "arguments": args, "is_error": result.is_error, "mutated": result.mutated, "session": self.session_id}),
                self.trusted,
            );
            if post.error.is_none() && post.ran() {
                self.log_internal(
                    json!({"type": "hook", "event": "post_tool", "results": &post.results}),
                );
                result.content.push_str("\n[post_tool hooks]\n");
                result.content.push_str(&post.format_results());
                if post.blocked() {
                    result.content.push_str(
                        "\nWarning: a post_tool hook failed (the tool itself already ran).",
                    );
                }
            }
        }
        let content = truncate_chars(&result.content, 20_000);
        print_tool_status(name, &content, result.is_error, self.quiet);
        (content, result.is_error)
    }

    /// Send one user message and run the complete tool loop for it.
    pub fn send(&mut self, prompt: &str) -> Result<SendOutcome, String> {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return Err("prompt must not be empty".to_string());
        }
        let user_msg = Message::user(prompt);
        self.messages.push(user_msg.clone());
        self.log_message(&user_msg);
        let mut tool_calls_total = 0usize;

        for step in 1..=self.max_steps {
            self.compact_if_needed();
            let reply = match self.complete(true, None) {
                Ok(r) => r,
                Err(e) => {
                    self.log_internal(json!({"type": "error", "step": step, "error": e}));
                    return Err(e);
                }
            };
            let has_calls = !reply.tool_calls.is_empty();
            let content_opt = if reply.content.trim().is_empty() {
                None
            } else {
                Some(reply.content.trim().to_string())
            };
            let assistant = Message::assistant(content_opt.clone(), reply.tool_calls.clone());
            self.messages.push(assistant.clone());
            self.log_message(&assistant);
            if let Some(c) = &content_opt {
                if !self.quiet {
                    println!("{} {}", ui::magenta("uh›"), c);
                }
            }
            if !has_calls {
                let text = content_opt
                    .unwrap_or_else(|| "(The model returned an empty response.)".to_string());
                self.log_internal(json!({
                    "type": "turn_end",
                    "steps": step,
                    "tool_calls": tool_calls_total,
                    "finish_reason": reply.finish_reason,
                    "budget_exhausted": false,
                }));
                return Ok(SendOutcome {
                    text,
                    steps: step,
                    tool_calls: tool_calls_total,
                    budget_exhausted: false,
                });
            }
            for call in &reply.tool_calls {
                self.tool_call_counter += 1;
                tool_calls_total += 1;
                let (content, _is_error) = self.run_tool_call(call);
                let tool_msg = Message::tool(&call.id, &content);
                self.messages.push(tool_msg.clone());
                self.log_message(&tool_msg);
            }
        }

        // Step budget exhausted: ask once for a plain final answer with no tools.
        self.compact_if_needed();
        let note = "Tool/step budget reached. Do not call more tools. Answer now using the conversation and tool results above. Report exactly what was done and verified, and what remains unresolved. Never claim actions that were not performed.";
        match self.complete(false, Some(note)) {
            Ok(reply) => {
                let content_opt = if reply.content.trim().is_empty() {
                    None
                } else {
                    Some(reply.content.trim().to_string())
                };
                if let Some(c) = &content_opt {
                    if !self.quiet {
                        println!("{} {}", ui::magenta("uh›"), c);
                    }
                }
                let assistant = Message::assistant(content_opt.clone(), vec![]);
                self.messages.push(assistant.clone());
                self.log_message(&assistant);
                let text = content_opt
                    .unwrap_or_else(|| "(The model returned an empty final response.)".to_string());
                self.log_internal(json!({
                    "type": "turn_end",
                    "steps": self.max_steps,
                    "tool_calls": tool_calls_total,
                    "budget_exhausted": true,
                }));
                Ok(SendOutcome {
                    text,
                    steps: self.max_steps,
                    tool_calls: tool_calls_total,
                    budget_exhausted: true,
                })
            }
            Err(e) => {
                let msg = format!("Step budget reached and the final answer request failed: {e}");
                self.log_internal(json!({"type": "error", "error": msg}));
                Err(msg)
            }
        }
    }
}

/// Convenience for one-shot runs (`uh launch "prompt"`, plays).
pub fn run_one_shot(
    root: &std::path::Path,
    config: Config,
    prompt: &str,
    options: AgentOptions,
) -> Result<SendOutcome, String> {
    let mut session = AgentSession::new(root, config, options)?;
    let result = session.send(prompt);
    session.finish(if result.is_ok() { "exit" } else { "error" });
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration as StdDuration, Instant};

    fn read_http_request(stream: &mut TcpStream) -> String {
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let header_end;
        loop {
            match stream.read(&mut buf) {
                Ok(0) => return String::new(),
                Ok(n) => {
                    raw.extend_from_slice(&buf[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = pos;
                        break;
                    }
                }
                Err(_) => return String::new(),
            }
        }
        let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
        let content_length = head
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
            })
            .unwrap_or(0);
        while raw.len() < header_end + 4 + content_length {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => raw.extend_from_slice(&buf[..n]),
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&raw[header_end + 4..]).to_string()
    }

    /// Start a scripted OpenAI-compatible server. Returns base URL and a
    /// receiver yielding captured request bodies.
    fn fake_server(responses: Vec<String>) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let start = Instant::now();
            for resp in responses {
                loop {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            stream.set_nonblocking(false).ok();
                            stream
                                .set_read_timeout(Some(StdDuration::from_secs(5)))
                                .ok();
                            let body = read_http_request(&mut stream);
                            let _ = tx.send(body);
                            let out = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                resp.len(),
                                resp
                            );
                            let _ = stream.write_all(out.as_bytes());
                            let _ = stream.flush();
                            break;
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            if start.elapsed() > StdDuration::from_secs(20) {
                                return;
                            }
                            thread::sleep(StdDuration::from_millis(10));
                        }
                        Err(_) => return,
                    }
                }
            }
        });
        (format!("http://127.0.0.1:{port}/v1"), rx)
    }

    fn tool_call_response(id: &str, name: &str, args: &str) -> String {
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": id,
                        "type": "function",
                        "function": {"name": name, "arguments": args}
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        })
        .to_string()
    }

    fn final_response(text: &str) -> String {
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": text},
                "finish_reason": "stop"
            }]
        })
        .to_string()
    }

    fn setup_workspace() -> (tempfile::TempDir, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            root.join("src/main.rs"),
            "pub fn main() { println!(\"hello\"); }\n",
        )
        .unwrap();
        crate::init::init_workspace(&root).unwrap();
        (tmp, root)
    }

    fn base_options(base_url: &str) -> AgentOptions {
        AgentOptions {
            model: Some("fake-model".into()),
            base_url: Some(base_url.to_string()),
            approval: ApprovalMode::ReadOnly,
            quiet: true,
            ..Default::default()
        }
    }

    #[test]
    fn tool_loop_persists_session_and_resume_reloads_messages() {
        let (_tmp, root) = setup_workspace();
        let (base, rx) = fake_server(vec![
            tool_call_response("call_1", "read_file", r#"{"path":"src/main.rs"}"#),
            final_response("The crate prints hello."),
            final_response("Follow-up answered from history."),
        ]);
        let cfg = Config::default();
        let mut session = AgentSession::new(&root, cfg.clone(), base_options(&base)).unwrap();
        let out = session
            .send("Read src/main.rs and say what it prints")
            .unwrap();
        assert_eq!(out.tool_calls, 1);
        assert_eq!(out.steps, 2);
        assert_eq!(out.text, "The crate prints hello.");
        let first_req = rx.recv_timeout(StdDuration::from_secs(3)).unwrap();
        assert!(first_req.contains("Read src/main.rs"));
        assert!(first_req.contains("\"tools\""));
        let second_req = rx.recv_timeout(StdDuration::from_secs(3)).unwrap();
        assert!(
            second_req.contains("src/main.rs (lines 1-1"),
            "tool output missing: {second_req}"
        );
        assert!(second_req.contains("\"role\":\"tool\""));
        let events = memory::read_session_events(&session.paths, &session.session_id);
        assert!(
            events
                .iter()
                .any(|e| e.get("type").and_then(|t| t.as_str()) == Some("turn_end"))
        );
        let id = session.session_id.clone();
        session.finish("exit");
        assert!(session.ended);

        // Resume the same session: prior messages are model-visible again.
        let mut opts = base_options(&base);
        opts.resume = true;
        opts.session_id = Some(id.clone());
        let mut resumed = AgentSession::new(&root, cfg, opts).unwrap();
        assert!(resumed.resumed);
        assert_eq!(resumed.session_id, id);
        // messages loaded: user, assistant(tool call), tool result, assistant(final) = 4
        assert_eq!(resumed.messages.len(), 4);
        let out2 = resumed.send("What did you just say?").unwrap();
        assert_eq!(out2.text, "Follow-up answered from history.");
        let third_req = rx.recv_timeout(StdDuration::from_secs(3)).unwrap();
        assert!(third_req.contains("The crate prints hello."));
        assert!(third_req.contains("What did you just say?"));
        resumed.finish("exit");
    }

    #[test]
    fn read_only_mode_denies_write_tools() {
        let (_tmp, root) = setup_workspace();
        let (base, rx) = fake_server(vec![
            tool_call_response(
                "call_1",
                "write_file",
                r#"{"path":"new.txt","content":"nope"}"#,
            ),
            final_response("Could not write because the session is read-only."),
        ]);
        let mut session = AgentSession::new(&root, Config::default(), base_options(&base)).unwrap();
        let out = session.send("Create new.txt").unwrap();
        assert_eq!(out.tool_calls, 1);
        assert!(!root.join("new.txt").exists());
        let _ = rx.recv_timeout(StdDuration::from_secs(3)).unwrap();
        let second = rx.recv_timeout(StdDuration::from_secs(3)).unwrap();
        assert!(second.contains("read-only"));
        session.finish("exit");
    }

    #[test]
    fn max_steps_forces_final_answer_without_tools() {
        let (_tmp, root) = setup_workspace();
        let (base, rx) = fake_server(vec![
            tool_call_response(
                "call_1",
                "todo_write",
                r#"{"items":[{"text":"step","status":"in_progress"}]}"#,
            ),
            final_response("Final summary after budget."),
        ]);
        let mut opts = base_options(&base);
        opts.max_steps = Some(1);
        opts.approval = ApprovalMode::Auto;
        let mut session = AgentSession::new(&root, Config::default(), opts).unwrap();
        let out = session.send("Do a big task").unwrap();
        assert!(out.budget_exhausted);
        assert_eq!(out.steps, 1);
        assert_eq!(out.tool_calls, 1);
        assert_eq!(out.text, "Final summary after budget.");
        assert_eq!(session.todos.len(), 1);
        let _ = rx.recv_timeout(StdDuration::from_secs(3)).unwrap();
        let second = rx.recv_timeout(StdDuration::from_secs(3)).unwrap();
        assert!(!second.contains("\"tools\":"));
        assert!(second.contains("Tool/step budget reached"));
        session.finish("exit");
    }

    #[test]
    fn compaction_drops_oldest_turns_and_logs_event() {
        let (_tmp, root) = setup_workspace();
        let cfg = Config {
            max_context_chars: 8000,
            ..Default::default()
        };
        let mut session = AgentSession::new(
            &root,
            cfg,
            AgentOptions {
                model: Some("fake-model".into()),
                base_url: Some("http://127.0.0.1:9/v1".into()),
                quiet: true,
                ..Default::default()
            },
        )
        .unwrap();
        // Simulate three turns with large tool results.
        for i in 0..3 {
            session.messages.push(Message::user(&format!("turn {i}")));
            session
                .messages
                .push(Message::assistant(Some("ok".into()), vec![]));
            session.messages.push(Message::tool("x", &"a".repeat(4000)));
        }
        session.messages.push(Message::user("latest"));
        let before = session.messages.len();
        let dropped = session.compact_if_needed();
        assert!(
            dropped > 0,
            "expected compaction to drop messages (before={before})"
        );
        assert_eq!(
            session.messages.last().unwrap().content.as_deref(),
            Some("latest")
        );
        assert!(session.messages[0].role == "user");
        let events = memory::read_session_events(&session.paths, &session.session_id);
        assert!(
            events
                .iter()
                .any(|e| e.get("type").and_then(|t| t.as_str()) == Some("compaction"))
        );
    }

    #[test]
    fn parses_models_and_responses() {
        assert_eq!(
            pick_model(&[
                "nomic-embed-text:latest".into(),
                "qwen3-coder:30b".into(),
                "llama3:8b".into()
            ])
            .as_deref(),
            Some("qwen3-coder:30b")
        );
        assert!(pick_model(&["nomic-embed-text".into()]).is_none());
        let r = parse_chat_response(&final_response("hi")).unwrap();
        assert_eq!(r.content, "hi");
        assert!(r.tool_calls.is_empty());
        let r = parse_chat_response(&tool_call_response("id1", "read_file", r#"{"path":"a"}"#))
            .unwrap();
        assert_eq!(r.tool_calls.len(), 1);
        assert_eq!(r.tool_calls[0].function.name, "read_file");
        let err = parse_chat_response(r#"{"error":{"message":"bad model"}}"#).unwrap_err();
        assert!(err.contains("bad model"));
        assert!(parse_chat_response("not json").is_err());
    }
}
