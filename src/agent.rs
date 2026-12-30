//! Agent loop: OpenAI-compatible chat completions, durable sessions, guarded
//! tool pipeline, hooks, context compaction, and forced final answers.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::thread;
use std::time::{Duration, Instant};

use crate::config::{AutonomyProfile, Config, HarnessPaths};
use crate::context;
use crate::detect::ProjectInfo;
use crate::hooks;
use crate::http;
use crate::mcp_client::{self, McpRegistry};
use crate::memory;
use crate::provider::{self, ApiKind, ResolvedTarget, TargetRequest};
use crate::sandbox::{ResolvedSandbox, SandboxMode};
use crate::tasks;
use crate::tools::{self, ApprovalMode, TodoItem};
use crate::ui;
use crate::util::truncate_chars;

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

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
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
    /// Injected by the harness (step warnings, nudges), not typed by the user.
    /// Kept in the session log so resume can tell them apart; never sent to a
    /// provider. Compaction must not mistake one for the task.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub harness: bool,
}

impl Message {
    fn harness_note(text: &str) -> Self {
        Self {
            harness: true,
            ..Self::user(text)
        }
    }

    /// A real user request. Logs written before v0.28.3 have no `harness`
    /// flag, so the note prefixes used then are recognized too.
    fn is_user_task(&self) -> bool {
        let text = self.content.as_deref().unwrap_or("");
        self.role == "user"
            && !self.harness
            && !text.starts_with("[harness] ")
            && !text.starts_with("Your last reply was empty. Continue the task now:")
            && !text.starts_with("Your last reply ran out of output tokens before producing")
    }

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
            ..Default::default()
        }
    }

    fn tool(tool_call_id: &str, content: &str) -> Self {
        Self {
            role: "tool".into(),
            content: Some(content.to_string()),
            tool_call_id: Some(tool_call_id.to_string()),
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug)]
pub struct AgentOptions {
    pub model: Option<String>,
    pub provider: Option<String>,
    pub role: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub max_steps: Option<usize>,
    pub approval: ApprovalMode,
    /// True when the user explicitly passed `--yes` for this run.
    pub yes: bool,
    pub session_id: Option<String>,
    pub resume: bool,
    pub quiet: bool,
    pub timeout_secs: Option<u64>,
    pub stream: Option<bool>,
    pub max_retries: Option<u32>,
    pub retry_base_ms: Option<u64>,
    pub sandbox_mode: Option<SandboxMode>,
    pub sandbox_network: Option<bool>,
    pub project: Option<ProjectInfo>,
    pub read_only_sources: Vec<crate::sandbox::ReadOnlySource>,
    /// Constructor workers: a final answer before any file was written gets
    /// sent back once ("you said you would write it; write it now").
    pub require_writes: bool,
}

impl Default for AgentOptions {
    fn default() -> Self {
        Self {
            model: None,
            provider: None,
            role: None,
            base_url: None,
            api_key: None,
            max_steps: None,
            approval: ApprovalMode::Ask,
            yes: false,
            session_id: None,
            resume: false,
            quiet: false,
            timeout_secs: None,
            stream: None,
            max_retries: None,
            retry_base_ms: None,
            sandbox_mode: None,
            sandbox_network: None,
            project: None,
            read_only_sources: Vec::new(),
            require_writes: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct SendOutcome {
    pub text: String,
    pub steps: usize,
    pub tool_calls: usize,
    pub budget_exhausted: bool,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct ModelReply {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: String,
    pub usage: Usage,
}

pub fn normalize_base_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        crate::config::DEFAULT_BASE_URL.to_string()
    } else {
        trimmed.to_string()
    }
}

/// List models exposed by an OpenAI-compatible endpoint (backwards-compatible
/// helper used by status/doctor and older callers).
pub fn list_remote_models(
    base_url: &str,
    api_key: Option<&str>,
    timeout_secs: u64,
) -> Result<Vec<String>, String> {
    provider::list_models(ApiKind::OpenAiCompatible, base_url, api_key, timeout_secs)
}

pub fn model_score(name: &str) -> i32 {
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

/// Parse a non-streaming OpenAI-compatible chat completion response.
pub fn parse_chat_response(body: &str) -> Result<ModelReply, String> {
    provider::provider_for(ApiKind::OpenAiCompatible).parse_response(body, false)
}

pub fn resolve_model_for_target(
    target: &ResolvedTarget,
    api_key: Option<&str>,
) -> Result<String, String> {
    if let Some(m) = target
        .explicit_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(m.to_string());
    }
    match provider::list_models(target.api, &target.base_url, api_key, 10) {
        Ok(models) => {
            if let Some(m) = pick_model(&models) {
                Ok(m)
            } else if !target.default_model.is_empty() {
                Ok(target.default_model.clone())
            } else {
                Err(format!(
                    "No chat model found at {} for provider `{}` (found: {}). Set HARNESS_MODEL / --model or run `uh model <name> --provider {}`.",
                    target.base_url,
                    target.provider_id,
                    models.join(", "),
                    target.provider_id
                ))
            }
        }
        Err(e) => Err(format!(
            "No model configured and auto-detection failed ({e}). Use `uh model <name> --provider {}` or set HARNESS_MODEL / --model. Endpoint: {}",
            target.provider_id, target.base_url
        )),
    }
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

/// Restore cumulative token/cost totals when resuming a session.
fn load_usage_from_events(events: &[Value]) -> (u64, u64, f64, bool) {
    let mut prompt = 0u64;
    let mut completion = 0u64;
    let mut cost = 0.0f64;
    let mut cost_known = false;
    for e in events {
        if e.get("type").and_then(|t| t.as_str()) == Some("model_call") {
            prompt += e.get("prompt_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
            completion += e
                .get("completion_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            if let Some(c) = e.get("cost_usd").and_then(|v| v.as_f64()) {
                cost += c;
                cost_known = true;
            }
        }
    }
    (prompt, completion, cost, cost_known)
}

fn is_context_overflow(status: u16, body: &str) -> bool {
    if status == 413 {
        return true;
    }
    if status != 400 && status != 422 {
        return false;
    }
    let lower = body.to_ascii_lowercase();
    [
        "context length",
        "context_length_exceeded",
        "maximum context",
        "too many tokens",
        "prompt is too long",
        "input length",
        "exceeds the context window",
        "request too large",
        "token limit",
        "context window",
        "input is too long",
        "maximum number of tokens",
        "reduce the length of the messages",
        "context_length",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

#[derive(Debug)]
enum CompleteError {
    ContextOverflow(String),
    Other(String),
}

impl CompleteError {
    fn message(self) -> String {
        match self {
            CompleteError::ContextOverflow(m) | CompleteError::Other(m) => m,
        }
    }
}

pub struct AgentSession {
    pub paths: HarnessPaths,
    pub config: Config,
    pub session_id: String,
    pub model: String,
    pub base_url: String,
    api_key: Option<String>,
    pub provider_id: String,
    pub provider_name: String,
    pub provider_source: String,
    pub base_url_source: String,
    pub model_source: String,
    pub role: Option<String>,
    pub api: ApiKind,
    pub approval: ApprovalMode,
    pub yes: bool,
    pub profile: AutonomyProfile,
    pub trusted: bool,
    pub mcp: McpRegistry,
    pub sandbox: ResolvedSandbox,
    pub max_steps: usize,
    pub timeout_secs: u64,
    pub quiet: bool,
    pub stream: bool,
    pub max_retries: u32,
    pub retry_base_ms: u64,
    pub max_output_tokens: u32,
    pub temperature: f32,
    pub forced_final: bool,
    pub context_tokens: u64,
    pub context_budget_chars: usize,
    pub total_prompt_tokens: u64,
    pub total_completion_tokens: u64,
    pub total_cost_usd: f64,
    pub cost_known: bool,
    pub system_prompt: String,
    pub messages: Vec<Message>,
    pub todos: Vec<TodoItem>,
    pub project: ProjectInfo,
    pub resumed: bool,
    pub ended: bool,
    pub skipped_hook_note: bool,
    pub tool_call_counter: u64,
    lock_path: Option<std::path::PathBuf>,
    require_writes: bool,
    /// Company agent binding (`uh company` runs): enables the `flywheel_*` tools.
    pub company: Option<crate::company::AgentBinding>,
    /// When true only the company tools are offered (no workspace file/shell tools).
    pub company_tools_only: bool,
    /// When this file appears, the loop stops before its next model call.
    pub stop_file: Option<std::path::PathBuf>,
}

/// A final reply that says files are about to be written ("Writing report.md
/// now", "I'll create src/main.rs next") when none were.
fn announces_unwritten_work(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    if t.contains("already done")
        || t.contains("nothing to change")
        || t.contains("no changes needed")
    {
        return false;
    }
    let intent = [
        "writing ",
        "will write",
        "i'll write",
        "i will write",
        "now write",
        "next i",
        "i'll create",
        "i will create",
        "creating ",
        "will create",
        "let me write",
        "let me create",
        "going to write",
        "going to create",
        "now — ",
        " now.",
        " now:",
        " now!",
        "next step",
    ];
    intent.iter().any(|k| t.contains(k))
}

impl AgentSession {
    pub fn new(
        root: &std::path::Path,
        config: Config,
        options: AgentOptions,
    ) -> Result<Self, String> {
        let paths = HarnessPaths::new(root);
        let trusted = crate::config::is_trusted(&paths.root)
            || crate::config::is_trusted_harness_worktree(&paths.root);
        let profile = crate::config::workspace_profile(&paths.root);
        // Trusted workspaces may launch project-configured MCP servers; untrusted repos cannot.
        let mcp = if trusted {
            mcp_client::start_registry(&paths, options.approval == ApprovalMode::Auto)
                .map_err(|e| format!("MCP server startup failed: {e}"))?
        } else {
            McpRegistry {
                clients: Vec::new(),
                tools: Vec::new(),
                definitions: Vec::new(),
            }
        };
        // Reject malformed .harness/tools.json before any model call.
        tools::load_custom_tools(&paths)?;
        let (mut config, config_warnings) = config.effective_for_trust(trusted);
        for warning in &config_warnings {
            if options.quiet {
                eprintln!("uh: warning: {warning}");
            } else {
                ui::warn(warning);
            }
        }
        let mut role_name = options
            .role
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let explicit_target = [&options.provider, &options.model, &options.base_url]
            .iter()
            .any(|v| v.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false));
        if role_name.is_none() && !explicit_target && !config.hierarchy.director.is_empty() {
            role_name = Some("director".to_string());
        }
        let role_cfg = role_name.as_ref().and_then(|r| config.role_config(r));
        let role_max_steps = role_cfg.as_ref().and_then(|r| r.max_steps);
        if let Some(rc) = &role_cfg {
            if !rc.provider.trim().is_empty() {
                config.provider = rc.provider.trim().to_ascii_lowercase();
            }
            if !rc.model.trim().is_empty() {
                config.model = rc.model.trim().to_string();
            }
            if !rc.base_url.trim().is_empty() {
                config.base_url = rc.base_url.trim().trim_end_matches('/').to_string();
            }
        }
        let env_get = |key: &str| crate::credentials::env_or_stored(key);
        let selection = provider::load_selection();
        let target = provider::resolve_target(
            &TargetRequest {
                provider_override: options.provider.as_deref(),
                model_override: options.model.as_deref(),
                base_url_override: options.base_url.as_deref(),
                config: &config,
                selection: &selection,
            },
            &env_get,
        )?;
        let api_key =
            provider::resolve_api_key_for_target(options.api_key.as_deref(), &target, &env_get)?;
        let model = resolve_model_for_target(&target, api_key.as_deref())?;
        let mut model_source = if target.explicit_model.is_some() {
            target.model_source.clone()
        } else {
            format!("auto-detect ({})", target.provider_id)
        };
        let mut provider_source = target.provider_source.clone();
        let mut base_url_source = target.base_url_source.clone();
        if let (Some(role), Some(rc)) = (&role_name, &role_cfg) {
            if provider_source == "config"
                && rc.provider.trim().eq_ignore_ascii_case(&target.provider_id)
            {
                provider_source = format!("role:{role}");
            }
            if model_source == "config"
                && rc.model.trim() == target.explicit_model.as_deref().unwrap_or("")
            {
                model_source = format!("role:{role}");
            }
            if base_url_source == "config" && !rc.base_url.trim().is_empty() {
                base_url_source = format!("role:{role}");
            }
        }
        let max_steps = options
            .max_steps
            .or(role_max_steps)
            .unwrap_or(config.max_steps)
            .clamp(1, 100);
        let env_timeout = std::env::var("HARNESS_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok());
        let timeout_secs = options
            .timeout_secs
            .or(env_timeout)
            .unwrap_or(config.timeout_secs)
            .clamp(10, 1800);
        let parse_bool = |v: &str| match v.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        };
        let env_stream = env_get("HARNESS_STREAM").and_then(|v| parse_bool(&v));
        let stream = options.stream.or(env_stream).unwrap_or(config.stream);
        let env_retries = env_get("HARNESS_MAX_RETRIES").and_then(|v| v.trim().parse::<u32>().ok());
        let max_retries = options
            .max_retries
            .or(env_retries)
            .unwrap_or(config.max_retries)
            .clamp(0, 10);
        let env_retry_base =
            env_get("HARNESS_RETRY_BASE_MS").and_then(|v| v.trim().parse::<u64>().ok());
        let retry_base_ms = options
            .retry_base_ms
            .or(env_retry_base)
            .unwrap_or(200)
            .min(5000);
        let max_output_tokens = config.max_output_tokens;
        let context_tokens = if config.context_tokens > 0 {
            config.context_tokens
        } else {
            target.context_tokens
        };
        let usable_tokens = context_tokens
            .saturating_sub(max_output_tokens as u64)
            .max(1024);
        let profile_budget = (usable_tokens.saturating_mul(4)).min(usize::MAX as u64) as usize;
        let context_budget_chars = config.max_context_chars.min(profile_budget).max(4000);
        let mut sandbox = ResolvedSandbox::resolve(
            &config.sandbox,
            options.sandbox_mode,
            options.sandbox_network,
            &paths.root,
        )?;
        sandbox.attach_sources(&paths.root, &options.read_only_sources)?;
        let requested_sandbox = options.sandbox_mode.unwrap_or(config.sandbox.mode);
        let (approval, guard_warning) = crate::tools::guard_unsandboxed_auto(
            options.approval,
            requested_sandbox,
            sandbox.backend,
            options.yes,
        );
        if let Some(warning) = &guard_warning {
            if options.quiet {
                eprintln!("uh: warning: {warning}");
            } else {
                ui::warn(warning);
            }
        }
        let project = options
            .project
            .clone()
            .unwrap_or_else(|| context::load_context_project(&paths));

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

        let (
            session_id,
            resumed,
            messages,
            todos,
            used_prompt,
            used_completion,
            used_cost,
            cost_known,
            lock_path,
        ) = if let Some(id) = existing {
            let lock = memory::acquire_session_lock(&paths, &id)?;
            let events = memory::read_session_events(&paths, &id);
            let msgs = load_messages_from_events(&events);
            let td = load_todos_from_events(&events);
            let (pt, ct, cost, known) = load_usage_from_events(&events);
            let _ = memory::log_event(
                &paths,
                &id,
                json!({
                    "type": "session_resume",
                    "model": model,
                    "provider": target.provider_id,
                    "workspace": paths.root.to_string_lossy(),
                }),
            );
            (id, true, msgs, td, pt, ct, cost, known, lock)
        } else {
            let id = memory::new_session_id(&paths);
            let lock = memory::acquire_session_lock(&paths, &id)?;
            if let Err(e) = memory::log_session_start(&paths, &id, &model, false) {
                memory::release_session_lock(&lock);
                return Err(e);
            }
            (id, false, Vec::new(), Vec::new(), 0, 0, 0.0, false, lock)
        };

        if let Some(warning) = &guard_warning {
            let _ = memory::log_event(
                &paths,
                &session_id,
                json!({
                    "type": "sandbox_guard",
                    "warning": warning,
                    "approval": approval.label(),
                }),
            );
        }
        if !cfg!(test) && config.mind.enabled && approval != ApprovalMode::ReadOnly {
            if let Err(e) = crate::mind::sync_capabilities_if_due(&paths) {
                let _ = memory::log_event(
                    &paths,
                    &session_id,
                    json!({
                        "type": crate::mind::events::MIND_ERROR,
                        "op": "capability_sync",
                        "error": e,
                    }),
                );
            }
        }
        let (system_prompt, mind_node_ids) = context::build_system_prompt_tracked(
            &paths,
            &config,
            &project,
            approval.label(),
            trusted,
        );
        if !resumed && !mind_node_ids.is_empty() {
            let _ = memory::log_event(
                &paths,
                &session_id,
                json!({
                    "type": crate::mind::events::MIND_INJECT,
                    "node_ids": mind_node_ids,
                }),
            );
        }
        let forced_final = config.forced_final;
        let temperature = config.temperature;
        let mut session = Self {
            paths,
            config,
            session_id,
            model,
            base_url: target.base_url.clone(),
            api_key,
            provider_id: target.provider_id.clone(),
            provider_name: target.provider_name.clone(),
            provider_source,
            base_url_source,
            model_source,
            role: role_name,
            api: target.api,
            approval,
            yes: options.yes,
            profile,
            trusted,
            mcp,
            sandbox,
            max_steps,
            timeout_secs,
            quiet: options.quiet,
            stream,
            max_retries,
            retry_base_ms,
            max_output_tokens,
            temperature,
            forced_final,
            context_tokens,
            context_budget_chars,
            total_prompt_tokens: used_prompt,
            total_completion_tokens: used_completion,
            total_cost_usd: used_cost,
            cost_known,
            system_prompt,
            messages,
            todos,
            project,
            resumed,
            ended: false,
            skipped_hook_note: false,
            tool_call_counter: 0,
            lock_path: Some(lock_path),
            require_writes: options.require_writes,
            company: None,
            company_tools_only: false,
            stop_file: None,
        };
        if !config_warnings.is_empty() {
            let _ = memory::log_event(
                &session.paths,
                &session.session_id,
                json!({"type": "config_warning", "warnings": &config_warnings}),
            );
        }
        let _ = memory::log_event(
            &session.paths,
            &session.session_id,
            json!({
                "type": "runtime_config",
                "role": session.role,
                "profile": session.profile.label(),
                "provider": session.provider_id,
                "provider_source": session.provider_source,
                "base_url": session.base_url,
                "base_url_source": session.base_url_source,
                "model": session.model,
                "model_source": session.model_source,
                "stream": session.stream,
                "max_retries": session.max_retries,
                "context_tokens": session.context_tokens,
                "context_budget_chars": session.context_budget_chars,
                "sandbox": session.sandbox.label(),
            }),
        );
        if !session.resumed {
            session.run_session_start_hook();
        }
        Ok(session)
    }

    fn run_session_start_hook(&mut self) {
        let out = hooks::run_event_in(
            &self.paths,
            "session_start",
            &json!({"session": self.session_id, "model": self.model}),
            self.trusted,
            &self.sandbox,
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
            let out = hooks::run_event_in(
                &self.paths,
                "session_end",
                &json!({"session": self.session_id, "reason": reason}),
                self.trusted,
                &self.sandbox,
            );
            if out.ran() {
                let _ = memory::log_event(
                    &self.paths,
                    &self.session_id,
                    json!({"type": "hook", "event": "session_end", "results": out.results}),
                );
            }
        }
        if self.config.auto_learn
            && self.approval != ApprovalMode::ReadOnly
            && self.tool_call_counter > 0
        {
            match crate::learn::distill_session(&self.paths, &self.session_id) {
                Ok(out) => {
                    self.log_internal(json!({
                        "type": "learned",
                        "skill": out.skill_name,
                        "skill_path": out.skill_path,
                        "fact_id": out.fact_id,
                        "fact_created": out.fact_created,
                        "files_touched": out.files_touched.len(),
                    }));
                    if !self.quiet {
                        println!(
                            "{}",
                            ui::dim(&format!(
                                "  learned skill `{}` from this session (+ memory fact)",
                                out.skill_name
                            ))
                        );
                    }
                }
                Err(e) => {
                    self.log_internal(json!({"type": "learn_error", "error": e}));
                }
            }
        }
        memory::log_session_end(&self.paths, &self.session_id, reason);
        if let Some(lock) = self.lock_path.take() {
            memory::release_session_lock(&lock);
        }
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

    fn message_chars(m: &Message) -> usize {
        m.content.as_deref().unwrap_or("").chars().count()
            + m.tool_calls
                .as_ref()
                .map(|calls| {
                    calls
                        .iter()
                        .map(|c| c.function.name.len() + c.function.arguments.len() + 16)
                        .sum::<usize>()
                })
                .unwrap_or(0)
            + 16
    }

    fn context_chars(&self) -> usize {
        self.system_prompt.chars().count()
            + self.messages.iter().map(Self::message_chars).sum::<usize>()
    }

    /// Index of the request being worked on. Everything from here on is the
    /// current turn and must survive compaction.
    fn current_task_index(&self) -> Option<usize> {
        self.messages.iter().rposition(Message::is_user_task)
    }

    /// Bring the context under budget: drop the oldest whole turns, then
    /// shorten old tool results inside the current turn. The current request
    /// is never dropped. Returns the number of dropped messages.
    pub fn compact_if_needed(&mut self) -> usize {
        let budget = self.context_budget_chars.max(4000);
        if self.context_chars() <= budget {
            return 0;
        }
        let Some(task) = self.current_task_index() else {
            return 0;
        };
        let system_len = self.system_prompt.chars().count();
        let available = budget.saturating_sub(system_len + 1500).max(3000);
        let mut cut = 0usize;
        while cut < task {
            let remaining: usize = self.messages[cut..].iter().map(Self::message_chars).sum();
            if remaining <= available {
                break;
            }
            cut += 1;
            while cut < task && !self.messages[cut].is_user_task() {
                cut += 1;
            }
        }
        let dropped = self.drop_prefix(cut, "context budget exceeded");
        if self.context_chars() > budget {
            // Shrink well below the budget so this does not run on every step
            // (each rewrite also invalidates the provider's prompt cache).
            self.shrink_old_tool_results(budget / 10 * 7, "context budget exceeded");
        }
        dropped
    }

    /// Replace the oldest tool results with a short stub until the context is
    /// at most `target` chars. The newest results stay intact.
    fn shrink_old_tool_results(&mut self, target: usize, reason: &str) -> bool {
        const KEEP_RECENT: usize = 4;
        const HEAD: usize = 300;
        const NOTE: &str = "\n[older tool output shortened by the harness to save context; call the tool again if you need it]";
        let tools: Vec<usize> = (0..self.messages.len())
            .filter(|&i| self.messages[i].role == "tool")
            .collect();
        let old = &tools[..tools.len().saturating_sub(KEEP_RECENT)];
        let mut total = self.context_chars();
        let mut shortened = 0usize;
        for &i in old {
            if total <= target {
                break;
            }
            let content = self.messages[i].content.as_deref().unwrap_or("");
            let len = content.chars().count();
            if len <= HEAD + NOTE.len() {
                continue;
            }
            let stub: String = content.chars().take(HEAD).chain(NOTE.chars()).collect();
            total -= len - stub.chars().count();
            self.messages[i].content = Some(stub);
            shortened += 1;
        }
        if shortened == 0 {
            return false;
        }
        self.log_internal(json!({
            "type": "compaction",
            "dropped_messages": 0,
            "shortened_tool_results": shortened,
            "remaining_messages": self.messages.len(),
            "reason": reason,
            "note": "full transcript remains in the session log",
        }));
        if !self.quiet {
            println!(
                "{}",
                ui::dim(&format!(
                    "  context compacted: shortened {shortened} older tool result(s); full transcript kept in session log"
                ))
            );
        }
        true
    }

    /// Explicit `/compact`: drop all turns before the latest user turn.
    pub fn compact_now(&mut self) -> usize {
        let Some(task) = self.current_task_index() else {
            return 0;
        };
        self.drop_prefix(task, "manual compact")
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

    fn estimate_tokens(chars: usize) -> u64 {
        (chars as u64).div_ceil(4)
    }

    /// Compact once after a provider-reported context overflow.
    fn compact_for_overflow(&mut self) -> bool {
        if let Some(task) = self.current_task_index() {
            if task > 0 {
                self.drop_prefix(task, "context overflow");
                return true;
            }
        }
        // Single-turn overflow: the provider's real limit is below our estimate,
        // so shorten old tool results, then truncate what is still oversized.
        let target = self.context_chars() / 2;
        let mut changed = self.shrink_old_tool_results(target, "context overflow");
        for m in &mut self.messages {
            if let Some(content) = &m.content {
                let max = match m.role.as_str() {
                    "tool" => 4000,
                    "user" => 16000,
                    _ => 0,
                };
                if max > 0 && content.chars().count() > max {
                    m.content = Some(truncate_chars(content, max));
                    changed = true;
                }
            }
        }
        if changed {
            self.log_internal(json!({
                "type": "compaction",
                "dropped_messages": 0,
                "remaining_messages": self.messages.len(),
                "reason": "context overflow (truncated oversized messages)",
            }));
            if !self.quiet {
                println!(
                    "{}",
                    ui::dim(
                        "  context compacted: truncated oversized messages in the current turn"
                    )
                );
            }
        }
        changed
    }

    fn record_model_call(&mut self, reply: &ModelReply, retries: u32, duration_ms: u64) {
        let usage = &reply.usage;
        self.total_prompt_tokens += usage.prompt_tokens;
        self.total_completion_tokens += usage.completion_tokens;
        let cost = self.config.prices.get(&self.model).map(|p| {
            (usage.prompt_tokens as f64 * p.input_per_million
                + usage.completion_tokens as f64 * p.output_per_million)
                / 1_000_000.0
        });
        if let Some(c) = cost {
            self.total_cost_usd += c;
            self.cost_known = true;
        }
        self.log_internal(json!({
            "type": "model_call",
            "provider": self.provider_id,
            "model": self.model,
            "stream": self.stream,
            "prompt_tokens": usage.prompt_tokens,
            "completion_tokens": usage.completion_tokens,
            "total_tokens": usage.total_tokens,
            "cost_usd": cost,
            "duration_ms": duration_ms,
            "retries": retries,
            "finish_reason": reply.finish_reason,
            "tool_calls": reply.tool_calls.len(),
            "session_prompt_tokens": self.total_prompt_tokens,
            "session_completion_tokens": self.total_completion_tokens,
            "session_cost_usd": if self.cost_known { Some(self.total_cost_usd) } else { None },
        }));
    }

    fn complete_with_retries(
        &mut self,
        include_tools: bool,
        budget_note: Option<&str>,
    ) -> Result<ModelReply, CompleteError> {
        let mut tool_defs = if include_tools && !self.company_tools_only {
            tools::tool_definitions_for(&self.paths).map_err(CompleteError::Other)?
        } else {
            Vec::new()
        };
        if include_tools && !self.company_tools_only {
            tool_defs.extend(self.mcp.definitions.iter().cloned());
        }
        if include_tools {
            if let Some(binding) = &self.company {
                tool_defs.extend(crate::company::tool_definitions(binding));
            }
        }
        let req = provider::ModelRequest {
            model: &self.model,
            system: &self.system_prompt,
            messages: &self.messages,
            tools: if include_tools {
                Some(tool_defs.as_slice())
            } else {
                None
            },
            budget_note,
            max_tokens: self.max_output_tokens,
            temperature: self.temperature,
            stream: self.stream,
        };
        let provider = provider::provider_for(self.api);
        let body = provider.build_body(&req).map_err(CompleteError::Other)?;
        let url = provider.endpoint_url(&self.base_url);
        let headers = provider.request_headers(self.api_key.as_deref());
        let timeout = Duration::from_secs(self.timeout_secs);
        let max_attempts = self.max_retries as usize + 1;
        let mut last_error: Option<CompleteError> = None;

        for attempt in 0..max_attempts {
            let started = Instant::now();
            let result = http::post_json(&url, &headers, &body.to_string(), timeout);
            match result {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    match provider.parse_response(&resp.body, self.stream) {
                        Ok(reply) => {
                            let ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
                            self.record_model_call(&reply, attempt as u32, ms);
                            return Ok(reply);
                        }
                        Err(e) => {
                            if is_context_overflow(resp.status, &resp.body) {
                                return Err(CompleteError::ContextOverflow(e));
                            }
                            return Err(CompleteError::Other(format!("model response error: {e}")));
                        }
                    }
                }
                Ok(resp) => {
                    let retryable = matches!(resp.status, 408 | 409 | 429) || resp.status >= 500;
                    let overflow = is_context_overflow(resp.status, &resp.body);
                    let msg = format!(
                        "model endpoint returned HTTP {}: {}",
                        resp.status,
                        truncate_chars(resp.body.trim(), 1500)
                    );
                    let err = if overflow {
                        CompleteError::ContextOverflow(msg)
                    } else {
                        CompleteError::Other(msg)
                    };
                    if retryable && attempt + 1 < max_attempts {
                        let delay = self
                            .retry_base_ms
                            .saturating_mul(1u64 << attempt.min(6))
                            .min(2000);
                        self.log_internal(json!({
                            "type": "retry",
                            "attempt": attempt + 1,
                            "max_attempts": max_attempts,
                            "status": resp.status,
                            "delay_ms": delay,
                            "reason": truncate_chars(resp.body.trim(), 200),
                        }));
                        if !self.quiet {
                            println!(
                                "{}",
                                ui::dim(&format!(
                                    "  transient HTTP {}; retrying in {}ms (attempt {}/{})",
                                    resp.status,
                                    delay,
                                    attempt + 2,
                                    max_attempts
                                ))
                            );
                        }
                        if delay > 0 {
                            thread::sleep(Duration::from_millis(delay));
                        }
                        last_error = Some(err);
                        continue;
                    }
                    return Err(err);
                }
                Err(e) => {
                    let msg = format!("model request failed ({url}): {e}");
                    let err = CompleteError::Other(msg);
                    if attempt + 1 < max_attempts {
                        let delay = self
                            .retry_base_ms
                            .saturating_mul(1u64 << attempt.min(6))
                            .min(2000);
                        self.log_internal(json!({
                            "type": "retry",
                            "attempt": attempt + 1,
                            "max_attempts": max_attempts,
                            "transport_error": e,
                            "delay_ms": delay,
                        }));
                        if !self.quiet {
                            println!(
                                "{}",
                                ui::dim(&format!(
                                    "  transport error; retrying in {}ms (attempt {}/{})",
                                    delay,
                                    attempt + 2,
                                    max_attempts
                                ))
                            );
                        }
                        if delay > 0 {
                            thread::sleep(Duration::from_millis(delay));
                        }
                        last_error = Some(err);
                        continue;
                    }
                    return Err(err);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| CompleteError::Other("model request failed".to_string())))
    }

    fn complete_with_recovery(
        &mut self,
        include_tools: bool,
        budget_note: Option<&str>,
    ) -> Result<ModelReply, CompleteError> {
        match self.complete_with_retries(include_tools, budget_note) {
            Ok(r) => Ok(r),
            Err(CompleteError::ContextOverflow(msg)) => {
                let before = self.messages.len();
                if !self.compact_for_overflow() {
                    return Err(CompleteError::ContextOverflow(msg));
                }
                self.log_internal(json!({
                    "type": "overflow_recovery",
                    "error": truncate_chars(&msg, 500),
                    "messages_before": before,
                    "messages_after": self.messages.len(),
                    "context_budget_chars": self.context_budget_chars,
                }));
                if !self.quiet {
                    println!(
                        "{}",
                        ui::dim(
                            "  context overflow reported by model; compacted context and retrying once"
                        )
                    );
                }
                self.complete_with_retries(include_tools, budget_note)
            }
            Err(e) => Err(e),
        }
    }

    pub fn estimated_context_tokens(&self) -> u64 {
        Self::estimate_tokens(self.context_chars())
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
            let pre = hooks::run_event_in(
                &self.paths,
                "pre_tool",
                &json!({"tool": name, "arguments": args, "session": self.session_id}),
                self.trusted,
                &self.sandbox,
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
        let mut result = if name.starts_with("flywheel_") {
            match &self.company {
                Some(binding) => crate::company::execute_tool_for_binding(binding, name, &args),
                None => tools::ToolResult::err(format!("Unknown tool `{name}`")),
            }
        } else if self.company_tools_only {
            tools::ToolResult::err(format!(
                "Tool `{name}` is not available to this company agent; use the flywheel_* company tools."
            ))
        } else if name == "delegate" {
            self.run_delegate(&args)
        } else if name.starts_with("mcp_") || self.mcp.tools.iter().any(|t| t.exposed_name == name)
        {
            self.run_mcp_tool(name, &args)
        } else {
            let ctx = tools::ToolContext {
                paths: self.paths.clone(),
                approval: self.approval,
                trusted: self.trusted,
                session_id: self.session_id.clone(),
                sandbox: self.sandbox.clone(),
            };
            tools::execute_tool(&ctx, name, &args)
        };
        if let Some(items) = result.todo_items.take() {
            self.todos = items;
        }
        if result.mutated {
            self.log_internal(
                json!({"type": "file_mutated", "tool": name, "session": self.session_id}),
            );
        }
        self.capture_tool_gap(name, &args, &result);
        if self.trusted {
            let post = hooks::run_event_in(
                &self.paths,
                "post_tool",
                &json!({"tool": name, "arguments": args, "is_error": result.is_error, "mutated": result.mutated, "session": self.session_id}),
                self.trusted,
                &self.sandbox,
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

    fn log_mind_gap_node(&mut self, node: &crate::mind::Node, demand_delta: f64) {
        let effective = crate::mind::effective_demand(node, crate::util::unix_millis(), 14.0);
        self.log_internal(json!({
            "type": crate::mind::events::MIND_GAP,
            "key": node.key,
            "node_id": node.id,
            "demand_delta": demand_delta,
            "effective_demand": effective,
        }));
    }

    fn log_adopted_call(&self, exposed_name: &str, outcome: &str) {
        if exposed_name.starts_with("adopted_") {
            let _ = crate::memory::log_event(
                &self.paths,
                &self.session_id,
                crate::adopted::evidence::adopted_call_event(exposed_name, outcome),
            );
        }
    }

    fn log_mind_error(&mut self, op: &str, error: &str) {
        self.log_internal(json!({
            "type": crate::mind::events::MIND_ERROR,
            "op": op,
            "error": error,
        }));
    }

    fn capture_tool_gap(&mut self, name: &str, args: &Value, result: &tools::ToolResult) {
        let read_only = self.approval == ApprovalMode::ReadOnly;
        if !crate::mind::capture_enabled(&self.config, read_only) {
            return;
        }
        if result.unknown_tool {
            let key = format!("missing_tool:{name}");
            let signal = crate::mind::GapSignal {
                key,
                title: format!("Missing tool: {name}"),
                body: format!("Model requested unknown tool `{name}`"),
                demand: 1.0,
                origin: crate::mind::Origin::Agent,
            };
            match crate::mind::record_gap(signal, &self.paths.root, Some(&self.session_id)) {
                Ok(node) => self.log_mind_gap_node(&node, 1.0),
                Err(e) => self.log_mind_error("record_gap", &e),
            }
        }
        if name == "run_command" {
            if let Some(cmd) = args.get("command").and_then(|v| v.as_str()) {
                if let Some(sig) = crate::mind::command_signature(cmd) {
                    match crate::mind::observe_command(
                        &sig,
                        &self.paths.root,
                        Some(&self.session_id),
                    ) {
                        Ok(Some((node, delta))) => self.log_mind_gap_node(&node, delta),
                        Ok(None) => {}
                        Err(e) => self.log_mind_error("observe_command", &e),
                    }
                }
            }
        }
        if result.is_error && matches!(name, "run_build" | "run_test" | "run_lint") {
            let stack = self
                .project
                .primary()
                .map(|s| s.kind.clone())
                .unwrap_or_else(|| "project".to_string());
            let check = match name {
                "run_build" => "build",
                "run_test" => "test",
                _ => "lint",
            };
            let failing_command = self.project.primary().and_then(|s| match name {
                "run_build" => s.build.clone(),
                "run_test" => s.test.clone(),
                _ => s.lint.clone(),
            });
            match crate::mind::observe_failure_with_command(
                &stack,
                check,
                failing_command.as_deref(),
                &result.content,
                &self.paths.root,
                Some(&self.session_id),
            ) {
                Ok(Some((node, delta))) => self.log_mind_gap_node(&node, delta),
                Ok(None) => {}
                Err(e) => self.log_mind_error("observe_failure", &e),
            }
        }
    }

    /// Hosted-site tool call. Site access: off = never; ask = prompt in
    /// interactive sessions, and in unattended (auto) runs only tools the
    /// site marks read-only; auto = allowed (still blocked in read-only mode
    /// unless the tool is read-only).
    fn run_site_tool(
        &mut self,
        exposed_name: &str,
        site_name: &str,
        tool_name: &str,
        args: &Value,
    ) -> tools::ToolResult {
        let home = crate::util::harness_home();
        let site = match crate::sites::get_site(&home, site_name) {
            Ok(s) => s,
            Err(e) => return tools::ToolResult::err(e),
        };
        let read_only = site
            .tools
            .iter()
            .any(|t| t.name == tool_name && t.read_only);
        if site.access == "off" {
            return tools::ToolResult::err(format!(
                "Agent access to site `{site_name}` is off (Sites card or `uh site access {site_name} auto`)"
            ));
        }
        match self.approval {
            ApprovalMode::ReadOnly if !read_only => {
                return tools::ToolResult::err(
                    "Site tools that change things are disabled in read-only mode",
                );
            }
            ApprovalMode::Ask if site.access != "auto" && !read_only => {
                ui::warn(&format!(
                    "Approval required: site tool `{tool_name}` on `{site_name}`"
                ));
                println!(
                    "{}",
                    ui::dim(&format!(
                        "arguments: {}",
                        truncate_chars(&args.to_string(), 1200)
                    ))
                );
                if !ui::confirm(&format!("Allow {site_name}:{tool_name}?")) {
                    return tools::ToolResult::err(format!(
                        "User denied site tool `{exposed_name}`"
                    ));
                }
            }
            ApprovalMode::Auto if site.access != "auto" && !read_only => {
                return tools::ToolResult::err(format!(
                    "Site `{site_name}` is set to ask before agents use tools that change things, and this run is unattended. Set it to Allow on the Sites card (or `uh site access {site_name} auto`) to let agents call `{tool_name}`."
                ));
            }
            _ => {}
        }
        self.log_internal(json!({"type": "site_tool", "site": site_name, "tool": tool_name}));
        match crate::sites::call_site_tool(&home, site_name, tool_name, args) {
            Ok(text) => tools::ToolResult::ok(format!(
                "[site {site_name}:{tool_name}]\n{}",
                crate::mind::neutralize_for_prompt(&text)
            )),
            Err(e) => tools::ToolResult::err(format!(
                "site `{site_name}` tool `{tool_name}` failed: {}",
                crate::mind::neutralize_for_prompt(&e)
            )),
        }
    }

    fn run_mcp_tool(&mut self, exposed_name: &str, args: &Value) -> tools::ToolResult {
        let Some(meta) = self
            .mcp
            .tools
            .iter()
            .find(|t| t.exposed_name == exposed_name)
            .cloned()
        else {
            return tools::ToolResult::err(format!("Unknown MCP tool `{exposed_name}`"));
        };
        if let Some(site_name) = &meta.site {
            return self.run_site_tool(exposed_name, site_name, &meta.tool_name, args);
        }
        if self.approval == ApprovalMode::ReadOnly {
            self.log_adopted_call(exposed_name, "denied");
            return tools::ToolResult::err("MCP tool execution is disabled in read-only mode");
        }
        if self.approval == ApprovalMode::Ask {
            ui::warn(&format!(
                "Approval required: external MCP tool `{exposed_name}` (server `{}`)",
                meta.server
            ));
            println!(
                "{}",
                ui::dim(&format!(
                    "arguments: {}",
                    truncate_chars(&args.to_string(), 1200)
                ))
            );
            if !ui::confirm(&format!(
                "Allow MCP tool `{}:{}`?",
                meta.server, meta.tool_name
            )) {
                self.log_adopted_call(exposed_name, "denied");
                return tools::ToolResult::err(format!(
                    "User denied MCP tool `{exposed_name}` on server `{}`",
                    meta.server
                ));
            }
        }
        if let Some(slug) = &meta.adopted_cli {
            let home = crate::util::harness_home();
            let res = match crate::adopted::run_cli_tool_at(&home, &self.paths.root, slug, args) {
                Ok(text) => tools::ToolResult::ok(format!(
                    "[adopted {}:run]\n{}",
                    slug,
                    crate::mind::neutralize_for_prompt(&text)
                )),
                Err(e) => tools::ToolResult::err(format!(
                    "adopted cli `{slug}` error: {}",
                    crate::mind::neutralize_for_prompt(&e)
                )),
            };
            self.log_adopted_call(exposed_name, if res.is_error { "tool_error" } else { "ok" });
            return res;
        }
        let Some(client) = self
            .mcp
            .clients
            .iter_mut()
            .find(|c| c.server_name() == meta.server)
        else {
            return tools::ToolResult::err(format!("MCP server `{}` is not running", meta.server));
        };
        let adopted = meta.server.starts_with("adopted_");
        let call_res = client.call_tool(&meta.tool_name, args);
        if adopted {
            let outcome = match &call_res {
                Ok(_) => "ok",
                Err(e)
                    if e.to_ascii_lowercase().contains("timeout")
                        || e.to_ascii_lowercase().contains("timed out") =>
                {
                    "timeout"
                }
                Err(_) => "tool_error",
            };
            self.log_adopted_call(exposed_name, outcome);
        }
        match call_res {
            Ok(text) => {
                let text = if adopted {
                    crate::util::truncate_chars(&crate::mind::neutralize_for_prompt(&text), 12_000)
                } else {
                    text
                };
                tools::ToolResult::ok(format!(
                    "[{} {}:{}]\n{}",
                    if adopted { "adopted" } else { "mcp" },
                    meta.server,
                    meta.tool_name,
                    text
                ))
            }
            Err(e) => tools::ToolResult::err(e),
        }
    }

    fn run_delegate(&mut self, args: &Value) -> tools::ToolResult {
        let task_text = match args.get("task").and_then(|v| v.as_str()) {
            Some(t) if !t.trim().is_empty() => t.trim().to_string(),
            _ => return tools::ToolResult::err("delegate requires a non-empty `task` string"),
        };
        let mut role = args
            .get("role")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        if role.is_none() && !self.config.hierarchy.worker.is_empty() {
            role = Some("worker".to_string());
        }
        let max_steps = args
            .get("max_steps")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .unwrap_or(4)
            .clamp(1, 16);
        if self.approval == ApprovalMode::ReadOnly {
            return tools::ToolResult::err("delegate is disabled in read-only mode");
        }
        if self.approval == ApprovalMode::Ask {
            ui::warn("Approval required: delegate task to an isolated git worktree child agent");
            println!(
                "{}",
                ui::dim(&format!(
                    "role: {}\nmax_steps: {max_steps}\ntask: {}",
                    role.as_deref().unwrap_or("(inherit)"),
                    truncate_chars(&task_text, 1000)
                ))
            );
            if !ui::confirm("Allow delegate to create a worktree and run a child agent?") {
                return tools::ToolResult::err("User denied delegate task");
            }
        }
        if !tasks::is_git_repo(&self.paths.root) {
            return tools::ToolResult::err(
                "delegate requires a git repository workspace (initialize git and commit before delegating)",
            );
        }
        let title = task_text.lines().next().unwrap_or(&task_text);
        let task = match tasks::add_task(
            &self.paths,
            title,
            role.as_deref().unwrap_or(""),
            &self.session_id,
        ) {
            Ok(t) => t,
            Err(e) => return tools::ToolResult::err(format!("task board: {e}")),
        };
        let (wt, branch) = match tasks::create_worktree(&self.paths.root, &self.paths, &task.id) {
            Ok(v) => v,
            Err(e) => {
                let _ = tasks::update_task(
                    &self.paths,
                    &task.id,
                    Some("failed"),
                    None,
                    Some(&format!("worktree creation failed: {e}")),
                    None,
                    None,
                    None,
                    None,
                );
                return tools::ToolResult::err(format!("delegate worktree creation failed: {e}"));
            }
        };
        let wt_s = wt.to_string_lossy().to_string();
        let _ = tasks::update_task(
            &self.paths,
            &task.id,
            Some("in_progress"),
            role.as_deref(),
            Some("child agent running in isolated worktree"),
            Some(&wt_s),
            Some(&branch),
            None,
            None,
        );
        let role_known = role
            .as_ref()
            .map(|r| self.config.has_role(r))
            .unwrap_or(false);
        let child_opts = AgentOptions {
            model: if role_known {
                None
            } else {
                Some(self.model.clone())
            },
            provider: if role_known {
                None
            } else {
                Some(self.provider_id.clone())
            },
            role: role.clone(),
            base_url: if role_known {
                None
            } else {
                Some(self.base_url.clone())
            },
            api_key: if role_known {
                None
            } else {
                self.api_key.clone()
            },
            max_steps: Some(max_steps),
            approval: self.approval,
            yes: self.yes,
            session_id: None,
            resume: false,
            quiet: true,
            timeout_secs: None,
            stream: None,
            max_retries: None,
            retry_base_ms: None,
            sandbox_mode: Some(self.sandbox.backend),
            sandbox_network: Some(self.sandbox.network),
            project: None,
            read_only_sources: Vec::new(),
            require_writes: false,
        };
        let mut child = match AgentSession::new(&wt, self.config.clone(), child_opts) {
            Ok(c) => c,
            Err(e) => {
                let _ = tasks::update_task(
                    &self.paths,
                    &task.id,
                    Some("failed"),
                    None,
                    Some(&format!("child session failed to start: {e}")),
                    Some(&wt_s),
                    Some(&branch),
                    None,
                    None,
                );
                return tools::ToolResult::err(format!(
                    "delegate child session failed to start: {e} (worktree {wt_s} kept for inspection)"
                ));
            }
        };
        let child_sid = child.session_id.clone();
        let outcome = child.send(&task_text);
        child.finish(if outcome.is_ok() {
            "task-complete"
        } else {
            "task-error"
        });
        match outcome {
            Err(e) => {
                let _ = tasks::update_task(
                    &self.paths,
                    &task.id,
                    Some("failed"),
                    None,
                    Some(&format!("child session error: {e}")),
                    Some(&wt_s),
                    Some(&branch),
                    Some(&child_sid),
                    None,
                );
                tools::ToolResult::err(format!(
                    "Delegated task {} failed in worktree {} (branch {branch}, session {child_sid}): {e}. Parent workspace untouched; worktree kept for inspection.",
                    task.id, wt_s
                ))
            }
            Ok(outcome) => {
                let changed = tasks::worktree_changed_files(&wt);
                match tasks::commit_worktree(&wt, &format!("uh task {}: {}", task.id, title)) {
                    Err(e) => {
                        let _ = tasks::update_task(
                            &self.paths,
                            &task.id,
                            Some("failed"),
                            None,
                            Some(&format!("commit failed: {e}")),
                            Some(&wt_s),
                            Some(&branch),
                            Some(&child_sid),
                            Some(&outcome.text),
                        );
                        tools::ToolResult::err(format!(
                            "Delegated task {} finished but committing worktree changes failed: {e} (worktree {wt_s} kept)",
                            task.id
                        ))
                    }
                    Ok(committed) => {
                        let _ = tasks::update_task(
                            &self.paths,
                            &task.id,
                            Some("done"),
                            None,
                            Some("completed in worktree; awaiting parent review/merge"),
                            Some(&wt_s),
                            Some(&branch),
                            Some(&child_sid),
                            Some(&outcome.text),
                        );
                        let files = if changed.is_empty() {
                            "(no workspace file changes)".to_string()
                        } else {
                            changed.join(", ")
                        };
                        tools::ToolResult::ok(format!(
                            "Delegated task {} completed.\nWorktree: {} (branch {})\nChild session: {}\nSteps: {} · tool calls: {} · tokens: {}\nCommitted: {}\nChanged files: {}\nSummary: {}\n\nParent workspace was NOT modified. Review the worktree/changes, then merge with `uh tasks merge {}` (the merge gate refuses on conflicts and keeps the parent intact).",
                            task.id,
                            wt_s,
                            branch,
                            child_sid,
                            outcome.steps,
                            outcome.tool_calls,
                            outcome.total_tokens,
                            if committed { "yes" } else { "no changes" },
                            files,
                            truncate_chars(&outcome.text, 2000),
                            task.id
                        ))
                        .mutated()
                    }
                }
            }
        }
    }

    /// Send one user message and run the complete tool loop for it.
    pub fn send(&mut self, prompt: &str) -> Result<SendOutcome, String> {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return Err("prompt must not be empty".to_string());
        }
        let start_prompt = self.total_prompt_tokens;
        let start_completion = self.total_completion_tokens;
        let start_cost = self.total_cost_usd;
        let start_cost_known = self.cost_known;
        let make_outcome = |session: &AgentSession,
                            text: String,
                            steps: usize,
                            tool_calls: usize,
                            budget_exhausted: bool| {
            let prompt_tokens = session.total_prompt_tokens.saturating_sub(start_prompt);
            let completion_tokens = session
                .total_completion_tokens
                .saturating_sub(start_completion);
            let cost_usd = if session.cost_known
                && (start_cost_known || session.total_cost_usd != start_cost)
            {
                Some(session.total_cost_usd - if start_cost_known { start_cost } else { 0.0 })
            } else {
                None
            };
            SendOutcome {
                text,
                steps,
                tool_calls,
                budget_exhausted,
                prompt_tokens,
                completion_tokens,
                total_tokens: prompt_tokens + completion_tokens,
                cost_usd,
            }
        };

        let user_msg = Message::user(prompt);
        self.messages.push(user_msg.clone());
        self.log_message(&user_msg);
        let mut tool_calls_total = 0usize;
        let mut empty_nudges = 0usize;
        let mut wrote_files = false;
        let mut write_nudged = false;

        for step in 1..=self.max_steps {
            if self.stop_file.as_ref().is_some_and(|f| f.exists()) {
                return Err("stopped: the run was cancelled".to_string());
            }
            self.compact_if_needed();
            // Budget warning: workers that keep reading run out of steps with
            // nothing written. Three steps before the end, tell them to write.
            let left = self.max_steps + 1 - step;
            if self.max_steps >= 8 && left == 3 && step > 1 {
                let warn = Message::harness_note(
                    "[harness] Only 3 steps left in this turn. Stop reading and exploring now: write or edit the deliverable files with what you already know (partial but working is better than nothing), then give your final summary.",
                );
                self.log_message(&warn);
                self.messages.push(warn);
            }
            let reply = match self.complete_with_recovery(true, None) {
                Ok(r) => r,
                Err(e) => {
                    let msg = e.message();
                    self.log_internal(json!({"type": "error", "step": step, "error": msg}));
                    return Err(msg);
                }
            };
            let has_calls = !reply.tool_calls.is_empty();
            let content_opt = if reply.content.trim().is_empty() {
                None
            } else {
                Some(reply.content.trim().to_string())
            };
            // Reasoning models (gpt-oss, qwen3, Muse) sometimes spend a whole
            // reply thinking and return no text and no tool call. That is not
            // a finished answer: nudge them to act instead of ending the turn.
            if !has_calls && content_opt.is_none() && empty_nudges < 2 && step < self.max_steps {
                empty_nudges += 1;
                let truncated = reply.finish_reason == "length";
                if truncated {
                    self.max_output_tokens = (self.max_output_tokens.max(1024) * 2).min(32_768);
                }
                self.log_internal(json!({
                    "type": "empty_reply_nudge",
                    "step": step,
                    "finish_reason": reply.finish_reason,
                    "max_output_tokens": self.max_output_tokens,
                }));
                let nudge = Message::harness_note(if truncated {
                    "Your last reply ran out of output tokens before producing anything. Keep reasoning short and act now: call a tool (write_file, edit_file, run_command, read_file, ...) or give your final answer."
                } else {
                    "Your last reply was empty. Continue the task now: call a tool (write_file, edit_file, run_command, read_file, ...) or, if the task is complete, give your final answer."
                });
                self.messages.push(nudge.clone());
                self.log_message(&nudge);
                continue;
            }
            let assistant = Message::assistant(content_opt.clone(), reply.tool_calls.clone());
            self.messages.push(assistant.clone());
            self.log_message(&assistant);
            if let Some(c) = &content_opt {
                if !self.quiet {
                    println!("{} {}", ui::magenta("uh›"), c);
                }
            }
            // Constructor workers often end with "writing report.md now" and
            // no write at all. Send that back once while steps remain.
            if !has_calls
                && self.require_writes
                && !wrote_files
                && !write_nudged
                && step < self.max_steps
                && announces_unwritten_work(content_opt.as_deref().unwrap_or(""))
            {
                write_nudged = true;
                let nudge = Message::harness_note(
                    "[harness] You ended your turn without writing any file — nothing you described exists yet. Do it now: call write_file / edit_file to create or change the files this task requires, then finish with a short summary. (If the existing files already fully satisfy the task, reply ALREADY DONE and stop.)",
                );
                self.log_message(&nudge);
                self.messages.push(nudge);
                continue;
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
                    "prompt_tokens": self.total_prompt_tokens.saturating_sub(start_prompt),
                    "completion_tokens": self.total_completion_tokens.saturating_sub(start_completion),
                }));
                return Ok(make_outcome(self, text, step, tool_calls_total, false));
            }
            for call in &reply.tool_calls {
                self.tool_call_counter += 1;
                tool_calls_total += 1;
                let (content, is_error) = self.run_tool_call(call);
                if !is_error
                    && matches!(
                        call.function.name.as_str(),
                        "write_file" | "edit_file" | "apply_patch" | "multi_edit" | "run_command"
                    )
                {
                    wrote_files = true;
                }
                let tool_msg = Message::tool(&call.id, &content);
                self.messages.push(tool_msg.clone());
                self.log_message(&tool_msg);
            }
        }

        // Step budget exhausted: ask once for a plain final answer with no tools
        // (unless loop policy disabled forced_final).
        if !self.forced_final {
            let msg = format!(
                "Step budget exhausted after {} step(s) and forced_final is disabled by loop policy; stopping without a final model call.",
                self.max_steps
            );
            self.log_internal(json!({"type": "error", "error": msg}));
            return Err(msg);
        }
        self.compact_if_needed();
        let note = "Tool/step budget reached. Do not call more tools. Answer now using the conversation and tool results above. Report exactly what was done and verified, and what remains unresolved. Never claim actions that were not performed.";
        match self.complete_with_recovery(false, Some(note)) {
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
                    "prompt_tokens": self.total_prompt_tokens.saturating_sub(start_prompt),
                    "completion_tokens": self.total_completion_tokens.saturating_sub(start_completion),
                }));
                Ok(make_outcome(
                    self,
                    text,
                    self.max_steps,
                    tool_calls_total,
                    true,
                ))
            }
            Err(e) => {
                let msg = format!(
                    "Step budget reached and the final answer request failed: {}",
                    e.message()
                );
                self.log_internal(json!({"type": "error", "error": msg}));
                Err(msg)
            }
        }
    }
}

impl Drop for AgentSession {
    fn drop(&mut self) {
        if let Some(lock) = self.lock_path.take() {
            memory::release_session_lock(&lock);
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

    fn read_http_request(stream: &mut TcpStream) -> Result<String, std::io::Error> {
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let header_end;
        loop {
            match stream.read(&mut buf) {
                Ok(0) => return Ok(String::new()),
                Ok(n) => {
                    raw.extend_from_slice(&buf[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = pos;
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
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
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(String::from_utf8_lossy(&raw[header_end + 4..]).to_string())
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
                            let body = read_http_request(&mut stream).unwrap_or_default();
                            let _ = tx.send(body);
                            let out = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                resp.len(),
                                resp
                            );
                            // A failed read/write on one connection must not kill
                            // the listener or skip the remaining scripted responses.
                            let _ = stream.write_all(out.as_bytes());
                            let _ = stream.flush();
                            break;
                        }
                        Err(_) => {
                            if start.elapsed() > StdDuration::from_secs(20) {
                                return;
                            }
                            thread::sleep(StdDuration::from_millis(10));
                        }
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
    fn worker_that_only_announces_a_write_is_sent_back_once() {
        let (_tmp, root) = setup_workspace();
        let (base, rx) = fake_server(vec![
            final_response("All patterns extracted. Writing report.md now."),
            tool_call_response(
                "call_1",
                "write_file",
                r##"{"path":"report.md","content":"# Report\n"}"##,
            ),
            final_response("Wrote report.md."),
        ]);
        let mut opts = base_options(&base);
        opts.max_steps = Some(10);
        opts.approval = ApprovalMode::Auto;
        opts.require_writes = true;
        opts.yes = true;
        let mut session = AgentSession::new(&root, Config::default(), opts).unwrap();
        let out = session.send("Write report.md").unwrap();
        assert_eq!(out.text, "Wrote report.md.");
        assert!(root.join("report.md").exists());
        let _ = rx.recv_timeout(StdDuration::from_secs(3)).unwrap();
        let second = rx.recv_timeout(StdDuration::from_secs(3)).unwrap();
        assert!(second.contains("without writing any file"), "{second}");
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
    fn harness_notes_never_replace_the_task_during_compaction() {
        let (_tmp, root) = setup_workspace();
        let mut session = AgentSession::new(
            &root,
            Config {
                max_context_chars: 30_000,
                ..Default::default()
            },
            AgentOptions {
                model: Some("fake-model".into()),
                base_url: Some("http://127.0.0.1:9/v1".into()),
                quiet: true,
                ..Default::default()
            },
        )
        .unwrap();
        let has = |s: &AgentSession, t: &str| {
            s.messages
                .iter()
                .any(|m| m.content.as_deref().is_some_and(|c| c.contains(t)))
        };
        session.messages.push(Message::user("OLD-TURN"));
        session.messages.push(Message::tool("o", &"z".repeat(4000)));
        session.messages.push(Message::user("THE-TASK"));
        for i in 0..12 {
            let body = format!("RESULT-{i} {}", "a".repeat(4000));
            session.messages.push(Message::tool("x", &body));
        }
        session
            .messages
            .push(Message::harness_note("[harness] Only 3 steps left"));
        assert!(session.compact_if_needed() > 0);
        assert!(has(&session, "THE-TASK"), "the task was dropped");
        assert!(!has(&session, "OLD-TURN"), "finished turns go first");
        assert!(session.context_chars() <= session.context_budget_chars);
        // The newest tool result is intact; the oldest is a stub.
        let tools: Vec<&str> = session
            .messages
            .iter()
            .filter(|m| m.role == "tool")
            .filter_map(|m| m.content.as_deref())
            .collect();
        assert_eq!(tools.len(), 12);
        assert!(tools[11].len() > 4000);
        assert!(tools[0].contains("shortened by the harness"));
        // Manual and overflow compaction keep the task as well.
        session.compact_now();
        session.compact_for_overflow();
        assert!(has(&session, "THE-TASK"));
        // Logs from older versions carry no flag.
        assert!(!Message::user("[harness] Only 3 steps left in this turn.").is_user_task());
    }

    #[test]
    fn session_lock_blocks_concurrent_resume_until_finished() {
        let (_tmp, root) = setup_workspace();
        let mut first = AgentSession::new(
            &root,
            Config::default(),
            base_options("http://127.0.0.1:9/v1"),
        )
        .unwrap();
        let id = first.session_id.clone();
        let mut opts = base_options("http://127.0.0.1:9/v1");
        opts.resume = true;
        opts.session_id = Some(id.clone());
        let err = AgentSession::new(&root, Config::default(), opts.clone())
            .err()
            .expect("second resume must be locked");
        assert!(err.contains("already locked"), "{err}");
        first.finish("exit");
        let mut second = AgentSession::new(&root, Config::default(), opts).unwrap();
        assert!(second.resumed);
        second.finish("exit");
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
