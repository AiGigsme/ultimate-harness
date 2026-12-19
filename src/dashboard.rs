//! v0.7.0 Control Room: local loopback admin dashboard + JSON API.
//! Token-authenticated (localhost only), no external CDN/JS build. Secrets are
//! never returned; API keys are shown only as env set/unset in provider profiles.

use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::VERSION;
use crate::config::{self, AutonomyProfile, Config, HarnessPaths};
use crate::detect;
use crate::eval;
use crate::hooks;
use crate::learn;
use crate::mcp_client;
use crate::memory;
use crate::plays;
use crate::provider::{self, TargetRequest, UserSelection};
use crate::tasks;
use crate::tools;
use crate::ui;
use crate::update;
use crate::util::{sha256_hex, unix_millis, write_atomic};

struct Ctx {
    paths: HarnessPaths,
    token: String,
    exe: PathBuf,
}

fn env_get(key: &str) -> Option<String> {
    crate::credentials::env_or_stored(key)
}

fn resolve_target(
    cfg: &Config,
    trusted: bool,
    sel: &UserSelection,
) -> Result<provider::ResolvedTarget, String> {
    let (cfg, _) = cfg.clone().effective_for_trust(trusted);
    provider::resolve_target(
        &TargetRequest {
            provider_override: None,
            model_override: None,
            base_url_override: None,
            config: &cfg,
            selection: sel,
        },
        &env_get,
    )
}

impl Ctx {
    fn settings(&self) -> (Config, bool, AutonomyProfile, config::Config) {
        let trusted = config::is_trusted(&self.paths.root);
        let profile = config::workspace_profile(&self.paths.root);
        let raw = self.paths.load_config();
        let (eff, _) = raw.clone().effective_for_trust(trusted);
        (raw, trusted, profile, eff)
    }

    fn overview(&self) -> Value {
        let (raw, trusted, profile, eff) = self.settings();
        let approval =
            tools::effective_approval_with_profile(&raw.approval, trusted, profile, false, false);
        let selection = provider::load_selection();
        let target = resolve_target(&raw, trusted, &selection);
        let model_info = match &target {
            Ok(t) => json!({
                "provider": t.provider_id, "provider_name": t.provider_name,
                "provider_source": t.provider_source, "api": t.api.label(),
                "model": t.explicit_model, "model_source": t.model_source,
                "base_url": t.base_url, "base_url_source": t.base_url_source,
                "context_tokens": if eff.context_tokens > 0 { eff.context_tokens } else { t.context_tokens },
            }),
            Err(e) => json!({"error": e}),
        };
        let sandbox = crate::sandbox::ResolvedSandbox::resolve(&eff.sandbox, None, None, &self.paths.root)
            .map(|s| json!({"active": s.label(), "backend": s.backend.label(), "network": s.network, "build_network": s.build_network, "availability": crate::sandbox::backend_status_line()}))
            .unwrap_or_else(|e| json!({"error": e}));
        let facts = memory::load_facts(&self.paths).len();
        let all_skills = crate::skills::list_skills(&self.paths);
        let learned = all_skills
            .iter()
            .filter(|s| s.name.starts_with("learned-"))
            .count();
        let tasks_all = tasks::load_tasks(&self.paths);
        let mut task_counts = serde_json::Map::new();
        for t in &tasks_all {
            let n = task_counts
                .get(&t.status)
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
                + 1;
            task_counts.insert(t.status.clone(), json!(n));
        }
        let sessions = memory::list_sessions(&self.paths);
        let mcp_res = mcp_client::load_server_configs(&self.paths);
        let mcp_servers = mcp_res.as_ref().map(|v| v.len()).unwrap_or(0);
        let mcp_error = mcp_res.err();
        let hooks_res = hooks::load_hooks(&self.paths);
        let hooks_n = hooks_res.as_ref().map(|f| f.hooks.len()).unwrap_or(0);
        let hooks_error = hooks_res.err();
        let target_json = self.paths.understanding_json.clone();
        let git_branch =
            crate::util::run_git(&self.paths.root, &["rev-parse", "--abbrev-ref", "HEAD"]);
        let git_dirty = crate::util::run_git(&self.paths.root, &["status", "--porcelain"])
            .map(|s| s.lines().count());
        let mut api_keys = serde_json::Map::new();
        for k in crate::exec::SECRET_ENV_VARS {
            let set = crate::credentials::is_set(k);
            api_keys.insert((*k).to_string(), json!(set));
        }
        json!({
            "version": VERSION,
            "workspace": self.paths.root,
            "profile": profile.label(),
            "trusted": trusted,
            "approval_mode": approval.label(),
            "auto_edits": approval == tools::ApprovalMode::Auto,
            "model": model_info,
            "sandbox": sandbox,
            "counts": {
                "facts": facts, "skills": all_skills.len(), "learned_skills": learned,
                "hooks": hooks_n, "mcp_client_servers": mcp_servers,
                "mcp_client_error": mcp_error, "hooks_error": hooks_error,
                "tasks": tasks_all.len(), "task_statuses": task_counts,
                "sessions": sessions.len(),
                "instructions": detect::load_project_state(&self.paths).is_some(),
            },
            "latest_session": sessions.first().map(|s| json!({"id": s.id, "messages": s.messages, "model": s.model, "tokens": s.total_tokens, "cost": s.cost_usd})),
            "git": {"branch": git_branch, "dirty_files": git_dirty},
            "config": raw,
            "effective_config": eff,
            "api_keys": api_keys,
            "hierarchy": {
                "director": eff.hierarchy.director.label(),
                "worker": eff.hierarchy.worker.label(),
            },
            "project_map_exists": target_json.is_file(),
        })
    }

    fn capabilities(&self) -> Value {
        let (_, trusted, profile, eff) = self.settings();
        let builtin: Vec<String> = tools::tool_definitions()
            .into_iter()
            .map(|t| t.name)
            .collect();
        let custom_res = tools::load_custom_tools(&self.paths);
        let custom: Vec<String> = custom_res
            .as_ref()
            .map(|v| v.iter().map(|t| format!("custom_{}", t.name)).collect())
            .unwrap_or_default();
        let client_servers = match mcp_client::load_server_configs(&self.paths) {
            Ok(v) => v.into_iter().map(|c| json!({"name": c.name, "command": c.command, "args": c.args, "enabled": c.enabled, "env_keys": c.env.keys().cloned().collect::<Vec<_>>()})).collect::<Vec<_>>(),
            Err(e) => vec![json!({"error": e})],
        };
        let skills: Vec<Value> = crate::skills::list_skills(&self.paths)
            .into_iter()
            .map(|s| json!({"name": s.name, "source": s.source, "description": s.description}))
            .collect();
        let hook_list = hooks::load_hooks(&self.paths)
            .map(|f| f.hooks)
            .unwrap_or_default();
        let plays_builtin: Vec<&str> = plays::BUILTIN_NAMES.to_vec();
        let plays_custom: Vec<String> = plays::load_custom_plays(&self.paths)
            .map(|p| p.into_iter().map(|x| x.name).collect())
            .unwrap_or_default();
        json!({
            "workspace": self.paths.root, "profile": profile.label(), "trusted": trusted,
            "tools": {"builtin": builtin, "custom": custom, "custom_error": custom_res.err()},
            "mcp_client_servers": client_servers,
            "mcp_server_surfaces": {"read": tools::mcp_read_tools(), "write": tools::mcp_write_tools(), "exec": tools::mcp_exec_tools()},
            "skills": skills,
            "hooks": hook_list,
            "plays": {"builtin": plays_builtin, "custom": plays_custom},
            "roles": eff.roles.keys().cloned().collect::<Vec<_>>(),
            "hierarchy": {
                "director": eff.hierarchy.director.label(),
                "worker": eff.hierarchy.worker.label(),
            },
            "secrets_backend": crate::credentials::backend().label(),
            "sandbox_availability": crate::sandbox::backend_status_line(),
        })
    }

    fn trace(&self, query: &HashMap<String, String>) -> Value {
        let sessions = memory::list_sessions(&self.paths);
        let want = query.get("session").map(|s| s.as_str()).unwrap_or("latest");
        let id = if want == "latest" || want.is_empty() {
            memory::latest_session_id(&self.paths)
        } else if memory::session_exists(&self.paths, want) {
            Some(want.to_string())
        } else {
            None
        };
        let limit = query
            .get("limit")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(80)
            .clamp(1, 500);
        match id {
            Some(id) => {
                let events = memory::read_session_events(&self.paths, &id);
                let start = events.len().saturating_sub(limit);
                json!({"sessions": sessions, "session": id, "total_events": events.len(), "events": &events[start..]})
            }
            None => json!({"sessions": sessions, "session": null, "events": []}),
        }
    }

    fn providers(&self) -> Value {
        let (raw, trusted, _, _) = self.settings();
        let selection = provider::load_selection();
        let profiles: Vec<Value> = provider::builtin_profiles().into_iter().map(|p| json!({
            "id": p.id, "name": p.name, "api": p.api.label(), "base_url": p.base_url,
            "env_key": p.env_key, "local": p.local, "context_tokens": p.context_tokens,
            "env_key_set": !p.env_key.is_empty() && crate::credentials::is_set(p.env_key),
            "key_source": if p.env_key.is_empty() { "none" } else { crate::credentials::source(p.env_key) },
        })).collect();
        let target = resolve_target(&raw, trusted, &selection);
        let target_json = match target {
            Ok(t) => json!({
                "provider": t.provider_id, "provider_name": t.provider_name,
                "provider_source": t.provider_source, "api": t.api.label(),
                "model": t.explicit_model, "model_source": t.model_source,
                "base_url": t.base_url, "base_url_source": t.base_url_source,
                "context_tokens": t.context_tokens,
            }),
            Err(e) => json!({"error": e}),
        };
        json!({"profiles": profiles, "selection": selection, "target": target_json})
    }
}

fn query_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
                if let Some(val) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    out.push(val);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn parse_query(q: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(query_decode(k), query_decode(v));
        }
    }
    map
}

type ReadReq = (
    String,
    String,
    HashMap<String, String>,
    HashMap<String, String>,
    String,
);

fn read_req(stream: &mut TcpStream) -> Result<ReadReq, String> {
    let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| e.to_string())?;
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() < 2 {
        return Err("bad request".into());
    }
    let method = parts[0].to_string();
    let target = parts[1].to_string();
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), parse_query(q)),
        None => (target, HashMap::new()),
    };
    let mut headers = HashMap::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let len = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0)
        .min(1024 * 1024);
    let mut body = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut body).map_err(|e| e.to_string())?;
    }
    Ok((
        method,
        path,
        query,
        headers,
        String::from_utf8_lossy(&body).to_string(),
    ))
}

fn send(stream: &mut TcpStream, status: u16, ctype: &str, body: &str) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Internal Server Error",
    };
    let out = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(out.as_bytes());
    let _ = stream.flush();
}

fn json_ok(v: Value) -> (u16, Value) {
    (200, v)
}
fn json_err(msg: impl Into<String>) -> (u16, Value) {
    (400, json!({"ok": false, "error": msg.into()}))
}

fn api(
    ctx: &Ctx,
    method: &str,
    path: &str,
    query: &HashMap<String, String>,
    body: &str,
) -> (u16, Value) {
    let parsed: Value = if body.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(body).unwrap_or(Value::Null)
    };
    match (method, path) {
        ("GET", "/api/overview") => json_ok(ctx.overview()),
        ("GET", "/api/capabilities") => json_ok(ctx.capabilities()),
        ("GET", "/api/trace") => json_ok(ctx.trace(query)),
        ("GET", "/api/providers") => json_ok(ctx.providers()),
        ("GET", "/api/models") => {
            let raw = query.get("provider").map(|s| s.as_str()).unwrap_or("");
            if raw.trim().is_empty() {
                return json_err("provider query parameter is required");
            }
            let canon = provider::canonical_provider_id(raw);
            let profile = if canon == "custom" {
                provider::custom_profile()
            } else {
                match provider::provider_by_id(&canon) {
                    Some(p) => p,
                    None => return json_err(format!("unknown provider `{raw}`")),
                }
            };
            let selection = provider::load_selection();
            let sel_url = selection.base_url.trim().trim_end_matches('/').to_string();
            let base_url = query
                .get("base_url")
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    if provider::canonical_provider_id(&selection.provider) == canon
                        && !sel_url.is_empty()
                    {
                        Some(sel_url)
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| profile.base_url.trim_end_matches('/').to_string());
            if base_url.is_empty() {
                return json_ok(json!({
                    "ok": false, "connected": false, "provider": canon, "name": profile.name,
                    "base_url": base_url, "reason": "missing_base_url",
                    "message": "Custom provider requires a base URL.",
                }));
            }
            let key = if profile.env_key.is_empty() {
                crate::credentials::env_or_stored("HARNESS_API_KEY")
            } else {
                crate::credentials::env_or_stored(profile.env_key)
                    .or_else(|| crate::credentials::env_or_stored("HARNESS_API_KEY"))
            };
            let key_source = if profile.env_key.is_empty() {
                if key.is_some() {
                    crate::credentials::source("HARNESS_API_KEY")
                } else {
                    "none"
                }
            } else {
                crate::credentials::source(profile.env_key)
            };
            if !profile.local && !profile.env_key.is_empty() && key.is_none() {
                return json_ok(json!({
                    "ok": false, "connected": false, "provider": canon, "name": profile.name,
                    "api": profile.api.label(), "base_url": base_url, "key_source": "none",
                    "reason": "missing_key", "env_key": profile.env_key,
                    "message": format!("No API key set for {}. Add one in API keys / secrets or run `uh keys set {}`.", profile.name, canon),
                }));
            }
            match provider::list_models(profile.api, &base_url, key.as_deref(), 6) {
                Ok(models) => json_ok(json!({
                    "ok": true, "connected": true, "provider": canon, "name": profile.name,
                    "api": profile.api.label(), "base_url": base_url, "key_source": key_source,
                    "models": models, "count": models.len(),
                })),
                Err(e) => {
                    let safe = crate::util::redact_secrets(&e);
                    json_ok(json!({
                        "ok": false, "connected": false, "provider": canon, "name": profile.name,
                        "api": profile.api.label(), "base_url": base_url, "key_source": key_source,
                        "reason": "connection_failed", "error": safe,
                        "message": format!("Could not connect to {} at {}: {}", profile.name, base_url, safe),
                    }))
                }
            }
        }
        ("GET", "/api/config") => {
            let (raw, trusted, profile, eff) = ctx.settings();
            json_ok(
                json!({"config": raw, "effective": eff, "trusted": trusted, "profile": profile.label()}),
            )
        }
        ("POST", "/api/config") => {
            let mut raw = ctx.paths.load_config();
            let v = match serde_json::to_value(&raw) {
                Ok(v) => v,
                Err(e) => return json_err(e.to_string()),
            };
            let mut obj = v.as_object().cloned().unwrap_or_default();
            let allowed = [
                "provider",
                "model",
                "base_url",
                "max_steps",
                "approval",
                "max_context_chars",
                "context_tokens",
                "max_output_tokens",
                "max_retries",
                "stream",
                "forced_final",
                "temperature",
                "timeout_secs",
                "retention_days",
                "auto_learn",
                "hierarchy",
            ];
            for k in allowed {
                if let Some(val) = parsed.get(k) {
                    obj.insert(k.into(), val.clone());
                }
            }
            if let Some(sb) = parsed.get("sandbox").and_then(|v| v.as_object()) {
                let mut c = serde_json::to_value(&raw.sandbox).unwrap_or_else(|_| json!({}));
                if let Some(co) = c.as_object_mut() {
                    for k in ["mode", "network", "build_network", "writable", "image"] {
                        if let Some(val) = sb.get(k) {
                            co.insert(k.into(), val.clone());
                        }
                    }
                }
                obj.insert("sandbox".into(), c);
            }
            match serde_json::from_value::<Config>(Value::Object(obj)) {
                Ok(c) => {
                    let mut c = c.normalized();
                    c.hierarchy.director.provider =
                        provider::canonical_provider_id(&c.hierarchy.director.provider);
                    c.hierarchy.worker.provider =
                        provider::canonical_provider_id(&c.hierarchy.worker.provider);
                    if let Err(e) = ctx.paths.save_config(&c) {
                        return json_err(e);
                    }
                    raw = c;
                    json_ok(json!({"ok": true, "config": raw}))
                }
                Err(e) => json_err(format!("invalid config: {e}")),
            }
        }
        ("POST", "/api/profile") => {
            let p = match parsed
                .get("profile")
                .and_then(|v| v.as_str())
                .and_then(|s| AutonomyProfile::parse(s).ok())
            {
                Some(p) => p,
                None => return json_err("profile must be plan, developer, or locked"),
            };
            match config::set_workspace_profile(&ctx.paths.root, p) {
                Ok(_) => json_ok(json!({"ok": true, "profile": p.label()})),
                Err(e) => json_err(e),
            }
        }
        ("POST", "/api/model") => {
            if parsed
                .get("reset")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                let sel = UserSelection::default();
                return match provider::save_selection(&sel) {
                    Ok(_) => json_ok(json!({"ok": true, "selection": sel})),
                    Err(e) => json_err(e),
                };
            }
            let mut sel = provider::load_selection();
            if let Some(p) = parsed
                .get("provider")
                .and_then(|v| v.as_str())
                .map(provider::canonical_provider_id)
                .filter(|s| !s.is_empty())
            {
                if p != "custom" && provider::provider_by_id(&p).is_none() {
                    return json_err(format!("unknown provider `{p}`"));
                }
                if sel.provider.to_ascii_lowercase() != p {
                    sel.base_url.clear();
                }
                sel.provider = p;
            }
            if let Some(m) = parsed.get("model").and_then(|v| v.as_str()) {
                sel.model = m.trim().to_string();
            }
            if let Some(u) = parsed.get("base_url").and_then(|v| v.as_str()) {
                sel.base_url = u.trim().trim_end_matches('/').to_string();
            }
            match provider::save_selection(&sel) {
                Ok(_) => json_ok(json!({"ok": true, "selection": sel})),
                Err(e) => json_err(e),
            }
        }
        ("GET", "/api/keys") => {
            let backend = crate::credentials::backend();
            let mut rows = Vec::new();
            for profile in provider::builtin_profiles() {
                if profile.env_key.is_empty() {
                    continue;
                }
                let src = crate::credentials::source(profile.env_key);
                rows.push(json!({
                    "provider": profile.id, "name": profile.name, "env_key": profile.env_key,
                    "source": src, "set": src != "none", "local": profile.local,
                }));
            }
            let custom_src = crate::credentials::source("HARNESS_API_KEY");
            rows.push(json!({
                "provider": "custom", "name": "Custom / any provider", "env_key": "HARNESS_API_KEY",
                "source": custom_src, "set": custom_src != "none", "local": false,
            }));
            let locals: Vec<Value> = provider::builtin_profiles()
                .into_iter()
                .filter(|p| p.local)
                .map(|p| json!({"provider": p.id, "name": p.name, "base_url": p.base_url}))
                .collect();
            json_ok(json!({
                "backend": backend.label(),
                "store": match backend {
                    crate::credentials::Backend::Keychain => "macOS Keychain".to_string(),
                    crate::credentials::Backend::File => crate::credentials::secrets_path().to_string_lossy().to_string(),
                },
                "keys": rows,
                "local_providers": locals,
            }))
        }
        ("POST", "/api/keys") => {
            let provider_raw = match parsed.get("provider").and_then(|v| v.as_str()) {
                Some(p) if !p.trim().is_empty() => p,
                _ => return json_err("missing provider"),
            };
            let key = parsed.get("key").and_then(|v| v.as_str()).unwrap_or("");
            let info = match provider::key_env_for_provider(provider_raw) {
                Ok(v) => v,
                Err(e) => return json_err(e),
            };
            if let Err(e) = crate::credentials::set_stored_key(&info.env_key, key) {
                return json_err(e);
            }
            let backend = crate::credentials::backend();
            json_ok(json!({
                "ok": true,
                "provider": info.provider,
                "env_key": info.env_key,
                "source": crate::credentials::source(&info.env_key),
                "backend": backend.label(),
                "env_override_active": std::env::var(&info.env_key).map(|v| !v.trim().is_empty()).unwrap_or(false),
            }))
        }
        ("POST", "/api/keys/remove") => {
            let provider_raw = match parsed.get("provider").and_then(|v| v.as_str()) {
                Some(p) if !p.trim().is_empty() => p,
                _ => return json_err("missing provider"),
            };
            let info = match provider::key_env_for_provider(provider_raw) {
                Ok(v) => v,
                Err(e) => return json_err(e),
            };
            match crate::credentials::remove_stored_key(&info.env_key) {
                Ok(removed) => json_ok(json!({
                    "ok": true,
                    "provider": info.provider,
                    "env_key": info.env_key,
                    "removed": removed,
                    "env_still_set": std::env::var(&info.env_key).map(|v| !v.trim().is_empty()).unwrap_or(false),
                })),
                Err(e) => json_err(e),
            }
        }
        ("GET", "/api/mcp") => {
            let path = mcp_client::servers_config_path(&ctx.paths);
            let mut raw: Value = fs::read_to_string(&path)
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_else(|| json!({"servers": []}));
            if let Some(arr) = raw.get_mut("servers").and_then(|s| s.as_array_mut()) {
                for srv in arr {
                    if let Some(obj) = srv.as_object_mut() {
                        if let Some(env) = obj.get_mut("env").and_then(|e| e.as_object_mut()) {
                            for v in env.values_mut() {
                                *v = json!("<redacted>");
                            }
                        }
                    }
                }
            }
            let err = mcp_client::load_server_configs(&ctx.paths).err();
            json_ok(
                json!({"path": path, "raw": raw, "error": err, "server_surfaces": {"read": tools::mcp_read_tools(), "write": tools::mcp_write_tools(), "exec": tools::mcp_exec_tools()}}),
            )
        }
        ("POST", "/api/mcp/toggle") => {
            let name = match parsed.get("name").and_then(|v| v.as_str()) {
                Some(n) => n.to_string(),
                None => return json_err("missing server name"),
            };
            let enabled = parsed
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let path = mcp_client::servers_config_path(&ctx.paths);
            let old = fs::read_to_string(&path).unwrap_or_else(|_| "{\"servers\":[]}\n".into());
            let mut v: Value = match serde_json::from_str(&old) {
                Ok(v) => v,
                Err(e) => return json_err(format!("invalid mcp_servers.json: {e}")),
            };
            let mut found = false;
            if let Some(arr) = v.get_mut("servers").and_then(|s| s.as_array_mut()) {
                for s in arr {
                    if s.get("name").and_then(|n| n.as_str()) == Some(&name) {
                        s["enabled"] = json!(enabled);
                        found = true;
                    }
                }
            }
            if !found {
                return json_err(format!("MCP server not found: {name}"));
            }
            let text = serde_json::to_string_pretty(&v).unwrap_or_default();
            if let Err(e) = write_atomic(&path, format!("{text}\n").as_bytes()) {
                return json_err(e);
            }
            if let Err(e) = mcp_client::load_server_configs(&ctx.paths) {
                let _ = write_atomic(&path, old.as_bytes());
                return json_err(e);
            }
            json_ok(json!({"ok": true, "raw": v}))
        }
        ("GET", "/api/hooks") => {
            let trusted = config::is_trusted(&ctx.paths.root);
            match hooks::load_hooks(&ctx.paths) {
                Ok(f) => json_ok(
                    json!({"hooks": f.hooks, "trusted": trusted, "events": hooks::ALL_EVENTS}),
                ),
                Err(e) => json_err(e),
            }
        }
        ("POST", "/api/hooks/toggle") => {
            let idx = parsed
                .get("index")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);
            let enabled = parsed
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mut file = match hooks::load_hooks(&ctx.paths) {
                Ok(f) => f,
                Err(e) => return json_err(e),
            };
            let Some(i) = idx else {
                return json_err("missing hook index");
            };
            let Some(h) = file.hooks.get_mut(i) else {
                return json_err("hook index out of range");
            };
            h.enabled = enabled;
            match hooks::save_hooks(&ctx.paths, &file) {
                Ok(_) => json_ok(json!({"ok": true, "hooks": file.hooks})),
                Err(e) => json_err(e),
            }
        }
        ("GET", "/api/skills") => {
            json_ok(json!({"skills": crate::skills::list_skills(&ctx.paths)}))
        }
        ("POST", "/api/skills/learn") => {
            let id = match learn::resolve_session_arg(
                &ctx.paths,
                parsed.get("session").and_then(|v| v.as_str()),
            ) {
                Ok(id) => id,
                Err(e) => return json_err(e),
            };
            match learn::distill_session(&ctx.paths, &id) {
                Ok(out) => json_ok(json!({"ok": true, "outcome": out})),
                Err(e) => json_err(e),
            }
        }
        ("GET", "/api/memory") => json_ok(json!({"facts": memory::load_facts(&ctx.paths)})),
        ("POST", "/api/memory") => memory_action(ctx, &parsed),
        ("GET", "/api/tasks") => json_ok(
            json!({"tasks": tasks::load_tasks(&ctx.paths), "git_repo": tasks::is_git_repo(&ctx.paths.root)}),
        ),
        ("POST", "/api/tasks") => tasks_action(ctx, &parsed),
        ("GET", "/api/eval") => {
            let p = ctx.paths.state.join("eval_result.json");
            match fs::read_to_string(&p)
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            {
                Some(v) => json_ok(json!({"saved": true, "report": v})),
                None => json_ok(json!({"saved": false, "report": null})),
            }
        }
        ("POST", "/api/eval/run") => match eval::run_eval_suite(&ctx.exe, "core") {
            Ok(report) => {
                if let Ok(text) = serde_json::to_string_pretty(&report) {
                    let _ = fs::create_dir_all(&ctx.paths.state);
                    let _ = write_atomic(
                        &ctx.paths.state.join("eval_result.json"),
                        format!("{text}\n").as_bytes(),
                    );
                }
                json_ok(json!({"ok": true, "report": report}))
            }
            Err(e) => json_err(e),
        },
        ("GET", "/api/update") => {
            let repo = update::update_repo();
            match update::check_latest(VERSION, &repo) {
                Ok(info) => json_ok(
                    json!({"ok": true, "current": VERSION, "latest": info.version, "tag": info.tag, "update_available": info.update_available, "url": info.html_url}),
                ),
                Err(e) => json_ok(json!({"ok": false, "current": VERSION, "error": e})),
            }
        }
        _ => (
            404,
            json!({"ok": false, "error": format!("unknown endpoint {method} {path}")}),
        ),
    }
}

fn memory_action(ctx: &Ctx, parsed: &Value) -> (u16, Value) {
    let action = parsed.get("action").and_then(|v| v.as_str()).unwrap_or("");
    let tags: Vec<String> = parsed
        .get("tags")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let out: Result<Value, String> = match action {
        "add" => {
            let text = parsed.get("text").and_then(|v| v.as_str()).unwrap_or("");
            memory::add_fact(&ctx.paths, text, &tags, "dashboard")
                .map(|f| json!({"ok": true, "fact": f}))
        }
        "edit" => {
            let id = parsed.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let text = parsed.get("text").and_then(|v| v.as_str()).unwrap_or("");
            memory::update_fact(
                &ctx.paths,
                id,
                text,
                if parsed.get("tags").is_some() {
                    Some(&tags)
                } else {
                    None
                },
            )
            .map(|f| json!({"ok": true, "fact": f}))
        }
        "forget" => {
            let id = parsed.get("id").and_then(|v| v.as_str()).unwrap_or("");
            memory::forget_fact(&ctx.paths, id).map(|f| json!({"ok": true, "fact": f}))
        }
        "compact" => memory::compact_facts(&ctx.paths)
            .map(|(removed, kept)| json!({"ok": true, "removed": removed, "kept": kept})),
        "gc" => {
            let days = parsed.get("days").and_then(|v| v.as_u64()).unwrap_or(30);
            let dry = parsed
                .get("dry_run")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            memory::prune_old_files(&ctx.paths, days, dry).map(|r| json!({"ok": true, "report": r}))
        }
        _ => Err(format!(
            "unknown memory action `{action}` (add/edit/forget/compact/gc)"
        )),
    };
    match out {
        Ok(v) => json_ok(v),
        Err(e) => json_err(e),
    }
}

fn tasks_action(ctx: &Ctx, parsed: &Value) -> (u16, Value) {
    let action = parsed.get("action").and_then(|v| v.as_str()).unwrap_or("");
    let id = parsed.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let out = match action {
        "merge" => tasks::merge_task(&ctx.paths.root, &ctx.paths, id)
            .map(|o| json!({"ok": true, "outcome": o})),
        "set" => {
            let status = parsed.get("status").and_then(|v| v.as_str()).unwrap_or("");
            tasks::update_task(
                &ctx.paths,
                id,
                Some(status),
                None,
                parsed.get("note").and_then(|v| v.as_str()),
                None,
                None,
                None,
                None,
            )
            .map(|t| json!({"ok": true, "task": t}))
        }
        "add" => {
            let title = parsed.get("title").and_then(|v| v.as_str()).unwrap_or("");
            tasks::add_task(
                &ctx.paths,
                title,
                parsed.get("role").and_then(|v| v.as_str()).unwrap_or(""),
                "dashboard",
            )
            .map(|t| json!({"ok": true, "task": t}))
        }
        _ => Err(format!("unknown task action `{action}` (merge/set/add)")),
    };
    match out {
        Ok(v) => json_ok(v),
        Err(e) => json_err(e),
    }
}

fn handle_conn(ctx: &Arc<Ctx>, mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let (method, path, query, headers, body) = match read_req(&mut stream) {
        Ok(v) => v,
        Err(e) => {
            send(
                &mut stream,
                400,
                "application/json",
                &json!({"ok": false, "error": e}).to_string(),
            );
            return;
        }
    };
    let authed = query.get("token").map(|t| t == &ctx.token).unwrap_or(false)
        || headers
            .get("x-uh-token")
            .map(|t| t == &ctx.token)
            .unwrap_or(false);
    if !authed {
        send(&mut stream, 403, "application/json", &json!({"ok": false, "error": "missing/invalid token (open the printed URL with ?token=...)"}).to_string());
        return;
    }
    if method == "GET" && (path == "/" || path == "/index.html") {
        send(&mut stream, 200, "text/html; charset=utf-8", HTML);
        return;
    }
    if path.starts_with("/api/") {
        let (status, val) = api(ctx, &method, &path, &query, &body);
        send(
            &mut stream,
            status,
            "application/json",
            &serde_json::to_string(&val).unwrap_or_else(|_| "{}".into()),
        );
    } else {
        send(
            &mut stream,
            404,
            "application/json",
            &json!({"ok": false, "error": "not found"}).to_string(),
        );
    }
}

/// Start the dashboard server. `port=0` chooses an ephemeral port; returns the
/// tokenized URL and blocks serving until the process exits.
pub fn serve(root: &std::path::Path, port: u16) -> Result<(), String> {
    let root = std::fs::canonicalize(root).map_err(|e| format!("cannot open workspace: {e}"))?;
    let paths = HarnessPaths::new(&root);
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let mut rand_bytes = [0u8; 24];
    let filled = fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut rand_bytes))
        .is_ok();
    let token = if filled {
        rand_bytes
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    } else {
        sha256_hex(
            format!(
                "{}:{}:{}:{:?}",
                std::process::id(),
                unix_millis(),
                port,
                std::thread::current().id()
            )
            .as_bytes(),
        )[..32]
            .to_string()
    };
    let listener = TcpListener::bind(("127.0.0.1", port))
        .map_err(|e| format!("bind 127.0.0.1:{port}: {e}"))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let url = format!("http://127.0.0.1:{}/?token={token}", addr.port());
    println!("Ultimate Harness v{VERSION} — Control Room");
    println!("Workspace: {}", root.display());
    println!("Dashboard: {url}");
    println!(
        "Press Ctrl-C to stop. Local loopback only; token required for every page/API request."
    );
    let ctx = Arc::new(Ctx { paths, token, exe });
    for conn in listener.incoming() {
        match conn {
            Ok(stream) => {
                let ctx = Arc::clone(&ctx);
                std::thread::spawn(move || handle_conn(&ctx, stream));
            }
            Err(_) => continue,
        }
    }
    Ok(())
}

pub fn run_cli(args: &[String]) -> i32 {
    let mut port: u16 = 7788;
    let mut workspace: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                println!(
                    "USAGE: uh dashboard [--port PORT] [--workspace PATH]\n\nStart the local Control Room (loopback-only web admin panel + token-protected JSON API): live overview, activity trace, profile/model/provider/sandbox/loop controls, MCP client servers, hooks, memory, skills, campaigns/tasks merge gate, eval, update check. Open the printed URL; token required. Secrets/API keys are shown only as set/unset, never returned."
                );
                return 0;
            }
            "--port" => {
                if i + 1 >= args.len() {
                    ui::err("--port requires a value");
                    return 2;
                }
                match args[i + 1].parse::<u16>() {
                    Ok(p) => port = p,
                    Err(_) => {
                        ui::err("invalid port");
                        return 2;
                    }
                }
                i += 1;
            }
            "--workspace" | "-C" => {
                if i + 1 >= args.len() {
                    ui::err("--workspace requires a value");
                    return 2;
                }
                workspace = Some(args[i + 1].clone());
                i += 1;
            }
            other => {
                ui::err(&format!("unknown dashboard option `{other}`"));
                return 2;
            }
        }
        i += 1;
    }
    let root = match crate::util::workspace_root(workspace.as_deref()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    match serve(&root, port) {
        Ok(()) => 0,
        Err(e) => {
            ui::err(&e);
            1
        }
    }
}

const HTML: &str = r##"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Ultimate Harness — Control Room</title>
<style>
:root{--bg:#0d1117;--panel:#161b22;--line:#30363d;--text:#e6edf3;--dim:#8b949e;--acc:#58a6ff;--ok:#3fb950;--warn:#d29922;--bad:#f85149}
*{box-sizing:border-box}body{margin:0;font:14px/1.5 system-ui,-apple-system,Segoe UI,sans-serif;background:var(--bg);color:var(--text)}
header{display:flex;gap:16px;align-items:center;padding:12px 20px;border-bottom:1px solid var(--line);position:sticky;top:0;background:var(--bg);z-index:2}
header h1{font-size:16px;margin:0;flex:1}main{display:grid;grid-template-columns:190px 1fr;min-height:calc(100vh - 56px)}
nav{border-right:1px solid var(--line);padding:12px 8px;display:flex;flex-direction:column;gap:4px}
nav button{text-align:left;background:transparent;border:0;color:var(--dim);padding:8px 10px;border-radius:6px;cursor:pointer;font:inherit}
nav button.on,nav button:hover{background:var(--panel);color:var(--text)}
#view{padding:18px;max-width:1400px;overflow:auto}.cards{display:grid;grid-template-columns:repeat(auto-fit,minmax(260px,1fr));gap:12px}
.card{background:var(--panel);border:1px solid var(--line);border-radius:8px;padding:12px}.card h3{margin:0 0 8px;font-size:12px;color:var(--dim);text-transform:uppercase;letter-spacing:.05em}
.kv{display:flex;justify-content:space-between;gap:10px;padding:3px 0;border-bottom:1px dashed #21262d}.kv:last-child{border:0}.kv span:first-child{color:var(--dim)}
.badge{padding:2px 8px;border-radius:999px;font-size:12px;border:1px solid var(--line)}.ok{color:var(--ok)}.warn{color:var(--warn)}.bad{color:var(--bad)}
.dot{display:inline-block;width:9px;height:9px;border-radius:50%;margin-right:6px;background:#6e7681;vertical-align:middle;flex:none}.dot.ok{background:var(--ok);box-shadow:0 0 6px var(--ok)}.dot.bad{background:var(--bad)}.dot.warn{background:var(--warn)}
.stat{display:inline-flex;align-items:center;gap:2px;border:1px solid var(--line);border-radius:999px;padding:4px 10px;background:#0d1117}
button.btn{background:#21262d;color:var(--text);border:1px solid var(--line);border-radius:6px;padding:6px 10px;cursor:pointer;font:inherit}button.btn:hover{border-color:var(--acc)}button.pri{background:#1f6feb;border-color:#1f6feb}
input,select,textarea{background:#0d1117;color:var(--text);border:1px solid var(--line);border-radius:6px;padding:6px 8px;font:inherit}label{display:flex;flex-direction:column;gap:4px;color:var(--dim);font-size:12px}
.grid2{display:grid;grid-template-columns:repeat(auto-fit,minmax(210px,1fr));gap:10px}table{width:100%;border-collapse:collapse}td,th{padding:6px 8px;border-bottom:1px solid var(--line);text-align:left;vertical-align:top}th{color:var(--dim);font-size:12px}
pre{white-space:pre-wrap;word-break:break-word;background:#0d1117;border:1px solid var(--line);border-radius:6px;padding:8px;max-height:420px;overflow:auto;font-size:12px}
.row{display:flex;gap:8px;align-items:center;flex-wrap:wrap}.muted{color:var(--dim)}.sp{height:12px}#toast{position:fixed;bottom:16px;right:16px;background:#1f6feb;padding:8px 14px;border-radius:8px;display:none;max-width:460px}
section{display:none}section.on{display:block}h2{font-size:15px;margin:0 0 12px}
</style></head><body>
<header><h1>◆ Ultimate Harness — Control Room</h1><span id="live" class="badge ok">connecting…</span><span id="ws" class="muted"></span><span id="ver" class="badge"></span></header>
<main><nav id="nav"></nav><div id="view">
<section id="overview" class="on"><h2>Overview <span class="muted" style="font-weight:400;font-size:12px">auto-refreshes every 5s · click the tabs on the left</span></h2><div class="cards" id="ovCards"></div><div class="sp"></div><div class="card"><h3>Effective policy</h3><pre id="ovPolicy"></pre></div></section>
<section id="trace"><h2>Live Activity / Trace</h2><div class="row"><select id="trSession"></select><button class="btn" onclick="loadTrace()">Refresh</button></div><div class="sp"></div><pre id="trEvents"></pre></section>
<section id="controls"><h2>Switches &amp; Knobs</h2><div class="card"><h3>Autonomy profile — one consent boundary</h3><div class="row"><button class="btn" onclick="setProfile('plan')">plan (read-only)</button><button class="btn" onclick="setProfile('developer')">developer (trust + auto inside sandbox)</button><button class="btn" onclick="setProfile('locked')">locked / untrusted</button></div><p class="muted" id="profNote"></p></div><div class="sp"></div>
<div class="card"><h3>Connection status</h3><div class="row" id="statusChips"><span class="muted">Checking providers and Ollama…</span></div><div class="sp"></div><div class="row"><button class="btn" onclick="refreshStatuses()">Test connections / refresh models</button><span class="muted">Green dot = live connection succeeded (key accepted / Ollama running). Click a status chip to choose that provider.</span></div></div><div class="sp"></div>
<div class="cards"><div class="card"><h3>API keys / secrets — stored outside the project</h3><div id="keyRows"></div><div class="sp"></div><div class="row"><select id="keyProvider"></select><input id="keyValue" type="password" placeholder="paste API key" autocomplete="off"><button class="btn pri" onclick="saveKey()">Save key</button><button class="btn" onclick="probeKeyProvider()">Test connection</button><button class="btn" onclick="removeKey()">Remove stored</button></div><p class="muted" id="keyNote"></p></div>
<div class="card"><h3>Model hierarchy — top model directs local worker agents</h3><div class="grid2"><label>Director provider (grok/claude/gemini/chatgpt)<input id="hDirProvider" onchange="refreshHierarchyModels()" placeholder="grok"></label><label>Director model (connected models)<select id="hDirModelSelect" onchange="el('hDirModel').value=this.value"></select><input type="hidden" id="hDirModel"></label><label>Worker provider (local)<input id="hWorkerProvider" onchange="refreshHierarchyModels()" placeholder="ollama"></label><label>Worker model (connected models)<select id="hWorkerModelSelect" onchange="el('hWorkerModel').value=this.value"></select><input type="hidden" id="hWorkerModel"></label></div><div class="sp"></div><div class="row"><button class="btn pri" onclick="saveHierarchy()">Save hierarchy</button><span class="muted">Trusted project config; director plans/reviews; delegate &amp; campaign default to worker.</span></div><p class="muted" id="hierarchyNote"></p></div></div>
<div class="cards"><div class="card"><h3>Model / provider (user selection)</h3><div class="grid2"><label>Provider<select id="mProvider" onchange="onProviderChange()"></select></label><label>Model (pick from available)<select id="mModelSelect" onchange="pickModel(this.value)"><option value="">Auto-detect (choose after testing a provider)</option></select><input type="hidden" id="mModel"></label><label>Base URL override<input id="mUrl" placeholder="profile default"></label></div><div class="sp"></div><div id="mStatus" class="muted">Select a provider to test connection and load available models.</div><div class="sp"></div><div class="row" id="mModels"></div><div class="sp"></div><div class="row"><button class="btn" onclick="probeSelectedProvider(true)">Test connection / refresh models</button><button class="btn pri" onclick="saveModel()">Save user model</button><button class="btn" onclick="resetModel()">Reset selection</button></div></div>
<div class="card"><h3>Project config (.harness/config.json)</h3><div class="grid2"><label>provider<input id="cProvider"></label><label>model<input id="cModel"></label><label>base_url<input id="cBaseUrl"></label><label>approval<select id="cApproval"><option>ask</option><option>auto</option><option>read-only</option></select></label><label>max_steps<input id="cMaxSteps" type="number"></label><label>max_context_chars<input id="cMaxCtx" type="number"></label><label>context_tokens<input id="cCtxTok" type="number"></label><label>max_output_tokens<input id="cMaxOut" type="number"></label><label>max_retries<input id="cRetries" type="number"></label><label>temperature<input id="cTemp" type="number" step="0.05"></label><label>timeout_secs<input id="cTimeout" type="number"></label><label>retention_days<input id="cRetention" type="number"></label><label>forced_final<select id="cForced"><option value="true">true</option><option value="false">false</option></select></label><label>auto_learn<select id="cLearn"><option value="true">true</option><option value="false">false</option></select></label><label>stream<select id="cStream"><option value="false">false</option><option value="true">true</option></select></label></div><div class="sp"></div><div class="row"><button class="btn pri" onclick="saveConfig()">Save config</button><span class="muted">Untrusted/locked workspace ignores provider/model/roles/loop/sandbox config — use profile developer.</span></div></div>
<div class="card"><h3>Sandbox policy</h3><div class="grid2"><label>mode<select id="sMode"><option>auto</option><option>none</option><option>sandbox-exec</option><option>bwrap</option><option>docker</option></select></label><label>network (run_command / custom)<select id="sNet"><option value="false">denied</option><option value="true">allowed</option></select></label><label>build_network (trusted build/test/lint)<select id="sBuildNet"><option value="true">allowed</option><option value="false">denied</option></select></label><label>writable (comma separated)<input id="sWritable"></label><label>docker image<input id="sImage"></label></div><p class="muted" id="sbAvail"></p></div></div>
<div class="sp"></div><div class="card"><h3>Raw capabilities</h3><button class="btn" onclick="loadCaps()">Refresh</button><pre id="capsJson"></pre></div></section>
<section id="connections"><h2>Connections — MCP client, hooks, skills, plays</h2><div class="cards"><div class="card"><h3>MCP client servers (.harness/mcp_servers.json)</h3><div id="mcpList"></div><p class="muted" id="mcpNote"></p></div><div class="card"><h3>Hooks (.harness/hooks.json)</h3><div id="hooksList"></div><p class="muted" id="hookNote"></p></div></div><div class="sp"></div><div class="card"><h3>MCP server surfaces (what other agents can call on `uh mcp`)</h3><pre id="surfaces"></pre></div><div class="sp"></div><div class="card"><h3>Skills &amp; plays</h3><div id="skillsPlays"></div></div></section>
<section id="campaigns"><h2>Campaigns / Task Board</h2><div class="card"><div class="row"><button class="btn" onclick="loadTasks()">Refresh</button><span class="muted">Merge gate requires done task + clean parent outside .harness; conflicts abort and keep parent intact.</span></div><div class="sp"></div><table><thead><tr><th>id</th><th>status</th><th>title</th><th>role</th><th>worktree / note</th><th>actions</th></tr></thead><tbody id="taskRows"></tbody></table></div></section>
<section id="memory"><h2>Memory &amp; Learned Skills</h2><div class="cards"><div class="card"><h3>Add fact</h3><div class="grid2"><label>text<input id="memText"></label><label>tags (comma)<input id="memTags"></label></div><div class="sp"></div><div class="row"><button class="btn pri" onclick="memAction('add')">Remember</button><button class="btn" onclick="memAction('compact')">Compact duplicates</button><button class="btn" onclick="learnLatest()">Learn latest session</button></div></div><div class="card"><h3>Retention (gc)</h3><div class="grid2"><label>days<input id="gcDays" type="number" value="30"></label><label>dry_run<select id="gcDry"><option value="true">true</option><option value="false">false</option></select></label></div><div class="sp"></div><button class="btn" onclick="gcRun()">Preview / apply gc</button><pre id="gcOut"></pre></div></div><div class="sp"></div><div class="card"><h3>Facts</h3><table><thead><tr><th>id</th><th>fact</th><th>tags</th><th></th></tr></thead><tbody id="factRows"></tbody></table></div><div class="sp"></div><div class="card"><h3>Skills</h3><div id="skillList"></div></div></section>
<section id="diag"><h2>Diagnostics — Eval, update, raw overview</h2><div class="cards"><div class="card"><h3>Offline eval (uh eval core, 9 scenarios)</h3><div class="row"><button class="btn pri" onclick="runEval()">Run eval</button><button class="btn" onclick="loadEval()">Load saved</button></div><pre id="evalOut"></pre></div><div class="card"><h3>Update check</h3><div class="row"><button class="btn" onclick="checkUpdate()">Check GitHub release</button></div><pre id="updOut"></pre></div></div><div class="sp"></div><div class="card"><h3>Overview JSON</h3><pre id="rawOverview"></pre></div></section>
</div></main><div id="toast"></div>
<script>
const TOKEN=new URLSearchParams(location.search).get('token')||'';
const TABS=[['overview','Overview'],['trace','Live Trace'],['controls','Controls'],['connections','Connections'],['campaigns','Campaigns'],['memory','Memory & Skills'],['diag','Diagnostics']];
let lastOverview=null;
function toast(m){const t=document.getElementById('toast');t.textContent=m;t.style.display='block';setTimeout(()=>t.style.display='none',3500)}
async function api(path,opt){opt=opt||{};const h=Object.assign({'X-UH-Token':TOKEN},opt.headers||{});if(opt.body&&typeof opt.body!=='string'){opt.body=JSON.stringify(opt.body);h['Content-Type']='application/json'}const r=await fetch(path,{method:opt.method||'GET',headers:h,body:opt.body});if(!r.ok){let e='HTTP '+r.status;try{const j=await r.json();e=j.error||e}catch(_){}throw new Error(e)}return r.json()}
function el(id){return document.getElementById(id)}
function kv(k,v,cls){return `<div class="kv"><span>${k}</span><span class="${cls||''}">${v}</span></div>`}
function esc(s){return String(s==null?'':s).replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]))}
function setupNav(){el('nav').innerHTML=TABS.map(([id,label],i)=>`<button class="${i==0?'on':''}" onclick="showTab('${id}',this)">${label}</button>`).join('')}
function showTab(id,btn){document.querySelectorAll('section').forEach(s=>s.classList.toggle('on',s.id===id));document.querySelectorAll('#nav button').forEach(b=>b.classList.toggle('on',b===btn));if(id==='overview')loadOverview();if(id==='trace')loadTrace();if(id==='controls'){loadControlForms();loadCaps()}if(id==='connections')loadConnections();if(id==='campaigns')loadTasks();if(id==='memory')loadMemory();if(id==='diag'){el('rawOverview').textContent=JSON.stringify(lastOverview,null,2)}}
async function loadOverview(){try{const o=await api('/api/overview');lastOverview=o;el('ws').textContent=o.workspace;el('ver').textContent='v'+o.version;el('live').textContent='live · '+new Date().toLocaleTimeString();const m=o.model||{};const sb=o.sandbox||{};const c=o.counts||{};
el('ovCards').innerHTML=`
<div class="card"><h3>Autonomy</h3>${kv('profile',`<span class="badge ${o.profile==='developer'?'ok':o.profile==='plan'?'warn':'bad'}">${o.profile}</span>`)}${kv('trusted',o.trusted)}${kv('approval',o.approval_mode)}${kv('auto-edits',o.auto_edits?'<span class="ok">on</span>':'off')}${kv('hooks',o.trusted?'enabled':'skipped')}</div>
<div class="card"><h3>Model / endpoint</h3>${m.error?kv('error',esc(m.error),'bad'):kv('provider',esc(m.provider_name||m.provider)+` <span class="muted">(${esc(m.provider_source)})</span>`)+kv('model',esc(m.model||'(auto-detect)')+` <span class="muted">(${esc(m.model_source)})</span>`)+kv('endpoint',esc(m.base_url||'')+` <span class="muted">(${esc(m.base_url_source)})</span>`)+kv('context window',(m.context_tokens||0)+' tokens')+kv('hierarchy','director='+esc((o.hierarchy||{}).director||'(inherit)')+' · worker='+esc((o.hierarchy||{}).worker||'(inherit)'))+kv('API keys',Object.entries(o.api_keys||{}).map(([k,v])=>`${k}: ${v?'set':'unset'}`).join(' · '))}</div>
<div class="card"><h3>Sandbox</h3>${sb.error?kv('error',esc(sb.error),'bad'):kv('active',esc(sb.active))+kv('network (run_command/custom)',sb.network?'allowed':'denied')+kv('build network (trusted)',sb.build_network?'allowed':'denied')+kv('availability',esc(sb.availability||''))}</div>
<div class="card"><h3>Project / counts</h3>${kv('facts',c.facts)}${kv('skills',`${c.skills} (${c.learned_skills} learned)`)}${kv('MCP client servers',c.mcp_client_servers+(c.mcp_client_error?` <span class="bad">(${esc(c.mcp_client_error)})</span>`:''))}${kv('hooks',c.hooks+(c.hooks_error?` <span class="bad">(${esc(c.hooks_error)})</span>`:''))}${kv('tasks',`${c.tasks} ${JSON.stringify(c.task_statuses||{})}`)}${kv('sessions',c.sessions)}${kv('git',`${o.git.branch||'?'} · ${o.git.dirty_files==null?'?':o.git.dirty_files} dirty`)}</div>
<div class="card"><h3>Latest session</h3>${o.latest_session?kv('id',esc(o.latest_session.id))+kv('messages',o.latest_session.messages)+kv('model',esc(o.latest_session.model))+kv('tokens',o.latest_session.tokens||0)+(o.latest_session.cost!=null?kv('cost','$'+Number(o.latest_session.cost).toFixed(6)):''):'<span class="muted">No sessions yet</span>'}</div>`;
el('ovPolicy').textContent=JSON.stringify({effective_config:o.effective_config,counts:c,git:o.git},null,2);el('rawOverview').textContent=JSON.stringify(o,null,2)}catch(e){el('live').textContent='offline';el('live').className='badge bad';toast('Overview: '+e.message)}}
async function loadTrace(){try{const q=el('trSession').value;const t=await api('/api/trace'+(q?'?session='+encodeURIComponent(q):''));el('trSession').innerHTML='<option value="latest">latest</option>'+t.sessions.map(s=>`<option value="${esc(s.id)}" ${s.id===t.session?'selected':''}>${esc(s.id)} (${s.messages} msg, ${s.total_tokens||0} tok)</option>`).join('');el('trEvents').textContent=(t.events||[]).map(e=>JSON.stringify(e)).join('\n')||'No events yet.'}catch(e){toast('Trace: '+e.message)}}
async function loadControlForms(){try{const c=await api('/api/config');const cfg=c.config;el('cProvider').value=cfg.provider||'';el('cModel').value=cfg.model||'';el('cBaseUrl').value=cfg.base_url||'';el('cApproval').value=cfg.approval||'ask';el('cMaxSteps').value=cfg.max_steps;el('cMaxCtx').value=cfg.max_context_chars;el('cCtxTok').value=cfg.context_tokens;el('cMaxOut').value=cfg.max_output_tokens;el('cRetries').value=cfg.max_retries;el('cTemp').value=cfg.temperature;el('cTimeout').value=cfg.timeout_secs;el('cRetention').value=cfg.retention_days;el('cForced').value=String(cfg.forced_final);el('cLearn').value=String(cfg.auto_learn);el('cStream').value=String(cfg.stream);const sb=cfg.sandbox||{};el('sMode').value=sb.mode||'auto';el('sNet').value=String(!!sb.network);el('sBuildNet').value=String(sb.build_network!==false);el('sWritable').value=(sb.writable||['.']).join(',');el('sImage').value=sb.image||'ubuntu:24.04';el('profNote').textContent=`profile=${c.profile}, trusted=${c.trusted}. locked ignores project config; developer enables project config/hooks/plays/tools/roles + auto edits inside sandbox.`;const p=await api('/api/providers');el('mProvider').innerHTML='<option value="">(none / infer)</option>'+p.profiles.map(x=>`<option value="${esc(x.id)}" ${p.selection.provider===x.id?'selected':''}>${esc(x.id)} — ${esc(x.name)}${x.env_key_set?' ✓key':''}</option>`).join('');const selProv=p.selection.provider||'';const firstKey=p.profiles.find(x=>x.env_key_set);el('mProvider').value=selProv||(firstKey&&firstKey.id)||'ollama';el('mModel').value=p.selection.model||'';el('mUrl').value=p.selection.base_url||'';el('mModelSelect').innerHTML='<option value="">Auto-detect (choose after testing a provider)</option>';const h=cfg.hierarchy||{};const hd=h.director||{};const hw=h.worker||{};const selP=p.selection.provider||'';const selM=p.selection.model||'';const selProf=p.profiles.find(x=>x.id===selP);let dirProv=hd.provider||'',dirModel=hd.model||'',wrkProv=hw.provider||'',wrkModel=hw.model||'',prefilled=false;if(selP){if(selProf&&selProf.local){if(!wrkProv){wrkProv=selP;wrkModel=selM;prefilled=true}}else if(!dirProv){dirProv=selP;dirModel=selM;prefilled=true}}el('hDirProvider').value=dirProv;el('hDirModel').value=dirModel;el('hWorkerProvider').value=wrkProv;el('hWorkerModel').value=wrkModel;el('hierarchyNote').textContent='Effective: director='+(hd.provider?hd.provider+':'+(hd.model||'auto'):'(inherit)')+' · worker='+(hw.provider?hw.provider+':'+(hw.model||'auto'):'(inherit)')+(prefilled?' · prefilled from selected model — click Save hierarchy to apply':'')+(c.trusted?'':' (locked/untrusted: ignored until uh trust)');loadKeys().then(()=>refreshStatuses());probeSelectedProvider(false);refreshHierarchyModels();el('sbAvail').textContent='Backends: '+(lastOverview&&lastOverview.sandbox&&lastOverview.sandbox.availability||'')}catch(e){toast('Controls: '+e.message)}}
async function setProfile(p){try{await api('/api/profile',{method:'POST',body:{profile:p}});toast('Profile → '+p);loadOverview();loadControlForms()}catch(e){toast(e.message)}}
async function saveModel(){try{const prov=el('mProvider').value,model=el('mModel').value,url=el('mUrl').value;await api('/api/model',{method:'POST',body:{provider:prov,model,base_url:url}});if(prov){const pdata=await api('/api/providers');const prof=pdata.profiles.find(x=>x.id===prov);const role=(prof&&prof.local)?'worker':'director';const cur={director:{provider:el('hDirProvider').value.trim(),model:el('hDirModel').value.trim()},worker:{provider:el('hWorkerProvider').value.trim(),model:el('hWorkerModel').value.trim()}};cur[role]={provider:prov,model,base_url:url};await api('/api/config',{method:'POST',body:{hierarchy:cur}});toast('Saved '+prov+(model?':'+model:'')+' — hierarchy '+role+' updated');}else{toast('Saved user model selection');}loadOverview();loadControlForms()}catch(e){toast(e.message)}}
async function resetModel(){try{await api('/api/model',{method:'POST',body:{reset:true}});toast('Model selection reset');loadOverview();loadControlForms()}catch(e){toast(e.message)}}
async function saveConfig(){try{const num=(id)=>Number(el(id).value);const body={provider:el('cProvider').value,model:el('cModel').value,base_url:el('cBaseUrl').value,approval:el('cApproval').value,max_steps:num('cMaxSteps'),max_context_chars:num('cMaxCtx'),context_tokens:num('cCtxTok'),max_output_tokens:num('cMaxOut'),max_retries:num('cRetries'),temperature:num('cTemp'),timeout_secs:num('cTimeout'),retention_days:num('cRetention'),forced_final:el('cForced').value==='true',auto_learn:el('cLearn').value==='true',stream:el('cStream').value==='true',sandbox:{mode:el('sMode').value,network:el('sNet').value==='true',build_network:el('sBuildNet').value==='true',writable:el('sWritable').value.split(',').map(s=>s.trim()).filter(Boolean),image:el('sImage').value}};await api('/api/config',{method:'POST',body});toast('Config saved');loadOverview();loadControlForms()}catch(e){toast(e.message)}}
window.probeCache=window.probeCache||{};
function escAttr(s){return esc(s).replace(/`/g,'&#96;')}
function dotClass(provider,res){if(!res)return '';if(res.connected)return 'ok';if(res.reason==='missing_key')return 'warn';return 'bad'}
function dotHtml(provider,res){return `<span class="dot ${dotClass(provider,res)}"></span>`}
function probeSummary(res){if(!res)return 'not tested';if(res.connected)return 'connected · '+res.count+' model'+(res.count===1?'':'s');if(res.reason==='missing_key')return 'needs API key';if(res.reason==='missing_base_url')return 'needs base URL';return 'not connected'}
function renderStatusChips(){
  const chips=[];
  const keys=(window.lastKeys&&window.lastKeys.keys)||[];
  for(const k of keys){if(!k.set)continue;const r=window.probeCache[k.provider];chips.push(`<button class="btn stat" onclick="useProvider('${escAttr(k.provider)}')" title="${escAttr((r&&(r.message||r.error))||'Click to test/use provider')}">${dotHtml(k.provider,r)}<b>${esc(k.provider==='xai'?'Grok / xAI':k.name)}</b>&nbsp;<span class="muted">${esc(probeSummary(r))}</span></button>`)}
  const ollama=window.probeCache['ollama'];chips.push(`<button class="btn stat" onclick="useProvider('ollama')" title="${escAttr((ollama&&(ollama.message||ollama.error))||'Ollama local endpoint')}">${dotHtml('ollama',ollama)}<b>Ollama</b>&nbsp;<span class="muted">${esc(probeSummary(ollama))}</span></button>`);
  const elc=el('statusChips');if(elc)elc.innerHTML=chips.join('')||'<span class="muted">No keys configured yet.</span>';
}
function renderKeyRows(){
  if(!window.lastKeys)return;
  const rows=window.lastKeys.keys.filter(x=>x.set).map(x=>{const r=window.probeCache[x.provider];return `<div class="kv"><span>${esc(x.name)} <span class="muted">${esc(x.env_key)} · ${esc(x.source)}</span></span><span>${dotHtml(x.provider,r)} ${esc(probeSummary(r))}</span></div>`}).join('');
  el('keyRows').innerHTML=rows||'<span class="muted">No provider API keys stored yet. Paste one below and click Save key.</span>';
}
function renderProbeToModelCard(provider,res){
  if(!el('mProvider')||el('mProvider').value!==provider)return;
  const st=el('mStatus'), sel=el('mModelSelect');
  if(res.connected){
    st.innerHTML=`<span class="dot ok"></span><span class="ok">Connected — ${res.count} model${res.count===1?'':'s'} available at ${esc(res.base_url)}</span>`;
    const cur=el('mModel').value||'';
    let opts='<option value="">Auto-detect (leave blank)</option>';
    if(cur && !res.models.includes(cur))opts+=`<option value="${escAttr(cur)}">${esc(cur)} (saved)</option>`;
    opts+=res.models.map(m=>`<option value="${escAttr(m)}">${esc(m)}</option>`).join('');
    sel.innerHTML=opts;
    if(cur && (res.models.includes(cur)||res.models.length>=0))sel.value=cur;
    el('mModels').innerHTML='<span class="muted">Quick pick:</span> '+res.models.map(m=>`<button class="btn" onclick="pickModel('${escAttr(m)}')">${esc(m)}</button>`).join('');
  }else{
    st.innerHTML=`${dotHtml(provider,res)}<span class="${res.reason==='missing_key'?'warn':'bad'}">${esc(res.reason==='missing_key'?'No API key set — add it in API keys above, then click Save key.':(res.message||res.error||'Not connected'))}</span>`;
    const cur=el('mModel').value||'';
    sel.innerHTML='<option value="">Auto-detect (provider not connected)</option>'+(cur?`<option value="${escAttr(cur)}">${esc(cur)} (saved)</option>`:'');
    if(cur)sel.value=cur;
    el('mModels').innerHTML='';
  }
}
function pickModel(m){
  if(el('mModelSelect')){const has=[...el('mModelSelect').options].some(o=>o.value===m);if(has)el('mModelSelect').value=m;}
  el('mModel').value=m;toast('Model selected: '+m+' — click Save user model');
}
function setHierarchySelect(selectId,inputId,provider,res){
  const sel=el(selectId), cur=el(inputId).value||'';
  let opts='<option value="">(auto-detect)</option>';
  if(res.connected){
    if(cur && !res.models.includes(cur))opts+=`<option value="${escAttr(cur)}">${esc(cur)} (saved)</option>`;
    opts+=res.models.map(m=>`<option value="${escAttr(m)}">${esc(m)}</option>`).join('');
    sel.innerHTML=opts;
    if(cur)sel.value=cur;
  }else{
    if(cur)opts=`<option value="${escAttr(cur)}">${esc(cur)} (saved)</option>`+opts;
    sel.innerHTML=opts;
    if(cur)sel.value=cur;
  }
}
async function refreshHierarchyModels(){
  if(!el('hDirModelSelect'))return;
  const jobs=[['hDirProvider','hDirModel','hDirModelSelect'],['hWorkerProvider','hWorkerModel','hWorkerModelSelect']];
  for(const [provId,inputId,selectId] of jobs){
    const prov=el(provId).value.trim();
    if(!prov){el(selectId).innerHTML='<option value="">(enter a provider first)</option>';continue}
    const res=await probeProvider(prov,null,true);
    setHierarchySelect(selectId,inputId,prov,res);
  }
}
function useProvider(id){el('mProvider').value=id;onProviderChange();}
function onProviderChange(){el('mModel').value='';el('mModelSelect').innerHTML='<option value="">Testing connection…</option>';el('mModels').innerHTML='';el('mStatus').textContent='Testing connection…';probeSelectedProvider(true);}
async function probeProvider(provider,base_url,silent){
  try{
    let url='/api/models?provider='+encodeURIComponent(provider);
    if(base_url)url+='&base_url='+encodeURIComponent(base_url);
    const res=await api(url);
    window.probeCache[provider]=res;renderStatusChips();renderKeyRows();renderProbeToModelCard(provider,res);
    if(!silent&&el('mProvider')&&el('mProvider').value!==provider)toast(provider+': '+probeSummary(res));
    return res;
  }catch(e){
    const res={ok:false,connected:false,provider,reason:'error',message:e.message};window.probeCache[provider]=res;renderStatusChips();renderKeyRows();if(!silent)toast(provider+': '+e.message);return res;
  }
}
async function probeSelectedProvider(showToast){
  const provider=el('mProvider').value;
  if(!provider){el('mStatus').textContent='Pick a provider to test and list models.';el('mModels').innerHTML='';el('mModelSelect').innerHTML='<option value="">Auto-detect (choose a provider first)</option>';return null}
  el('mStatus').textContent='Testing connection to '+provider+'…';
  const base=el('mUrl').value.trim()||'';
  const res=await probeProvider(provider,base||null,true);
  if(showToast)toast(provider+': '+probeSummary(res)+(res.connected?'':' — '+(res.error||res.message||'')));
  return res;
}
async function probeKeyProvider(){
  const provider=el('keyProvider').value;if(!provider)return;
  toast('Testing '+provider+'…');
  const res=await probeProvider(provider,null,true);
  toast(provider+': '+probeSummary(res)+(res.connected?'':' — '+(res.error||res.message||'')));
}
async function refreshStatuses(){
  const provs=[];
  const keys=(window.lastKeys&&window.lastKeys.keys)||[];
  for(const k of keys)if(k.set&&!provs.includes(k.provider))provs.push(k.provider);
  if(el('mProvider')&&el('mProvider').value&&!provs.includes(el('mProvider').value))provs.push(el('mProvider').value);
  if(!provs.includes('ollama'))provs.push('ollama');
  el('statusChips').innerHTML='<span class="muted">Checking '+provs.length+' connection(s)…</span>';
  await Promise.all(provs.map(p=>probeProvider(p,null,true)));
  const cur=el('mProvider')&&el('mProvider').value;if(cur&&window.probeCache[cur])renderProbeToModelCard(cur,window.probeCache[cur]);
}
async function loadKeys(){try{const k=await api('/api/keys');window.lastKeys=k;renderKeyRows();const prev=el('keyProvider').value;el('keyProvider').innerHTML=k.keys.map(x=>`<option value="${esc(x.provider)}">${esc(x.provider)} — ${esc(x.name)} (${esc(x.env_key)})${x.set?' ✓':''}</option>`).join('');if(prev&&k.keys.some(x=>x.provider===prev))el('keyProvider').value=prev;const local=(k.local_providers||[]).map(p=>p.provider).join(', ')||'ollama';el('keyNote').textContent='Stored per-user: '+k.backend+'. Local models ('+local+') need no key. Environment variables override stored secrets; values are never returned to the page.';renderStatusChips()}catch(e){toast('Keys: '+e.message)}}
async function saveKey(){const provider=el('keyProvider').value;const key=el('keyValue').value;if(!key.trim()){toast('Paste an API key first');return}try{el('keyNote').textContent='Saving key…';const r=await api('/api/keys',{method:'POST',body:{provider,key}});el('keyValue').value='';await loadKeys();toast('Saved '+r.env_key+' — testing connection…');const pr=await probeProvider(provider,null,true);if(pr.connected){toast('Connected ✓ '+r.env_key+' accepted — '+pr.count+' model'+(pr.count===1?'':'s')+' available');el('mProvider').value=provider;renderProbeToModelCard(provider,pr)}else{toast('Key saved, but connection failed: '+(pr.error||pr.message||'unknown error'));el('keyNote').textContent='Key saved to '+r.provider+' ('+r.source+'), but connection test failed: '+(pr.error||pr.message||'')}loadControlForms();loadOverview()}catch(e){el('keyNote').textContent='Save key failed: '+e.message;toast('Save key failed: '+e.message)}}
async function removeKey(){const provider=el('keyProvider').value;try{const r=await api('/api/keys/remove',{method:'POST',body:{provider}});toast(r.removed?('Removed stored '+r.env_key):'No stored key for '+r.provider);await loadKeys();await probeProvider(provider,null,true);loadControlForms();loadOverview()}catch(e){toast(e.message)}}
async function saveHierarchy(){try{const h={director:{provider:el('hDirProvider').value.trim(),model:el('hDirModel').value.trim()},worker:{provider:el('hWorkerProvider').value.trim(),model:el('hWorkerModel').value.trim()}};const r=await api('/api/config',{method:'POST',body:{hierarchy:h}});toast('Hierarchy saved');el('hierarchyNote').textContent='director='+(r.config.hierarchy.director.provider||'(inherit)')+':'+(r.config.hierarchy.director.model||'auto')+' · worker='+(r.config.hierarchy.worker.provider||'(inherit)')+':'+(r.config.hierarchy.worker.model||'auto');loadControlForms();loadOverview()}catch(e){toast(e.message)}}
async function loadCaps(){try{const c=await api('/api/capabilities');el('capsJson').textContent=JSON.stringify(c,null,2)}catch(e){toast(e.message)}}
async function loadConnections(){try{const m=await api('/api/mcp');el('mcpList').innerHTML=(m.raw.servers||[]).map((s,i)=>`<div class="kv"><span>${esc(s.name)} <span class="muted">${esc(s.command)} ${esc((s.args||[]).join(' '))}</span></span><button class="btn" onclick="toggleMcp('${esc(s.name)}',${s.enabled===false})">${s.enabled===false?'enable':'disable'}</button></div>`).join('')||'<span class="muted">No MCP client servers configured. Add .harness/mcp_servers.json; loaded only in developer/trusted workspaces.</span>';el('mcpNote').textContent=m.error?('Manifest error: '+m.error):'';const h=await api('/api/hooks');el('hooksList').innerHTML=(h.hooks||[]).map((x,i)=>`<div class="kv"><span>${esc(x.event)} · <span class="muted">${esc(x.command)}</span></span><button class="btn" onclick="toggleHook(${i},${!x.enabled})">${x.enabled?'disable':'enable'}</button></div>`).join('')||'<span class="muted">No hooks configured.</span>';el('hookNote').textContent=h.trusted?'Workspace trusted — enabled hooks run.':'Workspace locked/untrusted — hooks are skipped until `uh trust`.';el('surfaces').textContent=JSON.stringify(m.server_surfaces,null,2);const c=await api('/api/capabilities');el('skillsPlays').innerHTML='<b>Skills</b><br>'+c.skills.map(s=>`${esc(s.name)} <span class="muted">[${esc(s.source)}]</span>`).join(' · ')+'<br><br><b>Built-in plays</b>: '+esc(c.plays.builtin.join(', '))+'<br><b>Custom plays</b>: '+esc(c.plays.custom.join(', ')||'(none)')+'<br><b>Roles</b>: '+esc(c.roles.join(', ')||'(none)')}catch(e){toast('Connections: '+e.message)}}
async function toggleMcp(name,enabled){try{await api('/api/mcp/toggle',{method:'POST',body:{name,enabled}});toast('MCP server '+name+' '+(enabled?'enabled':'disabled'));loadConnections();loadOverview()}catch(e){toast(e.message)}}
async function toggleHook(i,enabled){try{await api('/api/hooks/toggle',{method:'POST',body:{index:i,enabled}});toast('Hook updated');loadConnections()}catch(e){toast(e.message)}}
async function loadTasks(){try{const t=await api('/api/tasks');el('taskRows').innerHTML=(t.tasks||[]).slice().reverse().map(x=>`<tr><td>${esc(x.id)}</td><td><span class="badge">${esc(x.status)}</span></td><td>${esc(x.title)}</td><td>${esc(x.role)}</td><td>${esc(x.worktree)}<br><span class="muted">${esc(x.note)}</span></td><td><div class="row">${x.status==='done'?'<button class="btn pri" onclick="taskAction(\'merge\',\''+esc(x.id)+'\')">merge</button>':''}<button class="btn" onclick="taskAction(\'set\',\''+esc(x.id)+'\',\'blocked\')">block</button></div></td></tr>`).join('')||'<tr><td colspan="6" class="muted">No tasks yet. Use `uh campaign` or `delegate`.</td></tr>'}catch(e){toast('Tasks: '+e.message)}}
async function taskAction(action,id,status){try{await api('/api/tasks',{method:'POST',body:{action,id,status}});toast(action+' '+id);loadTasks();loadOverview()}catch(e){toast(e.message)}}
async function loadMemory(){try{const m=await api('/api/memory');el('factRows').innerHTML=(m.facts||[]).map(f=>`<tr><td>${esc(f.id)}</td><td>${esc(f.text)}</td><td>${esc((f.tags||[]).join(', '))}</td><td><button class="btn" onclick="forgetFact('${esc(f.id)}')">forget</button></td></tr>`).join('')||'<tr><td colspan="4" class="muted">No facts yet.</td></tr>';const s=await api('/api/skills');el('skillList').innerHTML=s.skills.map(x=>`<div class="kv"><span><b>${esc(x.name)}</b> <span class="muted">[${esc(x.source)}]</span></span><span class="muted">${esc(x.description)}</span></div>`).join('')}catch(e){toast('Memory: '+e.message)}}
async function memAction(action){try{const body={action};if(action==='add'){body.text=el('memText').value;body.tags=el('memTags').value.split(',').map(s=>s.trim()).filter(Boolean)}await api('/api/memory',{method:'POST',body});toast('Memory '+action+' ok');if(action==='add'){el('memText').value='';el('memTags').value=''}loadMemory();loadOverview()}catch(e){toast(e.message)}}
async function forgetFact(id){try{await api('/api/memory',{method:'POST',body:{action:'forget',id}});toast('Forgot '+id);loadMemory();loadOverview()}catch(e){toast(e.message)}}
async function gcRun(){try{const r=await api('/api/memory',{method:'POST',body:{action:'gc',days:Number(el('gcDays').value),dry_run:el('gcDry').value==='true'}});el('gcOut').textContent=JSON.stringify(r,null,2);toast('gc done');loadOverview()}catch(e){toast(e.message)}}
async function learnLatest(){try{const r=await api('/api/skills/learn',{method:'POST',body:{}});toast('Learned '+r.outcome.skill_name);loadMemory();loadOverview()}catch(e){toast(e.message)}}
async function loadEval(){try{const r=await api('/api/eval');el('evalOut').textContent=r.report?JSON.stringify({version:r.report.version,ok:r.report.ok,passed:r.report.passed,total:r.report.total,checks:r.report.checks_passed+'/'+r.report.checks_total},null,2):'No saved eval report yet — click Run eval.'}catch(e){toast(e.message)}}
async function runEval(){try{el('evalOut').textContent='Running offline eval suite…';const r=await api('/api/eval/run',{method:'POST',body:{}});const q=r.report;el('evalOut').textContent=JSON.stringify({version:q.version,ok:q.ok,passed:q.passed,total:q.total,checks:q.checks_passed+'/'+q.checks_total,scenarios:q.scenarios.map(s=>({name:s.name,passed:s.passed}))},null,2);toast('Eval '+(q.ok?'passed':'failed'));loadOverview()}catch(e){toast(e.message);el('evalOut').textContent=e.message}}
async function checkUpdate(){try{el('updOut').textContent='Checking…';const r=await api('/api/update');el('updOut').textContent=JSON.stringify(r,null,2)}catch(e){el('updOut').textContent=e.message}}
setupNav();loadOverview();setInterval(()=>{if(el('overview').classList.contains('on'))loadOverview()},5000);
</script></body></html>"##;
