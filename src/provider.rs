//! Model provider seam: built-in provider profiles, user model selection,
//! OpenAI-compatible transport, and a native Anthropic Messages adapter.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::agent::{FunctionCall, Message, ModelReply, ToolCall, Usage};
use crate::config::{Config, DEFAULT_BASE_URL};
use crate::http;
use crate::tools::ToolDefinition;
use crate::util::{harness_home, truncate_chars, write_atomic};

pub const ANTHROPIC_VERSION: &str = "2023-06-01";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ApiKind {
    OpenAiCompatible,
    Anthropic,
}

impl ApiKind {
    pub fn label(self) -> &'static str {
        match self {
            ApiKind::OpenAiCompatible => "openai_compatible",
            ApiKind::Anthropic => "anthropic",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProviderProfile {
    pub id: &'static str,
    pub name: &'static str,
    pub api: ApiKind,
    pub base_url: &'static str,
    pub env_key: &'static str,
    pub local: bool,
    pub context_tokens: u64,
    pub default_model: &'static str,
    pub note: &'static str,
}

pub fn builtin_profiles() -> Vec<ProviderProfile> {
    vec![
        ProviderProfile {
            id: "ollama",
            name: "Ollama (local)",
            api: ApiKind::OpenAiCompatible,
            base_url: "http://127.0.0.1:11434/v1",
            env_key: "",
            local: true,
            context_tokens: 32_768,
            default_model: "",
            note: "Default local endpoint; models auto-detected.",
        },
        ProviderProfile {
            id: "lmstudio",
            name: "LM Studio (local)",
            api: ApiKind::OpenAiCompatible,
            base_url: "http://127.0.0.1:1234/v1",
            env_key: "",
            local: true,
            context_tokens: 32_768,
            default_model: "",
            note: "Local OpenAI-compatible server.",
        },
        ProviderProfile {
            id: "llamacpp",
            name: "llama.cpp server (local)",
            api: ApiKind::OpenAiCompatible,
            base_url: "http://127.0.0.1:8080/v1",
            env_key: "",
            local: true,
            context_tokens: 32_768,
            default_model: "",
            note: "llama-server OpenAI-compatible endpoint.",
        },
        ProviderProfile {
            id: "openai",
            name: "OpenAI",
            api: ApiKind::OpenAiCompatible,
            base_url: "https://api.openai.com/v1",
            env_key: "OPENAI_API_KEY",
            local: false,
            context_tokens: 128_000,
            default_model: "gpt-4.1",
            note: "Chat Completions API.",
        },
        ProviderProfile {
            id: "anthropic",
            name: "Anthropic",
            api: ApiKind::Anthropic,
            base_url: "https://api.anthropic.com/v1",
            env_key: "ANTHROPIC_API_KEY",
            local: false,
            context_tokens: 200_000,
            default_model: "claude-sonnet-4-5",
            note: "Native Messages API adapter.",
        },
        ProviderProfile {
            id: "openrouter",
            name: "OpenRouter",
            api: ApiKind::OpenAiCompatible,
            base_url: "https://openrouter.ai/api/v1",
            env_key: "OPENROUTER_API_KEY",
            local: false,
            context_tokens: 128_000,
            default_model: "",
            note: "Multi-provider gateway.",
        },
        ProviderProfile {
            id: "deepseek",
            name: "DeepSeek",
            api: ApiKind::OpenAiCompatible,
            base_url: "https://api.deepseek.com/v1",
            env_key: "DEEPSEEK_API_KEY",
            local: false,
            context_tokens: 64_000,
            default_model: "",
            note: "OpenAI-compatible DeepSeek API.",
        },
        ProviderProfile {
            id: "groq",
            name: "Groq",
            api: ApiKind::OpenAiCompatible,
            base_url: "https://api.groq.com/openai/v1",
            env_key: "GROQ_API_KEY",
            local: false,
            context_tokens: 131_072,
            default_model: "",
            note: "Fast inference endpoint.",
        },
        ProviderProfile {
            id: "mistral",
            name: "Mistral",
            api: ApiKind::OpenAiCompatible,
            base_url: "https://api.mistral.ai/v1",
            env_key: "MISTRAL_API_KEY",
            local: false,
            context_tokens: 128_000,
            default_model: "",
            note: "La Plateforme OpenAI-compatible API.",
        },
        ProviderProfile {
            id: "meta",
            name: "Meta (Muse)",
            api: ApiKind::OpenAiCompatible,
            base_url: "https://api.meta.ai/v1",
            env_key: "MODEL_API_KEY",
            local: false,
            context_tokens: 1_048_576,
            default_model: "muse-ember-1.1",
            note: "Meta Model API (Muse Spark / Muse Ember), OpenAI-compatible chat completions.",
        },
        ProviderProfile {
            id: "xai",
            name: "xAI",
            api: ApiKind::OpenAiCompatible,
            base_url: "https://api.x.ai/v1",
            env_key: "XAI_API_KEY",
            local: false,
            context_tokens: 131_072,
            default_model: "",
            note: "Grok API.",
        },
        ProviderProfile {
            id: "together",
            name: "Together AI",
            api: ApiKind::OpenAiCompatible,
            base_url: "https://api.together.xyz/v1",
            env_key: "TOGETHER_API_KEY",
            local: false,
            context_tokens: 128_000,
            default_model: "",
            note: "Hosted open models.",
        },
        ProviderProfile {
            id: "fireworks",
            name: "Fireworks AI",
            api: ApiKind::OpenAiCompatible,
            base_url: "https://api.fireworks.ai/inference/v1",
            env_key: "FIREWORKS_API_KEY",
            local: false,
            context_tokens: 128_000,
            default_model: "",
            note: "Hosted open models.",
        },
        ProviderProfile {
            id: "gemini",
            name: "Google Gemini (OpenAI-compatible)",
            api: ApiKind::OpenAiCompatible,
            base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
            env_key: "GEMINI_API_KEY",
            local: false,
            context_tokens: 128_000,
            default_model: "",
            note: "Gemini API via its OpenAI-compatible endpoint.",
        },
    ]
}

/// Map friendly names/aliases to canonical provider profile ids.
pub fn canonical_provider_id(id: &str) -> String {
    match id.trim().to_ascii_lowercase().as_str() {
        "grok" | "x-ai" | "xai" => "xai".to_string(),
        "meta" | "muse" | "meta-ai" | "metaai" => "meta".to_string(),
        "claude" | "anthropic" => "anthropic".to_string(),
        "chatgpt" | "gpt" | "openai" => "openai".to_string(),
        "google" | "gemini" => "gemini".to_string(),
        "local" | "ollama" => "ollama".to_string(),
        other => other.to_string(),
    }
}

pub fn provider_by_id(id: &str) -> Option<ProviderProfile> {
    let id = canonical_provider_id(id);
    builtin_profiles().into_iter().find(|p| p.id == id)
}

#[derive(Clone, Debug)]
pub struct KeyInfo {
    pub provider: String,
    pub name: String,
    pub env_key: String,
    pub local: bool,
}

/// Resolve a user-supplied provider name/alias to its API-key env variable.
pub fn key_env_for_provider(raw: &str) -> Result<KeyInfo, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("provider name is required".to_string());
    }
    // A raw key name (e.g. MODEL_API_KEY for a roster role's api_key_env).
    if trimmed.len() > 8
        && trimmed.ends_with("_API_KEY")
        && trimmed
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        return Ok(KeyInfo {
            provider: trimmed.to_string(),
            name: trimmed.to_string(),
            env_key: trimmed.to_string(),
            local: false,
        });
    }
    let low = canonical_provider_id(trimmed);
    if low == "custom" || low == "harness" || low == "default" {
        return Ok(KeyInfo {
            provider: "custom".to_string(),
            name: "Custom / any provider".to_string(),
            env_key: "HARNESS_API_KEY".to_string(),
            local: false,
        });
    }
    let profile = provider_by_id(&low).ok_or_else(|| {
        format!("unknown provider `{raw}`. Run `uh providers` to list built-in ids.")
    })?;
    if profile.env_key.is_empty() {
        if profile.local {
            return Err(format!(
                "`{}` is a local provider and needs no API key. Select a model with `uh model <name> --provider {}`.",
                profile.id, profile.id
            ));
        }
        return Err(format!(
            "`{}` has no provider-specific key variable; use `uh keys set custom` for HARNESS_API_KEY with --base-url.",
            profile.id
        ));
    }
    Ok(KeyInfo {
        provider: profile.id.to_string(),
        name: profile.name.to_string(),
        env_key: profile.env_key.to_string(),
        local: profile.local,
    })
}

pub fn custom_profile() -> ProviderProfile {
    ProviderProfile {
        id: "custom",
        name: "Custom OpenAI-compatible",
        api: ApiKind::OpenAiCompatible,
        base_url: "",
        env_key: "",
        local: false,
        context_tokens: 128_000,
        default_model: "",
        note: "User-supplied endpoint via --base-url or HARNESS_BASE_URL.",
    }
}

pub fn infer_profile_for_url(url: &str) -> Option<ProviderProfile> {
    let norm = url.trim().trim_end_matches('/').to_ascii_lowercase();
    builtin_profiles().into_iter().find(|p| {
        let b = p.base_url.trim_end_matches('/').to_ascii_lowercase();
        norm == b
            || (p.id == "ollama"
                && (norm.starts_with("http://localhost:11434")
                    || norm.starts_with("http://127.0.0.1:11434")))
            || (p.id == "lmstudio"
                && (norm.starts_with("http://localhost:1234")
                    || norm.starts_with("http://127.0.0.1:1234")))
    })
}

// ---------------------------------------------------------------------------
// User-level model selection (~/.ultimate-harness/model.json)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UserSelection {
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub base_url: String,
}

fn selection_path_at(home: &Path) -> PathBuf {
    home.join("model.json")
}

pub fn load_selection_at(home: &Path) -> UserSelection {
    fs::read_to_string(selection_path_at(home))
        .ok()
        .and_then(|t| serde_json::from_str::<UserSelection>(&t).ok())
        .unwrap_or_default()
}

pub fn save_selection_at(home: &Path, sel: &UserSelection) -> Result<(), String> {
    fs::create_dir_all(home).map_err(|e| format!("create {}: {e}", home.display()))?;
    let text = serde_json::to_string_pretty(sel).map_err(|e| e.to_string())?;
    write_atomic(&selection_path_at(home), format!("{text}\n").as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(selection_path_at(home), fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn load_selection() -> UserSelection {
    load_selection_at(&harness_home())
}

pub fn save_selection(sel: &UserSelection) -> Result<(), String> {
    save_selection_at(&harness_home(), sel)
}

// ---------------------------------------------------------------------------
// Provider trait + request types
// ---------------------------------------------------------------------------

pub struct ModelRequest<'a> {
    pub model: &'a str,
    pub system: &'a str,
    pub messages: &'a [Message],
    pub tools: Option<&'a [ToolDefinition]>,
    pub budget_note: Option<&'a str>,
    pub max_tokens: u32,
    pub temperature: f32,
    pub stream: bool,
}

pub trait ModelProvider: Send + Sync {
    fn api_kind(&self) -> ApiKind;
    fn endpoint_url(&self, base_url: &str) -> String;
    fn request_headers(&self, api_key: Option<&str>) -> Vec<(String, String)>;
    fn build_body(&self, req: &ModelRequest) -> Result<Value, String>;
    fn parse_response(&self, body: &str, stream: bool) -> Result<ModelReply, String>;
}

pub fn provider_for(api: ApiKind) -> Box<dyn ModelProvider> {
    match api {
        ApiKind::OpenAiCompatible => Box::new(OpenAiCompatProvider),
        ApiKind::Anthropic => Box::new(AnthropicProvider),
    }
}

pub fn endpoint_url(api: ApiKind, base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    match api {
        ApiKind::OpenAiCompatible => format!("{base}/chat/completions"),
        ApiKind::Anthropic => format!("{base}/messages"),
    }
}

pub fn provider_headers(api: ApiKind, api_key: Option<&str>) -> Vec<(String, String)> {
    let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    match api {
        ApiKind::OpenAiCompatible => {
            if let Some(k) = api_key {
                headers.push(("Authorization".to_string(), format!("Bearer {k}")));
            }
        }
        ApiKind::Anthropic => {
            headers.push((
                "anthropic-version".to_string(),
                ANTHROPIC_VERSION.to_string(),
            ));
            if let Some(k) = api_key {
                headers.push(("x-api-key".to_string(), k.to_string()));
            }
        }
    }
    headers
}

fn openai_tools_json(tools: &[ToolDefinition]) -> Value {
    Value::Array(
        tools
            .iter()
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

fn openai_body(req: &ModelRequest) -> Value {
    let mut messages: Vec<Value> = Vec::with_capacity(req.messages.len() + 2);
    messages.push(json!({"role": "system", "content": req.system}));
    for m in req.messages {
        let mut val = serde_json::to_value(m).unwrap_or_else(|_| json!({}));
        if let Value::Object(ref mut map) = val {
            map.remove("harness"); // local bookkeeping, not part of the wire format
        }
        if m.role == "assistant" && m.content.is_none() && m.tool_calls.is_some() {
            if let Value::Object(ref mut map) = val {
                map.insert("content".into(), Value::Null);
            }
        }
        messages.push(val);
    }
    if let Some(note) = req.budget_note {
        messages.push(json!({"role": "user", "content": note}));
    }
    let mut body = json!({
        "model": req.model,
        "messages": messages,
        "temperature": req.temperature,
        "stream": req.stream,
        "max_tokens": req.max_tokens.max(1),
    });
    if let Some(tools) = req.tools {
        if !tools.is_empty() {
            body["tools"] = openai_tools_json(tools);
        }
    }
    body
}

fn parse_tool_input(arguments: &str) -> Value {
    if arguments.trim().is_empty() {
        return json!({});
    }
    match serde_json::from_str::<Value>(arguments) {
        Ok(Value::Object(map)) => Value::Object(map),
        Ok(other) => json!({"value": other}),
        Err(_) => json!({"_raw": arguments}),
    }
}

fn push_anthropic_block(messages: &mut Vec<Value>, role: &str, block: Value) {
    if let Some(last) = messages.last_mut() {
        if last.get("role").and_then(|r| r.as_str()) == Some(role) {
            if let Some(arr) = last.get_mut("content").and_then(|c| c.as_array_mut()) {
                arr.push(block);
                return;
            }
        }
    }
    messages.push(json!({"role": role, "content": [block]}));
}

fn anthropic_body(req: &ModelRequest) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    for m in req.messages {
        match m.role.as_str() {
            "user" => {
                let text = m.content.clone().unwrap_or_default();
                if !text.is_empty() {
                    push_anthropic_block(
                        &mut messages,
                        "user",
                        json!({"type": "text", "text": text}),
                    );
                }
            }
            "assistant" => {
                if let Some(text) = m.content.as_deref() {
                    if !text.trim().is_empty() {
                        push_anthropic_block(
                            &mut messages,
                            "assistant",
                            json!({"type": "text", "text": text}),
                        );
                    }
                }
                if let Some(calls) = &m.tool_calls {
                    for call in calls {
                        push_anthropic_block(
                            &mut messages,
                            "assistant",
                            json!({
                                "type": "tool_use",
                                "id": call.id,
                                "name": call.function.name,
                                "input": parse_tool_input(&call.function.arguments),
                            }),
                        );
                    }
                }
            }
            "tool" => {
                let id = m.tool_call_id.clone().unwrap_or_default();
                let content = m.content.clone().unwrap_or_default();
                push_anthropic_block(
                    &mut messages,
                    "user",
                    json!({"type": "tool_result", "tool_use_id": id, "content": content}),
                );
            }
            _ => {}
        }
    }
    if let Some(note) = req.budget_note {
        push_anthropic_block(&mut messages, "user", json!({"type": "text", "text": note}));
    }
    if messages.is_empty() {
        messages.push(json!({"role": "user", "content": [{"type": "text", "text": "(empty)"}]}));
    }
    let mut body = json!({
        "model": req.model,
        "max_tokens": req.max_tokens.max(1),
        "system": req.system,
        "messages": messages,
        "temperature": req.temperature,
        "stream": req.stream,
    });
    if let Some(tools) = req.tools {
        if !tools.is_empty() {
            body["tools"] = Value::Array(
                tools
                    .iter()
                    .map(|t| {
                        json!({
                            "name": t.name,
                            "description": t.description,
                            "input_schema": t.input_schema,
                        })
                    })
                    .collect(),
            );
        }
    }
    body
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

fn error_message_from_value(v: &Value) -> Option<String> {
    if let Some(err) = v.get("error") {
        let msg = err
            .get("message")
            .and_then(|m| m.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| err.to_string());
        return Some(msg);
    }
    if v.get("type").and_then(|t| t.as_str()) == Some("error") {
        return Some(
            v.get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("provider error")
                .to_string(),
        );
    }
    None
}

fn usage_from_openai(v: Option<&Value>) -> Usage {
    let Some(u) = v else { return Usage::default() };
    let prompt = u.get("prompt_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
    let completion = u
        .get("completion_tokens")
        .and_then(|x| x.as_u64())
        .unwrap_or(0);
    let total = u
        .get("total_tokens")
        .and_then(|x| x.as_u64())
        .unwrap_or(prompt + completion);
    Usage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: total,
    }
}

fn usage_from_anthropic(v: Option<&Value>) -> Usage {
    let Some(u) = v else { return Usage::default() };
    let prompt = u.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
    let completion = u.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
    Usage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: prompt + completion,
    }
}

fn map_anthropic_stop(stop: &str) -> String {
    match stop {
        "tool_use" => "tool_calls".into(),
        "end_turn" | "stop_sequence" => "stop".into(),
        "max_tokens" => "length".into(),
        other => other.to_string(),
    }
}

fn parse_sse_data(body: &str) -> Vec<String> {
    let mut data = Vec::new();
    for raw in body.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("data:") {
            let rest = rest.trim();
            if rest.is_empty() {
                continue;
            }
            if rest == "[DONE]" {
                break;
            }
            data.push(rest.to_string());
        }
    }
    data
}

fn parse_openai_nonstream(body: &str) -> Result<ModelReply, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| {
        format!(
            "model response was not JSON ({e}): {}",
            truncate_chars(body.trim(), 400)
        )
    })?;
    if let Some(msg) = error_message_from_value(&v) {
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
                .unwrap_or_else(|| format!("call_{}_{idx}", crate::util::unix_millis()));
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
        usage: usage_from_openai(v.get("usage")),
    })
}

fn parse_openai_sse(body: &str) -> Result<ModelReply, String> {
    let data_lines = parse_sse_data(body);
    if data_lines.is_empty() {
        return Err("streaming response contained no SSE data events".to_string());
    }
    struct AccCall {
        id: String,
        name: String,
        arguments: String,
    }
    let mut content = String::new();
    let mut calls: BTreeMap<usize, AccCall> = BTreeMap::new();
    let mut finish_reason = String::new();
    let mut usage = Usage::default();
    for line in data_lines {
        let v: Value = serde_json::from_str(&line)
            .map_err(|e| format!("invalid SSE JSON ({e}): {}", truncate_chars(&line, 300)))?;
        if let Some(msg) = error_message_from_value(&v) {
            return Err(format!("model error: {}", truncate_chars(&msg, 1000)));
        }
        if v.get("usage").map(|u| u.is_object()).unwrap_or(false) {
            usage = usage_from_openai(v.get("usage"));
        }
        let Some(choice) = v.pointer("/choices/0") else {
            continue;
        };
        if let Some(fr) = choice.get("finish_reason").and_then(|f| f.as_str()) {
            if !fr.is_empty() {
                finish_reason = fr.to_string();
            }
        }
        let Some(delta) = choice.get("delta") else {
            continue;
        };
        if let Some(text) = delta.get("content").and_then(|c| c.as_str()) {
            content.push_str(text);
        }
        if let Some(arr) = delta.get("tool_calls").and_then(|t| t.as_array()) {
            for (pos, tc) in arr.iter().enumerate() {
                let index = tc
                    .get("index")
                    .and_then(|i| i.as_u64())
                    .map(|i| i as usize)
                    .unwrap_or(pos);
                let entry = calls.entry(index).or_insert_with(|| AccCall {
                    id: String::new(),
                    name: String::new(),
                    arguments: String::new(),
                });
                if let Some(id) = tc.get("id").and_then(|i| i.as_str()) {
                    if !id.is_empty() {
                        entry.id = id.to_string();
                    }
                }
                if let Some(name) = tc.pointer("/function/name").and_then(|n| n.as_str()) {
                    if !name.is_empty() {
                        entry.name.push_str(name);
                    }
                }
                if let Some(args) = tc.pointer("/function/arguments").and_then(|a| a.as_str()) {
                    entry.arguments.push_str(args);
                }
            }
        }
    }
    let tool_calls: Vec<ToolCall> = calls
        .into_values()
        .filter(|c| !c.name.is_empty())
        .enumerate()
        .map(|(idx, c)| ToolCall {
            id: if c.id.is_empty() {
                format!("call_{}_{idx}", crate::util::unix_millis())
            } else {
                c.id
            },
            kind: "function".into(),
            function: FunctionCall {
                name: c.name,
                arguments: if c.arguments.trim().is_empty() {
                    "{}".to_string()
                } else {
                    c.arguments
                },
            },
        })
        .collect();
    Ok(ModelReply {
        content,
        tool_calls,
        finish_reason,
        usage,
    })
}

fn parse_anthropic_nonstream(body: &str) -> Result<ModelReply, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| {
        format!(
            "model response was not JSON ({e}): {}",
            truncate_chars(body.trim(), 400)
        )
    })?;
    if let Some(msg) = error_message_from_value(&v) {
        return Err(format!("model error: {}", truncate_chars(&msg, 1000)));
    }
    let mut content = String::new();
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    if let Some(blocks) = v.get("content").and_then(|c| c.as_array()) {
        for block in blocks {
            match block.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                "text" => {
                    if let Some(t) = block.get("text").and_then(|t| t.as_str()) {
                        content.push_str(t);
                    }
                }
                "tool_use" => {
                    let name = block
                        .get("name")
                        .and_then(|n| n.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if name.is_empty() {
                        continue;
                    }
                    let id = block
                        .get("id")
                        .and_then(|i| i.as_str())
                        .unwrap_or("")
                        .to_string();
                    let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                    tool_calls.push(ToolCall {
                        id: if id.is_empty() {
                            format!("toolu_{}", crate::util::unix_millis())
                        } else {
                            id
                        },
                        kind: "function".into(),
                        function: FunctionCall {
                            name,
                            arguments: serde_json::to_string(&input)
                                .unwrap_or_else(|_| "{}".into()),
                        },
                    });
                }
                _ => {}
            }
        }
    }
    let stop = v.get("stop_reason").and_then(|s| s.as_str()).unwrap_or("");
    Ok(ModelReply {
        content,
        tool_calls,
        finish_reason: map_anthropic_stop(stop),
        usage: usage_from_anthropic(v.get("usage")),
    })
}

fn parse_anthropic_sse(body: &str) -> Result<ModelReply, String> {
    let data_lines = parse_sse_data(body);
    if data_lines.is_empty() {
        return Err("streaming response contained no SSE data events".to_string());
    }
    struct AccBlock {
        kind: String,
        id: String,
        name: String,
        text: String,
        args: String,
    }
    let mut content = String::new();
    let mut blocks: BTreeMap<usize, AccBlock> = BTreeMap::new();
    let mut stop_reason = String::new();
    let mut usage = Usage::default();
    for line in data_lines {
        let v: Value = serde_json::from_str(&line)
            .map_err(|e| format!("invalid SSE JSON ({e}): {}", truncate_chars(&line, 300)))?;
        if let Some(msg) = error_message_from_value(&v) {
            return Err(format!("model error: {}", truncate_chars(&msg, 1000)));
        }
        match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
            "message_start" => {
                if let Some(u) = v.pointer("/message/usage") {
                    usage = usage_from_anthropic(Some(u));
                }
            }
            "content_block_start" => {
                let index = v.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
                let cb = v.get("content_block").cloned().unwrap_or(Value::Null);
                let kind = cb
                    .get("type")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string();
                let text = cb
                    .get("text")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string();
                let block = AccBlock {
                    kind,
                    id: cb
                        .get("id")
                        .and_then(|i| i.as_str())
                        .unwrap_or("")
                        .to_string(),
                    name: cb
                        .get("name")
                        .and_then(|n| n.as_str())
                        .unwrap_or("")
                        .to_string(),
                    text,
                    args: String::new(),
                };
                if block.kind == "text" && !block.text.is_empty() {
                    content.push_str(&block.text);
                }
                blocks.insert(index, block);
            }
            "content_block_delta" => {
                let index = v.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
                let delta = v.get("delta").cloned().unwrap_or(Value::Null);
                let dtype = delta.get("type").and_then(|t| t.as_str()).unwrap_or("");
                match dtype {
                    "text_delta" => {
                        if let Some(t) = delta.get("text").and_then(|t| t.as_str()) {
                            content.push_str(t);
                        }
                    }
                    "input_json_delta" => {
                        if let Some(p) = delta.get("partial_json").and_then(|p| p.as_str()) {
                            blocks
                                .entry(index)
                                .or_insert_with(|| AccBlock {
                                    kind: "tool_use".into(),
                                    id: String::new(),
                                    name: String::new(),
                                    text: String::new(),
                                    args: String::new(),
                                })
                                .args
                                .push_str(p);
                        }
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(sr) = v.pointer("/delta/stop_reason").and_then(|s| s.as_str()) {
                    stop_reason = sr.to_string();
                }
                if let Some(u) = v.get("usage") {
                    if let Some(out) = u.get("output_tokens").and_then(|x| x.as_u64()) {
                        usage.completion_tokens = out;
                    }
                    if let Some(inp) = u.get("input_tokens").and_then(|x| x.as_u64()) {
                        usage.prompt_tokens = inp;
                    }
                    usage.total_tokens = usage.prompt_tokens + usage.completion_tokens;
                }
            }
            "message_stop" => break,
            _ => {}
        }
    }
    let tool_calls: Vec<ToolCall> = blocks
        .into_values()
        .filter(|b| b.kind == "tool_use" && !b.name.is_empty())
        .enumerate()
        .map(|(idx, b)| ToolCall {
            id: if b.id.is_empty() {
                format!("toolu_{}_{idx}", crate::util::unix_millis())
            } else {
                b.id
            },
            kind: "function".into(),
            function: FunctionCall {
                name: b.name,
                arguments: if b.args.trim().is_empty() {
                    "{}".to_string()
                } else {
                    b.args
                },
            },
        })
        .collect();
    Ok(ModelReply {
        content,
        tool_calls,
        finish_reason: map_anthropic_stop(&stop_reason),
        usage,
    })
}

pub struct OpenAiCompatProvider;
impl ModelProvider for OpenAiCompatProvider {
    fn api_kind(&self) -> ApiKind {
        ApiKind::OpenAiCompatible
    }
    fn endpoint_url(&self, base_url: &str) -> String {
        endpoint_url(ApiKind::OpenAiCompatible, base_url)
    }
    fn request_headers(&self, api_key: Option<&str>) -> Vec<(String, String)> {
        provider_headers(ApiKind::OpenAiCompatible, api_key)
    }
    fn build_body(&self, req: &ModelRequest) -> Result<Value, String> {
        Ok(openai_body(req))
    }
    fn parse_response(&self, body: &str, _stream: bool) -> Result<ModelReply, String> {
        if body.trim_start().starts_with('{') {
            parse_openai_nonstream(body)
        } else {
            parse_openai_sse(body)
        }
    }
}

pub struct AnthropicProvider;
impl ModelProvider for AnthropicProvider {
    fn api_kind(&self) -> ApiKind {
        ApiKind::Anthropic
    }
    fn endpoint_url(&self, base_url: &str) -> String {
        endpoint_url(ApiKind::Anthropic, base_url)
    }
    fn request_headers(&self, api_key: Option<&str>) -> Vec<(String, String)> {
        provider_headers(ApiKind::Anthropic, api_key)
    }
    fn build_body(&self, req: &ModelRequest) -> Result<Value, String> {
        Ok(anthropic_body(req))
    }
    fn parse_response(&self, body: &str, _stream: bool) -> Result<ModelReply, String> {
        if body.trim_start().starts_with('{') {
            parse_anthropic_nonstream(body)
        } else {
            parse_anthropic_sse(body)
        }
    }
}

// ---------------------------------------------------------------------------
// Model listing
// ---------------------------------------------------------------------------

pub fn list_models(
    api: ApiKind,
    base_url: &str,
    api_key: Option<&str>,
    timeout_secs: u64,
) -> Result<Vec<String>, String> {
    let base = base_url.trim().trim_end_matches('/');
    let timeout = Duration::from_secs(timeout_secs.clamp(1, 30));
    match api {
        ApiKind::Anthropic => {
            let headers = vec![
                ("Accept".to_string(), "application/json".to_string()),
                (
                    "anthropic-version".to_string(),
                    ANTHROPIC_VERSION.to_string(),
                ),
            ];
            let mut headers = headers;
            if let Some(k) = api_key {
                headers.push(("x-api-key".to_string(), k.to_string()));
            }
            let resp = http::get_json(&format!("{base}/models"), &headers, timeout)
                .map_err(|e| format!("model list request failed ({base}/models): {e}"))?;
            if !(200..300).contains(&resp.status) {
                return Err(format!(
                    "Anthropic models endpoint returned HTTP {}: {}",
                    resp.status,
                    truncate_chars(resp.body.trim(), 300)
                ));
            }
            let v: Value = serde_json::from_str(&resp.body)
                .map_err(|e| format!("invalid models JSON: {e}"))?;
            let mut models: Vec<String> = v
                .get("data")
                .and_then(|d| d.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|m| m.get("id").and_then(|i| i.as_str()).map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            models.sort();
            models.dedup();
            if models.is_empty() {
                return Err(format!("Anthropic endpoint {base} returned no models"));
            }
            Ok(models)
        }
        ApiKind::OpenAiCompatible => list_openai_models(base, api_key, timeout),
    }
}

fn list_openai_models(
    base_url: &str,
    api_key: Option<&str>,
    timeout: Duration,
) -> Result<Vec<String>, String> {
    let base = base_url.trim().trim_end_matches('/');
    let headers = provider_headers(ApiKind::OpenAiCompatible, api_key);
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
            format!("endpoint {base} returned no model list")
        }
        Ok(resp) => format!(
            "HTTP {} from {base}/models: {}",
            resp.status,
            truncate_chars(resp.body.trim(), 300)
        ),
        Err(e) => e,
    };
    // Ollama native tags fallback for local endpoints.
    let root = base
        .strip_suffix("/v1")
        .unwrap_or(base)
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

// ---------------------------------------------------------------------------
// Target/profile resolution
// ---------------------------------------------------------------------------

pub struct TargetRequest<'a> {
    pub provider_override: Option<&'a str>,
    pub model_override: Option<&'a str>,
    pub base_url_override: Option<&'a str>,
    pub config: &'a Config,
    pub selection: &'a UserSelection,
}

#[derive(Clone, Debug)]
pub struct ResolvedTarget {
    pub provider_id: String,
    pub provider_name: String,
    pub api: ApiKind,
    pub base_url: String,
    pub base_url_source: String,
    pub provider_source: String,
    pub env_key: String,
    pub local: bool,
    pub context_tokens: u64,
    pub default_model: String,
    pub explicit_model: Option<String>,
    pub model_source: String,
}

pub fn env_nonempty(get: &dyn Fn(&str) -> Option<String>, key: &str) -> Option<String> {
    get(key)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub fn resolve_target(
    req: &TargetRequest,
    get: &dyn Fn(&str) -> Option<String>,
) -> Result<ResolvedTarget, String> {
    let config = req.config;
    let sel = req.selection;

    let cli_provider = req
        .provider_override
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let env_provider = env_nonempty(get, "HARNESS_PROVIDER");
    let config_provider = Some(config.provider.trim().to_string()).filter(|s| !s.is_empty());
    let sel_provider = Some(canonical_provider_id(&sel.provider)).filter(|s| !s.is_empty());

    let cli_url = req
        .base_url_override
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let env_url = env_nonempty(get, "HARNESS_BASE_URL");
    let config_url = Some(config.base_url.trim().to_string()).filter(|s| !s.is_empty());
    let config_url_override = config_url
        .clone()
        .filter(|u| u.trim_end_matches('/') != DEFAULT_BASE_URL.trim_end_matches('/'));
    let sel_url = Some(sel.base_url.trim().to_string()).filter(|s| !s.is_empty());
    let provider_overridden =
        cli_provider.is_some() || env_provider.is_some() || config_provider.is_some();

    let (provider_id, provider_source) = if let Some(p) = cli_provider {
        (p, "cli --provider".to_string())
    } else if let Some(p) = env_provider {
        (p, "env HARNESS_PROVIDER".to_string())
    } else if let Some(p) = config_provider {
        (p, "config".to_string())
    } else if let Some(p) = sel_provider.clone() {
        (p, "user selection".to_string())
    } else {
        let url_hint = cli_url
            .as_ref()
            .or(env_url.as_ref())
            .or(config_url_override.as_ref())
            .or(sel_url.as_ref());
        if let Some(u) = url_hint {
            if let Some(p) = infer_profile_for_url(u) {
                (p.id.to_string(), "inferred from base_url".to_string())
            } else {
                ("custom".to_string(), "inferred from base_url".to_string())
            }
        } else {
            ("ollama".to_string(), "default".to_string())
        }
    };
    let profile = if provider_id.eq_ignore_ascii_case("custom") {
        custom_profile()
    } else {
        provider_by_id(&provider_id).ok_or_else(|| {
            format!(
                "unknown provider `{provider_id}` (from {provider_source}). Run `uh providers` to list built-in provider ids, or use `--base-url` for a custom OpenAI-compatible endpoint."
            )
        })?
    };
    let canonical_provider = profile.id.to_string();

    let (base_url, base_url_source) = if let Some(u) = cli_url {
        (normalize_url(&u), "cli --base-url".to_string())
    } else if let Some(u) = env_url {
        (normalize_url(&u), "env HARNESS_BASE_URL".to_string())
    } else if let Some(u) = config_url_override {
        (normalize_url(&u), "config".to_string())
    } else if let Some(u) = sel_url.filter(|_| {
        sel_provider
            .as_deref()
            .map(|p| p.eq_ignore_ascii_case(&canonical_provider))
            .unwrap_or(true)
    }) {
        (normalize_url(&u), "user selection".to_string())
    } else if profile.id == "custom" {
        return Err("custom provider requires --base-url or HARNESS_BASE_URL".to_string());
    } else {
        (profile.base_url.to_string(), "provider profile".to_string())
    };

    let cli_model = req
        .model_override
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let env_model = env_nonempty(get, "HARNESS_MODEL");
    let config_model = Some(config.model.trim().to_string()).filter(|s| !s.is_empty());
    let selection_model_ok = !provider_overridden
        || sel_provider
            .as_deref()
            .map(|p| p.eq_ignore_ascii_case(&canonical_provider))
            .unwrap_or(false);
    let sel_model = Some(sel.model.trim().to_string())
        .filter(|s| !s.is_empty())
        .filter(|_| selection_model_ok);

    let (explicit_model, model_source) = if let Some(m) = cli_model {
        (Some(m), "cli --model".to_string())
    } else if let Some(m) = env_model {
        (Some(m), "env HARNESS_MODEL".to_string())
    } else if let Some(m) = config_model {
        (Some(m), "config".to_string())
    } else if let Some(m) = sel_model {
        (Some(m), "user selection".to_string())
    } else {
        (None, "auto-detect".to_string())
    };

    Ok(ResolvedTarget {
        provider_id: canonical_provider,
        provider_name: profile.name.to_string(),
        api: profile.api,
        base_url,
        base_url_source,
        provider_source,
        env_key: profile.env_key.to_string(),
        local: profile.local,
        context_tokens: profile.context_tokens,
        default_model: profile.default_model.to_string(),
        explicit_model,
        model_source,
    })
}

fn normalize_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

pub fn resolve_api_key_for_target(
    options_key: Option<&str>,
    target: &ResolvedTarget,
    get: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<String>, String> {
    if let Some(k) = options_key {
        let k = k.trim();
        if !k.is_empty() {
            return Ok(Some(k.to_string()));
        }
    }
    let mut key = env_nonempty(get, "HARNESS_API_KEY");
    if key.is_none() && !target.env_key.is_empty() {
        key = env_nonempty(get, &target.env_key);
    }
    if key.is_none() {
        key = env_nonempty(get, "OPENAI_API_KEY");
    }
    if key.is_none() && !target.local && target.provider_id != "custom" {
        let hint = if target.env_key.is_empty() {
            "HARNESS_API_KEY".to_string()
        } else {
            format!("{} (or HARNESS_API_KEY)", target.env_key)
        };
        return Err(format!(
            "Provider `{}` requires an API key. Set {hint}, or run `uh keys set {}` (or add it in the dashboard). Keys are stored per-user (never in project files).",
            target.provider_id, target.provider_id
        ));
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_env_accepts_raw_api_key_names() {
        let k = key_env_for_provider("MODEL_API_KEY").unwrap();
        assert_eq!(k.env_key, "MODEL_API_KEY");
        assert_eq!(key_env_for_provider("grok").unwrap().env_key, "XAI_API_KEY");
        assert!(key_env_for_provider("model_api_key").is_err());
    }
    use serde_json::json;

    fn fake_env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k: &str| {
            vars.iter()
                .find(|(key, _)| *key == k)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn profiles_and_resolution() {
        let ids: Vec<&str> = builtin_profiles().into_iter().map(|p| p.id).collect();
        for expected in [
            "ollama",
            "lmstudio",
            "openai",
            "anthropic",
            "openrouter",
            "deepseek",
            "groq",
            "mistral",
            "xai",
            "together",
            "fireworks",
            "gemini",
        ] {
            assert!(ids.contains(&expected), "missing provider {expected}");
        }
        let cfg = Config::default();
        let sel = UserSelection::default();
        let env = fake_env(&[]);
        let t = resolve_target(
            &TargetRequest {
                provider_override: None,
                model_override: None,
                base_url_override: None,
                config: &cfg,
                selection: &sel,
            },
            &env,
        )
        .unwrap();
        assert_eq!(t.provider_id, "ollama");
        assert_eq!(t.api, ApiKind::OpenAiCompatible);
        assert_eq!(t.base_url, DEFAULT_BASE_URL);
        assert!(t.local);

        let env = fake_env(&[
            ("HARNESS_PROVIDER", "anthropic"),
            ("ANTHROPIC_API_KEY", "k"),
        ]);
        let t = resolve_target(
            &TargetRequest {
                provider_override: None,
                model_override: Some("claude-x"),
                base_url_override: None,
                config: &cfg,
                selection: &sel,
            },
            &env,
        )
        .unwrap();
        assert_eq!(t.provider_id, "anthropic");
        assert_eq!(t.api, ApiKind::Anthropic);
        assert_eq!(t.base_url, "https://api.anthropic.com/v1");
        assert_eq!(t.explicit_model.as_deref(), Some("claude-x"));
        assert_eq!(t.model_source, "cli --model");
        let key = resolve_api_key_for_target(None, &t, &env).unwrap();
        assert_eq!(key.as_deref(), Some("k"));

        // Hosted provider without a key fails clearly.
        let missing = resolve_api_key_for_target(None, &t, &fake_env(&[]));
        assert!(missing.unwrap_err().contains("ANTHROPIC_API_KEY"));

        // Unknown provider id fails with guidance.
        let unknown = resolve_target(
            &TargetRequest {
                provider_override: Some("nope"),
                model_override: None,
                base_url_override: None,
                config: &cfg,
                selection: &sel,
            },
            &env,
        );
        assert!(unknown.unwrap_err().contains("uh providers"));
    }

    #[test]
    fn selection_roundtrip_and_override_precedence() {
        let home = tempfile::tempdir().unwrap();
        let sel = UserSelection {
            provider: "openai".into(),
            model: "gpt-4.1-mini".into(),
            base_url: String::new(),
        };
        save_selection_at(home.path(), &sel).unwrap();
        let loaded = load_selection_at(home.path());
        assert_eq!(loaded.provider, "openai");
        assert_eq!(loaded.model, "gpt-4.1-mini");
        let cfg = Config::default();
        let t = resolve_target(
            &TargetRequest {
                provider_override: None,
                model_override: None,
                base_url_override: None,
                config: &cfg,
                selection: &loaded,
            },
            &fake_env(&[]),
        )
        .unwrap();
        assert_eq!(t.provider_id, "openai");
        assert_eq!(t.base_url, "https://api.openai.com/v1");
        assert_eq!(t.explicit_model.as_deref(), Some("gpt-4.1-mini"));
        assert_eq!(t.model_source, "user selection");
        // Explicit provider override with no model ignores a selection model from another provider.
        let t = resolve_target(
            &TargetRequest {
                provider_override: Some("openai"),
                model_override: None,
                base_url_override: None,
                config: &cfg,
                selection: &UserSelection {
                    provider: "ollama".into(),
                    model: "qwen3:8b".into(),
                    base_url: String::new(),
                },
            },
            &fake_env(&[("OPENAI_API_KEY", "k")]),
        )
        .unwrap();
        assert!(t.explicit_model.is_none());
        assert_eq!(t.model_source, "auto-detect");
    }

    #[test]
    fn anthropic_request_shape_and_response_parsing() {
        let provider = AnthropicProvider;
        let messages = vec![
            Message {
                role: "user".into(),
                content: Some("read a file".into()),
                tool_calls: None,
                tool_call_id: None,
                ..Default::default()
            },
            Message {
                role: "assistant".into(),
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "toolu_1".into(),
                    kind: "function".into(),
                    function: FunctionCall {
                        name: "read_file".into(),
                        arguments: r#"{"path":"a.txt"}"#.into(),
                    },
                }]),
                tool_call_id: None,
                ..Default::default()
            },
            Message {
                role: "tool".into(),
                content: Some("hello".into()),
                tool_calls: None,
                tool_call_id: Some("toolu_1".into()),
                ..Default::default()
            },
        ];
        let defs = vec![ToolDefinition {
            name: "read_file".into(),
            description: "Read".into(),
            input_schema: json!({"type":"object"}),
        }];
        let req = ModelRequest {
            model: "claude-test",
            system: "sys",
            messages: &messages,
            tools: Some(&defs),
            budget_note: None,
            max_tokens: 1024,
            temperature: 0.2,
            stream: false,
        };
        let body = provider.build_body(&req).unwrap();
        assert_eq!(body["model"], "claude-test");
        assert_eq!(body["max_tokens"], 1024);
        assert_eq!(body["system"], "sys");
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[1]["content"][0]["type"], "tool_use");
        assert_eq!(msgs[1]["content"][0]["input"]["path"], "a.txt");
        assert_eq!(msgs[2]["role"], "user");
        assert_eq!(msgs[2]["content"][0]["type"], "tool_result");
        assert_eq!(msgs[2]["content"][0]["tool_use_id"], "toolu_1");
        let headers = provider.request_headers(Some("sk-ant-test"));
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "x-api-key" && v == "sk-ant-test")
        );
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "anthropic-version" && v == ANTHROPIC_VERSION)
        );

        let resp = json!({
            "content": [
                {"type": "text", "text": "Checking..."},
                {"type": "tool_use", "id": "toolu_2", "name": "read_file", "input": {"path": "b.txt"}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 12, "output_tokens": 7}
        })
        .to_string();
        let reply = provider.parse_response(&resp, false).unwrap();
        assert_eq!(reply.content, "Checking...");
        assert_eq!(reply.finish_reason, "tool_calls");
        assert_eq!(reply.tool_calls[0].id, "toolu_2");
        assert_eq!(
            reply.tool_calls[0].function.arguments,
            r#"{"path":"b.txt"}"#
        );
        assert_eq!(reply.usage.prompt_tokens, 12);
        assert_eq!(reply.usage.completion_tokens, 7);
        assert_eq!(reply.usage.total_tokens, 19);

        let err = provider
            .parse_response(
                r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
                false,
            )
            .unwrap_err();
        assert!(err.contains("Overloaded"));
    }

    #[test]
    fn openai_request_usage_and_sse_accumulation() {
        let provider = OpenAiCompatProvider;
        let messages = vec![Message {
            role: "user".into(),
            content: Some("hi".into()),
            tool_calls: None,
            tool_call_id: None,
            ..Default::default()
        }];
        let req = ModelRequest {
            model: "m",
            system: "s",
            messages: &messages,
            tools: None,
            budget_note: Some("answer now"),
            max_tokens: 100,
            temperature: 0.2,
            stream: true,
        };
        let body = provider.build_body(&req).unwrap();
        assert_eq!(body["stream"], true);
        assert_eq!(
            body["messages"].as_array().unwrap().last().unwrap()["content"],
            "answer now"
        );
        let resp = json!({
            "choices": [{"message": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7}
        })
        .to_string();
        let reply = provider.parse_response(&resp, false).unwrap();
        assert_eq!(reply.usage.total_tokens, 7);
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"lo\",\"tool_calls\":[{\"index\":0,\"id\":\"call_9\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"a.txt\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":4,\"total_tokens\":7}}\n\n",
            "data: [DONE]\n\n"
        );
        let reply = provider.parse_response(sse, true).unwrap();
        assert_eq!(reply.content, "Hello");
        assert_eq!(reply.tool_calls.len(), 1);
        assert_eq!(reply.tool_calls[0].id, "call_9");
        assert_eq!(reply.tool_calls[0].function.name, "read_file");
        assert_eq!(
            reply.tool_calls[0].function.arguments,
            r#"{"path":"a.txt"}"#
        );
        assert_eq!(reply.finish_reason, "tool_calls");
        assert_eq!(reply.usage.total_tokens, 7);
    }

    #[test]
    fn openai_reasoning_fields_are_ignored_and_only_content_is_parsed() {
        let provider = OpenAiCompatProvider;
        let resp = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "{\"ok\":true}",
                    "reasoning": "secret chain of thought with {bad}",
                    "reasoning_content": "more hidden reasoning"
                },
                "finish_reason": "stop"
            }]
        })
        .to_string();
        let reply = provider.parse_response(&resp, false).unwrap();
        assert_eq!(reply.content, "{\"ok\":true}");
        assert!(!reply.content.contains("reasoning"));
        assert!(!reply.content.contains("secret"));
    }

    #[test]
    fn anthropic_sse_accumulation() {
        let provider = AnthropicProvider;
        let sse = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":9,\"output_tokens\":0}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi \"}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_7\",\"name\":\"read_file\",\"input\":{}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"a.txt\\\"}\"}}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":6}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
        );
        let reply = provider.parse_response(sse, true).unwrap();
        assert_eq!(reply.content, "Hi ");
        assert_eq!(reply.tool_calls[0].id, "toolu_7");
        assert_eq!(reply.tool_calls[0].function.name, "read_file");
        assert_eq!(
            reply.tool_calls[0].function.arguments,
            r#"{"path":"a.txt"}"#
        );
        assert_eq!(reply.finish_reason, "tool_calls");
        assert_eq!(reply.usage.prompt_tokens, 9);
        assert_eq!(reply.usage.completion_tokens, 6);
    }
}
