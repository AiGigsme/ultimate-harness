//! v0.7.0 Control Room: local loopback admin dashboard + JSON API.
//! Token-authenticated (localhost only), no external CDN/JS build. Secrets are
//! never returned; API keys are shown only as env set/unset in provider profiles.

use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::VERSION;
use crate::bench::{
    self,
    risk::{RiskClass, effective_class},
    run as bench_run,
};
use crate::config::{self, AutonomyProfile, Config, HarnessPaths};
use crate::detect;
use crate::eval;
use crate::hooks;
use crate::learn;
use crate::mcp_client;
use crate::memory;
use crate::mind;
use crate::plays;
use crate::provider::{self, TargetRequest, UserSelection};
use crate::scout;
use crate::tasks;
use crate::tools;
use crate::ui;
use crate::update;
use crate::util::{harness_home, sha256_hex, unix_millis, write_atomic};

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct ScoutDryState {
    #[serde(default)]
    status: String,
    #[serde(default)]
    report: Option<Value>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    finished_at: Option<String>,
}

#[derive(Default)]
struct BinaryVersionCache {
    checked_at: Option<Instant>,
    version: Option<String>,
}

struct Ctx {
    paths: HarnessPaths,
    token: String,
    /// Port actually bound (the `--port 0` case resolves here); reused on restart.
    port: u16,
    exe: PathBuf,
    control: Arc<Mutex<crate::orchestrator::ControlState>>,
    map_cache: Arc<Mutex<Option<(String, crate::mindmap::MindMap)>>>,
    scout: Arc<Mutex<ScoutDryState>>,
    attract: Arc<Mutex<ScoutDryState>>,
    binary_version_cache: Arc<Mutex<BinaryVersionCache>>,
}

pub fn parse_binary_version_output(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("ultimate-harness ") {
            if let Some(token) = rest.split_whitespace().next() {
                let v = token.trim();
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

/// Pure comparison for the stale-dashboard header warning.
pub fn stale_binary_warning(running: &str, binary: Option<&str>) -> Option<String> {
    let installed = binary?.trim();
    if installed.is_empty() || installed == running {
        return None;
    }
    Some(format!(
        "Dashboard v{running} is stale: installed v{installed}. Restart `uh dashboard`."
    ))
}

fn cached_binary_version(ctx: &Ctx) -> Option<String> {
    let mut cache = ctx
        .binary_version_cache
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if let Some(checked) = cache.checked_at {
        if now.duration_since(checked) < Duration::from_secs(60) {
            return cache.version.clone();
        }
    }
    let version = std::env::current_exe()
        .ok()
        .and_then(|exe| {
            std::process::Command::new(exe)
                .arg("version")
                .stdin(std::process::Stdio::null())
                .output()
                .ok()
        })
        .filter(|o| o.status.success())
        .and_then(|o| parse_binary_version_output(&String::from_utf8_lossy(&o.stdout)));
    cache.checked_at = Some(now);
    cache.version = version.clone();
    version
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
        let base_approval =
            tools::effective_approval_with_profile(&raw.approval, trusted, profile, false, false);
        let sandbox_resolved =
            crate::sandbox::ResolvedSandbox::resolve(&eff.sandbox, None, None, &self.paths.root);
        let sandbox_backend = sandbox_resolved
            .as_ref()
            .map(|s| s.backend)
            .unwrap_or(crate::sandbox::SandboxMode::None);
        let (approval, _) =
            tools::guard_unsandboxed_auto(base_approval, eff.sandbox.mode, sandbox_backend, false);
        let auto_edits_reason = if base_approval == tools::ApprovalMode::Auto
            && approval != tools::ApprovalMode::Auto
        {
            Some("no sandbox")
        } else {
            None
        };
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
        let sandbox = sandbox_resolved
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
        let binary_version = cached_binary_version(self);
        let stale_warning = stale_binary_warning(VERSION, binary_version.as_deref());
        json!({
            "version": VERSION,
            "binary_version": binary_version,
            "stale_warning": stale_warning,
            "workspace": self.paths.root,
            "profile": profile.label(),
            "trusted": trusted,
            "approval_mode": approval.label(),
            "auto_edits": approval == tools::ApprovalMode::Auto,
            "auto_edits_reason": auto_edits_reason,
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
            "codemap": crate::codemap::status_at(&harness_home(), &self.paths.root),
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
        let mind_stats = mind::Mind::load_at(&crate::util::harness_home().join("mind"))
            .ok()
            .map(|m| m.stats());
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
            "codemap": crate::codemap::status_at(&crate::util::harness_home(), &self.paths.root),
            "mind": {
                "enabled": eff.mind.enabled,
                "inject": eff.mind.inject,
                "inject_max_chars": eff.mind.inject_max_chars,
                "gap_capture": eff.mind.gap_capture,
                "stats": mind_stats,
            },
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

fn read_jsonl_events(path: &std::path::Path, max: usize) -> Vec<Value> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out: Vec<Value> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect();
    if out.len() > max {
        let drop = out.len() - max;
        out.drain(0..drop);
    }
    out
}

fn session_files(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                continue;
            }
            let mt = fs::metadata(&p)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            files.push((mt, p));
        }
    }
    files.sort_by_key(|a| a.0);
    files.into_iter().map(|(_, p)| p).collect()
}

fn build_live_view(ctx: &Ctx, limit: usize) -> Value {
    let state = ctx
        .control
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut events: Vec<Value> = Vec::new();
    let mut session_info: Vec<Value> = Vec::new();
    // Orchestrator conversation + plan + constructor log.
    for m in &state.conversation {
        events.push(json!({
            "ts": m.at, "source": "orchestrator", "type": "chat", "role": m.role,
            "content": truncate_chars_local(&m.content, 2000), "session": "orchestrator",
        }));
    }
    if let Some(plan) = &state.plan {
        events.push(json!({
            "ts": plan.created_at, "source": "orchestrator", "type": "plan",
            "content": format!("Plan `{}` — {} task(s), model {}", plan.project_name, plan.tasks.len(), plan.model),
            "session": plan.id,
        }));
    }
    if let Some(job) = &state.constructor {
        session_info.push(json!({
            "kind": "constructor", "id": job.id, "status": job.status,
            "project": job.project_dir, "merged": job.merged, "failed": job.failed, "empty": job.empty,
        }));
        for line in &job.log {
            let (ts, msg) = if let Some(rest) = line.strip_prefix('[') {
                match rest.split_once("] ") {
                    Some((t, m)) => (t.to_string(), m.to_string()),
                    None => (job.updated_at.clone(), line.clone()),
                }
            } else {
                (job.started_at.clone(), line.clone())
            };
            events.push(json!({
                "ts": ts, "source": "constructor", "type": "constructor",
                "content": truncate_chars_local(&msg, 2000), "session": job.id,
            }));
        }
        // Live worker sessions inside constructor worktrees (if job still running).
        let pd = std::path::Path::new(&job.project_dir);
        let worktrees_dir = pd.join(".harness/worktrees");
        if let Ok(rd) = fs::read_dir(&worktrees_dir) {
            let mut wts: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            wts.sort();
            for wt in wts {
                let sess_dir = wt.join(".harness/sessions");
                for f in session_files(&sess_dir) {
                    let sid = f
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let task = wt
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let evs = read_jsonl_events(&f, 80);
                    session_info.push(json!({
                        "kind": "worker", "id": sid, "task": task,
                        "project": wt.to_string_lossy(), "events": evs.len(),
                    }));
                    for mut ev in evs {
                        if let Some(obj) = ev.as_object_mut() {
                            obj.insert("source".into(), json!("worker"));
                            obj.insert("session".into(), json!(sid));
                            obj.insert("workspace".into(), json!(wt.to_string_lossy()));
                            obj.insert("task".into(), json!(task));
                        }
                        events.push(ev);
                    }
                }
            }
        }
    }
    // Workspace durable sessions (uh launch / REPL in this dashboard workspace).
    for f in session_files(&ctx.paths.sessions).into_iter().rev().take(3) {
        let sid = f
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let evs = read_jsonl_events(&f, 80);
        session_info.push(json!({
            "kind": "workspace", "id": sid, "workspace": ctx.paths.root.to_string_lossy(), "events": evs.len(),
        }));
        for mut ev in evs {
            if let Some(obj) = ev.as_object_mut() {
                obj.insert("source".into(), json!("workspace"));
                obj.insert("session".into(), json!(sid));
                obj.insert("workspace".into(), json!(ctx.paths.root.to_string_lossy()));
            }
            events.push(ev);
        }
    }
    events.sort_by(|a, b| {
        let ta = a.get("ts").and_then(|v| v.as_str()).unwrap_or("");
        let tb = b.get("ts").and_then(|v| v.as_str()).unwrap_or("");
        ta.cmp(tb)
    });
    if events.len() > limit {
        let drop = events.len() - limit;
        events.drain(0..drop);
    }
    let running = state
        .constructor
        .as_ref()
        .map(|j| j.status == "running")
        .unwrap_or(false);
    json!({
        "ok": true,
        "generated_at": crate::util::utc_now_iso(),
        "workspace": ctx.paths.root,
        "events": events,
        "sessions": session_info,
        "active": {
            "constructor_running": running,
            "constructor_status": state.constructor.as_ref().map(|j| j.status.clone()),
        },
    })
}

fn truncate_chars_local(s: &str, max: usize) -> String {
    crate::util::truncate_chars(s, max)
}

fn map_root(ctx: &Ctx) -> PathBuf {
    std::env::var("HARNESS_MINDMAP_ROOT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| ctx.paths.root.clone())
}

fn load_mindmap(ctx: &Ctx, refresh: bool) -> crate::mindmap::MindMap {
    let root = map_root(ctx);
    let key = root.to_string_lossy().to_string();
    if !refresh {
        let cache = ctx.map_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((k, map)) = cache.as_ref() {
            if k == &key {
                return map.clone();
            }
        }
    }
    let map = crate::mindmap::scan_map(&root);
    let mut cache = ctx.map_cache.lock().unwrap_or_else(|e| e.into_inner());
    *cache = Some((key, map.clone()));
    map
}

fn orchestrator_view(ctx: &Ctx) -> Value {
    let state = ctx
        .control
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let director = crate::orchestrator::preview_route(&ctx.paths.root, Some("director"), &[]).ok();
    let worker =
        crate::orchestrator::preview_route(&ctx.paths.root, Some("worker"), &["director"]).ok();
    let suggested = state
        .plan
        .as_ref()
        .map(crate::orchestrator::suggested_destination);
    let trusted = config::is_trusted(&ctx.paths.root);
    let profile = config::workspace_profile(&ctx.paths.root).label();
    json!({
        "state": state,
        "director": director,
        "worker": worker,
        "suggested_destination": suggested,
        "map_connected": true,
        "workspace": ctx.paths.root,
        "profile": profile,
        "trusted": trusted,
    })
}

fn sandbox_view(ctx: &Ctx) -> Value {
    let (raw, trusted, profile, eff) = ctx.settings();
    let resolved = crate::sandbox::ResolvedSandbox::resolve(&eff.sandbox, None, None, &ctx.paths.root)
        .map(|s| {
            json!({
                "active": s.label(),
                "backend": s.backend.label(),
                "network": s.network,
                "build_network": s.build_network,
                "writable": s.writable.iter().map(|p| p.to_string_lossy().to_string()).collect::<Vec<_>>(),
                "image": s.image,
            })
        })
        .unwrap_or_else(|e| json!({"error": e}));
    json!({
        "profile": profile.label(),
        "trusted": trusted,
        "config": raw,
        "effective_config": eff,
        "sandbox": resolved,
        "backend_status": crate::sandbox::backend_status_line(),
        "workspace": ctx.paths.root,
    })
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
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    };
    let out = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(out.as_bytes());
    let _ = stream.flush();
}

/// Env var that carries the dashboard token across a self-restart so open
/// browser tabs keep working. Read once at startup and removed.
const RESTART_TOKEN_ENV: &str = "UH_DASHBOARD_RESTART_TOKEN";
const RESTART_PORT_ENV: &str = "UH_DASHBOARD_RESTART_PORT";

fn inherited_restart_port() -> Option<u16> {
    let p = std::env::var(RESTART_PORT_ENV).ok()?;
    // SAFETY: called once in `serve` before any worker threads are spawned.
    unsafe { std::env::remove_var(RESTART_PORT_ENV) };
    p.parse::<u16>().ok().filter(|p| *p != 0)
}

fn inherited_restart_token() -> Option<String> {
    let t = std::env::var(RESTART_TOKEN_ENV).ok()?;
    // SAFETY: called once in `serve` before any worker threads are spawned.
    unsafe { std::env::remove_var(RESTART_TOKEN_ENV) };
    valid_restart_token(&t).then_some(t)
}

fn valid_restart_token(t: &str) -> bool {
    t.len() >= 32 && t.len() <= 128 && t.chars().all(|c| c.is_ascii_hexdigit())
}

/// Replace this process with the `uh` binary currently on disk, same argv.
/// argv[0] is re-resolved (PATH lookup), so a rebuilt or reinstalled binary is
/// what comes back. Only returns on failure.
fn restart_self(token: &str, port: u16) -> String {
    let mut args = std::env::args_os();
    let Some(argv0) = args.next() else {
        return "missing argv[0]".to_string();
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new(&argv0)
            .args(args)
            .env(RESTART_TOKEN_ENV, token)
            .env(RESTART_PORT_ENV, port.to_string())
            .exec();
        err.to_string()
    }
    #[cfg(not(unix))]
    {
        let _ = (argv0, args, token, port);
        "restart is only supported on unix".to_string()
    }
}

fn sites_view() -> Value {
    let home = harness_home();
    let sites: Vec<Value> = crate::sites::load_sites_at(&home)
        .iter()
        .map(|s| {
            json!({
                "name": s.name, "url": s.url, "auth": s.auth, "access": s.access,
                "token_env": s.token_env, "has_client_id": !s.client_id.is_empty(),
                "status": crate::sites::auth_status(s),
                "signed_in": crate::sites::signed_in(s),
                "docs_url": s.docs_url, "notes": s.notes,
                "tools": s.tools.iter().map(|t| json!({"name": t.name, "description": t.description, "read_only": t.read_only})).collect::<Vec<_>>(),
                "tools_fetched_at": s.tools_fetched_at,
                "login": crate::sites::login_state(&s.name),
            })
        })
        .collect();
    json!({"sites": sites, "presets": crate::sites::PRESETS})
}

fn json_ok(v: Value) -> (u16, Value) {
    (200, v)
}

/// Root of the standalone Rust Skill Tree foundry project.
fn skilltree_root_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join("uh-constructs").join("rust-skilltree")
}

fn skilltree_bin(root: &std::path::Path) -> PathBuf {
    root.join("target").join("release").join("skilltree")
}

fn skilltree_run(args: &[&str]) -> Result<String, String> {
    let root = skilltree_root_dir();
    let bin = skilltree_bin(&root);
    if !bin.is_file() {
        return Err(format!(
            "skilltree binary not found at {} — build it with `cargo build --release` in {}",
            bin.display(),
            root.display()
        ));
    }
    let out = Command::new(&bin)
        .args(args)
        .current_dir(&root)
        .output()
        .map_err(|e| format!("run skilltree {}: {e}", args.join(" ")))?;
    let mut text = String::new();
    text.push_str(&String::from_utf8_lossy(&out.stdout));
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    if out.status.success() {
        Ok(text.trim_end().to_string())
    } else {
        let tail: String = text.chars().rev().take(1800).collect::<Vec<_>>().into_iter().rev().collect();
        Err(format!(
            "skilltree {} exited with {}: {}",
            args.join(" "),
            out.status,
            tail.trim()
        ))
    }
}

fn skilltree_eff_rank(effort: &str) -> u32 {
    match effort {
        "tiny" => 0,
        "small" => 1,
        "medium" => 2,
        "large" => 3,
        "xl" => 4,
        _ => 9,
    }
}

fn skilltree_summary() -> Value {
    let root = skilltree_root_dir();
    let bin = skilltree_bin(&root);
    let registry_path = root.join("registry.json");
    let ui_path = root.join("site").join("index.html");
    let mut out = json!({
        "ok": true,
        "root": root.display().to_string(),
        "exists": root.is_dir(),
        "bin_exists": bin.is_file(),
        "ui_exists": ui_path.is_file(),
        "planned": 0, "scaffolded": 0, "verified": 0, "failed": 0,
        "total": 0, "updated_at": 0, "loop_ticks": 0,
        "next": Value::Null,
    });
    if let Ok(text) = fs::read_to_string(&registry_path) {
        if let Ok(reg) = serde_json::from_str::<Value>(&text) {
            let entries = reg.get("entries").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let count = |st: &str| entries.iter().filter(|e| e.get("status").and_then(|v| v.as_str()) == Some(st)).count();
            let mut next: Option<(u32, u64, u64, Value)> = None;
            for e in &entries {
                if e.get("status").and_then(|v| v.as_str()) != Some("planned") {
                    continue;
                }
                let effort = e.get("effort").and_then(|v| v.as_str()).unwrap_or("");
                let resources = e.get("resources").and_then(|v| v.as_u64()).unwrap_or(0);
                let order = e.get("order").and_then(|v| v.as_u64()).unwrap_or(0);
                let key = (skilltree_eff_rank(effort), resources, order);
                let better = next.as_ref().map(|n| key < (n.0, n.1, n.2)).unwrap_or(true);
                if better {
                    next = Some((
                        key.0,
                        key.1,
                        key.2,
                        json!({
                            "id": e.get("skill_id").cloned().unwrap_or(Value::Null),
                            "title": e.get("title").cloned().unwrap_or(Value::Null),
                            "effort": e.get("effort").cloned().unwrap_or(Value::Null),
                            "resources": e.get("resources").cloned().unwrap_or(Value::Null),
                            "discipline": e.get("discipline_name").cloned().unwrap_or(Value::Null),
                        }),
                    ));
                }
            }
            out["planned"] = json!(count("planned"));
            out["scaffolded"] = json!(count("scaffolded"));
            out["verified"] = json!(count("verified"));
            out["failed"] = json!(count("failed"));
            out["total"] = json!(entries.len());
            out["updated_at"] = reg.get("updated_at").cloned().unwrap_or(json!(0));
            out["loop_ticks"] = reg.get("loop_ticks").cloned().unwrap_or(json!(0));
            out["next"] = next.map(|n| n.3).unwrap_or(Value::Null);
        }
    }
    out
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
        ("POST", "/api/restart") => {
            let busy = {
                let st = ctx.control.lock().unwrap_or_else(|e| e.into_inner());
                st.constructor
                    .as_ref()
                    .map(|j| j.status == "running")
                    .unwrap_or(false)
            };
            if busy {
                return (
                    409,
                    json!({"ok": false, "error": "a Constructor job is running; wait for it to stop before restarting"}),
                );
            }
            let active_run = crate::builds::load_at(&harness_home())
                .into_iter()
                .any(|b| {
                    PathBuf::from(&b.dest).is_dir()
                        && crate::builds::list_runs(&PathBuf::from(&b.dest), 8)
                            .iter()
                            .any(|r| r["status"] == "running")
                });
            if active_run {
                return (
                    409,
                    json!({"ok": false, "error": "a build is still running; close it before restarting UH"}),
                );
            }
            let token = ctx.token.clone();
            let port = ctx.port;
            std::thread::spawn(move || {
                // Let the HTTP response flush before the process image is replaced.
                std::thread::sleep(std::time::Duration::from_millis(400));
                let err = restart_self(&token, port);
                eprintln!("uh dashboard restart failed: {err}");
            });
            json_ok(json!({"ok": true, "restarting": true}))
        }
        ("GET", "/api/overview") => json_ok(ctx.overview()),
        ("GET", "/api/codemap") => {
            json_ok(crate::codemap::status_at(&harness_home(), &ctx.paths.root))
        }
        ("POST", "/api/codemap/rebuild") => {
            let opts = crate::codemap::options_for_status(&ctx.paths.root);
            match crate::codemap::sync_at(&harness_home(), &ctx.paths.root, &opts) {
                Ok(report) => json_ok(json!({
                    "ok": true,
                    "report": report,
                    "status": crate::codemap::status_at(&harness_home(), &ctx.paths.root),
                })),
                Err(e) => json_err(e),
            }
        }
        ("GET", "/api/capabilities") => json_ok(ctx.capabilities()),
        ("GET", "/api/live") => {
            let limit = query
                .get("limit")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(150)
                .clamp(10, 500);
            json_ok(build_live_view(ctx, limit))
        }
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
                "roles",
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
            if let Some(ms) = parsed.get("mind").and_then(|v| v.as_object()) {
                let mut c = serde_json::to_value(&raw.mind).unwrap_or_else(|_| json!({}));
                if let Some(co) = c.as_object_mut() {
                    for k in ["enabled", "inject", "gap_capture"] {
                        if let Some(val) = ms.get(k).filter(|v| v.is_boolean()) {
                            co.insert(k.into(), val.clone());
                        }
                    }
                    for sub in ["scout", "attractor"] {
                        if let Some(en) = ms
                            .get(sub)
                            .and_then(|v| v.get("enabled"))
                            .filter(|v| v.is_boolean())
                        {
                            if let Some(so) = co.get_mut(sub).and_then(|v| v.as_object_mut()) {
                                so.insert("enabled".into(), en.clone());
                            }
                        }
                    }
                }
                obj.insert("mind".into(), c);
            }
            if let Some(cs) = parsed.get("constructor").and_then(|v| v.as_object()) {
                let mut c = serde_json::to_value(&raw.constructor).unwrap_or_else(|_| json!({}));
                if let Some(co) = c.as_object_mut() {
                    for k in [
                        "routes",
                        "escalate_role",
                        "worker_max_steps",
                        "require_tests",
                    ] {
                        if let Some(val) = cs.get(k) {
                            co.insert(k.into(), val.clone());
                        }
                    }
                }
                obj.insert("constructor".into(), c);
            }
            match serde_json::from_value::<Config>(Value::Object(obj)) {
                Ok(c) => {
                    let mut c = c.normalized();
                    c.hierarchy.director.provider =
                        provider::canonical_provider_id(&c.hierarchy.director.provider);
                    c.hierarchy.worker.provider =
                        provider::canonical_provider_id(&c.hierarchy.worker.provider);
                    c.hierarchy.manager.provider =
                        provider::canonical_provider_id(&c.hierarchy.manager.provider);
                    for rc in c.roles.values_mut() {
                        rc.provider = provider::canonical_provider_id(&rc.provider);
                    }
                    if let Some(bad) = c
                        .constructor
                        .routes
                        .values()
                        .chain(std::iter::once(&c.constructor.escalate_role))
                        .find(|r| {
                            let r = r.trim();
                            !r.is_empty() && !c.has_role(r)
                        })
                    {
                        return json_err(format!(
                            "route uses unknown role `{bad}`; add it to the model roster first"
                        ));
                    }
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
        ("GET", "/api/mindmap") => {
            let refresh = query
                .get("refresh")
                .map(|v| v == "1" || v == "true")
                .unwrap_or(false);
            let map = load_mindmap(ctx, refresh);
            let selected = ctx
                .control
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .selected
                .clone();
            let codemaps: serde_json::Map<String, Value> = map
                .projects
                .iter()
                .filter_map(|p| {
                    crate::codemap::brief(std::path::Path::new(&p.path))
                        .map(|b| (p.path.clone(), b))
                })
                .collect();
            json_ok(json!({
                "ok": true,
                "map": map,
                "selected": selected,
                "codemaps": Value::Object(codemaps),
                "orchestrator_connected": true,
            }))
        }
        ("POST", "/api/mindmap/select") => {
            let raw_path = parsed
                .get("path")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if raw_path.is_empty() {
                return json_err("path is required");
            }
            let p = PathBuf::from(&raw_path);
            if !p.is_dir() {
                return json_err(format!("target path is not a directory: {raw_path}"));
            }
            let canon = fs::canonicalize(&p).unwrap_or(p);
            let canon_s = canon.to_string_lossy().to_string();
            let selected = parsed
                .get("selected")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mut st = ctx.control.lock().unwrap_or_else(|e| e.into_inner());
            if selected {
                if !st.selected.contains(&canon_s) {
                    st.selected.push(canon_s.clone());
                }
            } else {
                st.selected.retain(|s| s != &canon_s && s != &raw_path);
            }
            crate::orchestrator::persist_locked(&st);
            json_ok(json!({"ok": true, "selected": st.selected.clone()}))
        }
        ("GET", "/api/orchestrator") => json_ok(orchestrator_view(ctx)),
        ("POST", "/api/orchestrator/chat") => {
            let message = parsed
                .get("message")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if message.is_empty() {
                return json_err("message is required");
            }
            let poteto = parsed
                .get("poteto")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let (selected, history) = {
                let st = ctx.control.lock().unwrap_or_else(|e| e.into_inner());
                (st.selected.clone(), st.conversation.clone())
            };
            let extra = if poteto {
                Some(crate::orchestrator::POTETO_MODE_PROMPT)
            } else {
                None
            };
            let (text, reply, route) = match crate::orchestrator::chat_with_extra(
                &ctx.paths.root,
                &selected,
                &history,
                &message,
                extra,
            ) {
                Ok(v) => v,
                Err(e) => return json_err(e),
            };
            let mut st = ctx.control.lock().unwrap_or_else(|e| e.into_inner());
            let now = crate::util::utc_now_iso();
            if st.goal.trim().is_empty() {
                st.goal = message.clone();
            }
            st.conversation.push(crate::orchestrator::ChatMsg {
                role: "user".to_string(),
                content: message,
                at: now,
            });
            st.conversation.push(reply);
            if st.conversation.len() > 60 {
                let drop = st.conversation.len() - 60;
                st.conversation.drain(0..drop);
            }
            crate::orchestrator::persist_locked(&st);
            json_ok(json!({
                "ok": true,
                "reply": text,
                "route": route,
                "state": st.clone(),
            }))
        }
        ("POST", "/api/orchestrator/plan") => {
            let (selected, state_goal) = {
                let st = ctx.control.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(job) = &st.constructor {
                    if job.status == "running" {
                        return json_err(
                            "a constructor job is running; wait for it to finish before replacing the plan",
                        );
                    }
                }
                let last_user = st
                    .conversation
                    .iter()
                    .rev()
                    .find(|m| m.role == "user")
                    .map(|m| m.content.clone())
                    .unwrap_or_default();
                (st.selected.clone(), (last_user, st.goal.clone()))
            };
            let goal = parsed
                .get("goal")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    if !state_goal.0.trim().is_empty() {
                        Some(state_goal.0)
                    } else {
                        Some(state_goal.1)
                    }
                })
                .unwrap_or_default();
            // Weigh everything else already on this machine, not only the
            // selected targets: other Mind Map projects and MCP servers.
            let map = load_mindmap(ctx, false);
            let projects: Vec<(String, String)> = map
                .projects
                .iter()
                .map(|p| (p.name.clone(), p.path.clone()))
                .collect();
            let mcp: Vec<(String, String)> = crate::mcp_client::load_server_configs(&ctx.paths)
                .unwrap_or_default()
                .into_iter()
                .filter(|c| c.enabled)
                .map(|c| (c.name, c.command))
                .collect();
            let mut capabilities = crate::orchestrator::site_capabilities(&harness_home(), &goal);
            capabilities.extend(crate::orchestrator::rank_capabilities(
                &goal, &selected, &projects, &mcp, 6,
            ));
            let poteto = parsed
                .get("poteto")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let extra = if poteto {
                Some(crate::orchestrator::POTETO_MODE_PROMPT)
            } else {
                None
            };
            let (mut plan, route) = match crate::orchestrator::generate_plan_with_capabilities_extra(
                &ctx.paths.root,
                &selected,
                &goal,
                &capabilities,
                extra,
            ) {
                Ok(v) => v,
                Err(e) => return json_err(e),
            };
            if poteto {
                plan.require_tests = Some(true);
            }
            let mut st = ctx.control.lock().unwrap_or_else(|e| e.into_inner());
            st.goal = plan.goal.clone();
            st.plan = Some(plan.clone());
            st.constructor = None;
            crate::orchestrator::persist_locked(&st);
            json_ok(json!({
                "ok": true,
                "plan": plan,
                "route": route,
                "capabilities": capabilities,
                "state": st.clone(),
            }))
        }
        ("POST", "/api/orchestrator/reset") => {
            let mut st = ctx.control.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(job) = &st.constructor {
                if job.status == "running" {
                    return json_err("constructor job is still running; wait for it to finish");
                }
            }
            st.goal.clear();
            st.conversation.clear();
            st.plan = None;
            st.constructor = None;
            crate::orchestrator::persist_locked(&st);
            json_ok(json!({"ok": true, "state": st.clone()}))
        }
        ("POST", "/api/constructor/start") => {
            // Builds → Update: always edit that build in place.
            let update_target = {
                let st = ctx.control.lock().unwrap_or_else(|e| e.into_inner());
                st.update_target.clone().filter(|_| {
                    st.plan
                        .as_ref()
                        .map(|p| p.goal.starts_with("Update the existing project"))
                        .unwrap_or(false)
                })
            };
            let path = update_target
                .clone()
                .or_else(|| {
                    parsed
                        .get("path")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                })
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    let st = ctx.control.lock().unwrap_or_else(|e| e.into_inner());
                    st.plan
                        .as_ref()
                        .map(crate::orchestrator::suggested_destination)
                });
            let Some(path) = path else {
                return json_err("no plan yet — design a plan in the Orchestrator panel first");
            };
            let sandbox_mode = match parsed.get("sandbox") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if s.trim().is_empty() => None,
                Some(Value::String(s)) => match crate::sandbox::SandboxMode::parse(s) {
                    Ok(m) => Some(m),
                    Err(e) => return json_err(e),
                },
                Some(Value::Object(obj)) => {
                    match obj
                        .get("mode")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        None => None,
                        Some(s) => match crate::sandbox::SandboxMode::parse(s) {
                            Ok(m) => Some(m),
                            Err(e) => return json_err(e),
                        },
                    }
                }
                Some(_) => {
                    return json_err(
                        "sandbox must be a mode string (auto|none|sandbox-exec|bwrap|docker)",
                    );
                }
            };
            let require_tests = match parsed.get("require_tests") {
                None | Some(Value::Null) => None,
                Some(Value::Bool(b)) => Some(*b),
                Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "on" => Some(true),
                    "0" | "false" | "no" | "off" => Some(false),
                    _ => return json_err("require_tests must be a boolean"),
                },
                Some(_) => return json_err("require_tests must be a boolean"),
            };
            let worker_max_steps = match parsed.get("worker_max_steps") {
                None | Some(Value::Null) => None,
                Some(Value::Number(n)) => match n.as_u64() {
                    Some(v) => Some(v as usize),
                    None => return json_err("worker_max_steps must be an integer 5..=100"),
                },
                Some(Value::String(s)) => match s.trim().parse::<usize>() {
                    Ok(v) => Some(v),
                    Err(_) => return json_err("worker_max_steps must be an integer 5..=100"),
                },
                Some(_) => return json_err("worker_max_steps must be an integer 5..=100"),
            };
            let sources = match parsed.get("sources") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(arr)) => {
                    let mut out = Vec::new();
                    for item in arr {
                        let Some(obj) = item.as_object() else {
                            return json_err("sources entries must be objects {path, as}");
                        };
                        let path = obj
                            .get("path")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let Some(path) = path else {
                            return json_err("source entry is missing a non-empty `path`");
                        };
                        let name = obj
                            .get("as")
                            .or_else(|| obj.get("name"))
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| {
                                std::path::Path::new(path)
                                    .file_name()
                                    .map(|n| n.to_string_lossy().to_string())
                                    .unwrap_or_default()
                            });
                        if name.is_empty() {
                            return json_err("source entry is missing a non-empty `as` name");
                        }
                        out.push(crate::orchestrator::ConstructorSource {
                            path: path.to_string(),
                            name,
                        });
                    }
                    out
                }
                Some(_) => return json_err("sources must be an array of {path, as} objects"),
            };
            let opts = crate::orchestrator::ConstructorStartOptions {
                sandbox_mode,
                require_tests,
                worker_max_steps,
                sources,
            };
            match crate::orchestrator::start_constructor_with_options(
                &ctx.paths.root,
                Arc::clone(&ctx.control),
                &path,
                opts,
            ) {
                Ok(job) => {
                    let state = ctx
                        .control
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    json_ok(json!({"ok": true, "job": job, "state": state}))
                }
                Err(e) => json_err(e),
            }
        }
        ("POST", "/api/constructor/stop") => {
            let running = ctx
                .control
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .constructor
                .as_ref()
                .map(|j| j.status == "running")
                .unwrap_or(false);
            if !running {
                return json_err("no Constructor job is running");
            }
            crate::orchestrator::request_constructor_stop();
            json_ok(
                json!({"ok": true, "stopping": true, "message": "Stopping after the current model call finishes."}),
            )
        }
        ("POST", "/api/constructor/resume") => {
            let job_id = parsed
                .get("job_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    ctx.control
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .constructor
                        .as_ref()
                        .map(|j| j.id.clone())
                });
            let Some(job_id) = job_id else {
                return json_err("no constructor job to resume");
            };
            // Current Source folders list (paths are re-validated by the resume).
            let new_sources: Option<Vec<crate::orchestrator::ConstructorSource>> =
                parsed.get("sources").and_then(|v| v.as_array()).map(|arr| {
                    arr.iter()
                        .filter_map(|it| {
                            let path = it.get("path")?.as_str()?.trim().to_string();
                            if path.is_empty() {
                                return None;
                            }
                            let name = it
                                .get("as")
                                .or_else(|| it.get("name"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .trim()
                                .to_string();
                            Some(crate::orchestrator::ConstructorSource { path, name })
                        })
                        .collect()
                });
            match crate::orchestrator::resume_constructor_job_sync(
                &ctx.paths.root,
                Arc::clone(&ctx.control),
                &job_id,
                new_sources,
            ) {
                Ok(job) => {
                    let state = ctx
                        .control
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    json_ok(json!({"ok": true, "job": job, "state": state}))
                }
                Err(e) => json_err(e),
            }
        }
        ("GET", "/api/sandbox") => json_ok(sandbox_view(ctx)),
        ("POST", "/api/sandbox/preset") => {
            let mode = parsed.get("mode").and_then(|v| v.as_str()).unwrap_or("");
            let mut raw = ctx.paths.load_config();
            let profile = match mode {
                "safe" => {
                    raw.approval = "read-only".to_string();
                    raw.sandbox.network = false;
                    raw.sandbox.build_network = false;
                    AutonomyProfile::Plan
                }
                "real" => {
                    raw.approval = "ask".to_string();
                    raw.sandbox.network = false;
                    raw.sandbox.build_network = true;
                    AutonomyProfile::Developer
                }
                _ => return json_err("mode must be `safe` or `real`"),
            };
            if let Err(e) = ctx.paths.save_config(&raw.normalized()) {
                return json_err(e);
            }
            if let Err(e) = config::set_workspace_profile(&ctx.paths.root, profile) {
                return json_err(e);
            }
            json_ok(json!({"ok": true, "view": sandbox_view(ctx)}))
        }
        ("GET", "/api/self") => {
            let mut v = crate::self_improve::status_view();
            v["repo_default"] = json!(ctx.paths.root.to_string_lossy());
            json_ok(v)
        }
        ("POST", "/api/self/init") => {
            let Some(home) = std::env::var_os("HOME") else {
                return json_err("HOME is not set");
            };
            let self_dir = std::path::PathBuf::from(home)
                .join("uh-constructs")
                .join(crate::self_improve::SELF_NAME);
            match crate::self_improve::init(&ctx.paths.root, &ctx.paths.root, &self_dir) {
                Ok(st) => json_ok(
                    json!({"ok": true, "message": format!("Self copy ready at {}", st.self_dir)}),
                ),
                Err(e) => json_err(e),
            }
        }
        ("POST", "/api/self/evaluate") => {
            let Some(i) = parsed.get("index").and_then(|v| v.as_u64()) else {
                return json_err("index is required");
            };
            match crate::self_improve::start_evaluate(i as usize) {
                Ok(m) => json_ok(json!({"ok": true, "message": m})),
                Err(e) => json_err(e),
            }
        }
        ("POST", "/api/self/research") => {
            if crate::self_improve::is_researching() {
                return json_err("research is already running");
            }
            if crate::self_improve::load_state().is_none() {
                return json_err("create the self copy first");
            }
            std::thread::spawn(|| {
                let _ = crate::self_improve::research();
            });
            json_ok(json!({"ok": true, "message": "Research started — this takes a minute or two"}))
        }
        (
            "POST",
            "/api/self/sync"
            | "/api/self/verify"
            | "/api/self/install"
            | "/api/self/rollback"
            | "/api/self/push"
            | "/api/self/unschedule"
            | "/api/self/schedule"
            | "/api/self/log",
        ) => {
            use crate::self_improve as si;
            let r: Result<Value, String> = match path {
                "/api/self/sync" => si::sync().map(|m| json!({"ok": true, "message": m})),
                "/api/self/verify" => si::verify().map(|id| json!({"ok": true, "run": id, "message": "Verification started (tests + clippy + release build)"})),
                "/api/self/install" => si::install().map(|m| json!({"ok": true, "message": m})),
                "/api/self/rollback" => si::rollback().map(|m| json!({"ok": true, "message": m})),
                "/api/self/push" => si::push_to_github().map(|m| json!({"ok": true, "message": m})),
                "/api/self/unschedule" => si::unschedule().map(|m| json!({"ok": true, "message": m})),
                "/api/self/schedule" => match serde_json::from_value::<crate::builds::ScheduleSpec>(
                    parsed.get("spec").cloned().unwrap_or(Value::Null),
                ) {
                    Ok(spec) => si::schedule(&spec).map(|m| json!({"ok": true, "message": m})),
                    Err(e) => Err(format!("bad schedule: {e}")),
                },
                _ => {
                    let run = parsed.get("run").and_then(|v| v.as_str()).unwrap_or("");
                    match si::load_state() {
                        Some(st) => crate::builds::run_log(std::path::Path::new(&st.self_dir), run)
                            .map(|log| json!({"ok": true, "log": log})),
                        None => Err("no self copy".into()),
                    }
                }
            };
            match r {
                Ok(v) => json_ok(v),
                Err(e) => json_err(e),
            }
        }
        ("GET", "/api/builds") => json_ok(crate::builds::list_view()),
        ("GET", "/api/skilltree") => json_ok(skilltree_summary()),
        ("POST", "/api/skilltree/tick") => match skilltree_run(&["tick", "--builder", "uh"]) {
            Ok(out) => {
                let render = skilltree_run(&["render"]);
                match render {
                    Ok(rout) => json_ok(json!({
                        "ok": true,
                        "output": format!("{out}\n{rout}"),
                        "summary": skilltree_summary(),
                    })),
                    Err(e) => json_err(format!("tick ran but render failed: {e}\n{out}")),
                }
            }
            Err(e) => json_err(e),
        },
        ("POST", "/api/skilltree/render") => match skilltree_run(&["render"]) {
            Ok(out) => json_ok(json!({"ok": true, "output": out, "summary": skilltree_summary()})),
            Err(e) => json_err(e),
        },
        (
            "POST",
            "/api/builds/run"
            | "/api/builds/build"
            | "/api/builds/schedule"
            | "/api/builds/schedule-set"
            | "/api/builds/open"
            | "/api/builds/log"
            | "/api/builds/run-command"
            | "/api/builds/delete"
            | "/api/builds/update",
        ) => {
            let home = harness_home();
            let id = parsed.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let b = match crate::builds::get_at(&home, id) {
                Ok(b) => b,
                Err(e) => return json_err(e),
            };
            let dest = std::path::PathBuf::from(&b.dest);
            let r: Result<Value, String> = match path {
                "/api/builds/run" => {
                    crate::builds::start_run(&b).map(|run| json!({"ok": true, "run": run}))
                }
                "/api/builds/build" => {
                    crate::builds::start_build(&b).map(|run| json!({"ok": true, "run": run}))
                }
                "/api/builds/schedule" => {
                    if parsed.get("on").and_then(|v| v.as_bool()).unwrap_or(false) {
                        crate::builds::schedule_on(&b)
                    } else {
                        crate::builds::schedule_off(&b)
                    }
                    .map(|m| json!({"ok": true, "message": m}))
                }
                "/api/builds/open" => crate::builds::open_folder(&b).map(|_| json!({"ok": true})),
                "/api/builds/schedule-set" => {
                    match serde_json::from_value::<crate::builds::ScheduleSpec>(
                        parsed.get("spec").cloned().unwrap_or(Value::Null),
                    ) {
                        Ok(spec) => crate::builds::set_schedule(&b, &spec)
                            .map(|m| json!({"ok": true, "message": m})),
                        Err(e) => Err(format!("bad schedule: {e}")),
                    }
                }
                "/api/builds/log" => {
                    let run = parsed.get("run").and_then(|v| v.as_str()).unwrap_or("");
                    crate::builds::run_log(&dest, run).map(|log| json!({"ok": true, "log": log}))
                }
                "/api/builds/run-command" => {
                    let cmd = parsed.get("command").and_then(|v| v.as_str()).unwrap_or("");
                    crate::builds::set_run_command_at(&home, id, cmd).map(|_| json!({"ok": true}))
                }
                "/api/builds/delete" => {
                    let trash = parsed
                        .get("trash")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    crate::builds::delete_at(&home, id, trash)
                        .map(|m| json!({"ok": true, "message": m}))
                }
                _ => {
                    // update: point the Orchestrator at this folder with the change.
                    let change = parsed
                        .get("change")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if change.is_empty() {
                        return json_err("describe the change");
                    }
                    let mut st = ctx.control.lock().unwrap_or_else(|e| e.into_inner());
                    if st
                        .constructor
                        .as_ref()
                        .map(|j| j.status == "running")
                        .unwrap_or(false)
                    {
                        return json_err("a constructor job is running; wait for it to finish");
                    }
                    let goal = format!(
                        "Update the existing project `{}` at {} (already built by UH and working; keep what works). Change requested: {}. Tasks must edit the project's existing files in place — do not re-scaffold or create a new project; keep its tests passing and add a test for the change.{}",
                        b.name,
                        b.dest,
                        change,
                        if crate::self_improve::is_self_dir(&dest) {
                            format!(
                                " This is Ultimate Harness's own source: {}",
                                crate::self_improve::SELF_DOC_GUIDANCE
                            )
                        } else {
                            String::new()
                        }
                    );
                    // Only the build itself: other Mind Map picks would be
                    // mounted as unrelated sources.
                    st.selected = vec![b.dest.clone()];
                    st.goal = goal.clone();
                    st.update_target = Some(b.dest.clone());
                    crate::orchestrator::persist_locked(&st);
                    Ok(json!({"ok": true, "goal": goal, "dest": b.dest}))
                }
            };
            match r {
                Ok(v) => json_ok(v),
                Err(e) => json_err(e),
            }
        }
        ("GET", "/api/sites") => json_ok(sites_view()),
        ("POST", "/api/sites/add") => {
            let home = harness_home();
            let r = match parsed
                .get("preset")
                .and_then(|v| v.as_str())
                .filter(|v| !v.is_empty())
            {
                Some(id) => crate::sites::add_preset(&home, id),
                None => {
                    let name = parsed.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let url = parsed.get("url").and_then(|v| v.as_str()).unwrap_or("");
                    let auth = parsed
                        .get("auth")
                        .and_then(|v| v.as_str())
                        .unwrap_or("oauth");
                    crate::sites::add_site(&home, name, url, auth, None).and_then(|site| {
                        match parsed
                            .get("token_env")
                            .and_then(|v| v.as_str())
                            .filter(|v| !v.is_empty())
                        {
                            Some(t) => crate::sites::set_token_env(&home, &site.name, t),
                            None => Ok(site),
                        }
                    })
                }
            };
            match r {
                Ok(site) => json_ok(json!({"ok": true, "site": site.name, "auth": site.auth})),
                Err(e) => json_err(e),
            }
        }
        ("POST", "/api/sites/login") => {
            let Some(name) = parsed.get("name").and_then(|v| v.as_str()) else {
                return json_err("missing site name");
            };
            match crate::sites::begin_login(&harness_home(), name) {
                Ok((url, _handle)) => {
                    // The dashboard runs on this Mac: open the approval page in the
                    // user's browser; the page also shows the link as a fallback.
                    if parsed.get("open").and_then(|v| v.as_bool()).unwrap_or(true) {
                        crate::sites::open_browser(&url);
                    }
                    json_ok(json!({"ok": true, "auth_url": url}))
                }
                Err(e) => json_err(e),
            }
        }
        ("POST", "/api/sites/refresh") => {
            let Some(name) = parsed.get("name").and_then(|v| v.as_str()) else {
                return json_err("missing site name");
            };
            match crate::sites::refresh_tools(&harness_home(), name) {
                Ok(n) => json_ok(json!({"ok": true, "tools": n})),
                Err(e) => json_err(e),
            }
        }
        ("POST", "/api/sites/access") => {
            let name = parsed.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let access = parsed.get("access").and_then(|v| v.as_str()).unwrap_or("");
            match crate::sites::set_access(&harness_home(), name, access) {
                Ok(s) => json_ok(json!({"ok": true, "access": s.access})),
                Err(e) => json_err(e),
            }
        }
        ("POST", "/api/sites/client-id") => {
            let name = parsed.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let id = parsed
                .get("client_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match crate::sites::set_client_id(&harness_home(), name, id) {
                Ok(_) => json_ok(json!({"ok": true})),
                Err(e) => json_err(e),
            }
        }
        ("POST", "/api/sites/logout") => {
            let name = parsed.get("name").and_then(|v| v.as_str()).unwrap_or("");
            match crate::sites::sign_out(name) {
                Ok(_) => json_ok(json!({"ok": true})),
                Err(e) => json_err(e),
            }
        }
        ("POST", "/api/sites/remove") => {
            let name = parsed.get("name").and_then(|v| v.as_str()).unwrap_or("");
            match crate::sites::remove_site(&harness_home(), name) {
                Ok(_) => json_ok(json!({"ok": true})),
                Err(e) => json_err(e),
            }
        }
        ("POST", "/api/sites/call") => {
            let name = parsed.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let tool = parsed.get("tool").and_then(|v| v.as_str()).unwrap_or("");
            let args = parsed.get("args").cloned().unwrap_or_else(|| json!({}));
            if !args.is_object() {
                return json_err("args must be a JSON object");
            }
            match crate::sites::call_site_tool(&harness_home(), name, tool, &args) {
                Ok(text) => json_ok(json!({"ok": true, "result": text})),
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
            let adopted_sources: Vec<Value> = crate::adopted::load_registry_at(&harness_home())
                .unwrap_or_default()
                .into_iter()
                .filter(|e| matches!(e.status.as_str(), "probation" | "adopted"))
                .map(|e| {
                    json!({
                        "slug": e.slug,
                        "server": format!("adopted_{}", e.slug),
                        "source": "adopted",
                        "label": "adopted",
                        "status": e.status,
                        "kind": e.manifest.kind,
                        "tools": if e.manifest.kind == "cli" {
                            json!([crate::adopted::adopted_cli_tool_name(&e.slug)])
                        } else {
                            json!([format!("adopted_{}_*", e.slug)])
                        },
                    })
                })
                .collect();
            json_ok(
                json!({"path": path, "raw": raw, "error": err, "adopted": adopted_sources, "presets": mcp_client::PRESETS, "server_surfaces": {"read": tools::mcp_read_tools(), "write": tools::mcp_write_tools(), "exec": tools::mcp_exec_tools()}}),
            )
        }
        ("POST", "/api/mcp/add-preset") => {
            let preset_id = parsed
                .get("preset")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let Some(preset) = mcp_client::PRESETS.iter().find(|p| p.id == preset_id) else {
                return json_err(format!("unknown MCP preset `{preset_id}`"));
            };
            let path = mcp_client::servers_config_path(&ctx.paths);
            let old = fs::read_to_string(&path).unwrap_or_else(|_| "{\"servers\":[]}\n".into());
            let mut v: Value = match serde_json::from_str(&old) {
                Ok(v) => v,
                Err(e) => return json_err(format!("invalid mcp_servers.json: {e}")),
            };
            if !v.get("servers").map(|s| s.is_array()).unwrap_or(false) {
                v["servers"] = json!([]);
            }
            let arr = v["servers"].as_array_mut().unwrap();
            if arr
                .iter()
                .any(|s| s.get("name").and_then(|n| n.as_str()) == Some(preset.name))
            {
                return json_err(format!(
                    "MCP server `{}` is already configured",
                    preset.name
                ));
            }
            arr.push(json!({
                "name": preset.name,
                "command": preset.command,
                "args": preset.args,
                "enabled": true,
            }));
            if let Some(parent) = path.parent() {
                if let Err(e) = fs::create_dir_all(parent) {
                    return json_err(format!("create {}: {e}", parent.display()));
                }
            }
            // `McpServerConfig` reads the explicit `env` map; omit when empty.
            for srv in arr.iter_mut() {
                if let Some(o) = srv.as_object_mut() {
                    if let Some(env) = o.remove("env") {
                        if env.as_object().map(|m| !m.is_empty()).unwrap_or(false) {
                            o.insert("env".into(), env);
                        }
                    }
                }
            }
            let text = serde_json::to_string_pretty(&v).unwrap_or_default();
            if let Err(e) = write_atomic(&path, format!("{text}\n").as_bytes()) {
                return json_err(e);
            }
            if let Err(e) = mcp_client::load_server_configs(&ctx.paths) {
                let _ = write_atomic(&path, old.as_bytes());
                return json_err(e);
            }
            json_ok(json!({"ok": true, "preset": preset.id, "raw": v}))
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
        ("GET", "/api/lifecycle") => json_ok(lifecycle_view(ctx)),
        ("POST", "/api/lifecycle/decide") => {
            let home = harness_home();
            let now = unix_millis();
            let apply = parsed
                .get("apply")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let slug = parsed
                .get("slug")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let slugs: Vec<String> = if let Some(s) = slug {
                vec![s]
            } else {
                crate::adopted::load_registry_at(&home)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|e| matches!(e.status.as_str(), "probation" | "adopted"))
                    .map(|e| e.slug)
                    .collect()
            };
            let mut reports = Vec::new();
            for s in slugs {
                let res = if apply {
                    crate::adopted::evaluate_at(&home, &ctx.paths.root, &s, now)
                } else {
                    crate::adopted::preview_decision_at(&home, &ctx.paths.root, &s, now)
                };
                match res {
                    Ok(r) => reports.push(serde_json::to_value(r).unwrap_or_else(|_| json!({}))),
                    Err(e) => return json_err(e),
                }
            }
            json_ok(json!({"ok": true, "applied": apply, "reports": reports}))
        }
        ("POST", "/api/lifecycle/adopt") => {
            let Some(slug) = parsed
                .get("slug")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return json_err("missing slug");
            };
            let home = harness_home();
            match crate::adopted::adopt_at(&home, &ctx.paths.root, slug, unix_millis()) {
                Ok(r) => json_ok(json!({"ok": true, "report": r})),
                Err(e) => json_err(e),
            }
        }
        ("POST", "/api/lifecycle/retire") => {
            let Some(slug) = parsed
                .get("slug")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return json_err("missing slug");
            };
            let reason = parsed
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if reason.is_empty() {
                return json_err("reason is required to retire an adopted tool");
            }
            let home = harness_home();
            match crate::adopted::apply_retire_at(
                &home,
                &ctx.paths.root,
                slug,
                reason,
                unix_millis(),
            ) {
                Ok(()) => json_ok(
                    json!({"ok": true, "slug": slug, "status": "retired", "reason": reason}),
                ),
                Err(e) => json_err(e),
            }
        }
        ("POST", "/api/lifecycle/purge") => {
            let home = harness_home();
            let slug = parsed
                .get("slug")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let root = home.join("adopted/_retired");
            let mut removed = Vec::new();
            if let Ok(rd) = fs::read_dir(&root) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    if let Some(want) = slug {
                        if !name.starts_with(&format!("{want}-")) && name != want {
                            continue;
                        }
                    }
                    let p = e.path();
                    crate::adopted::remove_snapshot_dir(&p);
                    removed.push(name);
                }
            }
            json_ok(json!({"ok": true, "removed": removed, "count": removed.len()}))
        }
        ("GET", "/api/mind/stats") => {
            let (_, _, _, eff) = ctx.settings();
            match mind::Mind::load_at(&crate::util::harness_home().join("mind")) {
                Ok(m) => {
                    let st = m.stats();
                    let mut v = serde_json::to_value(&st).unwrap_or_else(|_| json!({}));
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("ok".to_string(), json!(true));
                        obj.insert("enabled".to_string(), json!(eff.mind.enabled));
                        obj.insert("inject".to_string(), json!(eff.mind.inject));
                        obj.insert(
                            "inject_max_chars".to_string(),
                            json!(eff.mind.inject_max_chars),
                        );
                        obj.insert("gap_capture".to_string(), json!(eff.mind.gap_capture));
                    }
                    json_ok(v)
                }
                Err(e) => json_err(format!("mind: {e}")),
            }
        }
        ("GET", "/api/mind/gaps") => {
            let limit = query
                .get("limit")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(20)
                .clamp(1, 100);
            let all = query
                .get("all")
                .map(|v| matches!(v.as_str(), "1" | "true" | "yes"))
                .unwrap_or(false);
            match mind::Mind::load_at(&crate::util::harness_home().join("mind")) {
                Ok(m) => {
                    let gaps = m.top_gaps(
                        if all {
                            None
                        } else {
                            Some(ctx.paths.root.as_path())
                        },
                        limit,
                        unix_millis(),
                    );
                    json_ok(json!({"ok": true, "gaps": gaps, "count": gaps.len()}))
                }
                Err(e) => json_err(format!("mind: {e}")),
            }
        }
        ("GET", "/api/mind/candidates") => {
            let limit = query
                .get("limit")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(50)
                .clamp(1, 200);
            let eligible = query
                .get("eligible")
                .map(|v| matches!(v.as_str(), "1" | "true" | "yes"))
                .unwrap_or(false);
            let gap = query.get("gap").map(|s| s.as_str());
            match mind::Mind::load_at(&crate::util::harness_home().join("mind")) {
                Ok(m) => {
                    let rows = scout::candidate_rows(&m, eligible, gap, limit);
                    json_ok(json!({"ok": true, "candidates": rows, "count": rows.len()}))
                }
                Err(e) => json_err(format!("mind: {e}")),
            }
        }
        ("GET", "/api/scout/status") => {
            let st = ctx.scout.lock().unwrap_or_else(|e| e.into_inner()).clone();
            json_ok(json!({
                "ok": true,
                "status": if st.status.is_empty() { "idle".to_string() } else { st.status },
                "report": st.report,
                "error": st.error,
                "started_at": st.started_at,
                "finished_at": st.finished_at,
            }))
        }
        ("POST", "/api/scout/dry-run") | ("POST", "/api/scout/run") => {
            let dry = path == "/api/scout/dry-run";
            let mut st = ctx.scout.lock().unwrap_or_else(|e| e.into_inner());
            if st.status == "running" {
                return json_ok(json!({"ok": true, "status": "running"}));
            }
            st.status = "running".to_string();
            st.report = None;
            st.error = None;
            st.started_at = Some(crate::util::utc_now_iso());
            st.finished_at = None;
            drop(st);
            let state_arc = Arc::clone(&ctx.scout);
            let root = ctx.paths.root.clone();
            std::thread::spawn(move || {
                let opts = scout::ScoutOptions {
                    dry_run: dry,
                    ..scout::ScoutOptions::for_workspace(root)
                };
                let result = scout::run(opts);
                let mut st = state_arc.lock().unwrap_or_else(|e| e.into_inner());
                st.finished_at = Some(crate::util::utc_now_iso());
                match result {
                    Ok(report) => {
                        st.status = "done".to_string();
                        st.report = serde_json::to_value(&report).ok();
                        st.error = None;
                    }
                    Err(e) => {
                        st.status = "error".to_string();
                        st.report = None;
                        st.error = Some(e);
                    }
                }
            });
            json_ok(json!({"ok": true, "status": "running"}))
        }
        ("GET", "/api/mind/proposals") => {
            match mind::Mind::load_at(&crate::util::harness_home().join("mind")) {
                Ok(m) => {
                    let kind = query.get("kind").and_then(|k| mind::EdgeKind::parse(k));
                    let mut edges: Vec<Value> = m
                        .all_edges()
                        .into_iter()
                        .filter(|e| e.status == mind::EdgeStatus::Candidate)
                        .filter(|e| kind.map(|k| e.kind == k).unwrap_or(true))
                        .map(|e| {
                            json!({
                                "edge": e,
                                "id": e.id,
                                "from": e.from,
                                "to": e.to,
                                "from_title": m.get(&e.from).map(|n| n.title.clone()),
                                "to_title": m.get(&e.to).map(|n| n.title.clone()),
                                "from_kind": m.get(&e.from).map(|n| n.kind.label()),
                                "to_kind": m.get(&e.to).map(|n| n.kind.label()),
                                "kind": e.kind.label(),
                                "confidence": e.confidence,
                                "basis": e.meta.get("basis"),
                                "score": e.meta.get("score"),
                                "created": e.created,
                                "last_reinforced": e.last_reinforced,
                            })
                        })
                        .collect();
                    edges.sort_by(|a, b| {
                        let sa = a["score"].as_f64().unwrap_or(0.0);
                        let sb = b["score"].as_f64().unwrap_or(0.0);
                        sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
                    });
                    json_ok(json!({"ok": true, "proposals": edges, "count": edges.len()}))
                }
                Err(e) => json_err(format!("mind: {e}")),
            }
        }
        ("POST", p)
            if p.starts_with("/api/mind/edges/")
                && (p.ends_with("/confirm") || p.ends_with("/reject")) =>
        {
            let rest = p.trim_start_matches("/api/mind/edges/");
            let (edge_id, action) = rest.rsplit_once('/').unwrap_or(("", ""));
            let confirm = action == "confirm";
            if edge_id.is_empty() {
                return (404, json!({"ok": false, "error": "edge id is required"}));
            }
            let mind_dir = crate::util::harness_home().join("mind");
            match mind::with_mind_lock(&mind_dir, |m| {
                let mut edge = m
                    .all_edges()
                    .into_iter()
                    .find(|e| e.id == edge_id)
                    .cloned()
                    .ok_or_else(|| format!("edge not found: {edge_id}"))?;
                if confirm {
                    edge.origin = mind::EdgeOrigin::User;
                    edge.status = mind::EdgeStatus::Confirmed;
                } else {
                    edge.status = mind::EdgeStatus::Decayed;
                    edge.meta.insert("rejected".into(), json!(true));
                }
                edge.last_reinforced = crate::util::utc_now_iso();
                let saved = m.upsert_edge(edge)?;
                Ok(saved)
            }) {
                Ok(saved) => json_ok(json!({"ok": true, "edge": saved})),
                Err(e) if e.contains("not found") => (404, json!({"ok": false, "error": e})),
                Err(e) => json_err(e),
            }
        }
        ("POST", "/api/mind/promote") => {
            let candidate_id = parsed
                .get("candidate_id")
                .or_else(|| parsed.get("id"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if candidate_id.is_empty() {
                return json_err("candidate_id is required");
            }
            let force = parsed
                .get("force")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let dest = parsed.get("dest").and_then(|v| v.as_str());
            let mind_dir = crate::util::harness_home().join("mind");
            let exists = mind::Mind::load_at(&mind_dir).ok().and_then(|m| {
                m.get(candidate_id)
                    .or_else(|| m.find_by_key(mind::NodeKind::Candidate, candidate_id))
                    .cloned()
            });
            if exists.is_none() {
                return (
                    404,
                    json!({"ok": false, "error": format!("candidate not found: {candidate_id}")}),
                );
            }
            match crate::orchestrator::promote_candidate(
                &ctx.paths.root,
                candidate_id,
                dest,
                force,
                crate::util::effective_now_ms(),
            ) {
                Ok(v) => json_ok(v),
                Err(e) if e.contains("not found") => (404, json!({"ok": false, "error": e})),
                Err(e) => json_err(e),
            }
        }
        ("POST", "/api/mind/promotion/verify") => {
            let candidate_id = parsed
                .get("candidate_id")
                .or_else(|| parsed.get("id"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if candidate_id.is_empty() {
                return json_err("candidate_id is required");
            }
            let sandbox_mode = match parsed.get("sandbox").and_then(|v| v.as_str()) {
                Some(s) if !s.trim().is_empty() => match crate::sandbox::SandboxMode::parse(s) {
                    Ok(m) => Some(m),
                    Err(e) => return json_err(e),
                },
                _ => None,
            };
            let prep = match crate::orchestrator::prepare_promotion_verify(
                &ctx.paths.root,
                candidate_id,
                sandbox_mode,
            ) {
                Ok(p) => p,
                Err(e) => return json_err(e),
            };
            let mut approvals: crate::bench::run::Approvals = std::collections::BTreeMap::new();
            for (id, class) in prep.item_classes() {
                approvals.insert(id, vec![class]);
            }
            match crate::orchestrator::run_promotion_verify(&ctx.paths.root, &prep, &approvals) {
                Ok(res) => json_ok(res),
                Err(e) => json_err(e),
            }
        }
        ("POST", "/api/attract/dry-run") | ("POST", "/api/attract/run") => {
            let dry_run = path.ends_with("/dry-run");
            let mut st = ctx.attract.lock().unwrap_or_else(|e| e.into_inner());
            if st.status == "running" {
                return json_ok(json!({"ok": true, "status": "running"}));
            }
            st.status = "running".to_string();
            st.report = None;
            st.error = None;
            st.started_at = Some(crate::util::utc_now_iso());
            st.finished_at = None;
            drop(st);
            let state_arc = Arc::clone(&ctx.attract);
            let root = ctx.paths.root.clone();
            std::thread::spawn(move || {
                let mut opts = crate::mind::attract::AttractOptions::for_workspace(root, dry_run);
                opts.now_ms = Some(crate::util::effective_now_ms());
                let result = crate::mind::attract::run_pass(opts);
                let mut st = state_arc.lock().unwrap_or_else(|e| e.into_inner());
                st.finished_at = Some(crate::util::utc_now_iso());
                match result {
                    Ok(report) => {
                        st.status = "done".to_string();
                        st.report = serde_json::to_value(&report).ok();
                        st.error = None;
                    }
                    Err(e) => {
                        st.status = "error".to_string();
                        st.report = None;
                        st.error = Some(e);
                    }
                }
            });
            json_ok(json!({"ok": true, "status": "running"}))
        }
        ("GET", "/api/attract/status") => {
            let st = ctx
                .attract
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            json_ok(json!({
                "ok": true,
                "status": if st.status.is_empty() { "idle".to_string() } else { st.status },
                "report": st.report,
                "error": st.error,
                "started_at": st.started_at,
                "finished_at": st.finished_at,
            }))
        }
        ("GET", "/api/bench/packs") => bench_packs_view(ctx),
        ("POST", "/api/bench/import") => bench_import_action(ctx, &parsed),
        ("POST", "/api/bench/toggle") => bench_toggle_action(ctx, &parsed),
        ("GET", "/api/bench/runs") => {
            let runs = bench_run::list_runs_at(&harness_home(), 20);
            json_ok(json!({"ok": true, "runs": runs, "count": runs.len()}))
        }
        ("POST", "/api/bench/run") => bench_run_start(ctx, &parsed),
        ("DELETE", p) if p.starts_with("/api/bench/packs/") => {
            let id = p.trim_start_matches("/api/bench/packs/");
            if id.is_empty() || id.contains('/') {
                return (404, json!({"ok": false, "error": "pack id is required"}));
            }
            if !bench::valid_id(id) {
                return json_err(format!("invalid pack id `{id}`"));
            }
            match bench::delete_pack_at(&harness_home(), id) {
                Ok(true) => json_ok(json!({"ok": true, "deleted": id})),
                Ok(false) => (
                    404,
                    json!({"ok": false, "error": format!("pack not found: {id}")}),
                ),
                Err(e) => json_err(e),
            }
        }
        ("GET", p) if p.starts_with("/api/bench/runs/") && p.ends_with("/report") => {
            let id = p
                .trim_start_matches("/api/bench/runs/")
                .trim_end_matches("/report")
                .trim_end_matches('/');
            match bench::report::report_at(&harness_home(), id) {
                Ok((run_id, md)) => json_ok(json!({"ok": true, "run_id": run_id, "markdown": md})),
                Err(_) => (
                    404,
                    json!({"ok": false, "error": format!("run not found: {id}")}),
                ),
            }
        }
        ("GET", p) if p.starts_with("/api/bench/runs/") && p.ends_with("/log") => {
            let id = p
                .trim_start_matches("/api/bench/runs/")
                .trim_end_matches("/log")
                .trim_end_matches('/');
            let item_id = query.get("item").map(|s| s.as_str()).unwrap_or("");
            if item_id.is_empty() {
                return json_err("item query parameter is required");
            }
            let offset = query
                .get("offset")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            match bench_run::load_run_at(&harness_home(), id) {
                Ok(run) => {
                    let Some(item) = run.items.iter().find(|i| i.id == item_id) else {
                        return (
                            404,
                            json!({"ok": false, "error": format!("item not found: {item_id}")}),
                        );
                    };
                    let run_dir = bench_run::run_dir_at(&harness_home(), id).unwrap_or_default();
                    match bench_run::read_log_slice(&run_dir, item_id, offset) {
                        Ok((log, next)) => json_ok(json!({
                            "ok": true, "run_id": id, "item": item_id, "log": log,
                            "offset": next, "status": item.status,
                            "run_status": run.status,
                        })),
                        Err(e) => json_err(e),
                    }
                }
                Err(_) => (
                    404,
                    json!({"ok": false, "error": format!("run not found: {id}")}),
                ),
            }
        }
        ("POST", p) if p.starts_with("/api/bench/runs/") && p.ends_with("/stop") => {
            let id = p
                .trim_start_matches("/api/bench/runs/")
                .trim_end_matches("/stop")
                .trim_end_matches('/');
            match bench_run::load_run_at(&harness_home(), id) {
                Ok(run) => {
                    if run.status == "running" {
                        if let Ok(dir) = bench_run::run_dir_at(&harness_home(), &run.id) {
                            let _ = fs::write(
                                dir.join("stop"),
                                b"stop
",
                            );
                        }
                        json_ok(json!({"ok": true, "run_id": run.id, "status": "stopping"}))
                    } else {
                        json_ok(json!({"ok": true, "run_id": run.id, "status": run.status}))
                    }
                }
                Err(_) => (
                    404,
                    json!({"ok": false, "error": format!("run not found: {id}")}),
                ),
            }
        }
        ("POST", p)
            if p.starts_with("/api/bench/runs/")
                && p.contains("/repair/")
                && p.ends_with("/approve") =>
        {
            let rest = p.trim_start_matches("/api/bench/runs/");
            let (run_id, tail) = rest.split_once("/repair/").unwrap_or(("", ""));
            let item_id = tail.trim_end_matches("/approve").trim_end_matches('/');
            bench_approve_repair(ctx, run_id, item_id, &parsed)
        }
        ("GET", p) if p.starts_with("/api/bench/runs/") => {
            let id = p.trim_start_matches("/api/bench/runs/");
            if id.is_empty() || id.contains('/') {
                return (404, json!({"ok": false, "error": "run id is required"}));
            }
            match bench_run::load_run_at(&harness_home(), id) {
                Ok(run) => json_ok(json!({"ok": true, "run": run})),
                Err(_) => (
                    404,
                    json!({"ok": false, "error": format!("run not found: {id}")}),
                ),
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

fn bench_user_home() -> Option<PathBuf> {
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .map(PathBuf::from)
}

fn bench_roots_for(ctx: &Ctx, eff: &Config) -> bench::AllowedRoots {
    bench::allowed_roots(
        &ctx.paths.root,
        &eff.bench,
        &harness_home(),
        bench_user_home().as_deref(),
    )
}

fn lifecycle_view(ctx: &Ctx) -> Value {
    let home = harness_home();
    let now = unix_millis();
    let entries = crate::adopted::load_registry_at(&home).unwrap_or_default();
    let mind = mind::Mind::load_at(&home.join("mind")).ok();
    let (mut candidates, mut proposed, mut built, mut prob, mut adp, mut ret) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    if let Some(m) = &mind {
        for n in m.all_nodes() {
            if n.kind != mind::NodeKind::Candidate {
                continue;
            }
            candidates += 1;
            if n.status == mind::NodeStatus::Proposed {
                proposed += 1;
            }
            if n.meta
                .get("promotion")
                .and_then(|p| p.get("status"))
                .and_then(|v| v.as_str())
                == Some("built")
            {
                built += 1;
            }
            match n.status {
                mind::NodeStatus::Probation => prob += 1,
                mind::NodeStatus::Adopted => adp += 1,
                mind::NodeStatus::Retired => ret += 1,
                _ => {}
            }
        }
    }
    let retired_snapshots = std::fs::read_dir(home.join("adopted/_retired"))
        .map(|rd| rd.count())
        .unwrap_or(0);
    let mut tools = Vec::new();
    for e in &entries {
        let preview = crate::adopted::preview_decision_at(&home, &ctx.paths.root, &e.slug, now)
            .ok()
            .and_then(|r| serde_json::to_value(r).ok());
        tools.push(json!({
            "slug": e.slug,
            "status": e.status,
            "candidate_id": e.candidate_id,
            "gap_ids": e.gap_ids,
            "tree_sha": e.tree_sha,
            "install_dir": e.install_dir,
            "network_approved": e.network_approved,
            "started_at": e.started_at,
            "decided_at": e.decided_at,
            "decision_reason": e.decision_reason,
            "extended": e.extended,
            "evidence": e.evidence,
            "preview": preview,
        }));
    }
    json!({
        "ok": true,
        "funnel": {
            "candidates": candidates, "proposed": proposed, "built": built,
            "probation": prob, "adopted": adp, "retired": ret,
        },
        "probation": entries.iter().filter(|e| e.status == "probation").count(),
        "adopted": entries.iter().filter(|e| e.status == "adopted").count(),
        "retired": entries.iter().filter(|e| e.status == "retired").count(),
        "retired_snapshots": retired_snapshots,
        "tools": tools,
        "count": entries.len(),
    })
}

fn bench_packs_view(ctx: &Ctx) -> (u16, Value) {
    let home = harness_home();
    let (_, trusted, profile, eff) = ctx.settings();
    let allowed = bench_roots_for(ctx, &eff);
    let _ = bench::suggest::refresh_gap_packs(&home, &allowed);
    let _ = bench::suggest::refresh_probation_packs(&home, &allowed);
    let packs = bench::list_packs_at(&home).unwrap_or_default();
    let mut views = Vec::new();
    for pack in &packs {
        let mut v = serde_json::to_value(pack).unwrap_or_else(|_| json!({}));
        let mut info = serde_json::Map::new();
        for item in &pack.items {
            let (class, refused) = match effective_class(&item.command, item.risk.as_deref()) {
                Ok(c) => (
                    Some(c.label().to_string()),
                    bench::confine_cwd(&item.cwd, &allowed)
                        .err()
                        .map(|e| e.to_string()),
                ),
                Err(e) => (None, Some(format!("refused: {e}"))),
            };
            let safe = matches!(
                RiskClass::parse(class.as_deref().unwrap_or("")),
                Some(RiskClass::ReadOnly) | Some(RiskClass::Build)
            );
            info.insert(
                item.id.clone(),
                json!({"class": class, "safe": safe, "refused_reason": refused}),
            );
        }
        v["item_info"] = Value::Object(info);
        views.push(v);
    }
    let suggestions: Vec<Value> = views
        .iter()
        .filter(|v| v["source"] == "uh")
        .cloned()
        .collect();
    let roots: Vec<String> = allowed
        .roots
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect();
    let (batch_safe_allowed, sandbox_backend) =
        match crate::sandbox::ResolvedSandbox::resolve(&eff.sandbox, None, None, &ctx.paths.root) {
            Ok(s) => (
                s.backend != crate::sandbox::SandboxMode::None,
                s.backend.label().to_string(),
            ),
            Err(_) => (false, "none".to_string()),
        };
    json_ok(json!({
        "ok": true,
        "enabled": eff.bench.enabled,
        "trusted": trusted,
        "profile": profile.label(),
        "config": eff.bench,
        "roots": roots,
        "batch_safe_allowed": batch_safe_allowed,
        "sandbox_backend": sandbox_backend,
        "packs": views,
        "suggestions": suggestions,
        "count": views.len(),
    }))
}

fn bench_import_action(ctx: &Ctx, parsed: &Value) -> (u16, Value) {
    let (_, _, _, eff) = ctx.settings();
    let home = harness_home();
    let allowed = bench_roots_for(ctx, &eff);
    let text = if let Some(p) = parsed
        .get("path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let expanded = bench::expand_tilde(p, bench_user_home().as_deref());
        match fs::read_to_string(&expanded) {
            Ok(t) => t,
            Err(e) => return json_err(format!("read bench pack {}: {e}", expanded.display())),
        }
    } else if let Some(t) = parsed
        .get("text")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        t.to_string()
    } else {
        return json_err("provide `text` or `path` to import a bench pack");
    };
    match bench::import_pack_text_at(&home, &allowed, &text) {
        Ok(pack) => json_ok(json!({"ok": true, "pack": pack})),
        Err(e) => json_err(e),
    }
}

fn bench_toggle_action(ctx: &Ctx, parsed: &Value) -> (u16, Value) {
    let Some(enabled) = parsed.get("enabled").and_then(|v| v.as_bool()) else {
        return json_err("enabled boolean is required");
    };
    let mut raw = ctx.paths.load_config();
    raw.bench.enabled = enabled;
    let raw_enabled = raw.bench.enabled;
    let normalized = raw.normalized();
    if let Err(e) = ctx.paths.save_config(&normalized) {
        return json_err(e);
    }
    let (_, trusted, _, eff) = ctx.settings();
    json_ok(
        json!({"ok": true, "enabled": eff.bench.enabled, "raw_enabled": raw_enabled, "trusted": trusted}),
    )
}

fn bench_run_start(ctx: &Ctx, parsed: &Value) -> (u16, Value) {
    let home = harness_home();
    let Some(pack_id) = parsed
        .get("pack")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return json_err("pack is required");
    };
    let pack = match bench::load_pack_at(&home, pack_id) {
        Ok(p) => p,
        Err(e) => return (404, json!({"ok": false, "error": e})),
    };
    let mut items: Vec<String> = Vec::new();
    if let Some(arr) = parsed.get("items").and_then(|v| v.as_array()) {
        for v in arr {
            let Some(id) = v.as_str() else {
                return json_err("items entries must be strings");
            };
            items.push(id.to_string());
        }
        if items.is_empty() {
            return json_err("items must not be empty");
        }
    } else if parsed.get("items").is_some() && !parsed["items"].is_null() {
        return json_err("items must be an array of item ids");
    }
    let approvals: bench_run::Approvals = match parsed.get("approvals") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(v) => match serde_json::from_value::<bench_run::Approvals>(v.clone()) {
            Ok(a) => a,
            Err(e) => return json_err(format!("invalid approvals: {e}")),
        },
    };
    let approve_repairs = match parsed.get("approve_repairs") {
        Some(Value::Bool(b)) => *b,
        Some(Value::Array(a)) => !a.is_empty(),
        _ => false,
    };
    let (_, _, _, eff) = ctx.settings();
    if !eff.bench.enabled {
        return json_err(
            "bench is disabled: enable the Bench ON toggle or set bench.enabled=true in trusted workspace config",
        );
    }
    let sandbox =
        match crate::sandbox::ResolvedSandbox::resolve(&eff.sandbox, None, None, &ctx.paths.root) {
            Ok(s) => s,
            Err(e) => return json_err(e),
        };
    let mut opts =
        bench_run::RunOptions::new(&ctx.paths.root, &eff.bench, sandbox, eff.sandbox.mode);
    opts.repair.approve_repairs = approve_repairs;
    match bench_run::run_items(&pack, &items, &approvals, opts) {
        Ok(handle) => json_ok(json!({
            "ok": true,
            "run_id": handle.run_id,
            "pack": pack.id,
            "items": items,
        })),
        Err(e) => json_err(e),
    }
}

fn bench_approve_repair(ctx: &Ctx, run_id: &str, item_id: &str, parsed: &Value) -> (u16, Value) {
    let home = harness_home();
    let mut run = match bench_run::load_run_at(&home, run_id) {
        Ok(r) => r,
        Err(_) => {
            return (
                404,
                json!({"ok": false, "error": format!("run not found: {run_id}")}),
            );
        }
    };
    let Some(item_idx) = run.items.iter().position(|i| i.id == item_id) else {
        return (
            404,
            json!({"ok": false, "error": format!("item not found: {item_id}")}),
        );
    };
    let Some(repair_idx) = run.items[item_idx]
        .repairs
        .iter()
        .rposition(|r| r["status"] == "pending")
    else {
        return json_err(format!("no pending repair for item `{item_id}`"));
    };
    let entry = run.items[item_idx].repairs[repair_idx].clone();
    let proposed_command = entry["proposed_command"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();
    if proposed_command.is_empty() {
        return json_err("pending repair has no proposed command");
    }
    let proposed_cwd = entry["proposed_cwd"].as_str().map(|s| s.to_string());
    let mut pack = match bench::load_pack_at(&home, &run.pack_id) {
        Ok(p) => p,
        Err(e) => return json_err(e),
    };
    let Some(pack_item) = pack.items.iter_mut().find(|i| i.id == item_id) else {
        return json_err(format!("pack item `{item_id}` no longer exists"));
    };
    if let Some(cwd) = &proposed_cwd {
        pack_item.cwd = cwd.clone();
    }
    pack_item.command = proposed_command;
    let (_, _, _, eff) = ctx.settings();
    if !eff.bench.enabled {
        return json_err("bench is disabled");
    }
    let sandbox =
        match crate::sandbox::ResolvedSandbox::resolve(&eff.sandbox, None, None, &ctx.paths.root) {
            Ok(s) => s,
            Err(e) => return json_err(e),
        };
    let mut opts =
        bench_run::RunOptions::new(&ctx.paths.root, &eff.bench, sandbox, eff.sandbox.mode);
    opts.repair.approve_repairs = parsed
        .get("approve_repairs")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let approvals = run.approvals.clone();
    match bench_run::run_items(&pack, &[item_id.to_string()], &approvals, opts) {
        Ok(handle) => {
            let new_id = handle.run_id.clone();
            run.items[item_idx].repairs[repair_idx]["status"] = json!("applied_approved");
            run.items[item_idx].repairs[repair_idx]["applied"] = json!(true);
            run.items[item_idx].repairs[repair_idx]["rerun_run_id"] = json!(new_id);
            if let Ok(dir) = bench_run::run_dir_at(&home, run_id) {
                let _ = bench_run::write_run(&dir, &run);
            }
            json_ok(json!({
                "ok": true,
                "run_id": new_id,
                "parent_run": run_id,
                "pack": pack.id,
                "item": item_id,
            }))
        }
        Err(e) => json_err(e),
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

fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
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
    let authed = query
        .get("token")
        .map(|t| ct_eq(t, &ctx.token))
        .unwrap_or(false)
        || headers
            .get("x-uh-token")
            .map(|t| ct_eq(t, &ctx.token))
            .unwrap_or(false);
    if !authed && method == "GET" && (path == "/" || path == "/index.html") {
        send(&mut stream, 403, "text/html; charset=utf-8", REOPEN_HTML);
        return;
    }
    if !authed {
        send(
            &mut stream,
            403,
            "application/json",
            &json!({
                "ok": false,
                "error": "Session token removed from URL for safety. Reopen the URL printed in the terminal."
            })
            .to_string(),
        );
        return;
    }
    if method == "GET" && (path == "/" || path == "/index.html") {
        send(&mut stream, 200, "text/html; charset=utf-8", HTML);
        return;
    }
    if method == "GET" && path == "/skilltree/ui" {
        let ui = skilltree_root_dir().join("site").join("index.html");
        match fs::read_to_string(&ui) {
            Ok(html) => send(&mut stream, 200, "text/html; charset=utf-8", &html),
            Err(e) => {
                let page = format!(
                    "<!doctype html><html><body style=\"background:#080a12;color:#e7ecf7;font-family:sans-serif;padding:24px\"><h2>Rust Skill Tree UI not rendered yet</h2><p>Expected <code>{}</code>: {}</p><p>Open the <b>Skill Tree</b> tab and click <b>Render UI</b> (or run <code>skilltree render</code>).</p></body></html>",
                    ui.display(),
                    e
                );
                send(&mut stream, 200, "text/html; charset=utf-8", &page);
            }
        }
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
    let _state_lock = crate::orchestrator::acquire_state_lock()?;
    let root = std::fs::canonicalize(root).map_err(|e| format!("cannot open workspace: {e}"))?;
    let paths = HarnessPaths::new(&root);
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let mut rand_bytes = [0u8; 24];
    let filled = fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut rand_bytes))
        .is_ok();
    let token = if let Some(t) = inherited_restart_token() {
        t
    } else if filled {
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
    let port = inherited_restart_port().unwrap_or(port);
    let listener = TcpListener::bind(("127.0.0.1", port))
        .map_err(|e| format!("bind 127.0.0.1:{port}: {e}"))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let url = format!("http://127.0.0.1:{}/?token={token}", addr.port());
    println!("Ultimate Harness v{VERSION} — Control Room");
    println!("Workspace: {}", root.display());
    println!("Dashboard: {url}");
    // Private copy so `uh dashboard url` can print it again (0600).
    let url_file = crate::util::harness_home().join("dashboard-url");
    if crate::util::write_atomic(&url_file, format!("{url}\n").as_bytes()).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&url_file, std::fs::Permissions::from_mode(0o600));
        }
    }
    println!(
        "Press Ctrl-C to stop. Local loopback only; token required for every page/API request."
    );
    let ctx = Arc::new(Ctx {
        paths,
        token,
        port: addr.port(),
        exe,
        control: Arc::new(Mutex::new(crate::orchestrator::load_state_recovering())),
        map_cache: Arc::new(Mutex::new(None)),
        scout: Arc::new(Mutex::new(ScoutDryState {
            status: "idle".to_string(),
            ..Default::default()
        })),
        attract: Arc::new(Mutex::new(ScoutDryState {
            status: "idle".to_string(),
            ..Default::default()
        })),
        binary_version_cache: Arc::new(Mutex::new(BinaryVersionCache::default())),
    });
    let active_conns = Arc::new(AtomicUsize::new(0));
    for conn in listener.incoming() {
        match conn {
            Ok(mut stream) => {
                if active_conns.load(Ordering::SeqCst) >= 32 {
                    send(
                        &mut stream,
                        503,
                        "application/json",
                        &json!({"ok": false, "error": "too many concurrent dashboard connections"})
                            .to_string(),
                    );
                    continue;
                }
                active_conns.fetch_add(1, Ordering::SeqCst);
                struct ConnGuard(Arc<AtomicUsize>);
                impl Drop for ConnGuard {
                    fn drop(&mut self) {
                        self.0.fetch_sub(1, Ordering::SeqCst);
                    }
                }
                let guard = ConnGuard(Arc::clone(&active_conns));
                let ctx = Arc::clone(&ctx);
                std::thread::spawn(move || {
                    let _guard = guard;
                    handle_conn(&ctx, stream);
                });
            }
            Err(_) => continue,
        }
    }
    Ok(())
}

/// Served at / without a valid token: reuses the token this browser saved
/// (reload, restored tab) once; if it is stale, explains how to get back in.
const REOPEN_HTML: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Ultimate Harness</title>
<style>body{background:#0d1117;color:#e6edf3;font:16px -apple-system,system-ui,sans-serif;display:flex;align-items:center;justify-content:center;height:100vh;margin:0}div{max-width:560px;padding:24px;border:1px solid #30363d;border-radius:10px;background:#161b22}code{background:#0d1117;padding:2px 6px;border-radius:4px}</style></head>
<body><div id="m">Reconnecting…</div><script>
var t=null;try{t=localStorage.getItem('uh_token')}catch(e){}
if(t&&location.hash!=='#retried'){location.replace('/?token='+encodeURIComponent(t)+'#retried')}
else{try{localStorage.removeItem('uh_token')}catch(e){}
document.getElementById('m').innerHTML='<h3>Ultimate Harness is running</h3><p>This tab lost its sign-in (UH was started again, or the link had no token).</p><p>In Terminal run <code>uh dashboard url</code> and open the address it prints, or use the address UH printed when it started.</p>'}
</script></body></html>"#;

pub fn run_cli(args: &[String]) -> i32 {
    if args.first().map(|a| a == "url").unwrap_or(false) {
        return match std::fs::read_to_string(crate::util::harness_home().join("dashboard-url")) {
            Ok(u) => {
                println!("{}", u.trim());
                0
            }
            Err(_) => {
                ui::err("no dashboard address saved yet; start it with `uh dashboard`");
                1
            }
        };
    }
    let mut port: u16 = 7788;
    let mut workspace: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                println!(
                    "USAGE: uh dashboard [--port PORT] [--workspace PATH]\n       uh dashboard url   print the current dashboard address (with its token)\n\nStart the local Control Room (loopback-only web admin panel + token-protected JSON API): Overview, Orchestrator (director chat + project plan), Constructor (worker build of plan into a fresh git project), PC Mind Map (interactive project constellation + target selection), Sandbox (resources + safe/real presets + policy switches), Live Trace, Model Control (profile/model/keys/hierarchy/config), Connections (MCP/hooks), Campaigns, Workbench, Memory & Skills, Diagnostics. Open the printed URL; token required. Secrets/API keys are shown only as set/unset, never returned."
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
button.btn{background:#21262d;color:var(--text);border:1px solid var(--line);border-radius:6px;padding:6px 10px;cursor:pointer;font:inherit}button.btn:hover{border-color:var(--acc)}button.pri{background:#1f6feb;border-color:#1f6feb}button.btn:disabled,button.btn[disabled]{opacity:.45;cursor:not-allowed;border-color:var(--line)}
input,select,textarea{background:#0d1117;color:var(--text);border:1px solid var(--line);border-radius:6px;padding:6px 8px;font:inherit}label{display:flex;flex-direction:column;gap:4px;color:var(--dim);font-size:12px}
.grid2{display:grid;grid-template-columns:repeat(auto-fit,minmax(210px,1fr));gap:10px}table{width:100%;border-collapse:collapse}td,th{padding:6px 8px;border-bottom:1px solid var(--line);text-align:left;vertical-align:top}th{color:var(--dim);font-size:12px}
pre{white-space:pre-wrap;word-break:break-word;background:#0d1117;border:1px solid var(--line);border-radius:6px;padding:8px;max-height:420px;overflow:auto;font-size:12px}
.row{display:flex;gap:8px;align-items:center;flex-wrap:wrap}.muted{color:var(--dim)}.sp{height:12px}#toast{position:fixed;bottom:16px;right:16px;background:#1f6feb;padding:8px 14px;border-radius:8px;display:none;max-width:460px}
section{display:none}section.on{display:block}h2{font-size:15px;margin:0 0 12px}

nav{width:196px}main{grid-template-columns:196px 1fr}
.chatlog{max-height:340px;overflow:auto;display:flex;flex-direction:column;gap:8px}
.msg{padding:8px 10px;border-radius:8px;border:1px solid var(--line);background:#0d1117;white-space:pre-wrap;font-size:13px}
.msg.user{border-color:#1f6feb55;background:#0e1a2f}
.msg.assistant{border-color:#2b6b4a55;background:#0e1f18}
.msg .who{font-family:var(--mono);font-size:10px;letter-spacing:.12em;text-transform:uppercase;color:var(--dim);margin-bottom:4px}
.switchrow{display:flex;flex-direction:row;align-items:center;gap:8px;color:var(--text);font-size:13px;padding:7px 0;cursor:pointer}
.switchrow input{width:16px;height:16px;accent-color:#3fb950}
.taskrow{padding:9px 10px;border:1px solid var(--line);border-radius:8px;margin-bottom:8px;background:#0d1117}
.taskrow .ttl{font-weight:600}.taskrow .desc{color:var(--dim);font-size:12px;margin-top:3px;white-space:pre-wrap}
.badge.blue{color:#58a6ff;border-color:#1f6feb55}.badge.warn{color:var(--warn)}
@keyframes selfPulse{0%,100%{box-shadow:0 0 0 0 rgba(88,166,255,.42);filter:brightness(1)}50%{box-shadow:0 0 0 7px rgba(88,166,255,0);filter:brightness(1.18)}}
.selfNext{animation:selfPulse 1.5s ease-in-out infinite;border:1px solid #1f6feb!important}
details.selfPickDone>summary{cursor:pointer;color:var(--ok);font-weight:600}
.pair{display:inline-flex;align-items:center;gap:3px}.tip{position:relative;display:inline-flex;align-items:center;flex:none}
.tip .info{display:inline-flex;align-items:center;justify-content:center;width:17px;height:17px;border-radius:50%;border:1px solid var(--line);background:#0d1117;color:var(--dim);font-size:11px;font-weight:700;line-height:1;cursor:help;user-select:none}
.tip:hover .info,.tip:focus-within .info{color:var(--acc);border-color:var(--acc)}
.tip .tipbox{display:none;position:absolute;left:0;bottom:calc(100% + 8px);z-index:40;width:min(320px,75vw);padding:8px 10px;border:1px solid var(--line);border-radius:8px;background:#0d1117;color:var(--text);font-size:12px;line-height:1.4;font-weight:400;text-align:left;text-transform:none;letter-spacing:normal;box-shadow:0 8px 24px rgba(0,0,0,.45);white-space:normal}
.tip:hover .tipbox,.tip:focus-within .tipbox{display:block}
.mapwrap{position:relative;background:#080b14;border:1px solid var(--line);border-radius:10px;overflow:hidden;height:640px}
#mapCanvas{width:100%;height:100%;display:block;cursor:grab;touch-action:none}
.maptool{background:rgba(13,17,23,.86);border:1px solid var(--line);border-radius:8px;padding:8px 10px;font-size:12px}
#mapLegend{position:absolute;top:12px;right:12px;max-height:260px;overflow:auto;min-width:170px}
.legrow{display:flex;align-items:center;gap:7px;padding:4px 6px;border-radius:6px;cursor:pointer;font-size:12px}
.legrow:hover{background:#141b2e}.legrow.off{opacity:.35}.legrow .n{margin-left:auto;color:var(--dim);font-family:var(--mono);font-size:11px}
#mapDetail{position:absolute;left:12px;bottom:12px;width:min(380px,80%);display:none;max-height:55%;overflow:auto;background:rgba(10,14,25,.94);border:1px solid var(--line);border-radius:10px;padding:10px 12px}
#mapDetail .row{padding:2px 0;font-size:12px}
code.path{font-family:var(--mono);font-size:11px;color:#9fb0cf;word-break:break-all}
</style></head><body>
<header><h1>◆ Ultimate Harness — Control Room</h1><span id="live" class="badge ok">connecting…</span><span id="ws" class="muted"></span><span id="ver" class="badge"></span><span id="staleBadge" class="badge bad" style="display:none"></span><button class="btn" id="restartBtn" onclick="restartUh()" title="Restart the dashboard on the uh binary currently installed (picks up a rebuild)">Restart UH</button></header>
<main><nav id="nav"></nav><div id="view">
<section id="overview" class="on"><h2>Overview <span class="muted" style="font-weight:400;font-size:12px">auto-refreshes every 5s · click the tabs on the left</span></h2><div class="cards" id="ovCards"></div>
<div class="sp"></div><div class="card" id="pstackCard"><h3>pstack — poteto-mode rigor</h3><p class="muted">Vendored from <a href="https://github.com/cursor/plugins/tree/main/pstack" target="_blank" rel="noopener">cursor/plugins/pstack</a> (MIT): <b>60 skills · 22 playbooks · 24 principles</b> under <code>vendor/pstack/</code>. Built-in skill <code>poteto-mode</code> is available to agents via <code>load_skill</code>; start non-trivial work with <code>load_skill poteto-mode</code> / ask for “poteto-mode”. It picks a playbook, applies principles (Prove It Works, Fix Root Causes, Subtract Before You Add…), and requires runtime evidence — not “it compiles”.</p><div class="row"><span class="badge ok">built-in skill: poteto-mode</span><span class="badge">playbooks: bug-fix · investigation · feature · perf · hillclimb · shipping · autonomous-run · visual-parity</span></div></div>
<div class="sp"></div><div class="card"><h3>Effective policy</h3><pre id="ovPolicy"></pre></div></section>
<section id="orchestrator">
<h2>Orchestrator <span class="muted" style="font-weight:400;font-size:12px">analyze, design and plan a new project with the director model</span></h2>
<div class="cards">
 <div class="card"><h3>Director model — Orchestrator</h3><div id="orchDirector" class="muted">Loading…</div><p class="muted">Plans and reviews using the selected PC Mind Map targets. Director comes from your hierarchy config (trusted workspace) or user model selection.</p></div>
 <div class="card"><h3>Worker model — Constructor</h3><div id="orchWorker" class="muted">Loading…</div><p class="muted">Executes Constructor plan tasks in isolated worktrees with the worker model, then merges clean results.</p></div>
 <div class="card"><h3>Selected PC targets <button class="btn" style="float:right;padding:2px 8px" onclick="openTab('mindmap')">Open map</button></h3><div id="orchTargets" class="row"></div><p class="muted" id="orchWorkspaceNote"></p></div>
</div><div class="sp"></div>
<div class="card"><h3>Analyze &amp; design</h3>
 <div class="row" style="margin-bottom:8px"><button type="button" class="btn" id="orchPotetoBtn" aria-pressed="false" onclick="toggleOrchPoteto()" title="pstack rigorous mode: pick playbook, apply principles, prove it works against the real artifact">🍥 Poteto mode</button><span class="muted" id="orchPotetoNote">Off — normal Orchestrator</span></div>
 <textarea id="orchInput" rows="4" style="width:100%" placeholder="Describe what you want to analyze, design and build... e.g. Build a small Flask app that tracks reading goals with tests, using my existing notes as reference"></textarea>
 <div class="sp"></div>
 <div class="row"><button class="btn" id="orchChatBtn" onclick="sendOrchChat()">Send to Orchestrator</button><button class="btn pri" id="orchPlanBtn" onclick="generateOrchPlan()">Analyze &amp; Design Plan</button><button class="btn" onclick="resetOrchestrator()">New plan / clear</button><span class="muted" id="orchStatus"></span></div>
</div><div class="sp"></div>
<div class="cards">
 <div class="card" style="grid-column:span 2;min-width:360px"><h3>Conversation</h3><div id="orchChat" class="chatlog"><span class="muted">No messages yet — describe your idea or click Analyze &amp; Design Plan.</span></div></div>
 <div class="card"><h3>Current plan</h3><div id="orchPlanPreview" class="muted">No plan yet.</div><div class="sp"></div><button class="btn pri" onclick="openTab('constructor')">Open Constructor</button></div>
</div>
</section>
<section id="constructor">
<h2>Constructor <span class="muted" style="font-weight:400;font-size:12px">complete the designed plan with the connected models</span></h2>
<div id="constructPromoteBanner" class="badge ok" style="display:none;margin:8px 0"></div>
<div class="cards">
 <div class="card"><h3>Plan</h3><div id="constructPlanMeta" class="muted">No plan yet — design one in Orchestrator.</div></div>
 <div class="card"><h3>Build model</h3><div id="constructRoute" class="muted">Loading…</div><p class="muted" id="constructDestNote"></p></div>
</div><div class="sp"></div>
<div class="card"><h3>Destination &amp; execution</h3>
 <div class="row"><input id="constructPath" style="flex:1;min-width:300px" placeholder="~/uh-constructs/my-project"><select id="constructSandbox" title="Constructor sandbox mode"><option value="">sandbox: auto</option><option value="none">sandbox: none</option><option value="sandbox-exec">sandbox-exec</option><option value="bwrap">bwrap</option><option value="docker">docker</option></select><button class="btn" onclick="resetConstructPath()">Use default path</button><button class="btn pri" id="constructStartBtn" onclick="startConstructor()">Start Construction</button><button class="btn" id="constructResumeBtn" onclick="resumeConstructor()">Resume failed tasks</button><button class="btn" id="constructStopBtn" onclick="stopConstructor()">Stop job</button><button class="btn" id="constructVerifyPromotionBtn" onclick="verifyPromotionFromDashboard()">Verify promotion</button><button class="btn" onclick="loadOrchestrator()">Refresh</button></div>
 <div class="sp"></div><div class="row"><label class="switchrow" style="margin:0"><input type="checkbox" id="constructRequireTests" checked> Require tests before merging (task 1 may set up the project unverified; uncheck to merge unverified)</label><label class="muted">worker max steps <input id="constructWorkerMaxSteps" type="number" min="5" max="100" value="30" style="width:70px"></label></div>
 <p class="muted">Creates a fresh git project at the destination (existing non-empty path is refused). The Constructor <b>Manager</b> runs plan tasks <b>one at a time</b>: it briefs the worker with the Orchestrator plan + director direction + existing files, verifies each task committed changes <b>and passes the detected test command</b> (in the sandboxed worktree), retries no-change/failed/test-failing tasks with manager feedback, and merges verified work before moving on. With Require tests on, task 1 may merge unverified to set up the project, then task 2 requires a real test command or the job stops <code>needs_tests</code>. Conflicts or failed verification after retry keep their worktree for review.</p>
 <div id="constructStatus" class="muted"></div><div class="sp"></div><div id="constructTasks"></div><div class="sp"></div><pre id="constructLog" style="max-height:260px">No job yet.</pre>
</div>
<div class="sp"></div>
<div class="card"><h3>Source folders <span class="muted" style="font-weight:400;font-size:12px">read-only reference repos for analysis plans</span></h3>
 <div class="row"><input id="constructSourcePath" style="flex:1;min-width:300px" placeholder="/abs/path/to/source-repo"><input id="constructSourceName" style="width:160px" placeholder="name (optional)"><button class="btn" onclick="addConstructSource()">Add source folder</button></div>
 <div class="sp"></div><div id="constructSourceList" class="row"><span class="muted">No source folders added.</span></div>
 <p class="muted">Source folders must exist and are mounted read-only at <code>.harness/sources/&lt;name&gt;</code> in each task worktree; they are never committed. Paths inside the destination or harness home are rejected. Under <code>sandbox: none</code> they are symlinked only (not write-protected).</p>
</div>
</section>
<section id="bench">
<h2>Workbench <span class="muted" style="font-weight:400;font-size:12px">checks suggested, approved, run in UH's sandbox, streamed, judged by code</span></h2>
<div class="card"><div class="row"><label class="switchrow" style="margin:0"><input type="checkbox" id="benchEnabled" onchange="toggleBench(this.checked)"> Bench ON/OFF</label><select id="benchPack" onchange="selectBenchPack()" title="bench pack"></select><button class="btn" onclick="deleteBenchPack()">Delete pack</button><button class="btn" onclick="loadBench()">Refresh</button><span id="benchStatus" class="muted"></span></div><p class="muted">A bench pack is untrusted input. Nothing runs without approval; read_only/build can be batch-approved, writes/network need a per-item click with the exact command and cwd. Allowed roots: workspace, ~/uh-constructs, bench.roots. When OFF suggestions are hidden and runs are disabled.</p></div>
<div class="sp"></div>
<div class="card"><h3>Checks <span id="benchPackMeta" class="muted"></span></h3>
<div class="row"><button class="btn" id="benchApproveSafeBtn" onclick="benchApproveSafe()">Approve all safe</button><button class="btn pri" id="benchRunBtn" onclick="benchRunSelected()">Run</button><button class="btn" id="benchStopBtn" onclick="benchStop()" style="display:none">Stop</button><span id="benchRunStatus" class="muted"></span></div>
<div class="sp"></div>
<table><thead><tr><th></th><th>item</th><th>risk</th><th>cwd</th><th>command (click to expand)</th><th>result</th></tr></thead><tbody id="benchItemRows"></tbody></table>
<div id="benchRepairCards"></div></div>
<div class="sp"></div>
<div class="card"><h3>Terminal <span id="benchTermMeta" class="muted"></span></h3><pre id="benchTerminal" style="background:#010409;color:#c9d1d9;font-family:ui-monospace,SFMono-Regular,Menlo,monospace;min-height:220px;max-height:420px;overflow:auto;white-space:pre-wrap">Run a check to stream output.</pre></div>
<div class="sp"></div>
<div class="card"><div class="row"><button class="btn" onclick="benchCopyReport()">Copy report</button><button class="btn" onclick="loadBenchHistory()">History</button><span id="benchReportNote" class="muted"></span></div><div class="sp"></div><div id="benchHistory"></div></div>
<div class="sp"></div>
<div class="card"><h3>Import</h3><div class="row"><input id="benchImportPath" style="flex:1;min-width:240px" placeholder="path to pack .json or spec .md"><button class="btn" onclick="benchImport(true)">Import path</button></div><div class="sp"></div><textarea id="benchImportText" rows="6" style="width:100%" placeholder="or paste pack JSON / markdown with a ```bench block"></textarea><div class="sp"></div><button class="btn pri" onclick="benchImport(false)">Import pasted</button></div>
<div class="sp"></div>
<div class="card"><h3>Suggested <span class="muted">UH-generated packs · never auto-run</span></h3><div id="benchSuggestions" class="muted">No suggestions yet.</div></div>
</section>
<section id="mindmap">
<h2>PC Mind Map <span id="mapOrchBadge" class="badge"><span class="dot"></span>connecting…</span> <span class="muted" id="mapSummary" style="font-weight:400;font-size:12px"></span></h2>
<div class="mapwrap">
 <canvas id="mapCanvas"></canvas>
 <div class="maptool" style="position:absolute;top:12px;left:12px;display:flex;gap:6px;flex-wrap:wrap"><button class="btn" onclick="loadMindMap(true)">Refresh map</button><button class="btn" onclick="resetMapView()">Reset view</button><span class="muted" style="align-self:center">drag = rotate · wheel = zoom · click project = select/deselect</span></div>
 <div class="maptool" id="mapLegend" style="position:absolute;top:12px;right:12px"><span class="muted">Loading domains…</span></div>
 <div class="maptool" id="mapDetail" style="position:absolute;left:12px;bottom:12px;display:none"></div>
</div><div class="sp"></div>
<div class="card"><h3>Selected for Orchestrator <span id="mapSelCount" class="badge">0</span> <button class="btn" style="float:right;padding:2px 8px" onclick="openTab('orchestrator')">Open Orchestrator</button></h3><div id="mapSelected" class="row"><span class="muted">No targets selected — Orchestrator will design a greenfield project.</span></div><p class="muted">Click project nodes on the map to select/deselect what the Orchestrator analyses. Selected nodes get a green ring; the green dot above shows the map is connected to the Orchestrator.</p></div>
</section>
<section id="sandbox">
<h2>Sandbox <span id="sandboxProfileBadge" class="badge"><span class="dot"></span>loading…</span> <span class="muted" style="font-weight:400;font-size:12px">resources, permissions and safe-testing / real-work switches</span></h2>
<div class="cards">
 <div class="card"><h3>Mode presets</h3><div class="row"><button class="btn" onclick="setSandboxPreset('safe')">Safe testing</button><button class="btn pri" onclick="setSandboxPreset('real')">Real work</button><button class="btn" onclick="loadSandbox()">Refresh</button></div><p class="muted" id="sandboxPresetNote">Safe testing = plan profile (read-only) + no network + no build network. Real work = developer profile (trusted) + sandboxed build network, run_command network still off unless toggled.</p></div>
 <div class="card"><h3>Autonomy profile</h3><div class="row"><button class="btn" onclick="setProfile('plan')">plan</button><button class="btn" onclick="setProfile('developer')">developer</button><button class="btn" onclick="setProfile('locked')">locked</button></div><p class="muted">plan = read-only; developer = trusted, auto-edits inside sandbox; locked = ask before mutations. Shared with CLI in this workspace.</p></div>
 <div class="card"><h3>Sandbox backend</h3><div id="sandboxBackend" class="muted">Loading…</div></div>
</div><div class="sp"></div>
<div class="cards">
 <div class="card"><h3>Policy switches</h3><div class="grid2"><label>Sandbox mode<select id="sbMode" onchange="saveSandboxPolicy()"><option>auto</option><option>sandbox-exec</option><option>bwrap</option><option>docker</option><option>none</option></select></label><label>Writable paths (comma)<input id="sbWritable" onchange="saveSandboxPolicy()"></label><label>Docker image<input id="sbImage" onchange="saveSandboxPolicy()"></label></div><div class="sp"></div>
 <label class="switchrow"><input type="checkbox" id="sbNetwork" onchange="saveSandboxPolicy()"> Allow network for run_command / custom tools</label>
 <label class="switchrow"><input type="checkbox" id="sbBuildNetwork" onchange="saveSandboxPolicy()"> Allow network for trusted builds / tests / lint</label>
 <div class="sp"></div><p class="muted" id="sbSaveNote">Changes save directly to this project's .harness/config.json and apply on the next run.</p></div>
 <div class="card"><h3>Connected resources</h3><div id="sandboxResources"><span class="muted">Loading…</span></div><div class="sp"></div><div id="sandboxMcpHooks"></div></div>
</div>
</section>
<section id="trace"><h2>Live Activity / Trace <span id="traceLiveBadge" class="badge"><span class="dot"></span>idle</span> <span class="muted" style="font-weight:400;font-size:12px">auto-refreshing unified stream: Orchestrator, Constructor, worker sessions, workspace sessions</span></h2>
<div class="row"><select id="trSource" onchange="renderLiveEvents()"><option value="">All sources</option><option value="orchestrator">Orchestrator</option><option value="constructor">Constructor</option><option value="worker">Worker sessions</option><option value="workspace">Workspace sessions</option></select><button class="btn" onclick="loadLiveTrace()">Refresh now</button><span class="muted" id="trMeta"></span></div><div class="sp"></div>
<div class="card"><h3>Unified event stream</h3><div id="liveEvents" class="chatlog" style="max-height:520px"><span class="muted">No activity yet. Run uh launch here, chat/plan in Orchestrator, or start a Constructor job.</span></div></div><div class="sp"></div>
<div class="card"><h3>Raw workspace session trace</h3><div class="row"><select id="trSession"></select><button class="btn" onclick="loadTrace()">Inspect session</button></div><div class="sp"></div><pre id="trEvents"></pre></div></section>
<section id="controls"><h2>Switches &amp; Knobs</h2><div class="card" id="teamCard"><h3>Team — who does what</h3><p class="muted">Every connected model is listed. Click a role on a model to give it that job. <b>1 model:</b> click <i>All three</i> on it. <b>2 models:</b> Orchestrator + Manager on one, Worker on the other. <b>3 models:</b> one role each. Orchestrator designs the plan · Manager directs each task · Worker writes the code.</p><div id="teamSummary" class="row"></div><div class="sp"></div><div id="teamModels" class="muted">Loading connected models…</div></div><div class="sp"></div><div class="card"><h3>Autonomy profile — one consent boundary</h3><div class="row"><button class="btn" onclick="setProfile('plan')">plan (read-only)</button><button class="btn" onclick="setProfile('developer')">developer (trust + auto inside sandbox)</button><button class="btn" onclick="setProfile('locked')">locked / untrusted</button></div><p class="muted" id="profNote"></p></div><div class="sp"></div>
<div class="card"><h3>Connection status</h3><div class="row" id="statusChips"><span class="muted">Checking providers and Ollama…</span></div><div class="sp"></div><div class="row"><button class="btn" onclick="refreshStatuses()">Test connections / refresh models</button><span class="muted">Green dot = live connection succeeded (key accepted / Ollama running). Click a status chip to choose that provider.</span></div></div><div class="sp"></div>
<div class="cards"><div class="card"><h3>API keys / secrets — stored outside the project</h3><div id="keyRows"></div><div class="sp"></div><div class="row"><select id="keyProvider"></select><input id="keyValue" type="password" placeholder="paste API key" autocomplete="off"><button class="btn pri" onclick="saveKey()">Save key</button><button class="btn" onclick="probeKeyProvider()">Test connection</button><button class="btn" onclick="removeKey()">Remove stored</button></div><p class="muted" id="keyNote"></p></div>
<div class="card"><h3>Model hierarchy — top model directs local worker agents</h3><div class="grid2"><label>Director provider (grok/claude/gemini/chatgpt)<input id="hDirProvider" onchange="refreshHierarchyModels()" placeholder="grok"></label><label>Director model (connected models)<select id="hDirModelSelect" onchange="el('hDirModel').value=this.value"></select><input type="hidden" id="hDirModel"></label><label>Worker provider (local)<input id="hWorkerProvider" onchange="refreshHierarchyModels()" placeholder="ollama"></label><label>Worker model (connected models)<select id="hWorkerModelSelect" onchange="el('hWorkerModel').value=this.value"></select><input type="hidden" id="hWorkerModel"></label></div><div class="sp"></div><div class="row"><button class="btn pri" onclick="saveHierarchy()">Save hierarchy</button><span class="muted">Trusted project config; director plans/reviews; delegate &amp; campaign default to worker.</span></div><p class="muted" id="hierarchyNote"></p></div></div>
<div class="card"><h3>Model roster &amp; Constructor routing</h3><p class="muted">Add as many models as you want — local Ollama or any API provider with a stored key (see API keys above). Pick the provider, then the model. Then choose which model does each kind of Constructor task.</p><table class="tbl" id="rosterTbl"><thead><tr><th>name</th><th>provider</th><th>model</th><th></th></tr></thead><tbody id="rosterBody"></tbody></table><datalist id="rosterProviders"></datalist><div class="sp"></div><div class="row"><button class="btn" onclick="addRosterRow()">+ Add model</button></div><div class="sp"></div><div class="grid2" id="routeGrid"></div><div class="sp"></div><div class="row"><button class="btn pri" onclick="saveRoster()">Save roster &amp; routing</button><span class="muted" id="rosterNote"></span></div></div>
<div class="cards"><div class="card"><h3>Model / provider (user selection)</h3><div class="grid2"><label>Provider<select id="mProvider" onchange="onProviderChange()"></select></label><label>Model (pick from available)<select id="mModelSelect" onchange="pickModel(this.value)"><option value="">Auto-detect (choose after testing a provider)</option></select><input type="hidden" id="mModel"></label><label>Base URL override<input id="mUrl" placeholder="profile default"></label></div><div class="sp"></div><div id="mStatus" class="muted">Select a provider to test connection and load available models.</div><div class="sp"></div><div class="row" id="mModels"></div><div class="sp"></div><div class="row"><button class="btn" onclick="probeSelectedProvider(true)">Test connection / refresh models</button><button class="btn pri" onclick="saveModel()">Save user model</button><button class="btn" onclick="resetModel()">Reset selection</button></div></div>
<div class="card"><h3>Project config (.harness/config.json)</h3><div class="grid2"><label>provider<input id="cProvider"></label><label>model<input id="cModel"></label><label>base_url<input id="cBaseUrl"></label><label>approval<select id="cApproval"><option>ask</option><option>auto</option><option>read-only</option></select></label><label>max_steps<input id="cMaxSteps" type="number"></label><label>max_context_chars<input id="cMaxCtx" type="number"></label><label>context_tokens<input id="cCtxTok" type="number"></label><label>max_output_tokens<input id="cMaxOut" type="number"></label><label>max_retries<input id="cRetries" type="number"></label><label>temperature<input id="cTemp" type="number" step="0.05"></label><label>timeout_secs<input id="cTimeout" type="number"></label><label>retention_days<input id="cRetention" type="number"></label><label>forced_final<select id="cForced"><option value="true">true</option><option value="false">false</option></select></label><label>auto_learn<select id="cLearn"><option value="true">true</option><option value="false">false</option></select></label><label>stream<select id="cStream"><option value="false">false</option><option value="true">true</option></select></label></div><div class="sp"></div><div class="row"><button class="btn pri" onclick="saveConfig()">Save config</button><span class="muted">Untrusted/locked workspace ignores provider/model/roles/loop/sandbox config — use profile developer.</span></div></div>
<div class="card"><h3>Sandbox policy</h3><div class="grid2"><label>mode<select id="sMode"><option>auto</option><option>none</option><option>sandbox-exec</option><option>bwrap</option><option>docker</option></select></label><label>network (run_command / custom)<select id="sNet"><option value="false">denied</option><option value="true">allowed</option></select></label><label>build_network (trusted build/test/lint)<select id="sBuildNet"><option value="true">allowed</option><option value="false">denied</option></select></label><label>writable (comma separated)<input id="sWritable"></label><label>docker image<input id="sImage"></label></div><p class="muted" id="sbAvail"></p></div></div>
<div class="sp"></div><div class="card"><h3>Raw capabilities</h3><button class="btn" onclick="loadCaps()">Refresh</button><pre id="capsJson"></pre></div></section>
<section id="selfimprove"><h2>Self-improve — UH researches and upgrades itself</h2><p class="muted">Every day UH searches GitHub, Hacker News and the official MCP registry for agent harnesses and AI tools, compares them with what it can do, records the gaps and the tools that address them in its Mind (scored by the Attractor), and proposes improvements. Improvements are built on a copy of UH's own code, installed only after the full test suite, clippy and a release build pass, and can be rolled back with one click. UH's safety files are off-limits to it. Self-improvements also document themselves: each build updates CHANGELOG.md, README.md and/or docs/ as part of the change.</p><div class="sp"></div><div id="selfBody" class="muted">Loading…</div></section>
<section id="builds"><h2>Builds — everything UH made, ready to use</h2><p class="muted">Every project the Constructor finishes lands here: what it does, when it runs, and buttons to run it now, turn its schedule on or off, update it or delete it. Projects UH built earlier in ~/uh-constructs are listed too.</p><div class="row"><button class="btn" onclick="loadBuilds()">Refresh</button><span id="buildsStatus" class="muted"></span></div><div class="sp"></div><div id="buildList"></div></section>
<section id="skilltree"><h2>Skill Tree <span class="muted" style="font-weight:400;font-size:12px">Rust skill foundry · standalone crates · carousel-disk encyclopedia</span></h2>
<div class="card"><div class="row"><button class="btn pri" id="skilltreeTickBtn" onclick="skilltreeTick()" title="Scaffold the next standalone Rust crate, then have UH in poteto-mode implement and verify it">Run tick + build (poteto)</button><button class="btn" id="skilltreeRenderBtn" onclick="skilltreeRender()">Render UI</button><button class="btn" onclick="loadSkillTree()">Refresh</button><a class="btn" id="skilltreeOpenLink" href="#" target="_blank" rel="noopener">Open in new tab</a><span class="muted" id="skilltreeStatus"></span></div>
<p class="muted" id="skilltreeInfo">Loading Rust Skill Tree status…</p>
<pre id="skilltreeOut" style="display:none;white-space:pre-wrap;max-height:180px;overflow:auto"></pre></div>
<div class="sp"></div>
<div class="card" style="padding:0;overflow:hidden"><iframe id="skilltreeFrame" title="Rust Skill Tree visual encyclopedia" style="display:block;width:100%;height:920px;border:0;background:#080a12"></iframe></div>
</section>
<section id="sites"><h2>Sites — sign in once, every tool callable</h2><p class="muted">Hosted MCP servers (Suno, GitHub, Notion, Replit, Figma, Meta Ads, TikTok, or any MCP URL). Sign in once with OAuth; UH keeps the token in your Keychain and refreshes it. Agents, Constructor workers and the programs they build (<code>uh site call &lt;site&gt; &lt;tool&gt; '&lt;json&gt;'</code>) can then use the site's tools.</p><div class="cards"><div class="card"><h3>One-click sites</h3><div id="sitePresets"></div><div class="sp"></div><h3>Any MCP URL</h3><div class="row"><input id="siteName" placeholder="name (e.g. mysite)" style="width:9em"><input id="siteUrl" placeholder="https://example.com/mcp" style="flex:1"><select id="siteAuth"><option value="oauth">OAuth sign-in</option><option value="token">API token</option><option value="none">no auth</option></select><input id="siteTokenEnv" placeholder="TOKEN_ENV (token only)" style="width:11em"><button class="btn" onclick="siteAddUrl()">Add</button></div></div></div><div class="sp"></div><div id="siteList"></div></section>
<section id="connections"><h2>Connections — MCP client, hooks, skills, plays</h2><div class="cards"><div class="card"><h3>MCP client servers (.harness/mcp_servers.json)</h3><div id="mcpPresets"></div><div class="sp"></div><div id="mcpList"></div><p class="muted" id="mcpNote"></p><p class="muted">Adopted tool sources (sandboxed, probation/adopted only):</p><div id="adoptedList"></div></div><div class="card"><h3>Hooks (.harness/hooks.json)</h3><div id="hooksList"></div><p class="muted" id="hookNote"></p></div></div><div class="sp"></div><div class="card"><h3>MCP server surfaces (what other agents can call on `uh mcp`)</h3><pre id="surfaces"></pre></div><div class="sp"></div><div class="card"><h3>Skills &amp; plays</h3><div id="skillsPlays"></div></div></section>
<section id="campaigns"><h2>Campaigns / Task Board</h2><div class="card"><div class="row"><button class="btn" onclick="loadTasks()">Refresh</button><span class="muted">Merge gate requires done task + clean parent outside .harness; conflicts abort and keep parent intact.</span></div><div class="sp"></div><table><thead><tr><th>id</th><th>status</th><th>title</th><th>role</th><th>worktree / note</th><th>actions</th></tr></thead><tbody id="taskRows"></tbody></table></div></section>
<section id="memory"><h2>Memory &amp; Learned Skills</h2><div class="cards"><div class="card"><h3>Add fact</h3><div class="grid2"><label>text<input id="memText"></label><label>tags (comma)<input id="memTags"></label></div><div class="sp"></div><div class="row"><button class="btn pri" onclick="memAction('add')">Remember</button><button class="btn" onclick="memAction('compact')">Compact duplicates</button><button class="btn" onclick="learnLatest()">Learn latest session</button></div></div><div class="card"><h3>Retention (gc)</h3><div class="grid2"><label>days<input id="gcDays" type="number" value="30"></label><label>dry_run<select id="gcDry"><option value="true">true</option><option value="false">false</option></select></label></div><div class="sp"></div><button class="btn" onclick="gcRun()">Preview / apply gc</button><pre id="gcOut"></pre></div></div><div class="sp"></div><div class="card"><h3>Facts</h3><table><thead><tr><th>id</th><th>fact</th><th>tags</th><th></th></tr></thead><tbody id="factRows"></tbody></table></div><div class="sp"></div><div class="card"><h3>Skills</h3><div id="skillList"></div></div><div class="sp"></div><div class="card"><h3>Mind</h3><div id="mindStats" class="muted">Loading…</div><div class="sp"></div><table><thead><tr><th>gap</th><th>key</th><th>demand</th><th>occurrences</th><th>project</th></tr></thead><tbody id="mindGapRows"></tbody></table><div class="sp"></div><div class="row" id="mindSwitches"><label style="display:inline-flex;align-items:center;gap:6px;margin-right:12px"><input type="checkbox" id="mswEnabled" onchange="saveMindSwitch()"> Mind on</label><label style="display:inline-flex;align-items:center;gap:6px;margin-right:12px"><input type="checkbox" id="mswInject" onchange="saveMindSwitch()"> Use mind in prompts</label><label style="display:inline-flex;align-items:center;gap:6px;margin-right:12px"><input type="checkbox" id="mswGaps" onchange="saveMindSwitch()"> Capture gaps</label><label style="display:inline-flex;align-items:center;gap:6px;margin-right:12px"><input type="checkbox" id="mswScout" onchange="saveMindSwitch()"> Scout live runs</label><label style="display:inline-flex;align-items:center;gap:6px;margin-right:12px"><input type="checkbox" id="mswAttractor" onchange="saveMindSwitch()"> Attractor live runs</label><span class="muted" id="mswNote"></span></div><div class="sp"></div><div class="row"><button class="btn" onclick="runScoutDryRun()">Run scout (dry run)</button><button class="btn pri" id="scoutLiveBtn" onclick="runScoutLive()">Run scout</button><span id="scoutRunStatus" class="muted">Scout idle</span></div><div class="sp"></div>
<h3>Attractor</h3>
<div class="row"><button class="btn" onclick="runAttractor(true)">Run attractor (dry run)</button><button class="btn pri" onclick="runAttractor(false)">Run attractor</button><span id="attractorRunStatus" class="muted">Attractor idle</span></div>
<div class="sp"></div>
<table><thead><tr><th>name</th><th>status</th><th>pull (demand/novelty vs overlap/risk)</th><th>eligible</th><th>top gap</th><th>source</th><th></th></tr></thead><tbody id="mindCandidateRows"></tbody></table>
<div class="sp"></div>
<div class="row" style="align-items:center"><b>Proposed edges</b><span class="tip" tabindex="0"><span class="info" role="note" aria-label="Info">i</span><span class="tipbox">These are proposed links in UH's Mind knowledge graph — not commands, approvals, builds or trades. Scored links come from the Attractor (basis + score). Unscored research links are bulk Candidate→Gap/Theme links created by self-improve research. Confirm accepts a link as meaningful (full weight in pull scoring); Reject marks it noise/duplicate and stops that pair from being proposed again.</span></span><span id="attractorEdgeStats" class="muted"></span></div>
<p class="muted" style="margin:4px 0 8px;line-height:1.5">These are <b>Mind graph links</b>, not actions. <b>Confirm</b> = “this relationship is meaningful”; <b>Reject</b> = “noise/duplicate, stop proposing this pair”. <b>Scored</b> links come from the Attractor (basis + score). <b>Unscored research links</b> are bulk Candidate→Gap/Theme links from self-improve research and are hidden in the collapsed section below so they don't drown out real proposals.</p>
<div class="row"><button class="btn" onclick="bulkEdges('reject-unscored')">Reject unscored research links (<span id="unscoredEdgeCount">0</span>)</button><button class="btn" onclick="bulkEdges('reject')">Reject all proposed edges</button><span class="muted">Graph cleanup only — nothing runs, builds, installs or trades.</span></div>
<div class="sp"></div>
<table><thead><tr><th>from</th><th>kind / meaning</th><th>to</th><th>basis</th><th>score</th><th>conf.</th><th>created</th><th></th></tr></thead><tbody id="attractorEdgeRows"></tbody></table>
<details id="unscoredEdgesWrap" style="margin-top:10px"><summary><b>Unscored research links (<span id="unscoredEdgesCount">0</span>)</b> <span class="muted">— grouped by target gap/theme; click to review, or reject the whole group</span></summary><div id="unscoredEdgeGroups" style="margin-top:6px"></div></details>
<div class="sp"></div><h3>Lifecycle</h3>
<div id="lifecycleFunnel" class="muted">No adopted tools yet.</div>
<div class="sp"></div>
<table><thead><tr><th>tool</th><th>status</th><th>calls ok/total</th><th>sessions</th><th>recurrences</th><th>preview</th><th>actions</th></tr></thead><tbody id="lifecycleRows"></tbody></table>
<div class="row"><button class="btn" onclick="loadLifecycle()">Refresh lifecycle</button><button class="btn" onclick="lifecycleDecideAll(false)">Preview all decisions</button><button class="btn pri" onclick="lifecycleDecideAll(true)">Apply auto decisions</button><span id="lifecycleStatus" class="muted"></span></div>
</div></section>
<section id="diag"><h2>Diagnostics — Eval, update, raw overview</h2><div class="cards"><div class="card"><h3>Offline eval (uh eval core, 27 scenarios)</h3><div class="row"><button class="btn pri" onclick="runEval()">Run eval</button><button class="btn" onclick="loadEval()">Load saved</button></div><pre id="evalOut"></pre></div><div class="card"><h3>Update check</h3><div class="row"><button class="btn" onclick="checkUpdate()">Check GitHub release</button></div><pre id="updOut"></pre></div></div><div class="sp"></div><div class="card"><h3>Overview JSON</h3><pre id="rawOverview"></pre></div></section>
</div></main><div id="toast"></div>
<script>
const TOKEN=new URLSearchParams(location.search).get('token')||'';
if(TOKEN){try{localStorage.setItem('uh_token',TOKEN)}catch(e){}history.replaceState(null,'',location.pathname);}
const TABS=[['overview','Overview'],['orchestrator','Orchestrator'],['constructor','Constructor'],['builds','Builds'],['skilltree','Skill Tree'],['selfimprove','Self-improve'],['bench','Workbench'],['sites','Sites'],['mindmap','PC Mind Map'],['sandbox','Sandbox'],['trace','Live Trace'],['controls','Model Control'],['connections','Connections'],['campaigns','Campaigns'],['memory','Memory & Skills'],['diag','Diagnostics']];
let lastOverview=null;
function toast(m){const t=document.getElementById('toast');t.textContent=m;t.style.display='block';setTimeout(()=>t.style.display='none',3500)}
async function restartUh(){if(!confirm('Restart UH on the installed binary? Running Workbench runs are cut off.'))return;const b=el('restartBtn');b.disabled=true;b.textContent='Restarting…';try{await api('/api/restart',{method:'POST'})}catch(e){toast('Restart refused: '+e.message);b.disabled=false;b.textContent='Restart UH';return}const t0=Date.now();await new Promise(r=>setTimeout(r,1200));while(Date.now()-t0<60000){try{const o=await api('/api/overview');toast('UH restarted · v'+o.version+' — reloading page');setTimeout(()=>{location.href=location.pathname+'?token='+encodeURIComponent(TOKEN)+location.hash},600);return}catch(_){await new Promise(r=>setTimeout(r,700))}}b.disabled=false;b.textContent='Restart UH';toast('UH did not come back within 60s — check the terminal')}
async function api(path,opt){opt=opt||{};const h=Object.assign({'X-UH-Token':TOKEN},opt.headers||{});if(opt.body&&typeof opt.body!=='string'){opt.body=JSON.stringify(opt.body);h['Content-Type']='application/json'}const r=await fetch(path,{method:opt.method||'GET',headers:h,body:opt.body});if(!r.ok){let e='HTTP '+r.status;try{const j=await r.json();e=j.error||e}catch(_){}throw new Error(e)}return r.json()}
function el(id){return document.getElementById(id)}
function kv(k,v,cls){return `<div class="kv"><span>${k}</span><span class="${cls||''}">${v}</span></div>`}
function esc(s){return String(s==null?'':s).replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]))}
function infoTip(text){return `<span class="tip" tabindex="0"><span class="info" role="note" aria-label="Info">i</span><span class="tipbox">${esc(text)}</span></span>`}
function setupNav(){el('nav').innerHTML=TABS.map(([id,label],i)=>`<button data-tab="${id}" class="${i==0?'on':''}" onclick="showTab('${id}',this)">${label}</button>`).join('')}
function openTab(id){const b=document.querySelector('#nav button[data-tab="'+id+'"]');if(b)showTab(id,b);}
function showTab(id,btn){document.querySelectorAll('#view > section').forEach(s=>s.classList.toggle('on',s.id===id));document.querySelectorAll('#nav button').forEach(b=>b.classList.toggle('on',b===btn));if(id==='overview')loadOverview();if(id==='orchestrator'||id==='constructor')loadOrchestrator();if(id==='mindmap')loadMindMap(false);if(id==='sandbox')loadSandbox();if(id==='trace'){loadLiveTrace();loadTrace();ensureTracePoll()}if(id==='controls'){loadControlForms();loadCaps()}if(id==='connections')loadConnections();if(id==='sites')loadSites();if(id==='builds')loadBuilds();if(id==='skilltree')loadSkillTree();if(id==='selfimprove')loadSelf();if(id==='campaigns')loadTasks();if(id==='bench')loadBench();if(id==='memory')loadMemory();if(id==='diag'){el('rawOverview').textContent=JSON.stringify(lastOverview,null,2)}}
async function loadOverview(){try{const o=await api('/api/overview');lastOverview=o;el('ws').textContent=o.workspace;el('ver').textContent='v'+o.version;const sbadge=el('staleBadge');if(sbadge){if(o.stale_warning){sbadge.textContent=o.stale_warning;sbadge.style.display='inline-block'}else{sbadge.style.display='none';sbadge.textContent=''}}el('live').textContent='live · '+new Date().toLocaleTimeString();const m=o.model||{};const sb=o.sandbox||{};const c=o.counts||{};
el('ovCards').innerHTML=`
<div class="card"><h3>Autonomy</h3>${kv('profile',`<span class="badge ${o.profile==='developer'?'ok':o.profile==='plan'?'warn':'bad'}">${o.profile}</span>`)}${kv('trusted',o.trusted)}${kv('approval',o.approval_mode)}${kv('auto-edits',o.auto_edits?'<span class="ok">on</span>':'off')}${kv('hooks',o.trusted?'enabled':'skipped')}</div>
<div class="card"><h3>Model / endpoint</h3>${m.error?kv('error',esc(m.error),'bad'):kv('provider',esc(m.provider_name||m.provider)+` <span class="muted">(${esc(m.provider_source)})</span>`)+kv('model',esc(m.model||'(auto-detect)')+` <span class="muted">(${esc(m.model_source)})</span>`)+kv('endpoint',esc(m.base_url||'')+` <span class="muted">(${esc(m.base_url_source)})</span>`)+kv('context window',(m.context_tokens||0)+' tokens')+kv('hierarchy','director='+esc((o.hierarchy||{}).director||'(inherit)')+' · worker='+esc((o.hierarchy||{}).worker||'(inherit)'))+kv('API keys',Object.entries(o.api_keys||{}).map(([k,v])=>`${k}: ${v?'set':'unset'}`).join(' · '))}</div>
<div class="card"><h3>Sandbox</h3>${sb.error?kv('error',esc(sb.error),'bad'):kv('active',esc(sb.active))+kv('network (run_command/custom)',sb.network?'allowed':'denied')+kv('build network (trusted)',sb.build_network?'allowed':'denied')+kv('availability',esc(sb.availability||''))}</div>
<div class="card"><h3>Code Map</h3>${(o.codemap&&o.codemap.indexed)?kv('files',o.codemap.files)+kv('symbols',o.codemap.symbols)+kv('references',o.codemap.refs)+kv('verified edges',Math.round((o.codemap.verified_share||0)*100)+'%')+kv('indexed',esc(o.codemap.indexed_at||''))+kv('stale',o.codemap.stale?'<span class="warn">yes — rebuild or sync</span>':'fresh')+kv('indexers',esc(JSON.stringify(o.codemap.indexers||{}))):kv('indexed',o.codemap&&o.codemap.enabled===false?'disabled':'not yet')}<button class="btn" onclick="codemapRebuild()">Rebuild</button></div>
<div class="card"><h3>Project / counts</h3>${kv('facts',c.facts)}${kv('skills',`${c.skills} (${c.learned_skills} learned)`)}${kv('MCP client servers',c.mcp_client_servers+(c.mcp_client_error?` <span class="bad">(${esc(c.mcp_client_error)})</span>`:''))}${kv('hooks',c.hooks+(c.hooks_error?` <span class="bad">(${esc(c.hooks_error)})</span>`:''))}${kv('tasks',`${c.tasks} ${JSON.stringify(c.task_statuses||{})}`)}${kv('sessions',c.sessions)}${kv('git',`${o.git.branch||'?'} · ${o.git.dirty_files==null?'?':o.git.dirty_files} dirty`)}</div>
<div class="card"><h3>Latest session</h3>${o.latest_session?kv('id',esc(o.latest_session.id))+kv('messages',o.latest_session.messages)+kv('model',esc(o.latest_session.model))+kv('tokens',o.latest_session.tokens||0)+(o.latest_session.cost!=null?kv('cost','$'+Number(o.latest_session.cost).toFixed(6)):''):'<span class="muted">No sessions yet</span>'}</div>`;
el('ovPolicy').textContent=JSON.stringify({effective_config:o.effective_config,counts:c,git:o.git},null,2);el('rawOverview').textContent=JSON.stringify(o,null,2)}catch(e){el('live').textContent='offline';el('live').className='badge bad';toast('Overview: '+e.message)}}
async function codemapRebuild(){try{const r=await api('/api/codemap/rebuild',{method:'POST',body:{}});const rep=r.report||{};toast('Code Map rebuilt: '+(rep.files||0)+' file(s), '+(rep.symbols||0)+' symbol(s), '+Math.round((rep.verified_share||0)*100)+'% verified');loadOverview();if(typeof loadMindMap==='function'&&el('mindmap')&&el('mindmap').classList.contains('on'))loadMindMap(true)}catch(e){toast('Code Map: '+e.message)}}
async function loadTrace(){try{const q=el('trSession').value;const t=await api('/api/trace'+(q?'?session='+encodeURIComponent(q):''));el('trSession').innerHTML='<option value="latest">latest</option>'+t.sessions.map(s=>`<option value="${esc(s.id)}" ${s.id===t.session?'selected':''}>${esc(s.id)} (${s.messages} msg, ${s.total_tokens||0} tok)</option>`).join('');el('trEvents').textContent=(t.events||[]).map(e=>JSON.stringify(e)).join('\n')||'No events yet.'}catch(e){toast('Trace: '+e.message)}}
async function loadControlForms(){try{const c=await api('/api/config');const cfg=c.config;el('cProvider').value=cfg.provider||'';el('cModel').value=cfg.model||'';el('cBaseUrl').value=cfg.base_url||'';el('cApproval').value=cfg.approval||'ask';el('cMaxSteps').value=cfg.max_steps;el('cMaxCtx').value=cfg.max_context_chars;el('cCtxTok').value=cfg.context_tokens;el('cMaxOut').value=cfg.max_output_tokens;el('cRetries').value=cfg.max_retries;el('cTemp').value=cfg.temperature;el('cTimeout').value=cfg.timeout_secs;el('cRetention').value=cfg.retention_days;el('cForced').value=String(cfg.forced_final);el('cLearn').value=String(cfg.auto_learn);el('cStream').value=String(cfg.stream);const sb=cfg.sandbox||{};el('sMode').value=sb.mode||'auto';el('sNet').value=String(!!sb.network);el('sBuildNet').value=String(sb.build_network!==false);el('sWritable').value=(sb.writable||['.']).join(',');el('sImage').value=sb.image||'ubuntu:24.04';el('profNote').textContent=`profile=${c.profile}, trusted=${c.trusted}. locked ignores project config; developer enables project config/hooks/plays/tools/roles + auto edits inside sandbox.`;const p=await api('/api/providers');el('mProvider').innerHTML='<option value="">(none / infer)</option>'+p.profiles.map(x=>`<option value="${esc(x.id)}" ${p.selection.provider===x.id?'selected':''}>${esc(x.id)} — ${esc(x.name)}${x.env_key_set?' ✓key':''}</option>`).join('');const selProv=p.selection.provider||'';const firstKey=p.profiles.find(x=>x.env_key_set);el('mProvider').value=selProv||(firstKey&&firstKey.id)||'ollama';el('mModel').value=p.selection.model||'';el('mUrl').value=p.selection.base_url||'';el('mModelSelect').innerHTML='<option value="">Auto-detect (choose after testing a provider)</option>';const h=cfg.hierarchy||{};const hd=h.director||{};const hw=h.worker||{};const selP=p.selection.provider||'';const selM=p.selection.model||'';const selProf=p.profiles.find(x=>x.id===selP);let dirProv=hd.provider||'',dirModel=hd.model||'',wrkProv=hw.provider||'',wrkModel=hw.model||'',prefilled=false;if(selP){if(selProf&&selProf.local){if(!wrkProv){wrkProv=selP;wrkModel=selM;prefilled=true}}else if(!dirProv){dirProv=selP;dirModel=selM;prefilled=true}}el('hDirProvider').value=dirProv;el('hDirModel').value=dirModel;el('hWorkerProvider').value=wrkProv;el('hWorkerModel').value=wrkModel;el('hierarchyNote').textContent='Effective: director='+(hd.provider?hd.provider+':'+(hd.model||'auto'):'(inherit)')+' · worker='+(hw.provider?hw.provider+':'+(hw.model||'auto'):'(inherit)')+(prefilled?' · prefilled from selected model — click Save hierarchy to apply':'')+(c.trusted?'':' (locked/untrusted: ignored until uh trust)');loadKeys().then(()=>refreshStatuses());probeSelectedProvider(false);refreshHierarchyModels();el('sbAvail').textContent='Backends: '+(lastOverview&&lastOverview.sandbox&&lastOverview.sandbox.availability||'');loadRoster(cfg);if(!window._teamLoading){window._teamLoading=1;loadTeam().finally(()=>{window._teamLoading=0})}}catch(e){toast('Model Control: '+e.message)}}
const ROUTE_KINDS=[['setup','Setup / scaffolding'],['code','Coding'],['analyze','Analyze (report only)'],['test','Tests'],['docs','Docs'],['default','Anything else']];
let rosterProviderList=[];let rosterSeq=0;
function rosterRowHtml(n,r){r=r||{};const id='rm'+(++rosterSeq);const prov=r.provider||'';const opts='<option value="">choose…</option>'+rosterProviderList.map(p=>`<option value="${esc(p.id)}" ${p.id===prov?'selected':''}>${esc(p.name)}${p.local?'':(p.env_key_set?' ✓key':' — no key')}</option>`).join('')+(prov&&!rosterProviderList.some(p=>p.id===prov)?`<option value="${esc(prov)}" selected>${esc(prov)}</option>`:'');return `<tr data-url="${esc(r.base_url||'')}" data-key="${esc(r.api_key_env||'')}"><td><input class="rName" value="${esc(n||'')}" placeholder="e.g. coder"></td><td><select class="rProv" onchange="rosterLoadModels(this.closest('tr'))">${opts}</select></td><td><input class="rModel" list="${id}" value="${esc(r.model||'')}" placeholder="pick or type a model"><datalist id="${id}"></datalist> <span class="muted rStat"></span></td><td><button class="btn" onclick="this.closest('tr').remove();renderRouteGrid()">✕</button></td></tr>`}
async function rosterLoadModels(tr){const prov=tr.querySelector('.rProv').value;const dl=tr.querySelector('datalist');const st=tr.querySelector('.rStat');dl.innerHTML='';if(!prov){st.textContent='';return}st.textContent='loading…';try{const r=await api('/api/models?provider='+encodeURIComponent(prov)+(tr.dataset.url?'&base_url='+encodeURIComponent(tr.dataset.url):''));const ms=(r.models||[]).map(m=>typeof m==='string'?m:(m.id||m.name||'')).filter(Boolean);dl.innerHTML=ms.map(m=>`<option value="${esc(m)}">`).join('');st.textContent=r.connected?ms.length+' models':(r.message||'not connected');const inp=tr.querySelector('.rModel');if(!inp.value&&ms.length)inp.placeholder=ms[0]}catch(e){st.textContent='not connected — '+e.message}}
function addRosterRow(){el('rosterBody').insertAdjacentHTML('beforeend',rosterRowHtml('',{}))}
function rosterNames(){return [...el('rosterBody').querySelectorAll('tr')].map(tr=>tr.querySelector('.rName').value.trim().toLowerCase()).filter(Boolean)}
let rosterRoutes={},rosterEscalate='';
function renderRouteGrid(){const names=['worker',...rosterNames().filter(n=>n!=='worker')];const opt=(sel)=>'<option value="">(hierarchy worker)</option>'+names.filter(n=>n!=='worker').map(n=>`<option value="${esc(n)}" ${sel===n?'selected':''}>${esc(n)}</option>`).join('');el('routeGrid').innerHTML=ROUTE_KINDS.map(([k,l])=>`<label>${esc(l)}<select class="rRoute" data-kind="${k}">${opt(rosterRoutes[k]||'')}</select></label>`).join('')+`<label>Retry failed tasks on (escalation)<select id="rEscalate"><option value="">(off — retry same model)</option>${names.filter(n=>n!=='worker').map(n=>`<option value="${esc(n)}" ${rosterEscalate===n?'selected':''}>${esc(n)}</option>`).join('')}</select></label>`}
async function loadRoster(cfg){try{const p=await api('/api/providers');rosterProviderList=p.profiles||[]}catch(_){}const roles=cfg.roles||{};el('rosterBody').innerHTML=Object.keys(roles).sort().map(n=>rosterRowHtml(n,roles[n])).join('');el('rosterBody').querySelectorAll('tr').forEach(tr=>rosterLoadModels(tr));const con=cfg.constructor||{};rosterRoutes=con.routes||{};rosterEscalate=con.escalate_role||'';renderRouteGrid();el('rosterBody').oninput=()=>{const keep={};document.querySelectorAll('.rRoute').forEach(s=>{if(s.value)keep[s.dataset.kind]=s.value});rosterRoutes=keep;const e=el('rEscalate');rosterEscalate=e?e.value:rosterEscalate;renderRouteGrid()}}
async function saveRoster(){const roles={};for(const tr of el('rosterBody').querySelectorAll('tr')){const n=tr.querySelector('.rName').value.trim().toLowerCase();if(!n)continue;if(['director','worker','scout','manager'].includes(n)){toast('Role name `'+n+'` is reserved — use the hierarchy card for it');return}const prov=tr.querySelector('.rProv').value.trim(),model=tr.querySelector('.rModel').value.trim();if(!prov||!model){toast('`'+n+'`: pick a provider and a model');return}roles[n]={provider:prov,model,base_url:tr.dataset.url||'',api_key_env:tr.dataset.key||''}}const routes={};document.querySelectorAll('.rRoute').forEach(s=>{if(s.value)routes[s.dataset.kind]=s.value});const escalate_role=(el('rEscalate')||{}).value||'';try{const r=await api('/api/config',{method:'POST',body:{roles,constructor:{routes,escalate_role}}});const rt=(r.config.constructor||{}).routes||{};el('rosterNote').textContent='Saved '+Object.keys(roles).length+' model(s). Routes: '+(Object.keys(rt).map(k=>k+'→'+rt[k]).join(', ')||'none (all tasks use worker)')+(escalate_role?' · retries → '+escalate_role:'');toast('Roster saved')}catch(e){toast(e.message)}}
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
let sitePoll=null;
let buildsPoll=null,buildsCache=[];
function buildCard(b){if(b.is_self)return `<div class="card"><h3>${esc(b.name)} <span class="badge">UH's own code</span></h3><div>${esc(b.summary||'')}</div><div class="sp"></div><div class="muted">${esc(b.dest)}</div><div class="sp"></div><div class="row"><button class="btn pri" onclick="showTab('selfimprove',document.querySelector('#nav button[data-tab=selfimprove]'))">Open Self-improve (verify, install, roll back)</button><button class="btn" onclick="buildUpdate('${esc(b.id)}')">Update / modify</button><button class="btn" onclick="buildOpen('${esc(b.id)}')">Open folder</button></div></div><div class="sp"></div>`;const sch=b.schedule;const runs=b.runs||[];const running=runs.some(r=>r.status==='running');
const sp=(sch&&sch.spec)||{freq:'daily',hour:9,minute:0,weekday:1,day:1};const h12=((sp.hour%12)||12),ampm=sp.hour>=12?'PM':'AM';const bid=esc(b.id);
const opt=(v,l,cur)=>`<option value="${v}" ${String(v)===String(cur)?'selected':''}>${l}</option>`;
const editor=`<span class="row" style="gap:6px;flex-wrap:wrap"><select id="sf_${bid}" onchange="schedToggle('${bid}')">${[['daily','Every day'],['every2','Every other day'],['every3','Every 3 days'],['weekly','Once a week'],['monthly','Once a month']].map(([v,l])=>opt(v,l,sp.freq)).join('')}</select><select id="sw_${bid}" style="display:${sp.freq==='weekly'?'':'none'}">${['Sunday','Monday','Tuesday','Wednesday','Thursday','Friday','Saturday'].map((l,i)=>opt(i,l,sp.weekday)).join('')}</select><select id="sd_${bid}" style="display:${sp.freq==='monthly'?'':'none'}">${Array.from({length:31},(_,i)=>opt(i+1,'day '+(i+1),sp.day)).join('')}</select> at <select id="sh_${bid}">${Array.from({length:12},(_,i)=>opt(i+1,i+1,h12)).join('')}</select>:<select id="sm_${bid}">${Array.from({length:12},(_,i)=>opt(i*5,String(i*5).padStart(2,'0'),sp.minute-(sp.minute%5))).join('')}</select><select id="sa_${bid}">${opt('AM','AM',ampm)}${opt('PM','PM',ampm)}</select><button class="btn" onclick="schedSave('${bid}')">${sch?'Save time':'Create schedule'}</button></span>`;
const schLine=`<div class="kv"><span><b>When it runs:</b> ${sch?esc(sch.when):'<span class="muted">only when you click Run now</span>'}</span>${sch?`<span>${sch.loaded?'<span class="badge ok">schedule on</span>':sch.installed?'<span class="badge warn">installed, not loaded</span>':'<span class="badge">schedule off</span>'} <button class="btn" onclick="buildSchedule('${bid}',${!sch.loaded})">${sch.loaded?'Turn schedule off':'Turn schedule on'}</button></span>`:''}</div><div class="kv"><span><b>${sch?'Change to:':'Run it on a schedule:'}</b> ${editor}</span></div>`;
const runRows=runs.map((r,rk)=>`<div class="kv"><span><span class="badge ${r.status==='ok'?'ok':r.status==='running'||r.status==='dry-run'?'warn':'bad'}">${esc(r.status==='dry-run'?'dry run — nothing sent':r.status)}</span> ${esc(r.label||r.kind)} · ${esc(r.started_at||'')}${r.exit_code!=null?' · exit '+esc(String(r.exit_code)):''}</span><span>${canFixRun(r,rk)?`<button class="btn pri" title="Designs an in-place fix plan from this failure log in the Orchestrator. Nothing changes until you review the plan and click Start Construction." onclick="buildFix('${esc(b.id)}','${esc(r.id)}')">Fix with UH</button> `:''}<button class="btn" onclick="buildLog('${esc(b.id)}','${esc(r.id)}')">Log</button></span></div>`).join('')||'<span class="muted">No runs from UH yet.</span>';
const st=b.status==='found'?'':b.status;
return `<div class="card"><h3>${esc(b.name)} ${st?`<span class="badge ${st==='done'?'ok':st==='failed'?'bad':'warn'}">${esc(st)}</span>`:''}${b.empty?' <span class="badge">empty project</span>':''}${b.exists?'':' <span class="badge bad">folder missing</span>'}</h3>
<div>${esc(b.summary||'(no description yet)')}</div><div class="sp"></div>
<div class="muted">${esc(b.dest)}${(b.stack||[]).length?' · '+(b.stack||[]).map(esc).join(', '):''}${b.finished_at?' · finished '+esc(b.finished_at):''}</div>${(b.codemap&&b.codemap.indexed)?`<div class="muted">Code Map: ${b.codemap.files} file(s) · ${b.codemap.symbols} symbol(s) · ${Math.round((b.codemap.verified_share||0)*100)}% verified · ${b.codemap.stale?'stale':'fresh'}</div>`:''}<div class="sp"></div>
${schLine}
<div class="kv"><span><b>Run command:</b> <input id="runcmd_${esc(b.id)}" value="${escAttr(b.run_command||'')}" placeholder="${escAttr(b.run_display||'set a command')}" style="width:28em"></span><button class="btn" onclick="buildSetCmd('${esc(b.id)}')">Save</button></div>
<div class="sp"></div><div class="row"><button class="btn pri" ${running?'disabled':''} onclick="buildRun('${esc(b.id)}')">${running?'Running…':'Run now'}</button>${b.runner&&b.runner.build?`<button class="btn" onclick="buildBuild('${esc(b.id)}')">Build</button>`:''}<button class="btn" onclick="buildOpen('${esc(b.id)}')">Open folder</button><button class="btn" onclick="buildUpdate('${esc(b.id)}')">Update / modify</button><button class="btn" onclick="buildDelete('${esc(b.id)}')">Delete</button></div>
<div class="sp"></div><details ${runs.length?'open':''}><summary>Runs (${runs.length})</summary>${runRows}</details>
${b.scheduled_output?`<details><summary>Last scheduled output</summary><pre style="white-space:pre-wrap">${esc(b.scheduled_output)}</pre></details>`:''}
${b.readme?`<details><summary>README</summary><pre style="white-space:pre-wrap">${esc(b.readme)}</pre></details>`:''}
${(b.history||[]).length?`<details><summary>History</summary>${(b.history||[]).map(h=>`<div class="muted">${esc(h)}</div>`).join('')}</details>`:''}
<pre id="buildOut_${esc(b.id)}" style="display:none;white-space:pre-wrap;max-height:420px;overflow:auto"></pre></div><div class="sp"></div>`}
function schedToggle(id){const f=el('sf_'+id).value;el('sw_'+id).style.display=f==='weekly'?'':'none';el('sd_'+id).style.display=f==='monthly'?'':'none'}
async function schedSave(id){let h=parseInt(el('sh_'+id).value,10)%12;if(el('sa_'+id).value==='PM')h+=12;const spec={freq:el('sf_'+id).value,hour:h,minute:parseInt(el('sm_'+id).value,10),weekday:parseInt(el('sw_'+id).value,10),day:parseInt(el('sd_'+id).value,10)};try{const r=await api('/api/builds/schedule-set',{method:'POST',body:{id,spec}});toast(r.message)}catch(e){toast(e.message)}loadBuilds()}
function canFixRun(r,rk){return rk===0&&(r.status==='failed'||r.status==='dry-run'||r.status==='timeout')}
async function buildFix(id,run){let log='';try{log=(await api('/api/builds/log',{method:'POST',body:{id,run}})).log||''}catch(e){}const tail=log.split('\n').filter(l=>l.trim()).slice(-25).join('\n');const b=buildsCache.find(x=>x.id===id);const change=prompt('UH will design a fix plan for '+(b?b.name:id)+' from this failure (nothing changes until you review the plan and click Start Construction). Add anything you know (optional):','');if(change===null)return;const text='Fix this failure from Run now so the program does its job for real (no dry run). '+(change.trim()?'Note from the user: '+change.trim()+'. ':'')+'Last output:\n'+tail.slice(-3000);try{const r=await api('/api/builds/update',{method:'POST',body:{id,change:text}});const btn=document.querySelector('#nav button[data-tab=orchestrator]');showTab('orchestrator',btn);el('orchInput').value=r.goal;await generateOrchPlan();el('constructPath').value=r.dest;toast('Fix plan ready — open Constructor and click Start Construction (it edits '+(b?b.name:id)+' in place)')}catch(e){toast(e.message)}}
let selfData=null,selfPoll=null,selfBuildsCache=[],selfOrchState={};
function selfPickState(p){
  const title=String(p.title||'').trim(),tl=title.toLowerCase();
  if(p.already_added)return {kind:'complete',label:'already added',note:p.added_note||'Already present in UH.',title};
  if(evalCovered(p))return {kind:'complete',label:'UH has this',note:'UH already covers this — no build needed.',title};
  const st=selfOrchState||{};
  const selfDir=String((selfData&&selfData.state&&selfData.state.self_dir)||'');
  const isSelf=d=>!!d&&(String(d)===selfDir||String(d).replace(/\/$/,'').endsWith('/uh-self'));
  const goal=(String(st.goal||'')+' '+String((st.plan&&st.plan.goal)||'')).toLowerCase();
  const matches=!!tl&&goal.includes(tl);
  const ctor=st.constructor||{};
  if(isSelf(st.update_target)&&matches){
    const ctorSelf=isSelf(ctor.project_dir);
    if(ctorSelf&&ctor.status==='running')return {kind:'active',label:'building now',running:true,title,ctor};
    if(ctorSelf&&ctor.status==='done')return {kind:'complete',label:'built',note:'Build finished — check Sync → Verify → Install if not done yet.',title,ctor};
    return {kind:'active',label:'plan ready',running:false,title,ctor};
  }
  const ub=(selfBuildsCache||[]).find(b=>b.id==='uh-self'||String(b.dest||'').replace(/\/$/,'').endsWith('/uh-self'));
  const hist=(ub&&ub.history)||[];
  const done=hist.find(h=>/update \(done\)/i.test(h)&&h.toLowerCase().includes(tl));
  if(done)return {kind:'complete',label:'built',note:done,title};
  return {kind:'idle',title};
}
function lt(iso){if(!iso)return '';const d=new Date(iso);return isNaN(d)?String(iso):d.toLocaleString([], {month:'short',day:'numeric',hour:'numeric',minute:'2-digit'})}
function selfSchedEditor(sp){sp=sp||{freq:'daily',hour:6,minute:0,weekday:1,day:1};const h12=((sp.hour%12)||12),ampm=sp.hour>=12?'PM':'AM';const opt=(v,l,c)=>`<option value="${v}" ${String(v)===String(c)?'selected':''}>${l}</option>`;
return `<span class="row" style="gap:6px;flex-wrap:wrap"><select id="sf_self" onchange="schedToggle('self')">${[['daily','Every day'],['every2','Every other day'],['every3','Every 3 days'],['weekly','Once a week'],['monthly','Once a month']].map(([v,l])=>opt(v,l,sp.freq)).join('')}</select><select id="sw_self" style="display:${sp.freq==='weekly'?'':'none'}">${['Sunday','Monday','Tuesday','Wednesday','Thursday','Friday','Saturday'].map((l,i)=>opt(i,l,sp.weekday)).join('')}</select><select id="sd_self" style="display:${sp.freq==='monthly'?'':'none'}">${Array.from({length:31},(_,i)=>opt(i+1,'day '+(i+1),sp.day)).join('')}</select> at <select id="sh_self">${Array.from({length:12},(_,i)=>opt(i+1,i+1,h12)).join('')}</select>:<select id="sm_self">${Array.from({length:12},(_,i)=>opt(i*5,String(i*5).padStart(2,'0'),sp.minute-(sp.minute%5))).join('')}</select><select id="sa_self">${opt('AM','AM',ampm)}${opt('PM','PM',ampm)}</select></span>`}
async function loadSelf(){try{const [d,bres,ores]=await Promise.all([api('/api/self'),api('/api/builds').catch(()=>({builds:[]})),api('/api/orchestrator').catch(()=>({state:{}}))]);selfData=d;selfBuildsCache=(bres.builds||[]);selfOrchState=(ores.state||{});const b=el('selfBody');b.classList.remove('muted');
if(!d.exists){b.innerHTML=`<div class="card"><h3>Start</h3><p>UH makes a copy of its own code at <code>~/uh-constructs/uh-self</code> (from <code>${esc(d.repo_default)}</code>). It never edits the running copy.</p><button class="btn pri" onclick="selfAct('init')">Create self copy</button></div>`;return}
const st=d.state||{},v=st.verify,r=d.report;const running=d.researching||(v&&v.status==='running')||(d.evaluating||[]).length>0;
const sched=d.schedule;const verifyLine=v?`<span class="badge ${v.status==='ok'?'ok':v.status==='running'?'warn':'bad'}">${esc(v.status)}</span> ${esc(v.commit)} · ${esc(lt(v.at))}${v.current?'':' <span class="badge warn">self copy changed since</span>'} <button class="btn" onclick="selfLog('${esc(v.run_id)}')">Log</button>`:'<span class="muted">not verified yet</span>';
const canInstall=v&&v.status==='ok'&&v.current;
let html=`<div class="cards"><div class="card"><h3>UH's self copy</h3><div class="muted">${esc(st.self_dir||'')} · HEAD ${esc(st.head||'')} · <b>${st.ahead||0}</b> change(s) not in the live UH</div><div class="sp"></div>${(st.changes||[]).length?'<div><b>Recent improvements:</b> '+st.changes.map(esc).join(' · ')+'</div><div class="sp"></div>':''}<div class="kv"><span><b>Verified:</b> ${verifyLine}</span></div><div class="kv"><span><b>Sent to GitHub:</b> ${st.last_push?`${st.last_push.url?`<a style="color:inherit;text-decoration:underline" href="${esc(st.last_push.url)}" target="_blank" rel="noopener">${esc(st.last_push.branch)}</a>`:esc(st.last_push.branch)} · ${esc(lt(st.last_push.at))} · ${(st.last_push.files||[]).map(esc).join(', ')}`:'<span class="muted">not yet</span>'}</span></div><div class="kv"><span><b>Installed:</b> ${st.installed?esc(String(st.installed.commit).slice(0,8))+' · '+esc(lt(st.installed.at))+' — click Restart UH if you have not yet':(st.install_replaced?'<span class="muted">your repo build (a later update replaced the installed candidate; merged improvements are in it)</span>':'<span class="muted">your repo build</span>')}</span></div><div class="sp"></div><div class="muted" style="margin:2px 0 8px;line-height:1.45"><b>Use these in order after a build or research change:</b> 1 <b>Sync with live UH</b> (if live UH is newer) → 2 <b>Verify</b> → 3 <b>Install into UH</b> → click <b>Restart UH</b> (top right). <b>Send to GitHub</b> is optional review; <b>Roll back</b> only undoes an Install.</div><div class="row"><span class="pair"><button class="btn" onclick="selfAct('sync')">Sync with live UH</button>${infoTip('Step 1 (when live UH is ahead): merge the latest live UH source into the self copy so Verify tests current code. Does not touch the live binary or install anything.')}</span><span class="pair"><button class="btn" ${v&&v.status==='running'?'disabled':''} onclick="selfAct('verify')">Verify (tests + clippy + build)</button>${infoTip('Step 2: runs the full test suite, clippy and a release build in the self copy, and records the verified commit + binary hash. Run this after any sync or build; Install is enabled only when Verify passes on the current self-copy HEAD.')}</span><span class="pair"><button class="btn pri" ${canInstall?'':'disabled'} onclick="selfInstall()">Install into UH</button>${infoTip('Step 3: copies the verified self-copy build over your live UH binary (keeps the previous binary for Roll back). Enabled only after Verify passes on the current HEAD. Click Restart UH (top right) afterwards to switch to the new binary.')}</span><span class="pair"><button class="btn" ${st.has_backup?'':'disabled'} onclick="selfAct('rollback','Roll back to the previous UH build?')">Roll back</button>${infoTip('Restores the previous live UH binary saved by Install into UH. Available only while an installed candidate is active; it does not revert source changes in the self copy.')}</span><span class="pair"><button class="btn" onclick="selfAct('push','Push the self copy to a new GitHub branch uh-self/… for review?')">Send to GitHub</button>${infoTip('Optional: pushes the self-copy changes to a new GitHub branch uh-self/<date>-<sha> for review or a PR. Does not install or merge anything.')}</span></div><div class="sp"></div><div class="muted">Off-limits to UH's own agents: ${(d.protected||[]).map(esc).join(', ')}</div></div>
<div class="card"><h3>Daily research</h3><div class="kv"><span><b>Schedule:</b> ${sched&&d.schedule_on?esc(sched.when)+' <span class="badge ok">on</span>':'<span class="badge">off</span>'}</span>${sched&&d.schedule_on?`<button class="btn" onclick="selfAct('unschedule')">Turn off</button>`:''}</div><div class="kv"><span>${selfSchedEditor(sched&&sched.spec)}</span><button class="btn" onclick="selfSchedule()">${d.schedule_on?'Save time':'Turn on daily research'}</button></div><div class="sp"></div><div class="row"><button class="btn pri" ${d.researching?'disabled':''} onclick="selfResearch()">${d.researching?'Researching…':'Research now'}</button><span class="muted">Last: ${st.last_research?esc(lt(st.last_research)):'never'}</span></div><div class="sp"></div><div class="muted">Sources: GitHub, Hacker News, MCP registry${r&&(r.sources||[]).includes('perplexity')?', <b>Perplexity</b>':''}${r&&(r.sources||[]).includes('grok')?', <b>Grok web + X search</b>':''}. Each run also uses the director model once.${(r&&!(r.sources||[]).includes('perplexity'))?' Add Perplexity with <code>uh keys set PERPLEXITY_API_KEY</code>.':''}</div></div></div><div class="sp"></div>`;
if(r){const props=(r.proposals||[]);const vd=r.verdict;
if(vd&&props[vd.pick]){
  const p=props[vd.pick],bs=selfPickState(p);
  const titleLine=`<div style="font-size:1.15em"><b>${esc(p.title)}</b> <span class="badge ${p.value==='high'?'ok':''}">${esc(p.value||'')} value</span> <span class="badge">${esc(p.effort||'')} effort</span>${p.already_added?' <span class="badge ok">already added</span>':''}${evalBadge(p)}</div>${evalNote(p)}`;
  const why=`<div class="sp"></div><div><b>Why:</b> ${esc(vd.why)}</div>${vd.risks?`<div class="muted"><b>Risk:</b> ${esc(vd.risks)}</div>`:''}</div>`;
  const runner=(vd.runner_up!=null&&props[vd.runner_up])?`<span class="muted">Runner-up: ${esc(props[vd.runner_up].title)}</span>`:'';
  if(bs.kind==='complete'){
    html+=`<details class="card selfPickDone" style="border-color:#2ea043"><summary>✓ ${esc(bs.label)} — ${esc(p.title)} <span class="muted" style="font-weight:400">· UH's pick from ${esc(lt(r.at))} (collapsed after completion; click to expand)</span></summary><div class="sp"></div>${titleLine}${why}<div class="sp"></div><div class="row">${evalBtn(vd.pick)}<span class="badge ok">✓ ${esc(bs.label)}</span><span class="muted">${esc(bs.note||'')}</span>${runner}</div></details><div class="sp"></div>`;
  } else if(bs.kind==='active'){
    const c=bs.ctor||{};
    const prog=bs.running?(c.total_tasks?`step ${c.step||0}/${c.total_tasks}${c.current_task?' · '+c.current_task:''}`:'building now'):'';
    html+=`<div class="card" style="border-color:#d29922"><h3>UH's pick — in process <span class="badge warn">${esc(bs.label)}</span> <span class="badge warn">not built yet</span> <span class="muted">· chosen by the Orchestrator (${esc(vd.model||'director')})</span></h3>${titleLine}${why}<div class="sp"></div><div class="row"><button class="btn pri selfNext" onclick="openTab('constructor')">${bs.running?'▶ Open Constructor — build running':'▶ Next step: Open Constructor → Start Construction'}</button><span class="muted">${bs.running?(esc(prog)+' — wait for completion, then Sync → Verify → Install'):'plan is ready — start Construction, then come back to Sync → Verify → Install'}</span></div></div><div class="sp"></div>`;
  } else {
    html+=`<div class="card" style="border-color:#2f81f7"><h3>UH's pick today <span class="badge ${vd.confidence==='high'?'ok':''}">${esc(vd.confidence||'')} confidence</span> <span class="badge warn">not built yet</span> <span class="muted">· chosen by the Orchestrator (${esc(vd.model||'director')})</span></h3>${titleLine}${why}<div class="sp"></div><div class="row">${evalBtn(vd.pick)}${p.already_added||evalCovered(p)?`<span class="pair"><button class="btn" disabled>${p.already_added?'Already added':'UH has this'}</button>${infoTip('The symbols this proposal asks to add are already present in UH. No need to build it again.')}</span>`:`<span class="pair"><button class="btn pri" onclick="selfBuild(${vd.pick})">Build this</button>${infoTip('Builds this proposal on the self copy via Orchestrator + Constructor. The build also updates CHANGELOG.md, README.md and docs/ for the change. When it finishes, come back here: Sync (if live changed) → Verify → Install into UH → Restart UH.')}</span>`}${runner}</div></div><div class="sp"></div>`;
  }
}
const strong=(r.themes||[]).filter(t=>t.uh_fit==='strong');
if(strong.length){html+=`<div class="card" style="border-color:#2ea043"><h3>Where UH is already strong <span class="muted">· rising trends UH already matches</span></h3>${strong.map(t=>`<div class="kv"><span><span class="badge ok">strong</span> <b>${esc(t.title)}</b> — ${esc(t.uh_note||'')}<br><span class="muted">${esc(t.summary)}</span>${(t.findings||[]).length?'<br>'+t.findings.slice(0,3).map(u=>`<a style="color:inherit;text-decoration:underline" href="${esc(u)}" target="_blank" rel="noopener">${esc(u.replace('https://','').slice(0,60))}</a>`).join(' · '):''}</span></div>`).join('')}</div><div class="sp"></div>`}
if((r.themes||[]).length){html+=`<div class="card"><h3>Research mind map <span class="muted">· ${r.themes.length} themes, grouped by ${esc(r.themes_model||'the worker')} · on the <a style="color:inherit;text-decoration:underline" href="#" onclick="showTab('mindmap',document.querySelector('#nav button[data-tab=mindmap]'));return false">PC Mind Map</a></span></h3><div class="cards">${r.themes.map(t=>`<div class="card" style="margin:0"><b>${esc(t.title)}</b> ${t.uh_fit?`<span class="badge ${t.uh_fit==='strong'?'ok':t.uh_fit==='gap'?'bad':'warn'}">UH: ${esc(t.uh_fit)}</span>`:''}<div class="muted">${esc(t.summary)}</div>${t.uh_note?`<div><i>${esc(t.uh_note)}</i></div>`:''}<div class="sp"></div><span class="badge">${(t.findings||[]).length} tool(s)</span> <span class="badge">${(t.gaps||[]).length} gap(s)</span></div>`).join('')}</div></div><div class="sp"></div>`}
html+=`<div class="card"><h3>Proposed improvements <span class="muted">· ${esc(lt(r.at))}</span></h3>${props.map((p,i)=>{const bs=selfPickState(p);const done=bs.kind==='complete',active=bs.kind==='active';const stateBadge=done?` <span class="badge ok">✓ ${esc(bs.label)}</span>`:(active?` <span class="badge warn">${esc(bs.label)}</span>`:'');const buildBtn=done?`<span class="badge ok">✓ ${esc(bs.label)}</span>`:(active?`<button class="btn selfNext" onclick="openTab('constructor')">${bs.running?'▶ Building — open Constructor':'▶ Next: Open Constructor → Start'}</button>`:(p.already_added||evalCovered(p)?`<span class="pair"><button class="btn" disabled>${p.already_added?'Already added':'UH has this'}</button>${infoTip('The symbols this proposal asks to add are already present in UH. No need to build it again.')}</span>`:`<span class="pair"><button class="btn pri" onclick="selfBuild(${i})">Build this</button>${infoTip('Builds this proposal on the self copy via Orchestrator + Constructor. The build also updates CHANGELOG.md, README.md and docs/ for the change. When it finishes, come back here: Sync (if live changed) → Verify → Install into UH → Restart UH.')}</span>`));return `<div class="kv"><span><b>${i+1}. ${esc(p.title)}</b>${vd&&vd.pick===i?' <span class="badge ok">UH\'s pick</span>':''}${stateBadge}${p.already_added?' <span class="badge ok">already added</span>':''}${evalBadge(p)} <span class="badge ${p.value==='high'?'ok':''}">${esc(p.value||'')} value</span> <span class="badge">${esc(p.effort||'')} effort</span>${p.blast_radius!=null?` <span class="badge warn" title="${escAttr(p.codemap_note||'')}">blast ${p.blast_radius}</span>`:''}<br><span class="muted">${esc(p.change)}</span>${p.codemap_note?`<br><span class="muted">${esc(p.codemap_note)}</span>`:''}${p.already_added?`<br><span class="muted"><span class="ok">✓</span> ${esc(p.added_note||'Already present in UH.')}</span>`:''}${done?`<br><span class="muted"><span class="ok">✓</span> ${esc(bs.note||'')}</span>`:''}${evalNote(p)}${(p.evidence||[]).length?'<br>'+p.evidence.map(u=>`<a style="color:inherit;text-decoration:underline" href="${esc(u)}" target="_blank" rel="noopener">${esc(u.replace('https://',''))}</a>`).join(' · '):''}</span><span class="row" style="flex-wrap:nowrap">${evalBtn(i)}${buildBtn}</span></div>`}).join('')||'<span class="muted">No proposals in the last run.</span>'}</div><div class="sp"></div>`;
html+=`<details class="card"><summary><b>Research details</b> <span class="muted">— what Perplexity and Grok said, gaps, ${(r.hosted_mcp||[]).length} hosted MCP servers, ${(r.findings||[]).length} findings${(r.errors||[]).length?', '+r.errors.length+' problem(s)':''}</span></summary><div class="sp"></div>`;
if((r.briefs||[]).length){html+=`<div class="cards">${r.briefs.map(b=>`<div class="card"><h3>What ${esc(b.source==='perplexity'?'Perplexity':b.source==='grok'?'Grok':b.source)} found <span class="muted">· ${esc(b.model)}</span></h3><div style="white-space:pre-wrap">${esc(b.text)}</div>${(b.citations||[]).length?'<div class="sp"></div><div class="muted">'+b.citations.slice(0,8).map(u=>`<a style="color:inherit;text-decoration:underline" href="${esc(u)}" target="_blank" rel="noopener">${esc(u.replace('https://','').slice(0,60))}</a>`).join(' · ')+'</div>':''}</div>`).join('')}</div><div class="sp"></div>`}
html+=`<div class="cards"><div class="card"><h3>Gaps found (in the Mind)</h3>${(r.gaps||[]).map(g=>`<div class="kv"><span><b>${esc(g.title)}</b> <span class="muted">${esc(g.why)}</span></span></div>`).join('')||'<span class="muted">none</span>'}<div class="sp"></div><div class="muted">Mind: +${r.gaps_recorded} gap(s), +${r.candidates_added} candidate(s), +${r.edges_added} link(s)${r.attractor&&r.attractor.edges_proposed!=null?' · Attractor proposed '+r.attractor.edges_proposed+' link(s)':''}. <a style="color:inherit;text-decoration:underline" href="#" onclick="showTab('mindmap',document.querySelector('#nav button[data-tab=mindmap]'));return false">Open the PC Mind Map</a></div></div>
<div class="card"><h3>Hosted MCP servers found (${(r.hosted_mcp||[]).length})</h3><div style="max-height:320px;overflow:auto">${(r.hosted_mcp||[]).slice(0,40).map((m,i)=>`<div class="kv"><span><b>${esc(m.name)}</b> <span class="muted">${esc(m.description)}</span><br><span class="muted">${esc(m.url)}</span></span><button class="btn" onclick="selfAddSite(${i})">Add to Sites</button></div>`).join('')||'<span class="muted">none</span>'}</div></div></div><div class="sp"></div>`;
html+=`<details class="card"><summary><b>Findings (${(r.findings||[]).length})</b></summary>${(r.findings||[]).map(f=>`<div class="kv"><span><span class="badge">${esc(f.source)}</span> <a style="color:inherit;text-decoration:underline" href="${esc(f.url)}" target="_blank" rel="noopener">${esc(f.name)}</a> ${f.stars?'· '+f.stars+(f.source==='github'?'★':' pts'):''} <span class="muted">${esc(f.description||'')}</span></span></div>`).join('')}</details>${(r.errors||[]).length?`<details class="card"><summary>Problems in the last run (${r.errors.length})</summary>${r.errors.map(e=>`<div class="muted">${esc(e)}</div>`).join('')}</details>`:''}</details>`}
html+=`<pre id="selfOut" style="display:none;white-space:pre-wrap;max-height:420px;overflow:auto"></pre>`;b.innerHTML=html;
if(running&&!selfPoll)selfPoll=setInterval(loadSelf,4000);if(!running&&selfPoll){clearInterval(selfPoll);selfPoll=null}}catch(e){toast('Self-improve: '+e.message)}}
async function selfAct(a,ask){if(ask&&!confirm(ask))return;try{const r=await api('/api/self/'+a,{method:'POST',body:{}});toast(r.message||'Done');if(a==='verify'&&r.run)setTimeout(()=>selfLog(r.run),800)}catch(e){toast(e.message)}loadSelf()}
async function selfInstall(){if(!confirm('Install the verified UH candidate?\n\nIt replaces the repo build of UH (the old one is kept for Roll back). Click Restart UH afterwards to switch.'))return;selfAct('install')}
async function selfResearch(){try{const r=await api('/api/self/research',{method:'POST',body:{}});toast(r.message)}catch(e){toast(e.message)}setTimeout(loadSelf,600)}
async function selfSchedule(){let h=parseInt(el('sh_self').value,10)%12;if(el('sa_self').value==='PM')h+=12;const spec={freq:el('sf_self').value,hour:h,minute:parseInt(el('sm_self').value,10),weekday:parseInt(el('sw_self').value,10),day:parseInt(el('sd_self').value,10)};try{const r=await api('/api/self/schedule',{method:'POST',body:{spec}});toast(r.message)}catch(e){toast(e.message)}loadSelf()}
async function selfLog(run){const out=el('selfOut');if(!out)return;out.style.display='block';try{const r=await api('/api/self/log',{method:'POST',body:{run}});out.textContent=r.log||'(no output yet)';out.scrollTop=out.scrollHeight}catch(e){out.textContent='Error: '+e.message}}
async function selfAddSite(i){const m=selfData.report.hosted_mcp[i];let name=(m.name.split('/').pop()||'site').toLowerCase().replace(/[^a-z0-9_-]/g,'-').replace(/^-+|-+$/g,'').slice(0,32)||'site';name=prompt('Name for this site in UH:',name);if(!name)return;try{await api('/api/sites/add',{method:'POST',body:{name,url:m.url,auth:'oauth'}});toast('Added '+name+' — open Sites to sign in');}catch(e){toast(e.message)}}
function evalCovered(p){const e=p.evaluation;return !!(e&&(e.verdict==='has'||e.verdict==='better'))}
function evalBadge(p){const e=p.evaluation;if(!e)return '';const m={has:['ok','UH has this'],better:['ok','UH does it better'],similar:['warn','UH has similar'],new:['','new to UH'],error:['bad','evaluate failed']}[e.verdict]||['',e.verdict];return ` <span class="badge ${m[0]}">${m[1]}</span>`}
function evalNote(p){const e=p.evaluation;if(!e)return '';if(e.verdict==='error')return `<br><span class="muted"><b>Evaluate failed:</b> ${esc(e.note)}</span>`;return `<br><span class="muted"><b>Orchestrator:</b> ${e.feature?esc(e.feature)+' — ':''}${esc(e.note)}${(e.files||[]).length?' <i>('+e.files.map(esc).join(', ')+')</i>':''}${e.verdict==='has'||e.verdict==='better'?' · added to “Where UH is already strong”':e.verdict==='similar'?' · added to the mind map as partial':''}</span>`}
function evalBtn(i){const busy=(selfData.evaluating||[]).includes(i);return `<span class="pair"><button class="btn" ${busy?'disabled':''} onclick="selfEvaluate(${i})">${busy?'Evaluating…':'Evaluate'}</button>${infoTip('The Orchestrator reads the UH code most related to this proposal and says whether UH already has it, has something similar, or does it better. Anything UH already covers is added to “Where UH is already strong” and the Mind.')}</span>`}
async function selfEvaluate(i){try{const r=await api('/api/self/evaluate',{method:'POST',body:{index:i}});toast(r.message)}catch(e){toast(e.message)}setTimeout(loadSelf,500)}
async function selfBuild(i){const p=selfData.report.proposals[i];if(!p)return;if(p.already_added||evalCovered(p)){toast('UH already has this — no need to build it');return}const id=selfData.self_build_id;if(!id){toast('Self copy is not on the Builds list; refresh Builds');return}if(!confirm("Plan this improvement on UH's self copy?\n\n"+p.title))return;try{const r=await api('/api/builds/update',{method:'POST',body:{id,change:p.title+'. '+p.change}});const btn=document.querySelector('#nav button[data-tab=orchestrator]');showTab('orchestrator',btn);el('orchInput').value=r.goal;await generateOrchPlan();el('constructPath').value=r.dest;toast('Plan ready — open Constructor and click Start Construction. Then Verify and Install on the Self-improve tab.')}catch(e){toast(e.message)}}
async function loadBuilds(){try{const d=await api('/api/builds');buildsCache=d.builds||[];const main=buildsCache.filter(b=>b.usable||(b.runs||[]).length),rest=buildsCache.filter(b=>!(b.usable||(b.runs||[]).length));el('buildList').innerHTML=(main.map(buildCard).join('')+(rest.length?`<details class="card"><summary><b>Not runnable yet (${rest.length})</b> <span class="muted">— no run command or schedule detected. Open one and set a run command, or delete what you don't need.</span></summary><div class="sp"></div>${rest.map(buildCard).join('')}</details>`:''))||'<div class="card muted">No builds yet. Finish a Constructor job and it appears here.</div>';el('buildsStatus').textContent=buildsCache.length+' build(s)';const running=buildsCache.some(b=>(b.runs||[]).some(r=>r.status==='running'));if(running&&!buildsPoll)buildsPoll=setInterval(loadBuilds,2500);if(!running&&buildsPoll){clearInterval(buildsPoll);buildsPoll=null}}catch(e){toast('Builds: '+e.message)}}
async function buildRun(id){const b=buildsCache.find(x=>x.id===id);if(!confirm('Run '+(b?b.name:id)+' now on this Mac?\n\n'+(b&&(b.run_command||b.run_display)||'')+'\n\nBots may spend credits (e.g. Suno) or post things.'))return;try{const r=await api('/api/builds/run',{method:'POST',body:{id}});toast('Started');await loadBuilds();buildLog(id,r.run)}catch(e){toast(e.message)}}
async function buildBuild(id){try{const r=await api('/api/builds/build',{method:'POST',body:{id}});toast('Building…');await loadBuilds();buildLog(id,r.run)}catch(e){toast(e.message)}}
async function loadSkillTree(){try{const d=await api('/api/skilltree');const nx=d.next?` · next: ${d.next.id} — ${d.next.title} (${d.next.effort}, ${d.next.resources} res, ${d.next.discipline})`:'';el('skilltreeInfo').textContent=`${d.exists?'Root: '+d.root:'Project missing: '+d.root} · ${d.total} skills · ${d.verified} verified · ${d.scaffolded} scaffolded · ${d.planned} planned · ${d.failed} failed · loops ${d.loop_ticks}${nx}`;const f=el('skilltreeFrame');const link=el('skilltreeOpenLink');const url='/skilltree/ui?token='+encodeURIComponent(TOKEN);if(link)link.href=url;if(f)f.src=url+'&t='+Date.now();return d}catch(e){if(el('skilltreeInfo'))el('skilltreeInfo').textContent='Skill Tree: '+e.message;toast('Skill Tree: '+e.message)}}
function reloadSkillTreeFrame(){const f=el('skilltreeFrame');if(f)f.src='/skilltree/ui?token='+encodeURIComponent(TOKEN)+'&t='+Date.now();}
async function skilltreeTick(){const b=el('skilltreeTickBtn');if(b)b.disabled=true;el('skilltreeStatus').textContent='Scaffolding next skill crate, then UH poteto-mode builds it (this can take a while)…';try{const r=await api('/api/skilltree/tick',{method:'POST',body:{}});const out=el('skilltreeOut');if(out){out.style.display='block';out.textContent=r.output||r.summary&&JSON.stringify(r.summary,null,2)||''}el('skilltreeStatus').textContent='Tick complete';reloadSkillTreeFrame();await loadSkillTree();toast('Skill Tree tick complete')}catch(e){el('skilltreeStatus').textContent=e.message;toast('Skill Tree tick: '+e.message)}finally{if(b)b.disabled=false}}
async function skilltreeRender(){const b=el('skilltreeRenderBtn');if(b)b.disabled=true;el('skilltreeStatus').textContent='Rendering UI…';try{const r=await api('/api/skilltree/render',{method:'POST',body:{}});const out=el('skilltreeOut');if(out){out.style.display='block';out.textContent=r.output||''}el('skilltreeStatus').textContent='UI rendered';reloadSkillTreeFrame();await loadSkillTree();toast('Skill Tree UI rendered')}catch(e){el('skilltreeStatus').textContent=e.message;toast('Render: '+e.message)}finally{if(b)b.disabled=false}}
async function buildLog(id,run){const out=el('buildOut_'+id);if(!out)return;out.style.display='block';try{const r=await api('/api/builds/log',{method:'POST',body:{id,run}});out.textContent=r.log||'(no output yet)';out.scrollTop=out.scrollHeight;const b=buildsCache.find(x=>x.id===id);const rr=b&&(b.runs||[]).find(x=>x.id===run);if(!rr||rr.status==='running')setTimeout(()=>{if(out.style.display==='block')buildLog(id,run)},2000)}catch(e){out.textContent='Error: '+e.message}}
async function buildSchedule(id,on){try{const r=await api('/api/builds/schedule',{method:'POST',body:{id,on}});toast(r.message)}catch(e){toast(e.message)}loadBuilds()}
async function buildSetCmd(id){try{await api('/api/builds/run-command',{method:'POST',body:{id,command:el('runcmd_'+id).value}});toast('Run command saved')}catch(e){toast(e.message)}loadBuilds()}
async function buildOpen(id){try{await api('/api/builds/open',{method:'POST',body:{id}})}catch(e){toast(e.message)}}
async function buildUpdate(id){const b=buildsCache.find(x=>x.id===id);const change=prompt('What should change in '+(b?b.name:id)+'?\n(UH designs a plan for this folder; you review it, then Start Construction updates the same project.)','');if(!change||!change.trim())return;try{const r=await api('/api/builds/update',{method:'POST',body:{id,change}});const btn=document.querySelector('#nav button[data-tab=orchestrator]');showTab('orchestrator',btn);el('orchInput').value=r.goal;el('constructPath').value=r.dest;await generateOrchPlan();toast('Plan ready — open Constructor and click Start Construction to update '+(b?b.name:id))}catch(e){toast(e.message)}}
async function buildDelete(id){const b=buildsCache.find(x=>x.id===id);const trash=confirm('Delete '+(b?b.name:id)+'?\n\nOK = turn off its schedule and move the folder to the Trash (you can restore it from there).\nCancel = keep it.');if(!trash){if(confirm('Remove it from the Builds list only (files stay on disk)?'))try{await api('/api/builds/delete',{method:'POST',body:{id,trash:false}});toast('Removed from list')}catch(e){toast(e.message)}loadBuilds();return}try{const r=await api('/api/builds/delete',{method:'POST',body:{id,trash:true}});toast(r.message)}catch(e){toast(e.message)}loadBuilds()}
async function loadSites(){try{const d=await api('/api/sites');const have=new Set(d.sites.map(s=>s.name));el('sitePresets').innerHTML=d.presets.map(p=>`<div class="kv"><span><b>${esc(p.name)}</b> <span class="muted">${esc(p.notes)}</span></span>${have.has(p.id)?'<span class="badge ok">added</span>':`<button class="btn" onclick="siteAddPreset('${esc(p.id)}')">Connect</button>`}</div>`).join('');
let waiting=false;el('siteList').innerHTML=d.sites.map(s=>{const lg=s.login||{};if(lg.status==='waiting')waiting=true;const tools=s.tools||[];const acc=['off','ask','auto'].map(a=>`<option value="${a}" ${s.access===a?'selected':''}>${a==='off'?'Agents: off':a==='ask'?'Agents: ask first':'Agents: allowed'}</option>`).join('');
return `<div class="card"><h3>${esc(s.name)} <span class="badge ${s.signed_in?'ok':'warn'}">${esc(s.status)}</span></h3><div class="muted">${esc(s.url)}${s.docs_url?` · <a style="color:inherit;text-decoration:underline" href="${esc(s.docs_url)}" target="_blank" rel="noopener">docs</a>`:''}</div>
${lg.status==='waiting'?`<p class="warn">Waiting for you to approve in the browser… <a href="${esc(lg.auth_url)}" target="_blank" rel="noopener">open the sign-in page</a></p>`:lg.status==='error'?`<p class="bad">${esc(lg.message)}</p>`:lg.status==='done'?`<p class="ok">${esc(lg.message)}</p>`:''}
<div class="row">${s.auth==='oauth'?`<button class="btn" onclick="siteLogin('${esc(s.name)}')">${s.signed_in?'Sign in again':'Sign in'}</button>`:''}<button class="btn" onclick="siteRefresh('${esc(s.name)}')">Refresh tools</button><select onchange="siteAccess('${esc(s.name)}',this.value)">${acc}</select>${s.signed_in&&s.auth==='oauth'?`<button class="btn" onclick="siteLogout('${esc(s.name)}')">Sign out</button>`:''}<button class="btn" onclick="siteRemove('${esc(s.name)}')">Remove</button></div>
<details ${tools.length&&tools.length<9?'open':''}><summary>${tools.length} tool(s)${s.tools_fetched_at?' · listed '+esc(s.tools_fetched_at):''}</summary>${tools.map(t=>`<div class="kv"><span><b>${esc(t.name)}</b>${t.read_only?' <span class="badge">read-only</span>':''} <span class="muted">${esc((t.description||'').split('\n')[0].slice(0,160))}</span></span><button class="btn" onclick="siteTry('${esc(s.name)}','${esc(t.name)}')">Try</button></div>`).join('')||'<span class="muted">No tools listed yet — sign in, then Refresh tools.</span>'}</details><pre id="siteOut_${esc(s.name)}" style="display:none;white-space:pre-wrap"></pre></div><div class="sp"></div>`}).join('')||'<div class="card muted">No sites yet. Click Connect on Suno (or any site) above, then Sign in.</div>';
if(waiting&&!sitePoll){sitePoll=setInterval(loadSites,2000)}if(!waiting&&sitePoll){clearInterval(sitePoll);sitePoll=null}}catch(e){toast('Sites: '+e.message)}}
async function siteAddPreset(id){try{await api('/api/sites/add',{method:'POST',body:{preset:id}});toast('Added '+id+'. Signing in…');await siteLogin(id)}catch(e){toast(e.message);loadSites()}}
async function siteAddUrl(){try{const r=await api('/api/sites/add',{method:'POST',body:{name:el('siteName').value.trim().toLowerCase(),url:el('siteUrl').value.trim(),auth:el('siteAuth').value,token_env:el('siteTokenEnv').value.trim()}});toast('Added '+r.site);if(r.auth==='oauth')await siteLogin(r.site);else await siteRefresh(r.site)}catch(e){toast(e.message);loadSites()}}
async function siteLogin(n){try{await api('/api/sites/login',{method:'POST',body:{name:n}});toast('Approve '+n+' in the browser window that opened');}catch(e){toast('Sign-in: '+e.message)}loadSites()}
async function siteRefresh(n){toast('Listing '+n+' tools…');try{const r=await api('/api/sites/refresh',{method:'POST',body:{name:n}});toast(n+': '+r.tools+' tool(s)')}catch(e){toast(n+': '+e.message)}loadSites()}
async function siteAccess(n,a){try{await api('/api/sites/access',{method:'POST',body:{name:n,access:a}});toast(n+' agents: '+a)}catch(e){toast(e.message)}loadSites()}
async function siteLogout(n){if(!confirm('Sign out of '+n+'? Agents lose access until you sign in again.'))return;try{await api('/api/sites/logout',{method:'POST',body:{name:n}})}catch(e){toast(e.message)}loadSites()}
async function siteRemove(n){if(!confirm('Remove '+n+' and its stored sign-in?'))return;try{await api('/api/sites/remove',{method:'POST',body:{name:n}})}catch(e){toast(e.message)}loadSites()}
async function siteTry(n,t){const raw=prompt('Arguments for '+n+':'+t+' (JSON object). This really runs the tool — it may spend credits or post things.','{}');if(raw===null)return;let args;try{args=JSON.parse(raw||'{}')}catch(e){toast('Not valid JSON');return}const out=el('siteOut_'+n);out.style.display='block';out.textContent='Running '+t+'…';try{const r=await api('/api/sites/call',{method:'POST',body:{name:n,tool:t,args}});out.textContent=r.result}catch(e){out.textContent='Error: '+e.message}}
async function loadConnections(){try{const m=await api('/api/mcp');const haveMcp=new Set((m.raw.servers||[]).map(s=>s.name));if(el('mcpPresets'))el('mcpPresets').innerHTML=(m.presets||[]).map(p=>`<div class="kv"><span><b>${esc(p.name)}</b> <span class="muted">${esc(p.notes)}</span></span>${haveMcp.has(p.name)?'<span class="badge ok">added</span>':`<button class="btn" onclick="addMcpPreset('${esc(p.id)}')">Add preset</button>`}</div>`).join('');el('mcpList').innerHTML=(m.raw.servers||[]).map((s,i)=>`<div class="kv"><span>${esc(s.name)} <span class="muted">${esc(s.command)} ${esc((s.args||[]).join(' '))}</span></span><button class="btn" onclick="toggleMcp('${esc(s.name)}',${s.enabled===false})">${s.enabled===false?'enable':'disable'}</button></div>`).join('')||'<span class="muted">No MCP client servers configured. Add .harness/mcp_servers.json; loaded only in developer/trusted workspaces.</span>';el('mcpNote').textContent=m.error?('Manifest error: '+m.error):'';if(el('adoptedList'))el('adoptedList').innerHTML=(m.adopted||[]).map(a=>`<div class="kv"><span><span class="badge">${esc(a.source||'adopted')}</span> <b>${esc(a.server)}</b> <span class="muted">${esc((a.tools||[]).join(', '))} · ${esc(a.kind)}</span></span><span class="badge ${a.status==='adopted'?'ok':'warn'}">${esc(a.status)}</span></div>`).join('')||'<span class="muted">No adopted tools active. Start a built tool with \`uh adopted start <candidate-id>\`.</span>';const h=await api('/api/hooks');el('hooksList').innerHTML=(h.hooks||[]).map((x,i)=>`<div class="kv"><span>${esc(x.event)} · <span class="muted">${esc(x.command)}</span></span><button class="btn" onclick="toggleHook(${i},${!x.enabled})">${x.enabled?'disable':'enable'}</button></div>`).join('')||'<span class="muted">No hooks configured.</span>';el('hookNote').textContent=h.trusted?'Workspace trusted — enabled hooks run.':'Workspace locked/untrusted — hooks are skipped until `uh trust`.';el('surfaces').textContent=JSON.stringify(m.server_surfaces,null,2);const c=await api('/api/capabilities');el('skillsPlays').innerHTML='<b>Skills</b><br>'+c.skills.map(s=>`${esc(s.name)} <span class="muted">[${esc(s.source)}]</span>`).join(' · ')+'<br><br><b>Built-in plays</b>: '+esc(c.plays.builtin.join(', '))+'<br><b>Custom plays</b>: '+esc(c.plays.custom.join(', ')||'(none)')+'<br><b>Roles</b>: '+esc(c.roles.join(', ')||'(none)')}catch(e){toast('Connections: '+e.message)}}
async function toggleMcp(name,enabled){try{await api('/api/mcp/toggle',{method:'POST',body:{name,enabled}});toast('MCP server '+name+' '+(enabled?'enabled':'disabled'));loadConnections();loadOverview()}catch(e){toast(e.message)}}
async function addMcpPreset(id){try{await api('/api/mcp/add-preset',{method:'POST',body:{preset:id}});toast('Added MCP server '+id+'. Its tools load in trusted workspaces.');loadConnections()}catch(e){toast(e.message)}}
async function toggleHook(i,enabled){try{await api('/api/hooks/toggle',{method:'POST',body:{index:i,enabled}});toast('Hook updated');loadConnections()}catch(e){toast(e.message)}}
async function loadTasks(){try{const t=await api('/api/tasks');el('taskRows').innerHTML=(t.tasks||[]).slice().reverse().map(x=>`<tr><td>${esc(x.id)}</td><td><span class="badge">${esc(x.status)}</span></td><td>${esc(x.title)}</td><td>${esc(x.role)}</td><td>${esc(x.worktree)}<br><span class="muted">${esc(x.note)}</span></td><td><div class="row">${x.status==='done'?'<button class="btn pri" onclick="taskAction(\'merge\',\''+esc(x.id)+'\')">merge</button>':''}<button class="btn" onclick="taskAction(\'set\',\''+esc(x.id)+'\',\'blocked\')">block</button></div></td></tr>`).join('')||'<tr><td colspan="6" class="muted">No tasks yet. Use `uh campaign` or `delegate`.</td></tr>'}catch(e){toast('Tasks: '+e.message)}}
async function taskAction(action,id,status){try{await api('/api/tasks',{method:'POST',body:{action,id,status}});toast(action+' '+id);loadTasks();loadOverview()}catch(e){toast(e.message)}}
async function loadMemory(){try{const m=await api('/api/memory');el('factRows').innerHTML=(m.facts||[]).map(f=>`<tr><td>${esc(f.id)}</td><td>${esc(f.text)}</td><td>${esc((f.tags||[]).join(', '))}</td><td><button class="btn" onclick="forgetFact('${esc(f.id)}')">forget</button></td></tr>`).join('')||'<tr><td colspan="4" class="muted">No facts yet.</td></tr>';const s=await api('/api/skills');el('skillList').innerHTML=s.skills.map(x=>`<div class="kv"><span><b>${esc(x.name)}</b> <span class="muted">[${esc(x.source)}]</span></span><span class="muted">${esc(x.description)}</span></div>`).join('')}catch(e){toast('Memory: '+e.message)}loadMind()}
async function loadMind(){loadMindSwitches();try{const s=await api('/api/mind/stats');const g=await api('/api/mind/gaps?limit=10');const gaps=(g.gaps||[]);const c=await api('/api/mind/candidates?limit=20');const cs=(c.candidates||[]);el('mindStats').textContent=`${s.nodes} node(s) · ${s.edges} edge(s) · ${(s.by_kind&&s.by_kind.gap)||0} gap(s) · enabled=${s.enabled} · inject=${s.inject} · gap_capture=${s.gap_capture} · last sync=${s.last_capability_sync||'(never)'}`;el('mindGapRows').innerHTML=gaps.map(x=>`<tr><td>${esc(x.title)}</td><td>${esc(x.key||'-')}</td><td>${Number(x.demand||0).toFixed(2)} (eff ${Number(x.effective_demand||0).toFixed(2)})</td><td>${x.occurrences}</td><td>${esc(x.project||'(none)')}</td></tr>`).join('')||'<tr><td colspan="5" class="muted">No gaps recorded for this workspace.</td></tr>';el('mindCandidateRows').innerHTML=cs.map(x=>{const m=x.meta||{};const bd=m.pull_breakdown||{};const st=(x.status||'active');const pull=Number(x.pull||0);const dem=Number(bd.demand||0),nov=Number(bd.novelty||0),ov=Number(bd.overlap||0),risk=Number(bd.risk||0);const maxv=Math.max(1,dem+nov,ov+risk);const bar=`<span title="demand ${dem.toFixed(2)} novelty ${nov.toFixed(2)} overlap ${ov.toFixed(2)} risk ${risk.toFixed(2)}" style="display:inline-flex;width:100px;height:8px;border:1px solid var(--line);border-radius:3px;overflow:hidden;vertical-align:middle"><span style="background:var(--ok);width:${Math.min(100,dem/maxv*100)}%"></span><span style="background:var(--acc);width:${Math.min(100,nov/maxv*100)}%"></span><span style="background:var(--warn);width:${Math.min(100,ov/maxv*100)}%"></span><span style="background:var(--bad);width:${Math.min(100,risk/maxv*100)}%"></span></span>`;const elig=m.build_eligible?'✓':'✗';const reasons=(bd.reasons||[]).join('; ');const gl=(x.linked_gaps||[]).map(g=>g.title).join(', ')||'-';const url=x.url||'';const action=st==='proposed'?`<button class="btn pri" onclick="promoteCandidate('${escAttr(x.id)}','${escAttr(x.title||'')}',false)">Promote</button>`:(st==='active'&&m.build_eligible?`<button class="btn" onclick="if(confirm('Force promote Active eligible candidate?'))promoteCandidate('${escAttr(x.id)}','${escAttr(x.title||'')}',true)">Force promote</button>`:'');return `<tr><td>${esc(x.title||'')}</td><td><span class="badge ${st==='proposed'?'ok':''}">${esc(st)}</span></td><td>${pull.toFixed(2)} ${bar}</td><td title="${escAttr(reasons)}">${elig}${m.build_eligible?'':' ⓘ'}</td><td>${esc(gl)}</td><td><a href="${escAttr(url)}" target="_blank" rel="noopener">${esc(m.source||url)}</a></td><td>${action}</td></tr>`}).join('')||'<tr><td colspan="7" class="muted">No candidates yet.</td></tr>';await loadAttractorEdges();await loadLifecycle()}catch(e){el('mindStats').textContent='Mind unavailable: '+e.message;el('mindGapRows').innerHTML='';el('mindCandidateRows').innerHTML='';el('attractorEdgeRows').innerHTML='';el('lifecycleRows').innerHTML=''}}
async function loadLifecycle(){try{const d=await api('/api/lifecycle');const f=d.funnel||{};el('lifecycleFunnel').textContent=`Funnel: ${f.candidates||0} candidates → ${f.proposed||0} proposed → ${f.built||0} built → ${f.probation||0} probation → ${f.adopted||0} adopted / ${f.retired||0} retired · retired snapshots: ${d.retired_snapshots||0}`;el('lifecycleRows').innerHTML=(d.tools||[]).map(t=>{const ev=t.evidence||{};const pv=t.preview||{};const dec=pv.decision||'wait';const reasons=(pv.reasons||[]).join('; ');const canAdopt=(t.status==='probation');const canRetire=(t.status==='probation'||t.status==='adopted');const click=pv.needs_click?' <span class="badge warn">needs click</span>':'';return `<tr><td><b>${esc(t.slug)}</b></td><td><span class="badge ${t.status==='adopted'?'ok':t.status==='retired'?'bad':''}">${esc(t.status)}</span></td><td>${ev.ok||0}/${ev.calls||0}</td><td>${ev.sessions_called||0} / ${ev.sessions_available||0}</td><td>${ev.recurrences||0}</td><td title="${escAttr(reasons)}">${esc(dec)}${click}</td><td><div class="row">${canAdopt?`<button class="btn pri" onclick="lifecycleAdopt('${escAttr(t.slug)}')">Adopt</button>`:''}${canRetire?`<button class="btn" onclick="lifecycleRetire('${escAttr(t.slug)}')">Retire</button>`:''}<button class="btn" onclick="lifecycleDecide('${escAttr(t.slug)}',true)">Decide</button></div></td></tr>`}).join('')||'<tr><td colspan="7" class="muted">No adopted tools registered yet.</td></tr>'}catch(e){if(el('lifecycleFunnel'))el('lifecycleFunnel').textContent='Lifecycle unavailable: '+e.message}}
async function lifecycleDecideAll(apply){try{const r=await api('/api/lifecycle/decide',{method:'POST',body:{apply:!!apply}});el('lifecycleStatus').textContent=(apply?'Applied auto decisions: ':'Previewed ')+(r.reports||[]).length+' tool(s)';toast('Lifecycle '+(apply?'decisions applied':'preview complete'));loadLifecycle();loadOverview()}catch(e){toast(e.message)}}
async function lifecycleDecide(slug,apply){try{const r=await api('/api/lifecycle/decide',{method:'POST',body:{slug,apply:!!apply}});const rep=(r.reports||[])[0]||{};el('lifecycleStatus').textContent=slug+': '+((rep.reasons||[]).join('; ')||rep.decision||'done');toast('Lifecycle '+slug+' '+((rep.decision)||''));loadLifecycle()}catch(e){toast(e.message)}}
function edgeKindDesc(k){return k==='addresses'?'tool/repo may fill this gap':(k==='belongs_to'?'belongs to this theme/sheet':(k==='similar_to'?'similar / likely duplicate':'related node'));}
function edgeDate(s){return s?String(s).slice(0,10):'-';}
async function loadAttractorEdges(){try{
 const r=await api('/api/mind/proposals');
 const ps=r.proposals||[]; window.__attractorProposals=ps;
 const isScored=p=>p.score!=null||p.basis!=null;
 const scored=ps.filter(isScored), unscored=ps.filter(p=>!isScored(p));
 const st=el('attractorEdgeStats'); if(st) st.textContent=`${ps.length} pending · ${scored.length} scored · ${unscored.length} unscored research link(s)`;
 const uc=el('unscoredEdgeCount'); if(uc) uc.textContent=unscored.length;
 const uc2=el('unscoredEdgesCount'); if(uc2) uc2.textContent=unscored.length;
 el('attractorEdgeRows').innerHTML=scored.map(p=>`<tr>
  <td>${esc(p.from_title||p.from)}<div class="muted" style="font-size:10px">${esc(p.from_kind||'node')}</div></td>
  <td><span class="badge warn" title="${escAttr(edgeKindDesc(p.kind))}">${esc(p.kind)}</span><div class="muted" style="font-size:10px">${esc(edgeKindDesc(p.kind))}</div></td>
  <td>${esc(p.to_title||p.to)}<div class="muted" style="font-size:10px">${esc(p.to_kind||'node')}</div></td>
  <td>${esc(p.basis||'-')}</td>
  <td>${p.score!=null?Number(p.score).toFixed(2):'-'}</td>
  <td>${p.confidence!=null?Number(p.confidence).toFixed(2):'-'}</td>
  <td class="muted">${esc(edgeDate(p.created))}</td>
  <td><div class="row"><button class="btn pri" onclick="edgeAction('${escAttr(p.id)}','confirm')">Confirm</button><button class="btn" onclick="edgeAction('${escAttr(p.id)}','reject')">Reject</button></div></td></tr>`).join('')||'<tr><td colspan="8" class="muted">No scored Attractor proposals. Unscored research links are listed below.</td></tr>';
 const groups={};
 unscored.forEach(p=>{const k=p.to_title||p.to||'(unknown target)'; if(!groups[k]) groups[k]={title:k,to_kind:p.to_kind||'node',items:[]}; groups[k].items.push(p);});
 const keys=Object.keys(groups).sort((a,b)=>a.localeCompare(b));
 const gb=el('unscoredEdgeGroups');
 if(gb){
  gb.innerHTML=keys.length?keys.map(k=>{
   const g=groups[k];
   const rows=g.items.map(p=>`<tr>
    <td>${esc(p.from_title||p.from)} <span class="muted" style="font-size:10px">${esc(p.from_kind||'')}</span></td>
    <td><span class="badge">${esc(edgeKindDesc(p.kind))}</span> <span class="muted">${esc(p.kind)}</span></td>
    <td>${p.confidence!=null?Number(p.confidence).toFixed(2):'-'}</td>
    <td class="muted">${esc(edgeDate(p.created))}</td>
    <td><div class="row"><button class="btn pri" onclick="edgeAction('${escAttr(p.id)}','confirm')">Confirm</button><button class="btn" onclick="edgeAction('${escAttr(p.id)}','reject')">Reject</button></div></td></tr>`).join('');
   return `<details class="edge-group" style="margin:6px 0;border:1px solid var(--line);border-radius:8px;padding:6px 8px"><summary><b>${esc(g.title)}</b> <span class="badge">${g.items.length}</span> <span class="muted">${esc(g.to_kind)} · ${g.items.length} tool link(s)</span> <button class="btn" style="padding:2px 7px;font-size:11px" data-group="${escAttr(k)}" onclick="event.preventDefault();event.stopPropagation();rejectEdgeGroup(this.getAttribute('data-group'))">Reject group</button></summary><div style="overflow-x:auto"><table><thead><tr><th>tool / candidate</th><th>relationship</th><th>confidence</th><th>created</th><th></th></tr></thead><tbody>${rows}</tbody></table></div></details>`;
  }).join(''):'<div class="muted">No unscored research links.</div>';
 }
}catch(e){el('attractorEdgeRows').innerHTML='<tr><td colspan="8" class="muted">Proposals unavailable: '+esc(e.message)+'</td></tr>';const gb=el('unscoredEdgeGroups');if(gb)gb.innerHTML='';}}
async function rejectEdgeGroup(target){
 let r;try{r=await api('/api/mind/proposals')}catch(e){toast(e.message);return}
 const ps=(r.proposals||[]).filter(p=>(p.score==null&&p.basis==null)&&((p.to_title||p.to||'(unknown target)')===target));
 if(!ps.length){toast('No unscored links for this group');return}
 if(!confirm('Reject '+ps.length+' unscored research link(s) to "'+target+'"?\n\nThis marks them rejected/decayed and stops those pairs from being proposed again. It does not change code, builds, tools or trades.'))return;
 let ok=0,bad=0;for(const p of ps){try{await api('/api/mind/edges/'+encodeURIComponent(p.id)+'/reject',{method:'POST',body:{}});ok++}catch(_){bad++}}
 toast('Rejected '+ok+' unscored link(s)'+(bad?' ('+bad+' failed)':''));loadMind();
}
async function lifecycleAdopt(slug){if(!confirm('Adopt `'+slug+'`? This creates a capability and archives its addressed gaps.'))return;try{const r=await api('/api/lifecycle/adopt',{method:'POST',body:{slug}});toast('Adopted '+slug);loadLifecycle();loadMind();loadOverview()}catch(e){toast(e.message)}}
async function lifecycleRetire(slug){const reason=prompt('Retire `'+slug+'` — reason:');if(!reason||!reason.trim())return;try{await api('/api/lifecycle/retire',{method:'POST',body:{slug,reason:reason.trim()}});toast('Retired '+slug);loadLifecycle();loadMind();loadOverview()}catch(e){toast(e.message)}}
let teamCfg=null;
const TEAM_ROLES=[['director','Orchestrator'],['manager','Manager'],['worker','Worker']];
function teamIs(rc,prov,model){return rc&&rc.provider===prov&&rc.model===model}
function teamLabel(rc){return rc&&rc.model?`${rc.provider}:${rc.model}`:''}
function teamWarn(model){return /non[-_]?reasoning/i.test(model||'')?' <span class="badge warn" title="Non-reasoning model: fast, but weaker at planning. A reasoning variant is a better Orchestrator.">non-reasoning</span>':''}
async function loadTeam(){const box=el('teamModels');if(!box)return;try{const c=await api('/api/config');teamCfg=c.config||{};const h=teamCfg.hierarchy||{};const mgr=(h.manager&&h.manager.model)?h.manager:null;el('teamSummary').innerHTML=[['Orchestrator',h.director],['Manager',mgr||h.director,!mgr],['Worker',h.worker]].map(([n,rc,same])=>`<span class="badge ${rc&&rc.model?'ok':'bad'}">${n}: ${rc&&rc.model?esc(teamLabel(rc)):'not set'}${same&&rc&&rc.model?' (same as Orchestrator)':''}</span>${rc?teamWarn(rc.model):''}`).join(' ');const pr=await api('/api/providers');const profs=(pr.profiles||[]).filter(p=>p.local||p.env_key_set);const groups=await Promise.all(profs.map(async p=>{try{const r=await api('/api/models?provider='+encodeURIComponent(p.id));const ms=(r.models||[]).map(m=>typeof m==='string'?m:(m.id||m.name||'')).filter(Boolean);return r.connected&&ms.length?{p,ms}:null}catch(_){return null}}));const live=groups.filter(Boolean);if(!live.length){box.innerHTML='<span class="muted">No connected models yet — store an API key below or start Ollama, then Refresh.</span>';return}box.innerHTML=live.map(({p,ms})=>`<div class="sp"></div><b>${esc(p.name)}</b> <span class="muted">${ms.length} model(s)</span><table><tbody>${ms.map(m=>{const chips=TEAM_ROLES.map(([k,l])=>{const on=teamIs(h[k],p.id,m)||(k==='manager'&&!mgr&&teamIs(h.director,p.id,m));return `<button class="btn ${on?'pri':''}" onclick="teamAssign('${escAttr(k)}','${escAttr(p.id)}','${escAttr(m)}')">${l}</button>`}).join('');return `<tr><td>${esc(m)}${teamWarn(m)}</td><td><div class="row">${chips}<button class="btn" onclick="teamAssign('all','${escAttr(p.id)}','${escAttr(m)}')">All three</button></div></td></tr>`}).join('')}</tbody></table>`).join('')+(mgr?'<div class="sp"></div><button class="btn" onclick="teamAssign(\'manager-same\',\'\',\'\')">Manager: same as Orchestrator</button>':'')}catch(e){box.textContent='Team unavailable: '+e.message}}
async function teamAssign(role,prov,model){const h=Object.assign({},(teamCfg&&teamCfg.hierarchy)||{});const rc={provider:prov,model};if(role==='all'){h.director=Object.assign({},h.director,rc);h.worker=Object.assign({},h.worker,rc);h.manager={}}else if(role==='manager-same'){h.manager={}}else{h[role]=Object.assign({},h[role]||{},rc,{base_url:''})}try{await api('/api/config',{method:'POST',body:{hierarchy:h}});toast(role==='all'?model+' now runs everything':role==='manager-same'?'Manager follows the Orchestrator':(TEAM_ROLES.find(r=>r[0]===role)||[0,role])[1]+' → '+model);loadTeam();if(typeof loadControlForms==='function')loadControlForms()}catch(e){toast(e.message)}}
async function loadMindSwitches(){try{const c=await api('/api/config');const m=(c.config||{}).mind||{};el('mswEnabled').checked=!!m.enabled;el('mswInject').checked=!!m.inject;el('mswGaps').checked=!!m.gap_capture;el('mswScout').checked=!!(m.scout&&m.scout.enabled);el('mswAttractor').checked=!!(m.attractor&&m.attractor.enabled);el('scoutLiveBtn').disabled=!el('mswScout').checked;el('mswNote').textContent=c.trusted?'':'(workspace not trusted: switches are saved but ignored until trusted)'}catch(e){el('mswNote').textContent='switches unavailable: '+e.message}}
async function saveMindSwitch(){const body={mind:{enabled:el('mswEnabled').checked,inject:el('mswInject').checked,gap_capture:el('mswGaps').checked,scout:{enabled:el('mswScout').checked},attractor:{enabled:el('mswAttractor').checked}}};try{await api('/api/config',{method:'POST',body});toast('Mind settings saved');el('scoutLiveBtn').disabled=!el('mswScout').checked;loadMind()}catch(e){toast(e.message);loadMindSwitches()}}
function scoutSummary(r){const parts=[(r.dry_run?'Dry run: ':'Scout done: ')+(r.targets_researched||0)+' gap(s) researched'+(r.explore_researched?' + '+r.explore_researched+' explore':''),(r.candidates_added||0)+' new candidate(s)'+(r.candidates_updated?', '+r.candidates_updated+' updated':''),(r.build_eligible||0)+' build-eligible'];if(r.targets_skipped_cooldown)parts.push(r.targets_skipped_cooldown+' on cooldown');if(r.budget_ended)parts.push('stopped: '+String(r.budget_ended).replace(/_/g,' '));if(!r.targets_researched&&!r.explore_researched)parts.push('no real gaps to research yet');return parts.join(' · ')}
async function runScoutLive(){try{el('scoutRunStatus').textContent='starting scout…';await api('/api/scout/run',{method:'POST',body:{}});const t=setInterval(async()=>{try{const s=await api('/api/scout/status');if(s.status==='running'){el('scoutRunStatus').textContent='Scout running…';return}clearInterval(t);if(s.status==='error'){el('scoutRunStatus').textContent='Scout failed: '+(s.error||'unknown')}else{el('scoutRunStatus').textContent=scoutSummary(s.report||{});loadMind()}}catch(_){clearInterval(t)}},1500)}catch(e){el('scoutRunStatus').textContent='Scout failed: '+e.message}}
async function bulkEdges(action){
 let r;try{r=await api('/api/mind/proposals')}catch(e){toast(e.message);return}
 const ps=r.proposals||[];if(!ps.length){toast('No proposed edges');return}
 const isScored=p=>p.score!=null||p.basis!=null;
 let targets=ps; let msg='';
 if(action==='reject-unscored'){
  targets=ps.filter(p=>!isScored(p));
  if(!targets.length){toast('No unscored research links');return}
  msg='Reject '+targets.length+' unscored research link(s)?\n\nThis marks them rejected/decayed and stops the same Candidate→Gap/Theme pairs from being proposed again. It does not change code, builds, tools or trades.';
 } else if(action==='reject'){
  msg='Reject ALL '+targets.length+' proposed edges?\n\nThis includes scored Attractor proposals. It only updates the Mind graph and stops these pairs from being re-proposed — nothing runs, builds, installs or trades.';
 } else if(action==='confirm'){
  msg='Confirm ALL '+targets.length+' proposed edges?\n\nOnly do this if you have reviewed them: it marks every link as user-confirmed in the Mind graph.';
 } else {toast('Unknown edge action');return}
 if(!confirm(msg))return;
 const ep=action==='reject-unscored'?'reject':action;
 let ok=0,bad=0;for(const p of targets){try{await api('/api/mind/edges/'+encodeURIComponent(p.id)+'/'+ep,{method:'POST',body:{}});ok++}catch(_){bad++}}
 const done=action==='confirm'?'Confirmed ':action==='reject-unscored'?'Rejected unscored link(s): ':'Rejected ';
 toast(done+ok+(bad?' ('+bad+' failed)':''));loadMind();
}
async function edgeAction(id,action){try{await api('/api/mind/edges/'+encodeURIComponent(id)+'/'+action,{method:'POST',body:{}});toast('Edge '+action+' '+id);loadMind()}catch(e){toast(e.message)}}
async function promoteCandidate(id,name,force){try{const r=await api('/api/mind/promote',{method:'POST',body:{candidate_id:id,force:!!force}});toast('Promoted to plan '+((r.plan||{}).id||''));if(el('constructPromoteBanner')){el('constructPromoteBanner').style.display='inline-block';el('constructPromoteBanner').textContent='Plan from candidate '+(r.candidate_name||name||id)+'. Review the tasks, then Start Construction.'}await loadMind();openTab('constructor');await loadOrchestrator()}catch(e){toast('Promote failed: '+e.message)}}
let attractorPoll=null;
async function runAttractor(dry){try{el('attractorRunStatus').textContent=(dry?'starting dry run…':'starting attractor pass…');const r=await api(dry?'/api/attract/dry-run':'/api/attract/run',{method:'POST',body:{}});toast('Attractor '+(r.status||'started'));if(attractorPoll)clearInterval(attractorPoll);attractorPoll=setInterval(pollAttractor,1000);await pollAttractor()}catch(e){el('attractorRunStatus').textContent='Attractor failed: '+e.message;toast(e.message)}}
async function pollAttractor(){try{const s=await api('/api/attract/status');const st=s.status||'idle';if(st==='running'){el('attractorRunStatus').textContent='Attractor running…';return}if(attractorPoll){clearInterval(attractorPoll);attractorPoll=null}if(st==='done'){const r=s.report||{};el('attractorRunStatus').textContent=`Done${r.dry_run?' (dry run)':''}: ${r.edges_proposed||0} proposed, ${r.edges_decayed||0} decayed, ${r.newly_proposed||0} proposed candidates, ${r.demoted||0} demoted`+((r.pruned_gaps||r.pruned_candidates)?` · cleaned up ${r.pruned_gaps||0} everyday-command gap(s) and ${r.pruned_candidates||0} candidate(s) found only for them`:'');toast('Attractor done');loadMind()}else if(st==='error'){el('attractorRunStatus').textContent='Attractor failed: '+(s.error||'unknown')}else{el('attractorRunStatus').textContent='Attractor idle'}}catch(e){if(attractorPoll){clearInterval(attractorPoll);attractorPoll=null}el('attractorRunStatus').textContent='Attractor status unavailable'}}
let scoutPoll=null;
async function runScoutDryRun(){try{el('scoutRunStatus').textContent='starting dry run…';const r=await api('/api/scout/dry-run',{method:'POST',body:{}});toast('Scout dry run '+(r.status||'started'));if(scoutPoll)clearInterval(scoutPoll);scoutPoll=setInterval(pollScout,1000);await pollScout()}catch(e){el('scoutRunStatus').textContent='Scout failed: '+e.message;toast(e.message)}}
async function pollScout(){try{const s=await api('/api/scout/status');const st=s.status||'idle';if(st==='running'){el('scoutRunStatus').textContent='Scout dry run running…';return}if(scoutPoll){clearInterval(scoutPoll);scoutPoll=null}if(st==='done'){el('scoutRunStatus').textContent=scoutSummary(s.report||{});toast('Scout dry run done');loadMind()}else if(st==='error'){el('scoutRunStatus').textContent='Scout failed: '+(s.error||'unknown')}else{el('scoutRunStatus').textContent='Scout idle'}}catch(e){if(scoutPoll){clearInterval(scoutPoll);scoutPoll=null}el('scoutRunStatus').textContent='Scout status unavailable'}}
async function memAction(action){try{const body={action};if(action==='add'){body.text=el('memText').value;body.tags=el('memTags').value.split(',').map(s=>s.trim()).filter(Boolean)}await api('/api/memory',{method:'POST',body});toast('Memory '+action+' ok');if(action==='add'){el('memText').value='';el('memTags').value=''}loadMemory();loadOverview()}catch(e){toast(e.message)}}
async function forgetFact(id){try{await api('/api/memory',{method:'POST',body:{action:'forget',id}});toast('Forgot '+id);loadMemory();loadOverview()}catch(e){toast(e.message)}}
async function gcRun(){try{const r=await api('/api/memory',{method:'POST',body:{action:'gc',days:Number(el('gcDays').value),dry_run:el('gcDry').value==='true'}});el('gcOut').textContent=JSON.stringify(r,null,2);toast('gc done');loadOverview()}catch(e){toast(e.message)}}
async function learnLatest(){try{const r=await api('/api/skills/learn',{method:'POST',body:{}});toast('Learned '+r.outcome.skill_name);loadMemory();loadOverview()}catch(e){toast(e.message)}}
async function loadEval(){try{const r=await api('/api/eval');el('evalOut').textContent=r.report?JSON.stringify({version:r.report.version,ok:r.report.ok,passed:r.report.passed,total:r.report.total,checks:r.report.checks_passed+'/'+r.report.checks_total},null,2):'No saved eval report yet — click Run eval.'}catch(e){toast(e.message)}}
async function runEval(){try{el('evalOut').textContent='Running offline eval suite…';const r=await api('/api/eval/run',{method:'POST',body:{}});const q=r.report;el('evalOut').textContent=JSON.stringify({version:q.version,ok:q.ok,passed:q.passed,total:q.total,checks:q.checks_passed+'/'+q.checks_total,scenarios:q.scenarios.map(s=>({name:s.name,passed:s.passed}))},null,2);toast('Eval '+(q.ok?'passed':'failed'));loadOverview()}catch(e){toast(e.message);el('evalOut').textContent=e.message}}
async function checkUpdate(){try{el('updOut').textContent='Checking…';const r=await api('/api/update');el('updOut').textContent=JSON.stringify(r,null,2)}catch(e){el('updOut').textContent=e.message}}

let orchData=null, orchPollId=null, routeProbes={};
function routeDot(res){if(!res)return '<span class="dot"></span>';return `<span class="dot ${res.connected?'ok':(res.reason==='missing_key'?'warn':'bad')}"></span>`}
async function probeRouteInto(elId, route){
  const target=el(elId);if(!target)return;
  if(!route){target.innerHTML='<span class="muted">Not configured</span>';return}
  const key=route.provider+'|'+route.base_url;
  if(routeProbes[key]){target.innerHTML=routeProbes[key];return}
  let res=null;try{res=await api('/api/models?provider='+encodeURIComponent(route.provider)+'&base_url='+encodeURIComponent(route.base_url))}catch(e){res={connected:false,error:e.message,reason:'error'}}
  const html=routeDot(res)+`<b>${esc(route.provider_name||route.provider)}</b> <span class="muted">${esc(route.model)}</span> <span class="muted">· ${esc(route.base_url)}</span> <span class="badge ${res.connected?'ok':'bad'}">${res.connected?'connected · '+res.count+' models':'not connected'}</span> <span class="muted">(${esc(route.role)} via ${esc(route.model_source||route.provider_source||'config')})</span>`;
  routeProbes[key]=html;target.innerHTML=html;
}
function renderOrchRoutes(d){
  const dir=el('orchDirector'),wrk=el('orchWorker');
  if(dir){dir.innerHTML='<span class="muted">Checking director connection…</span>';probeRouteInto('orchDirector',d.director)}
  if(wrk){wrk.innerHTML='<span class="muted">Checking worker connection…</span>';probeRouteInto('orchWorker',d.worker)}
  const cr=el('constructRoute');if(cr){cr.innerHTML='<span class="muted">Checking worker connection…</span>';probeRouteInto('constructRoute',d.worker)}
}
function renderOrchTargets(targets){
  const box=el('orchTargets');if(!box)return;
  if(!targets||!targets.length){box.innerHTML='<span class="muted">No targets selected — open PC Mind Map to select projects as context (greenfield design otherwise).</span>'}
  else box.innerHTML=targets.map(p=>`<span class="badge blue" title="${esc(p)}">${esc(p.split('/').filter(Boolean).pop()||p)} <a href="#" onclick="toggleMapSelection('${escAttr(p)}',false);return false" style="color:inherit;text-decoration:none">✕</a></span>`).join(' ');
  const note=el('orchWorkspaceNote');if(note&&orchData)note.textContent='Workspace: '+orchData.workspace+' · profile='+orchData.profile+(orchData.trusted?' (trusted hierarchy active)':' (locked: hierarchy config ignored — click developer in Sandbox or uh trust)');
}
function renderOrchPlan(plan){
  const meta=el('constructPlanMeta'),prev=el('orchPlanPreview');
  if(!plan){
    if(meta)meta.innerHTML='<span class="muted">No plan yet — design one in Orchestrator.</span>';
    if(prev)prev.innerHTML='<span class="muted">No plan yet.</span>';
    if(el('constructTasks'))el('constructTasks').innerHTML='';
    return;
  }
  const tasks=(plan.tasks||[]).map(t=>`<div class="taskrow"><div class="ttl">${esc(t.title)} <span class="badge ${taskStatusClass(t.status)}">${esc(t.status||'pending')}</span>${t.blast_radius!=null?` <span class="badge warn" title="${escAttr(t.codemap_note||'')}">blast ${t.blast_radius}</span>`:''}</div><div class="desc">${esc(t.description||'')}</div>${t.note?`<div class="desc">${esc(t.note)}</div>`:''}</div>`).join('');
  if(meta)meta.innerHTML=`<b>${esc(plan.project_name)}</b> <span class="muted">· ${esc(plan.model||'')} · ${esc(plan.created_at||'')}</span>${plan.restatement?`<div class="sp"></div><div><b>Restated goal:</b> ${esc(plan.restatement)}</div>`:''}${(plan.limits||[]).length?`<div class="sp"></div><div><b>Limits:</b> ${(plan.limits||[]).map(x=>`<span class="badge warn">${esc(x)}</span>`).join(' ')}</div>`:''}<div class="sp"></div><div>${esc(plan.summary||'')}</div><div class="sp"></div><div class="row">${(plan.stack||[]).map(x=>`<span class="badge">${esc(x)}</span>`).join('')}</div><div class="sp"></div><div class="muted">Goal: ${esc(plan.goal||'')}</div>${(plan.reuse||[]).length?`<div class="sp"></div><div><b>Reusing from this machine:</b> ${(plan.reuse||[]).map(r=>`<span class="badge ok" title="${escAttr(r.path)}">${esc(r.name||r.path)}</span> <span class="muted">${esc(r.why||'')}</span>`).join('<br>')}</div>`:''}`;
  if(prev)prev.innerHTML=`<b>${esc(plan.project_name)}</b>${plan.restatement?`<div class="sp"></div><div><b>Restated goal:</b> ${esc(plan.restatement)}</div>`:''}${(plan.limits||[]).length?`<div class="sp"></div><div><b>Limits:</b> ${(plan.limits||[]).map(x=>`<span class="badge warn">${esc(x)}</span>`).join(' ')}</div>`:''}${(plan.assumptions||[]).length?`<div class="sp"></div><div><b>Assumptions:</b> ${(plan.assumptions||[]).map(x=>`<span class="badge">${esc(x)}</span>`).join(' ')}</div>`:''}<div class="sp"></div><div class="muted">${esc(plan.summary||'')}</div><div class="sp"></div><div class="muted">${(plan.tasks||[]).length} task(s) · model ${esc(plan.model||'')}</div>${(plan.reuse||[]).length?`<div class="sp"></div><div><b>Reusing:</b> ${(plan.reuse||[]).map(r=>`<span class="badge ok" title="${escAttr((r.why||'')+' — '+r.path)}">${esc(r.name||r.path)}</span>`).join(' ')}</div>`:''}<div class="sp"></div>${(plan.tasks||[]).slice(0,4).map(t=>`<div class="kv"><span>${esc(t.title)}</span><span class="badge ${taskStatusClass(t.status)}">${esc(t.status||'pending')}</span></div>`).join('')}`;
  if(el('constructTasks'))el('constructTasks').innerHTML=tasks||'<span class="muted">No tasks in plan.</span>';
  const cr=el('constructPath');
  if(cr&&!cr.value.trim()&&orchData&&orchData.suggested_destination)cr.value=orchData.suggested_destination;
  if(cr&&orchData&&orchData.state&&orchData.state.update_target&&orchData.state.plan&&String(orchData.state.plan.goal||'').startsWith('Update the existing project')){cr.value=orchData.state.update_target;cr.title='Updating this build in place (set by Builds → Update)';}
}
function taskStatusClass(st){st=(st||'pending').toLowerCase();if(st==='done'||st==='merged')return 'ok';if(st==='failed')return 'bad';if(st==='running'||st==='partial'||st==='no_changes'||st==='merged_unverified'||st==='needs_tests')return 'warn';return ''}
function renderOrchChat(conv){
  const box=el('orchChat');if(!box)return;
  if(!conv||!conv.length){box.innerHTML='<span class="muted">No messages yet — describe your idea or click Analyze &amp; Design Plan.</span>';return}
  box.innerHTML=conv.map(m=>`<div class="msg ${m.role==='user'?'user':'assistant'}"><div class="who">${m.role==='user'?'you':'orchestrator'}</div>${esc(m.content)}</div>`).join('');
  box.scrollTop=box.scrollHeight;
}
function renderOrchState(d){
  if(!d)return;
  const st=d.state||{};
  renderOrchRoutes(d);
  renderOrchTargets(st.selected||[]);
  renderOrchChat(st.conversation||[]);
  renderOrchPlan(st.plan||null);
  const dest=el('constructPath');
  if(dest&&!dest.value.trim())dest.value=d.suggested_destination||'';
  const job=st.constructor;
  const status=el('constructStatus'),log=el('constructLog'),btn=el('constructStartBtn');
  if(status){
    if(!job){status.innerHTML=st.plan?'<span class="muted">Ready to start.</span>':'<span class="muted">No constructor job yet.</span>'}
    else{const cls=job.status==='running'?'warn':(job.status==='done'?'ok':(job.status==='partial'||job.status==='needs_tests'?'warn':'bad'));status.innerHTML=`<span class="dot ${job.status==='done'?'ok':job.status==='running'?'warn':'bad'}"></span> Job <b>${esc(job.id)}</b> <span class="badge ${cls}">${esc(job.status)}</span> · model ${esc(job.model||'')} · ${job.total_tasks?('step '+(job.step||0)+'/'+job.total_tasks+(job.current_task?' ('+esc(job.current_task)+')':'')+' · '):''}require_tests ${job.require_tests?'on':'off'} · worker_max_steps ${job.worker_max_steps||30}${(job.sources&&job.sources.length)?' · sources '+(job.sources||[]).map(s=>esc(s.as||s.name)).join(','):''} · merged ${job.merged||0} · unverified ${job.merged_unverified||0} · verified ${job.verified||0} · test-fail ${job.verify_failed||0} · failed ${job.failed||0} · empty ${job.empty||0} · project <code class="path">${esc(job.project_dir||'')}</code>${job.note?' · '+esc(job.note):''}`}
  }
  if(status&&job&&(job.status==='done'||job.status==='partial')&&(job.merged||job.merged_unverified))status.innerHTML+=` <button class="btn pri" onclick="showTab('builds',document.querySelector('#nav button[data-tab=builds]'))">Build ready — open in Builds</button>`;
  if(log&&job)log.textContent=(job.log||[]).join('\n')||'(no log yet)';
  if(btn)btn.disabled=!st.plan||(job&&job.status==='running');
  if(st.plan&&el('constructDestNote'))el('constructDestNote').textContent='Default destination (new folder): '+(d.suggested_destination||'');
  if(job&&job.status==='running'&&!orchPollId){orchPollId=setInterval(()=>loadOrchestrator(true),2000)}
  if((!job||job.status!=='running')&&orchPollId){clearInterval(orchPollId);orchPollId=null}
}
let orchPoteto=false;
function renderOrchPoteto(){const b=el('orchPotetoBtn');if(b){b.classList.toggle('pri',orchPoteto);b.setAttribute('aria-pressed',orchPoteto?'true':'false');b.textContent=orchPoteto?'🍥 Poteto mode: ON':'🍥 Poteto mode';}const n=el('orchPotetoNote');if(n)n.textContent=orchPoteto?'ON — pstack playbook + proof against the real artifact required':'Off — normal Orchestrator';}
function toggleOrchPoteto(){orchPoteto=!orchPoteto;renderOrchPoteto();toast('Poteto mode '+(orchPoteto?'ON':'OFF'));}
async function loadOrchestrator(silent){
  try{renderOrchPoteto();const d=await api('/api/orchestrator');orchData=d;routeProbes={};renderOrchState(d);renderConstructSources();if(silent!==true&&document.getElementById('sandbox').classList.contains('on'))loadSandbox();return d}
  catch(e){if(silent!==true)toast('Orchestrator: '+e.message)}
}
async function sendOrchChat(){
  const input=el('orchInput'),msg=input.value.trim();if(!msg){toast('Enter a message for the Orchestrator first');return}
  const b1=el('orchChatBtn'),b2=el('orchPlanBtn');if(b1)b1.disabled=true;if(b2)b2.disabled=true;
  el('orchStatus').textContent=(orchPoteto?'Poteto mode · ':'')+'Director model thinking…';
  try{const r=await api('/api/orchestrator/chat',{method:'POST',body:{message:msg,poteto:orchPoteto}});input.value='';routeProbes={};el('orchStatus').textContent='Reply received';await loadOrchestrator();toast('Orchestrator replied')}
  catch(e){toast(e.message);el('orchStatus').textContent=e.message}
  finally{if(b1)b1.disabled=false;if(b2)b2.disabled=false}
}
async function generateOrchPlan(){
  const input=el('orchInput');const goal=input.value.trim()||(orchData&&orchData.state&&orchData.state.goal)||'';
  if(!goal){toast('Enter a design brief first');return}
  const b1=el('orchChatBtn'),b2=el('orchPlanBtn');if(b1)b1.disabled=true;if(b2)b2.disabled=true;
  el('orchStatus').textContent=(orchPoteto?'Poteto mode · ':'')+'Designing plan with director model… this can take a moment';
  try{const r=await api('/api/orchestrator/plan',{method:'POST',body:{goal,poteto:orchPoteto}});routeProbes={};el('orchStatus').textContent=(orchPoteto?'Poteto mode · ':'')+'Plan created — open Constructor to build';const d=await loadOrchestrator();const st=(d&&d.state)||{};const isUpdate=st.update_target&&st.plan&&String(st.plan.goal||'').startsWith('Update the existing project');if(!isUpdate&&d&&d.suggested_destination)el('constructPath').value=d.suggested_destination;toast('Plan created: '+r.plan.project_name)}
  catch(e){toast('Plan failed: '+e.message);el('orchStatus').textContent=e.message}
  finally{if(b1)b1.disabled=false;if(b2)b2.disabled=false}
}
async function resetOrchestrator(){
  if(!confirm('Clear the current conversation, plan and constructor job? Selected map targets stay.'))return;
  try{await api('/api/orchestrator/reset',{method:'POST',body:{}});el('orchInput').value='';el('constructPath').value='';routeProbes={};await loadOrchestrator();toast('Orchestrator cleared')}catch(e){toast(e.message)}
}
function resetConstructPath(){if(orchData&&orchData.suggested_destination)el('constructPath').value=orchData.suggested_destination;else el('constructPath').value='';if(orchData&&orchData.suggested_destination)toast('Using fresh folder '+orchData.suggested_destination);}
let constructSourceList=[];
function renderConstructSources(){
  const box=el('constructSourceList');if(!box)return;
  if(!constructSourceList.length){const plan=orchData&&orchData.state&&orchData.state.plan;const job=orchData&&orchData.state&&orchData.state.constructor;const auto=(job&&job.sources&&job.sources.length?job.sources.map(s=>({name:s.as||s.name,path:s.path})):(plan&&plan.targets||[]).map(t=>({name:(t.split('/').filter(Boolean).pop()||t),path:t})));box.innerHTML=auto.length?auto.map(s=>`<span class="badge">.harness/sources/${esc(s.name)} ← <code class="path">${esc(s.path)}</code> <span class="muted">(automatic, from the Mind Map selection)</span></span>`).join('')+'<div class="muted">Used automatically. Add folders here only to override.</div>':'<span class="muted">No source folders — select projects on the PC Mind Map before designing the plan, or add one here.</span>';return}
  box.innerHTML=constructSourceList.map((s,i)=>`<span class="badge">.harness/sources/${esc(s.name)} ← <code class="path">${esc(s.path)}</code> <a href="#" onclick="removeConstructSource(${i});return false">✕</a></span>`).join('');
}
function addConstructSource(){
  const inp=el('constructSourcePath'),nameInp=el('constructSourceName');
  const path=(inp&&inp.value||'').trim();if(!path){toast('Enter a source folder path first');return}
  let name=(nameInp&&nameInp.value||'').trim()||path.replace(/\/+$/,'').split('/').filter(Boolean).pop()||'source';
  constructSourceList.push({path,as:name});if(inp)inp.value='';if(nameInp)nameInp.value='';renderConstructSources();
}
function removeConstructSource(i){constructSourceList.splice(i,1);renderConstructSources();}
async function startConstructor(){
  const path=el('constructPath').value.trim();
  const sandbox=el('constructSandbox')?el('constructSandbox').value:'';
  const req=el('constructRequireTests');
  const ws=el('constructWorkerMaxSteps');
  const body={path};if(sandbox)body.sandbox=sandbox;if(req)body.require_tests=req.checked;if(ws&&ws.value)body.worker_max_steps=Number(ws.value);if(constructSourceList.length)body.sources=constructSourceList.map(s=>({path:s.path,as:s.as}));
  const btn=el('constructStartBtn');if(btn)btn.disabled=true;el('constructStatus').textContent='Creating project and starting workers…';
  const live=setInterval(()=>{loadOrchestrator().catch(()=>{})},3000);
  try{const r=await api('/api/constructor/start',{method:'POST',body});toast('Constructor started: '+r.job.project_dir)}
  catch(e){toast('Constructor failed: '+e.message);el('constructStatus').textContent=e.message}
  finally{clearInterval(live);if(btn)btn.disabled=false;await loadOrchestrator()}
}
async function stopConstructor(){if(!confirm('Stop the running Constructor job? It stops after the current model call; Resume continues later.'))return;try{const r=await api('/api/constructor/stop',{method:'POST',body:{}});toast(r.message||'Stopping…');setTimeout(()=>loadOrchestrator(true),1500)}catch(e){toast(e.message)}}
async function resumeConstructor(){
  const job=orchData&&orchData.state&&orchData.state.constructor;
  if(!job){toast('No constructor job to resume');return}
  if(!confirm('Resume stopped Constructor job '+job.id+' on its failed/no_changes/skipped tasks?'))return;
  const btn=el('constructResumeBtn');if(btn)btn.disabled=true;
  el('constructStatus').textContent='Resuming job '+job.id+' on current destination HEAD…';
  // The resume call blocks until the run ends; refresh so the job shows "running" now, not its stale status.
  const live=setInterval(()=>{loadOrchestrator().catch(()=>{})},3000);setTimeout(()=>{loadOrchestrator().catch(()=>{})},800);
  try{const r=await api('/api/constructor/resume',{method:'POST',body:Object.assign({job_id:job.id},constructSourceList.length?{sources:constructSourceList.map(s=>({path:s.path,as:s.as}))}:{})});toast('Resume finished: '+((r.job||{}).status||''))}
  catch(e){toast('Resume failed: '+e.message);el('constructStatus').textContent=e.message}
  finally{clearInterval(live);if(btn)btn.disabled=false;await loadOrchestrator()}
}
async function verifyPromotionFromDashboard(){
  const plan=orchData&&orchData.state&&orchData.state.plan;
  const cid=plan&&plan.origin&&plan.origin.candidate_id;
  if(!cid){toast('No origin promotion plan to verify');return}
  if(!confirm('Generate and run Workbench pack promotion-verify-* at destination HEAD for candidate '+cid+'? All steps must pass to mark it built.'))return;
  const btn=el('constructVerifyPromotionBtn');if(btn)btn.disabled=true;
  el('constructStatus').textContent='Running promotion verification pack…';
  try{const r=await api('/api/mind/promotion/verify',{method:'POST',body:{candidate_id:cid}});toast('Promotion verify '+(r.ok?'passed — marked built':'failed')+' (run '+(r.run_id||'')+')');await loadOrchestrator();await loadMind()}
  catch(e){toast('Promotion verify failed: '+e.message);el('constructStatus').textContent=e.message;if(btn)btn.disabled=false}
}
// ---------------- PC Mind Map canvas ----------------
let mapData=null,mapSelected=new Set(),mapNodes=[],mapEdges=[],mapDimmed={},mapSelNode=null,mapRotX=-0.35,mapRotY=0.4,mapZoom=1,mapTargetZoom=1,mapDrag=false,mapLastX=0,mapLastY=0,mapMoved=0,mapHover=null,mapLoopStarted=false,mapW=900,mapH=640;
function updateMapBadge(ok,text){
  const b=el('mapOrchBadge');if(!b)return;
  b.innerHTML=`<span class="dot ${ok?'ok':'bad'}"></span>${esc(text||(ok?'Connected to Orchestrator':'Disconnected'))}`;
  b.className='badge '+(ok?'ok':'bad');
}
function buildMapGraph(){
  mapNodes=[];mapEdges=[];
  if(!mapData)return;
  const root={id:'__root',type:'root',name:(mapData.root||'PC').split('/').filter(Boolean).pop()||'PC',x:0,y:0,z:0,r:10,color:'#ffffff'};
  mapNodes.push(root);
  const domains=mapData.domains||[];
  const hubs=[];
  domains.forEach((d,i)=>{
    const ga=Math.PI*(3-Math.sqrt(5));const n=domains.length;
    const y=n<2?0:1-(i/(n-1))*2;const rad=Math.sqrt(Math.max(0,1-y*y));const t=ga*i;
    const hub={id:'hub:'+d.key,type:'hub',name:d.label,key:d.key,color:d.color,count:d.count,x:Math.cos(t)*rad*230,y:y*230,z:Math.sin(t)*rad*230,r:7.5};
    hubs.push(hub);mapNodes.push(hub);mapEdges.push([root,hub]);
  });
  for(const p of (mapData.projects||[])){
    let hub=hubs.find(h=>h.key===p.domain)||hubs[0];if(!hub)continue;
    const idx=(mapData.projects||[]).filter(x=>x.domain===p.domain).indexOf(p);
    const total=Math.max(1,hub.count);const ga=Math.PI*(3-Math.sqrt(5));
    const y=total<2?0:1-(idx/(total-1))*2;const rad=Math.sqrt(Math.max(0,1-y*y));const t=ga*idx;
    const spread=70+Math.min(total,30)*2.2;
    const node={id:p.id,type:'leaf',name:p.name,path:p.path,project:p,color:p.color,domain:p.domain,parent:hub,x:hub.x+Math.cos(t)*rad*spread,y:hub.y+y*spread,z:hub.z+Math.sin(t)*rad*spread,r:3.2+Math.sqrt(Math.max(1,p.files||1))*0.55};
    mapNodes.push(node);mapEdges.push([hub,node]);
  }
}
function resizeMapCanvas(){
  const c=el('mapCanvas');if(!c)return false;
  const rect=c.getBoundingClientRect();if(rect.width<10||rect.height<10)return false;
  const dpr=Math.min(window.devicePixelRatio||1,2);
  if(c.width!==Math.round(rect.width*dpr)||c.height!==Math.round(rect.height*dpr)){c.width=Math.round(rect.width*dpr);c.height=Math.round(rect.height*dpr)}
  mapW=rect.width;mapH=rect.height;
  const ctx=c.getContext('2d');ctx.setTransform(dpr,0,0,dpr,0,0);
  return true;
}
function drawMap(){
  const c=el('mapCanvas');if(!c)return;
  if(!el('mindmap').classList.contains('on')){requestAnimationFrame(drawMap);return}
  if(!resizeMapCanvas()){requestAnimationFrame(drawMap);return}
  const ctx=c.getContext('2d');mapZoom+=(mapTargetZoom-mapZoom)*0.12;
  if(!mapDrag)mapRotY+=0.0013;
  const W=mapW,H=mapH,FOV=900;
  const g=ctx.createRadialGradient(W/2,H*0.42,0,W/2,H*0.42,Math.max(W,H)*0.75);
  g.addColorStop(0,'#0e1424');g.addColorStop(1,'#060810');ctx.fillStyle=g;ctx.fillRect(0,0,W,H);
  const project=n=>{let cx=Math.cos(mapRotY),sx=Math.sin(mapRotY);let x1=n.x*cx+n.z*sx,z1=-n.x*sx+n.z*cx;let cy=Math.cos(mapRotX),sy=Math.sin(mapRotX);let y1=n.y*cy-z1*sy,z2=n.y*sy+z1*cy;const p=FOV/(FOV+z2);n.px=W/2+x1*p*mapZoom;n.py=H/2+y1*p*mapZoom;n.pz=z2;n.pp=p*mapZoom;};
  mapNodes.forEach(project);
  const anyDim=Object.values(mapDimmed).some(Boolean);
  const lit=n=>{if(n.type==='root')return true;const dom=n.type==='hub'?n.key:n.domain;return !anyDim||!mapDimmed[dom]};
  for(const [a,b] of mapEdges){const on=lit(b);const dep=Math.max(0,Math.min(1,(b.pz+340)/680));ctx.globalAlpha=(on?0.42:0.05)*(0.35+dep*0.65);ctx.strokeStyle=b.color;ctx.lineWidth=1;ctx.beginPath();ctx.moveTo(a.px,a.py);ctx.lineTo(b.px,b.py);ctx.stroke();}
  ctx.globalAlpha=1;
  const draws=[...mapNodes].sort((a,b)=>b.pz-a.pz);
  for(const n of draws){
    const on=lit(n);const dep=Math.max(0,Math.min(1,(n.pz+340)/680));const rr=Math.max(1.5,n.r*n.pp*(n.type==='root'?1:1));
    const sel=n.type==='leaf'&&mapSelected.has(n.path),hov=mapHover===n;
    let a=on?(0.55+dep*0.45):0.09;if(sel||hov)a=1;
    ctx.globalAlpha=a*(sel||hov?0.75:0.45);ctx.fillStyle=sel?'#3fb950':n.color;ctx.beginPath();ctx.arc(n.px,n.py,rr+(sel?8:hov?5:3),0,7);ctx.shadowBlur=sel?24:hov?16:10;ctx.shadowColor=sel?'#3fb950':n.color;ctx.fill();ctx.shadowBlur=0;
    ctx.globalAlpha=a;ctx.fillStyle=n.type==='root'?'#fff':n.color;ctx.beginPath();ctx.arc(n.px,n.py,rr,0,7);ctx.fill();
    if(sel){ctx.strokeStyle='#3fb950';ctx.lineWidth=2;ctx.beginPath();ctx.arc(n.px,n.py,rr+6,0,7);ctx.stroke();ctx.strokeStyle='#e8ecf5';ctx.lineWidth=1;ctx.beginPath();ctx.arc(n.px,n.py,rr+10,0,7);ctx.stroke();}
    else if(n.type==='leaf'&&n.project.git&&on){ctx.strokeStyle='#e8ecf5';ctx.globalAlpha=0.6*a;ctx.lineWidth=1;ctx.beginPath();ctx.arc(n.px,n.py,rr+2.5,0,7);ctx.stroke();}
    const showLabel=n.type!=='leaf'||sel||hov||n===mapSelNode;
    if(showLabel){ctx.globalAlpha=Math.min(1,a+0.35);ctx.fillStyle=n.type==='root'?'#fff':'#dfe5f2';ctx.font=(n.type==='root'?'700 15px ':n.type==='hub'?'600 12.5px ':'11px ')+'ui-monospace,"SF Mono",Menlo,monospace';ctx.textBaseline='middle';const raw=n.name,lbl=raw.length>26?raw.slice(0,25)+'…':raw;ctx.fillText(lbl,n.px+rr+7,n.py);}
  }
  ctx.globalAlpha=1;
  requestAnimationFrame(drawMap);
}
function pickMapNode(mx,my){
  let best=null,bestD=1e9;
  for(const n of mapNodes){const d=Math.hypot(n.px-mx,n.py-my);const lim=Math.max(12,n.r*n.pp+10);if(d<lim&&d<bestD){best=n;bestD=d}}
  return best;
}
function initMapCanvas(){
  const c=el('mapCanvas');if(!c||c.dataset.bound)return;c.dataset.bound='1';
  c.addEventListener('mousedown',e=>{mapDrag=true;mapLastX=e.clientX;mapLastY=e.clientY;mapMoved=0;c.style.cursor='grabbing'});
  window.addEventListener('mousemove',e=>{
    const c2=el('mapCanvas');if(!c2||!el('mindmap').classList.contains('on'))return;
    const r=c2.getBoundingClientRect();const mx=e.clientX-r.left,my=e.clientY-r.top;
    if(mapDrag){const dx=e.clientX-mapLastX,dy=e.clientY-mapLastY;mapLastX=e.clientX;mapLastY=e.clientY;mapMoved+=Math.abs(dx)+Math.abs(dy);mapRotY+=dx*0.006;mapRotX=Math.max(-1.3,Math.min(1.3,mapRotX+dy*0.004));}
    else{const n=pickMapNode(mx,my);mapHover=n&&n.type==='leaf'?n:null;c2.style.cursor=n?'pointer':'grab';}
  });
  c.addEventListener('mouseup',e=>{
    mapDrag=false;c.style.cursor='grab';
    if(mapMoved>4)return;
    const r=c.getBoundingClientRect();const n=pickMapNode(e.clientX-r.left,e.clientY-r.top);
    if(n&&n.type==='leaf'){mapSelNode=n;showMapDetail(n)}
  });
  c.addEventListener('wheel',e=>{e.preventDefault();mapTargetZoom=Math.max(0.5,Math.min(2.6,mapTargetZoom*(e.deltaY>0?0.9:1.1)));},{passive:false});
}
function renderMapLegend(){
  const box=el('mapLegend');if(!box||!mapData)return;
  box.innerHTML='<div class="muted" style="margin-bottom:4px">Domains (click to dim)</div>'+(mapData.domains||[]).map(d=>`<div class="legrow ${mapDimmed[d.key]?'off':''}" onclick="toggleMapDomain('${escAttr(d.key)}')"><span class="dot" style="background:${escAttr(d.color)}"></span><span>${esc(d.label)}</span><span class="n">${d.count}</span></div>`).join('');
}
function toggleMapDomain(key){mapDimmed[key]=!mapDimmed[key];renderMapLegend()}
function showMapDetail(n){
  const p=n.project;const box=el('mapDetail');if(!box)return;
  const sel=mapSelected.has(p.path);
  const items=(p.contents||[]).slice(0,18).map(it=>`<div class="row"><span class="ic">${it.dir?'▸':'·'}</span><span class="nm">${esc(it.name)}</span><span class="sz">${it.dir?it.items+' items':fmtBytes(it.size)}</span></div>`).join('');
  box.style.display='block';
  const cm=(mapData.codemaps||{})[p.path];const cmLine=cm?`<div class="muted">Code Map: ${cm.files} files · ${cm.symbols} symbols · ${cm.refs} refs · ${Math.round((cm.verified_share||0)*100)}% verified${cm.head_changed?' · stale':''}</div>`:'';
  box.innerHTML=`<div class="row" style="justify-content:space-between"><b>${esc(p.name)}</b><span class="badge" style="color:${escAttr(p.color)};border-color:${escAttr(p.color)}55">${esc(p.kind)}</span></div><div class="muted">${esc(p.domain_label)} · ${p.files} files · ${fmtBytes(p.bytes)} · ${p.age_days}d ago${p.git?' · git':''}</div>${cmLine}<div class="sp"></div><code class="path">${esc(p.path)}</code><div class="sp"></div><div class="row"><button class="btn ${sel?'':'pri'}" onclick="toggleMapSelection('${escAttr(p.path)}',${!sel})">${sel?'Deselect from Orchestrator':'Select for Orchestrator'}</button></div><div class="sp"></div><div class="muted">Top contents</div>${items||'<span class="muted">(empty)</span>'}`;
}
function fmtBytes(b){if(b>=1073741824)return (b/1073741824).toFixed(1)+' GB';if(b>=1048576)return (b/1048576).toFixed(1)+' MB';if(b>=1024)return Math.round(b/1024)+' KB';return (b||0)+' B'}
function renderMapSelected(){
  const box=el('mapSelected'),cnt=el('mapSelCount');if(!box)return;
  const arr=[...mapSelected];
  if(cnt)cnt.textContent=String(arr.length);
  if(!arr.length){box.innerHTML='<span class="muted">No targets selected — Orchestrator will design a greenfield project.</span>';return}
  box.innerHTML=arr.map(p=>`<span class="badge blue">${esc(p.split('/').filter(Boolean).pop()||p)} <a href="#" onclick="toggleMapSelection('${escAttr(p)}',false);return false" style="color:inherit;text-decoration:none">✕</a></span>`).join(' ');
  if(orchData&&orchData.state){orchData.state.selected=arr;renderOrchTargets(arr)}
}
async function toggleMapSelection(path,selected){
  try{const r=await api('/api/mindmap/select',{method:'POST',body:{path,selected}});mapSelected=new Set(r.selected||[]);renderMapSelected();if(mapSelNode&&mapSelNode.project&&mapSelNode.project.path===path)showMapDetail(mapSelNode);toast(selected?'Selected for Orchestrator: '+(path.split('/').filter(Boolean).pop()||path):'Deselected');if(orchData&&orchData.state)orchData.state.selected=[...mapSelected];}
  catch(e){toast(e.message)}
}
async function loadMindMap(refresh){
  updateMapBadge(true,'Connecting map…');
  try{
    const d=await api('/api/mindmap'+(refresh?'?refresh=1':''));mapData=d.map;mapData.codemaps=d.codemaps||{};mapSelected=new Set(d.selected||[]);
    buildMapGraph();renderMapLegend();renderMapSelected();
    el('mapSummary').textContent=(mapData.projects||[]).length+' projects · '+(mapData.domains||[]).length+' domains · root '+mapData.root+' · updated '+mapData.generated_at;
    updateMapBadge(d.orchestrator_connected!==false,'Connected to Orchestrator');
    if(orchData&&orchData.state){orchData.state.selected=[...mapSelected];renderOrchTargets([...mapSelected])}
    initMapCanvas();if(!mapLoopStarted){mapLoopStarted=true;requestAnimationFrame(drawMap)}
    if(refresh)toast('Mind map refreshed');
  }catch(e){updateMapBadge(false,'Map error');toast('Mind map: '+e.message)}
}
function resetMapView(){mapRotX=-0.35;mapRotY=0.4;mapTargetZoom=1;mapDimmed={};renderMapLegend();if(el('mapDetail'))el('mapDetail').style.display='none'}
// ---------------- Sandbox panel ----------------
let sandboxInfo=null;
async function loadSandbox(){
  try{
    const d=await api('/api/sandbox');sandboxInfo=d;
    const prof=el('sandboxProfileBadge');if(prof)prof.innerHTML=`<span class="dot ${d.profile==='developer'?'ok':(d.profile==='plan'?'warn':'')}"></span>${esc(d.profile)} · ${d.trusted?'trusted':'locked'}`;
    const sb=d.config.sandbox||{};const eff=d.effective_config.sandbox||{};
    if(el('sbMode'))el('sbMode').value=eff.mode||sb.mode||'auto';
    if(el('sbNetwork'))el('sbNetwork').checked=!!(eff.network!==undefined?eff.network:sb.network);
    if(el('sbBuildNetwork'))el('sbBuildNetwork').checked=!!(eff.build_network!==undefined?eff.build_network:sb.build_network);
    if(el('sbWritable'))el('sbWritable').value=(sb.writable||['.']).join(',');
    if(el('sbImage'))el('sbImage').value=sb.image||'ubuntu:24.04';
    const be=el('sandboxBackend');if(be)be.innerHTML=`<div class="kv"><span>active</span><span>${esc((d.sandbox||{}).active||'unknown')}</span></div><div class="kv"><span>backend</span><span>${esc((d.sandbox||{}).backend||'')}</span></div><div class="kv"><span>availability</span><span>${esc(d.backend_status||'')}</span></div><div class="kv"><span>workspace</span><span><code class="path">${esc(d.workspace||'')}</code></span></div><div class="kv"><span>profile</span><span>${esc(d.profile)} · ${d.trusted?'trusted':'locked'}</span></div>`;
    const [orch,caps,mcp,hooks]=await Promise.all([api('/api/orchestrator'),api('/api/capabilities'),api('/api/mcp'),api('/api/hooks')]);
    const resources=el('sandboxResources');
    if(resources){
      const routeRow=(label,r)=>`<div class="kv"><span>${label}</span><span id="sbRes_${label.replace(/[^a-z]/gi,'')}">${r?`<span class="dot"></span> ${esc(r.provider)}:${esc(r.model)}`:'<span class="muted">not configured</span>'}</span></div>`;
      resources.innerHTML=routeRow('Director model',orch.director)+routeRow('Worker model',orch.worker)+`<div class="kv"><span>Custom tools</span><span>${(caps.tools.custom||[]).length} configured</span></div><div class="kv"><span>Skills</span><span>${(caps.skills||[]).length} available</span></div><div class="kv"><span>MCP server surfaces</span><span>${esc(Object.keys(caps.mcp_server_surfaces||{}).join(', '))}</span></div><div class="kv"><span>API keys stored</span><span>${(await api('/api/keys')).keys.filter(k=>k.set).map(k=>k.provider).join(', ')||'none'}</span></div>`;
    }
    const mh=el('sandboxMcpHooks');
    if(mh){
      const servers=(mcp.raw&&mcp.raw.servers)||[];
      const hlist=hooks.hooks||[];
      mh.innerHTML='<b>MCP client servers</b>'+(servers.length?servers.map(s=>`<div class="kv"><span>${esc(s.name)} <span class="muted">${esc(s.command)}</span></span><button class="btn" onclick="sandboxToggleMcp('${escAttr(s.name)}',${s.enabled===false})">${s.enabled===false?'enable':'disable'}</button></div>`).join(''):'<div class="muted">none configured</div>')+'<div class="sp"></div><b>Hooks</b>'+(hlist.length?hlist.map((h,i)=>`<div class="kv"><span>${esc(h.event)} <span class="muted">${esc(h.command)}</span></span><button class="btn" onclick="sandboxToggleHook(${i},${!h.enabled})">${h.enabled?'disable':'enable'}</button></div>`).join(''):'<div class="muted">none configured</div>')+'<div class="muted">Hooks run only when the workspace is trusted (developer). MCP server enable/disable applies on next launch.</div>';
    }
    // probe routes in resource rows
    const rr=(id,r)=>{if(!r)return;const t=el(id);if(!t)return;const key=r.provider+'|'+r.base_url;const go=async()=>{let res=null;try{res=await api('/api/models?provider='+encodeURIComponent(r.provider)+'&base_url='+encodeURIComponent(r.base_url))}catch(e){res={connected:false}};routeProbes[key]=null;t.innerHTML=routeDot(res)+` ${esc(r.provider)}:${esc(r.model)} <span class="muted">${res.connected?'connected · '+(res.count||0)+' models':'not connected'}</span>`};go()};
    rr('sbRes_Directormodel',orch.director);rr('sbRes_Workermodel',orch.worker);
  }catch(e){toast('Sandbox: '+e.message)}
}
async function saveSandboxPolicy(){
  try{
    const body={sandbox:{mode:el('sbMode').value,network:el('sbNetwork').checked,build_network:el('sbBuildNetwork').checked,writable:el('sbWritable').value.split(',').map(s=>s.trim()).filter(Boolean),image:el('sbImage').value}};
    await api('/api/config',{method:'POST',body});el('sbSaveNote').textContent='Sandbox policy saved '+new Date().toLocaleTimeString();toast('Sandbox policy saved');loadSandbox();loadOverview();
  }catch(e){toast('Save sandbox: '+e.message);loadSandbox()}
}
async function setSandboxPreset(mode){
  try{const r=await api('/api/sandbox/preset',{method:'POST',body:{mode}});toast(mode==='safe'?'Safe testing enabled (plan/read-only, network off)':'Real work enabled (developer profile, trusted builds)');await loadSandbox();loadOverview();if(orchData)loadOrchestrator(true)}catch(e){toast(e.message)}
}
async function sandboxToggleMcp(name,enabled){try{await api('/api/mcp/toggle',{method:'POST',body:{name,enabled}});toast('MCP '+name+' '+(enabled?'enabled':'disabled'));loadSandbox()}catch(e){toast(e.message)}}
async function sandboxToggleHook(i,enabled){try{await api('/api/hooks/toggle',{method:'POST',body:{index:i,enabled}});toast('Hook updated');loadSandbox()}catch(e){toast(e.message)}}

let liveData=null,tracePollId=null;
function escAttr2(s){return escAttr(s)}
function liveSummary(e){
  if(e.content!==undefined&&e.content!==null){
    const c=typeof e.content==='string'?e.content:JSON.stringify(e.content);
    return c.replace(/\s+/g,' ').slice(0,320);
  }
  if(e.type==='model_call')return `model_call ${e.model||''} · ${e.total_tokens||0} tokens · ${e.finish_reason||''}`;
  if(e.type==='session_start')return `session started · model ${e.model||''} · provider ${e.provider||''}`;
  if(e.type==='session_end')return `session ended · ${e.reason||''}`;
  return JSON.stringify(e).slice(0,300);
}
function liveSourceLabel(s){return s==='worker'?'worker':s}
function renderLiveEvents(){
  const box=el('liveEvents');if(!box)return;
  if(!liveData){box.innerHTML='<span class="muted">No activity yet.</span>';return}
  const filt=el('trSource')?el('trSource').value:'';
  const evs=(liveData.events||[]).filter(e=>!filt||e.source===filt);
  if(!evs.length){box.innerHTML='<span class="muted">No events for this filter yet.</span>';return}
  const badgeClass=e=>e.source==='orchestrator'?'blue':(e.source==='constructor'?'warn':(e.source==='worker'?'ok':''));
  box.innerHTML=evs.map(e=>{
    const ts=String(e.ts||'').replace('T',' ').replace('Z','');
    const who=e.source==='orchestrator'?(e.role||'chat'):(e.source==='worker'?(e.task||e.session||'worker'):(e.session||e.type||''));
    return `<div class="msg"><div class="who"><span class="badge ${badgeClass(e)}">${esc(liveSourceLabel(e.source||'event'))}</span> ${esc(e.type||'')} ${e.role?('· '+esc(e.role)):''} <span class="muted">· ${esc(who)} · ${esc(ts)}</span></div><div>${esc(liveSummary(e))}</div></div>`;
  }).join('');
  box.scrollTop=box.scrollHeight;
}
async function loadLiveTrace(){
  try{
    const d=await api('/api/live?limit=160');liveData=d;
    const b=el('traceLiveBadge');
    if(b){b.className='badge ok';b.innerHTML=`<span class="dot ok"></span>live · ${new Date().toLocaleTimeString()}`}
    const meta=el('trMeta');
    if(meta){const n=(d.events||[]).length;const ws=(d.sessions||[]).filter(x=>x.kind==='worker').length;const st=d.active&&d.active.constructor_status;meta.textContent=`${n} event(s) · ${ws} worker session(s)${st?' · constructor '+st:''} · ${d.generated_at||''}`}
    renderLiveEvents();
  }catch(e){
    const b=el('traceLiveBadge');if(b){b.className='badge bad';b.innerHTML='<span class="dot bad"></span>trace error'}
    if(el('liveEvents'))el('liveEvents').innerHTML='<span class="muted">Trace error: '+esc(e.message)+'</span>';
  }
}
function ensureTracePoll(){
  if(tracePollId)return;
  tracePollId=setInterval(()=>{if(el('trace')&&el('trace').classList.contains('on'))loadLiveTrace()},1500);
}

let benchData=null,benchCurrentRun=null,benchCurrentRunId='',benchResultMap={},benchApproved={},benchChecked={},benchLogItem='',benchLogOffset=0,benchPollTimer=null,benchTermPinned=true,benchLastReport='';
function benchPackView(){if(!benchData)return null;return (benchData.packs||[]).find(p=>p.id===el('benchPack').value)||null}
function benchRiskBadge(cls){const map={read_only:'blue',build:'ok',writes:'warn',network:'bad'};const lab=cls||'refused';return `<span class="badge ${map[cls]||'bad'}">${esc(lab)}</span>`}
function benchShort(s,n){s=String(s||'');return s.length>n?s.slice(0,n-1)+'…':s}
function benchRenderItems(){
  const p=benchPackView();const tb=el('benchItemRows');if(!tb)return;
  if(!p){tb.innerHTML='<tr><td colspan="6" class="muted">No bench packs yet. Import a pack JSON or markdown spec below.</td></tr>';el('benchPackMeta').textContent='';el('benchRepairCards').innerHTML='';return}
  el('benchPackMeta').textContent=`${p.id} · ${p.title||''} · source ${p.source||'user'} · ${(p.items||[]).length} item(s)`;
  tb.innerHTML=(p.items||[]).map(it=>{
    const info=(p.item_info||{})[it.id]||{};const cls=info.class||'';const safe=!!info.safe&&!info.refused_reason;const approved=safe?!!benchChecked[it.id]:!!benchApproved[it.id];
    const res=(benchResultMap||{})[it.id]||'-';
    const dis=safe?'' : (approved?'':'disabled');
    const chk=`<input type="checkbox" ${approved?'checked':''} ${dis} onchange="benchToggleCheck('${escAttr(it.id)}',this.checked,${safe})" title="${safe?'Approve safe item':'Use Approve button first'}">`;
    const approveBtn=safe?'':(approved?'<span class="badge ok">approved ✓</span>':`<button class="btn" onclick="benchApproveItem('${escAttr(it.id)}')">Approve</button>`);
    const why=info.refused_reason?`<div class="muted" style="font-size:11px">${esc(info.refused_reason)}</div>`:'';
    return `<tr><td>${chk}${approveBtn}</td><td><b>${esc(it.title)}</b><div class="muted" style="font-size:11px">${esc(it.why||'')}</div></td><td>${benchRiskBadge(cls)}${why}</td><td><code class="path" title="${escAttr(it.cwd)}">${esc(benchShort(it.cwd,34))}</code></td><td><details><summary><code class="path">${esc(benchShort(it.command,70))}</code></summary><code class="path">${esc(it.command)}</code></details></td><td><span class="badge">${esc(res)}</span></td></tr>`;
  }).join('')||'<tr><td colspan="6" class="muted">Pack has no items.</td></tr>';
  benchRenderRepairs();
}
function benchToggleCheck(id,checked,safe){if(safe){benchChecked[id]=checked}else if(benchApproved[id]){benchChecked[id]=checked}else{benchChecked[id]=false;benchRenderItems()}}
function benchApproveSafe(){if(benchData&&benchData.batch_safe_allowed===false){toast('No sandbox active: approve items one by one.');return}const p=benchPackView();if(!p)return;for(const it of (p.items||[])){const info=(p.item_info||{})[it.id]||{};if(info.safe&&!info.refused_reason){benchChecked[it.id]=true}}benchRenderItems();toast('Approved all read_only/build items')}
function benchApproveItem(id){const p=benchPackView();if(!p)return;const it=(p.items||[]).find(x=>x.id===id);if(!it)return;if(!confirm('Approve this item to run in the sandbox?\n\ncwd: '+it.cwd+'\ncommand: '+it.command))return;benchApproved[id]=true;benchChecked[id]=true;benchRenderItems()}
function benchRenderRepairs(){
  const box=el('benchRepairCards');if(!box)return;if(!benchCurrentRun){box.innerHTML='';return}
  const runId=benchCurrentRun.id;let html='';
  for(const it of (benchCurrentRun.items||[])){
    for(const r of (it.repairs||[])){
      const st=r.status||'';const applied=!!r.applied;
      const cls=st==='rejected'?'bad':(st==='pending'?'warn':'ok');
      const cwdFrom=r.old_cwd||it.cwd||'';const cwdTo=(r.proposed_cwd===null||r.proposed_cwd===undefined)?cwdFrom:r.proposed_cwd;
      const cmdFrom=r.old_command||it.command||'';const cmdTo=r.proposed_command||'';
      const label=st==='applied_auto'?'auto-applied':(st==='applied_approved'?'approved & applied':st);
      html+=`<div class="card" style="margin-top:10px"><h3>Repair · ${esc(it.title)} <span class="badge ${cls}">${esc(label)}</span></h3><div class="muted">${esc(r.proposed_reason||r.gate_detail||'')}</div><div class="sp"></div><pre style="margin:0">cwd: - ${esc(cwdFrom)}\n     + ${esc(cwdTo)}\ncommand: - ${esc(cmdFrom)}\n         + ${esc(cmdTo)}</pre><div class="row" style="margin-top:8px"><span class="muted">gate: ${esc(r.gate_detail||'')}</span>${st==='pending'?`<button class="btn pri" onclick="benchApproveRepair('${escAttr(runId)}','${escAttr(it.id)}')">Approve repair &amp; rerun</button>`:''}${applied?'<span class="badge ok">applied</span>':'<span class="badge warn">not applied</span>'}</div></div>`;
    }
  }
  box.innerHTML=html;
}
function benchTermSet(text,append){const t=el('benchTerminal');if(!t)return;if(append){t.textContent+=text}else{t.textContent=text}if(benchTermPinned)t.scrollTop=t.scrollHeight}
async function loadBench(){
  try{
    const d=await api('/api/bench/packs');benchData=d;
    el('benchEnabled').checked=!!d.enabled;
    const sel=el('benchPack');const prev=sel.value;
    sel.innerHTML=(d.packs||[]).map(p=>`<option value="${escAttr(p.id)}">${esc(p.title||p.id)} (${esc(p.source||'user')})</option>`).join('');
    if(prev&&(d.packs||[]).some(p=>p.id===prev))sel.value=prev;else if((d.packs||[]).length)sel.value=d.packs[0].id;
    const sg=el('benchSuggestions');if(sg){const sug=d.suggestions||[];sg.innerHTML=sug.length?sug.map(p=>`<div class="kv"><span><b>${esc(p.title||p.id)}</b> <span class="badge">${esc(p.source)}</span> <span class="muted">${esc(p.id)}</span></span><span><button class="btn" onclick="benchOpenSuggestion('${escAttr(p.id)}')">Open</button> <button class="btn" onclick="benchDeleteId('${escAttr(p.id)}')">Delete</button></span></div>`).join('')+(sug.filter(p=>String(p.id).startsWith('job-construct-')).length>1?`<div class="sp"></div><button class="btn" onclick="benchClearJobPacks()">Clear old job packs (keep the newest)</button>`:''):'<span class="muted">No UH-generated suggestions yet.</span>';sg.parentElement.style.display=d.enabled?'':'none'}
    el('benchStatus').textContent=`bench ${d.enabled?'ON':'OFF'} · ${d.count||0} pack(s) · sandbox ${d.sandbox_backend||'none'} · roots: ${(d.roots||[]).join(', ')||'(none)'}`;
    if(el('benchRunBtn'))el('benchRunBtn').disabled=!d.enabled;
    const asb=el('benchApproveSafeBtn');if(asb){const allow=!!d.batch_safe_allowed;asb.disabled=!allow;asb.title=allow?'Approve all read_only/build items':'No sandbox active: approve items one by one.';asb.textContent=allow?'Approve all safe':'Approve all safe (no sandbox)';}
    if(!benchCurrentRun){(benchChecked={});(benchApproved={});}
    selectBenchPack();
  }catch(e){el('benchStatus').textContent='Bench unavailable: '+e.message}
}
function benchOpenSuggestion(id){const sel=el('benchPack');if(sel){sel.value=id;selectBenchPack()}}
function selectBenchPack(){benchChecked={};benchApproved={};benchResultMap={};benchRenderItems()}
async function toggleBench(enabled){try{const r=await api('/api/bench/toggle',{method:'POST',body:{enabled:!!enabled}});toast('Bench '+(r.enabled?'ON':'OFF'));await loadBench()}catch(e){toast('Bench toggle: '+e.message);el('benchEnabled').checked=!enabled}}
async function benchDeleteId(id){if(!confirm('Delete bench pack '+id+'?'))return;try{await api('/api/bench/packs/'+encodeURIComponent(id),{method:'DELETE'});toast('Deleted '+id)}catch(e){toast('Delete failed: '+e.message)}benchCurrentRun=null;await loadBench()}
async function benchClearJobPacks(){const d=await api('/api/bench/packs');const ids=(d.suggestions||[]).map(p=>String(p.id)).filter(i=>i.startsWith('job-construct-')).sort();const old=ids.slice(0,-1);if(!old.length)return;if(!confirm('Delete '+old.length+' old Constructor job pack(s)? The newest one is kept.'))return;let n=0;for(const id of old){try{await api('/api/bench/packs/'+encodeURIComponent(id),{method:'DELETE'});n++}catch(e){}}toast('Deleted '+n+' old job pack(s)');benchCurrentRun=null;await loadBench()}
async function deleteBenchPack(){const p=benchPackView();if(!p)return;if(!confirm('Delete bench pack '+p.id+'?'))return;try{await api('/api/bench/packs/'+encodeURIComponent(p.id),{method:'DELETE'});toast('Deleted '+p.id);benchCurrentRun=null;await loadBench()}catch(e){toast('Delete failed: '+e.message)}}
async function benchImport(usePath){const path=(el('benchImportPath').value||'').trim();const text=el('benchImportText').value||'';const body=usePath?{path}:{text};if(usePath&&!path){toast('Enter a path to import');return}if(!usePath&&!text.trim()){toast('Paste a pack JSON or markdown first');return}try{const r=await api('/api/bench/import',{method:'POST',body});toast('Imported '+(r.pack||{}).id);el('benchImportPath').value='';el('benchImportText').value='';await loadBench();if(r.pack&&r.pack.id){el('benchPack').value=r.pack.id;selectBenchPack()}}catch(e){toast('Import failed: '+e.message)}}
async function benchRunSelected(){const p=benchPackView();if(!p)return;if(benchData&&!benchData.enabled){toast('Bench is OFF');return}const ids=Object.keys(benchChecked).filter(k=>benchChecked[k]&&(p.items||[]).some(it=>it.id===k));if(!ids.length){toast('Select at least one approved item');return}const approvals={};for(const id of ids){const info=(p.item_info||{})[id]||{};if(info.class)approvals[id]=[info.class]}try{const r=await api('/api/bench/run',{method:'POST',body:{pack:p.id,items:ids,approvals}});benchCurrentRun=null;benchResultMap={};benchLogItem='';benchLogOffset=0;benchLastReport='';benchTermSet('Starting '+r.run_id+'…',false);el('benchRunStatus').textContent='Starting…';el('benchStopBtn').style.display='inline-block';el('benchRunBtn').disabled=true;if(el('benchReportNote'))el('benchReportNote').textContent='';benchPollRun(r.run_id)}catch(e){toast('Run failed: '+e.message);el('benchRunStatus').textContent=e.message}}
async function benchPollRun(runId){
  if(benchPollTimer){clearTimeout(benchPollTimer);benchPollTimer=null}
  if(benchCurrentRunId!==runId)return;
  try{
    const d=await api('/api/bench/runs/'+encodeURIComponent(runId));const run=d.run;benchCurrentRun=run;
    const map={};for(const it of (run.items||[]))map[it.id]=it.status;benchResultMap=map;
    el('benchRunStatus').textContent=`${run.id} · ${run.status} · ${(run.duration_ms/1000).toFixed(1)}s`;
    benchRenderItems();benchRenderRepairs();
    const running=(run.items||[]).find(i=>i.status==='running');
    let active=running;
    if(!active){const done=(run.items||[]).filter(i=>i.status!=='pending'&&i.status!=='skipped');active=done.length?done[done.length-1]:null}
    if(active){
      if(benchLogItem!==active.id){benchLogItem=active.id;benchLogOffset=0;benchTermSet('',false)}
      const lg=await api('/api/bench/runs/'+encodeURIComponent(runId)+'/log?item='+encodeURIComponent(active.id)+'&offset='+benchLogOffset);
      if(lg.log){benchTermSet(lg.log,true)}
      benchLogOffset=lg.offset||benchLogOffset;
      el('benchTermMeta').textContent=active.id+' · '+(active.status||'')+' · '+lg.offset+' bytes';
    }
    if(run.status==='running'){benchPollTimer=setTimeout(()=>benchPollRun(runId),500)}
    else{
      el('benchStopBtn').style.display='none';el('benchRunBtn').disabled=!(benchData&&benchData.enabled);
      try{const rep=await api('/api/bench/runs/'+encodeURIComponent(runId)+'/report');if(benchCurrentRunId===runId){benchLastReport=rep.markdown||'';if(el('benchReportNote'))el('benchReportNote').textContent=benchLastReport?'Report ready ('+benchLastReport.length+' chars)':'Report empty'}}catch(_){}
    }
  }catch(e){el('benchRunStatus').textContent='Poll error: '+e.message;if(benchCurrentRunId===runId){benchPollTimer=setTimeout(()=>benchPollRun(runId),1000)}}
}
async function benchStop(){if(!benchCurrentRunId)return;try{await api('/api/bench/runs/'+encodeURIComponent(benchCurrentRunId)+'/stop',{method:'POST',body:{}});toast('Stop requested')}catch(e){toast('Stop failed: '+e.message)}}
async function benchApproveRepair(runId,itemId){try{const r=await api('/api/bench/runs/'+encodeURIComponent(runId)+'/repair/'+encodeURIComponent(itemId)+'/approve',{method:'POST',body:{}});toast('Repair approved — rerunning '+r.run_id);benchCurrentRunId=r.run_id;benchCurrentRun=null;benchResultMap={};benchLogItem='';benchLogOffset=0;benchLastReport='';benchTermSet('Starting repair rerun '+r.run_id+'…',false);el('benchStopBtn').style.display='inline-block';el('benchRunBtn').disabled=true;benchPollRun(r.run_id)}catch(e){toast('Approve repair failed: '+e.message)}}
async function benchCopyReport(){if(!benchCurrentRunId){toast('No run selected');return}try{if(!benchLastReport){const rep=await api('/api/bench/runs/'+encodeURIComponent(benchCurrentRunId)+'/report');benchLastReport=rep.markdown||''}if(!benchLastReport){toast('No report yet');return}if(navigator.clipboard&&navigator.clipboard.writeText){await navigator.clipboard.writeText(benchLastReport)}else{const ta=document.createElement('textarea');ta.value=benchLastReport;document.body.appendChild(ta);ta.select();document.execCommand('copy');ta.remove()}toast('Report copied to clipboard');if(el('benchReportNote'))el('benchReportNote').textContent='Copied report ('+benchLastReport.length+' chars)'}catch(e){toast('Copy report failed: '+e.message)}}
async function loadBenchHistory(){try{const d=await api('/api/bench/runs');const runs=d.runs||[];el('benchHistory').innerHTML=runs.length?`<table><thead><tr><th>run</th><th>pack</th><th>status</th><th>duration</th><th>started</th><th></th></tr></thead><tbody>${runs.map(r=>`<tr><td><code class="path">${esc(r.id)}</code></td><td>${esc(r.pack_id)}</td><td><span class="badge ${r.status==='passed'?'ok':(r.status==='failed'?'bad':'warn')}">${esc(r.status)}</span></td><td>${((r.duration_ms||0)/1000).toFixed(1)}s</td><td class="muted">${esc(r.started_at||'')}</td><td><button class="btn" onclick="benchOpenRun('${escAttr(r.id)}')">Open</button></td></tr>`).join('')}</tbody></table>`:'<span class="muted">No bench runs yet.</span>'}catch(e){el('benchHistory').innerHTML='<span class="bad">'+esc(e.message)+'</span>'}}
async function benchOpenRun(runId){try{const d=await api('/api/bench/runs/'+encodeURIComponent(runId));benchCurrentRunId=runId;benchCurrentRun=d.run;benchResultMap={};for(const it of (d.run.items||[]))benchResultMap[it.id]=it.status;benchLogItem='';benchLogOffset=0;benchLastReport='';benchRenderItems();benchRenderRepairs();el('benchRunStatus').textContent=`${d.run.id} · ${d.run.status}`;el('benchStopBtn').style.display='none';try{const rep=await api('/api/bench/runs/'+encodeURIComponent(runId)+'/report');benchLastReport=rep.markdown||'';if(el('benchReportNote'))el('benchReportNote').textContent='Report ready ('+benchLastReport.length+' chars)'}catch(_){}}catch(e){toast('Open run failed: '+e.message)}}
const benchTermEl=el('benchTerminal');if(benchTermEl)benchTermEl.addEventListener('scroll',()=>{benchTermPinned=(benchTermEl.scrollHeight-benchTermEl.scrollTop-benchTermEl.clientHeight)<24});
setupNav();loadOverview();setInterval(()=>{if(el('overview').classList.contains('on'))loadOverview()},5000);
</script></body></html>"##;

#[cfg(test)]
mod token_tests {
    use super::ct_eq;

    #[test]
    fn ct_eq_compares_equal_unequal_and_lengths() {
        assert!(ct_eq("uh-secret-token", "uh-secret-token"));
        assert!(!ct_eq("uh-secret-token", "uh-secret-tokeN"));
        assert!(!ct_eq("short", "longer-token"));
        assert!(!ct_eq("", "nonempty"));
        assert!(ct_eq("", ""));
    }
}

#[cfg(test)]
mod dashboard_version_tests {
    use super::*;

    #[test]
    fn restart_token_must_be_hex_of_sane_length() {
        assert!(valid_restart_token(&"ab".repeat(24)));
        assert!(!valid_restart_token("short"));
        assert!(!valid_restart_token(&format!("{}zz", "ab".repeat(20))));
        assert!(!valid_restart_token(&"a".repeat(200)));
    }

    #[test]
    fn stale_binary_warning_compares_running_and_installed_versions() {
        assert_eq!(stale_binary_warning("0.14.1", Some("0.14.1")), None);
        assert_eq!(stale_binary_warning("0.14.1", None), None);
        let msg = stale_binary_warning("0.12.0", Some("0.14.1")).unwrap();
        assert_eq!(
            msg,
            "Dashboard v0.12.0 is stale: installed v0.14.1. Restart `uh dashboard`."
        );
        assert_eq!(
            parse_binary_version_output("ultimate-harness 0.14.1 (binary: uh)\n").as_deref(),
            Some("0.14.1")
        );
        assert_eq!(parse_binary_version_output("garbage"), None);
    }
}

#[cfg(test)]
mod phase_b_dashboard_tests {
    #[test]
    fn orchestrator_plan_preview_shows_intake_fields() {
        let html = super::HTML;
        assert!(html.contains("Restated goal:"), "missing restated goal");
        assert!(
            html.contains("plan.restatement"),
            "missing restatement render"
        );
        assert!(html.contains("plan.limits"), "missing limits render");
        assert!(
            html.contains("plan.assumptions"),
            "missing assumptions render"
        );
    }
}
