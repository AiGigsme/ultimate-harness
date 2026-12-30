//! External company harness adapters (M1): `claude_local`, `codex_local`,
//! `process` and `http`.
//!
//! These mirror Flywheel's adapters: they spawn the vendor CLI/command or send
//! a webhook, receive the run prompt with the per-run company MCP server, parse
//! stream-json/JSONL output for usage/session/cost, and return a normalized
//! outcome for the executor.

use crate::company::model::{Agent, CompanyState, Run, RunStatus, RunUsage, Task};
use crate::company::store::CompanyStore;
use crate::sandbox::{ResolvedSandbox, SandboxMode, SandboxPolicy};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default)]
pub struct HarnessOutcome {
    pub ok: bool,
    pub summary: Option<String>,
    pub failure_code: Option<String>,
    pub failure_message: Option<String>,
    pub usage: RunUsage,
    pub cost_usd: Option<f64>,
    pub cost_cents: Option<f64>,
    pub cost_status: Option<String>,
    pub billing: Option<String>,
    pub session_id: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
}

pub struct AdapterInput<'a> {
    pub store: &'a CompanyStore,
    pub state: &'a CompanyState,
    pub run: &'a Run,
    pub agent: &'a Agent,
    pub task: Option<&'a Task>,
    pub prompt: &'a str,
    pub system_prompt: &'a str,
    pub workdir: &'a Path,
    pub shared_dir: Option<&'a Path>,
    pub key: Option<&'a str>,
}

pub fn supported_kinds() -> &'static [&'static str] {
    &["uh_local", "claude_local", "codex_local", "process", "http"]
}

pub fn validate_config(kind: &str, config: &Value) -> Result<(), String> {
    if !config.is_object() {
        return Err("harness config must be a JSON object".to_string());
    }
    match kind {
        "uh_local" => Ok(()),
        "claude_local" | "codex_local" => {
            if !allow_unsandboxed(config) {
                return Err(format!(
                    "{kind} launches its vendor CLI outside UH's OS sandbox; set config.allowUnsandboxed=true to acknowledge and enable it"
                ));
            }
            Ok(())
        }
        "process" => {
            let cmd = config.get("command").and_then(|v| v.as_str()).unwrap_or("");
            if cmd.trim().is_empty() {
                return Err("process harness requires config.command".to_string());
            }
            if let Some(raw) = config
                .get("sandbox")
                .or_else(|| config.get("sandboxMode"))
                .and_then(|v| v.as_str())
            {
                SandboxMode::parse(raw)?;
            }
            if let Some(net) = config
                .get("network")
                .or_else(|| config.get("sandboxNetwork"))
            {
                if !net.is_boolean() && !net.is_null() {
                    return Err("process harness network must be a boolean".to_string());
                }
            }
            if let Some(writable) = config.get("sandboxWritable") {
                if !writable.is_array() {
                    return Err("process harness sandboxWritable must be an array".to_string());
                }
            }
            Ok(())
        }
        "http" => {
            let url = config.get("url").and_then(|v| v.as_str()).unwrap_or("");
            if !url.starts_with("http://") && !url.starts_with("https://") {
                return Err(
                    "http harness requires config.url starting with http:// or https://"
                        .to_string(),
                );
            }
            if let Some(method) = config.get("method").and_then(|v| v.as_str()) {
                if !method.eq_ignore_ascii_case("POST") && !method.eq_ignore_ascii_case("PUT") {
                    return Err("http harness method must be POST or PUT".to_string());
                }
            }
            if let Some(headers) = config.get("headers") {
                if !headers.is_object() {
                    return Err("http harness headers must be a JSON object".to_string());
                }
            }
            Ok(())
        }
        other => Err(format!(
            "unknown harness `{other}` (supported: {})",
            supported_kinds().join(", ")
        )),
    }
}

fn allow_unsandboxed(config: &Value) -> bool {
    config
        .get("allowUnsandboxed")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

pub fn find_on_path(command: &str) -> Option<String> {
    let command = command.trim();
    if command.is_empty() {
        return None;
    }
    let direct = Path::new(command);
    if command.contains('/') || direct.is_absolute() {
        return is_executable_file(direct).then(|| command.to_string());
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(command);
        if is_executable_file(&candidate) {
            return Some(candidate.to_string_lossy().to_string());
        }
    }
    None
}

fn resolve_claude_binary(config: &Value) -> Option<String> {
    if let Some(cmd) = config.get("command").and_then(|v| v.as_str()) {
        if !cmd.trim().is_empty() {
            return find_on_path(cmd);
        }
    }
    if let Some(home) = home_dir() {
        let local = home.join(".claude").join("local").join("claude");
        if is_executable_file(&local) {
            return Some(local.to_string_lossy().to_string());
        }
    }
    find_on_path("claude")
}

fn resolve_codex_binary(config: &Value) -> Option<String> {
    if let Some(cmd) = config.get("command").and_then(|v| v.as_str()) {
        if !cmd.trim().is_empty() {
            return find_on_path(cmd);
        }
    }
    find_on_path("codex")
}

/// Whether this agent's harness can actually be started right now.
pub fn is_configured(agent: &Agent) -> bool {
    let kind = agent.harness.kind.as_str();
    let config = &agent.harness.config;
    if validate_config(kind, config).is_err() {
        return false;
    }
    match kind {
        "uh_local" => true,
        "claude_local" => resolve_claude_binary(config).is_some(),
        "codex_local" => resolve_codex_binary(config).is_some(),
        "process" => config
            .get("command")
            .and_then(|v| v.as_str())
            .is_some_and(|c| find_on_path(c).is_some()),
        "http" => true,
        _ => false,
    }
}

pub fn prompt_with_skill_bodies(state: &CompanyState, prompt: &str) -> String {
    if state.skills.is_empty() {
        return prompt.to_string();
    }
    let mut out = prompt.to_string();
    out.push_str("\n\n## Skill reference\n");
    for skill in &state.skills {
        out.push_str(&format!(
            "\n### Skill: {} ({})\n{}\n",
            skill.slug, skill.description, skill.body
        ));
    }
    out
}

fn allow_env_var(key: &str) -> bool {
    matches!(
        key,
        "PATH"
            | "HOME"
            | "USER"
            | "LOGNAME"
            | "SHELL"
            | "TMPDIR"
            | "TMP"
            | "TEMP"
            | "LANG"
            | "LC_ALL"
            | "LC_CTYPE"
            | "TERM"
            | "SSH_AUTH_SOCK"
            | "CLAUDE_CONFIG_DIR"
            | "CODEX_HOME"
            | "SystemRoot"
            | "PATHEXT"
            | "USERPROFILE"
            | "APPDATA"
            | "LOCALAPPDATA"
    ) || key.starts_with("XDG_")
}

fn base_env() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (k, v) in std::env::vars() {
        if allow_env_var(&k) {
            out.push((k, v));
        }
    }
    out
}

fn run_identity_env(input: &AdapterInput<'_>) -> Vec<(String, String)> {
    let key = input.key.unwrap_or("");
    let company_id = input.state.company.slug.clone();
    let mut out = vec![
        (
            "UH_COMPANY_HOME".to_string(),
            input.store.home.to_string_lossy().to_string(),
        ),
        ("UH_COMPANY_ID".to_string(), company_id.clone()),
        ("UH_COMPANY_AGENT_ID".to_string(), input.agent.id.clone()),
        ("UH_COMPANY_RUN_ID".to_string(), input.run.id.clone()),
        (
            "UH_COMPANY_WAKE_REASON".to_string(),
            input.run.wake_reason.clone(),
        ),
        (
            "UH_COMPANY_AGENT_CLAIMS".to_string(),
            input.agent.claims.join(","),
        ),
        ("UH_COMPANY_API_KEY".to_string(), key.to_string()),
        ("FLYWHEEL_COMPANY_ID".to_string(), company_id),
        ("FLYWHEEL_AGENT_ID".to_string(), input.agent.id.clone()),
        ("FLYWHEEL_RUN_ID".to_string(), input.run.id.clone()),
        (
            "FLYWHEEL_WAKE_REASON".to_string(),
            input.run.wake_reason.clone(),
        ),
        (
            "FLYWHEEL_AGENT_CLAIMS".to_string(),
            input.agent.claims.join(","),
        ),
        ("FLYWHEEL_API_KEY".to_string(), key.to_string()),
    ];
    if let Some(task) = input.task {
        out.push(("UH_COMPANY_TASK_ID".to_string(), task.id.clone()));
        out.push(("FLYWHEEL_TASK_ID".to_string(), task.id.clone()));
    }
    if let Ok(url) = std::env::var("UH_COMPANY_API_URL") {
        out.push(("UH_COMPANY_API_URL".to_string(), url));
    }
    out
}

fn merged_env(input: &AdapterInput<'_>, extra: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut map: HashMap<String, String> = HashMap::new();
    for (k, v) in base_env() {
        map.insert(k, v);
    }
    // Provider keys are not inherited by default; explicit config.env wins if present.
    map.remove("ANTHROPIC_API_KEY");
    map.remove("OPENAI_API_KEY");
    map.remove("CODEX_API_KEY");
    if let Some(config_env) = input
        .agent
        .harness
        .config
        .get("env")
        .and_then(|v| v.as_object())
    {
        for (k, v) in config_env {
            if let Some(s) = v.as_str() {
                map.insert(k.clone(), s.to_string());
            }
        }
    }
    for (k, v) in run_identity_env(input) {
        map.insert(k, v);
    }
    for (k, v) in extra {
        map.insert(k, v);
    }
    let mut out: Vec<(String, String)> = map.into_iter().collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn company_binary(agent: &Agent) -> String {
    if let Some(v) = agent
        .harness
        .config
        .get("uh_bin")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        return v.to_string();
    }
    if let Ok(v) = std::env::var("UH_COMPANY_BIN") {
        if !v.trim().is_empty() {
            return v;
        }
    }
    std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "uh".to_string())
}

fn write_mcp_config(input: &AdapterInput<'_>) -> Result<PathBuf, String> {
    let key = input.key.unwrap_or("");
    let mcp_json = json!({
        "mcpServers": {
            "flywheel": {
                "command": company_binary(input.agent),
                "args": [
                    "company",
                    "mcp",
                    "--run",
                    input.run.id,
                    "--home",
                    input.store.home.to_string_lossy()
                ],
                "env": {
                    "UH_COMPANY_API_KEY": key,
                }
            }
        }
    });
    let path = input.store.run_dir(&input.run.id).join("mcp.json");
    input.store.write_private(
        &path,
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&mcp_json).unwrap_or_else(|_| "{}".into())
        ),
    )?;
    Ok(path)
}

struct ChildOutput {
    exit_code: Option<i32>,
    success: bool,
    timed_out: bool,
    stdout: String,
    stderr: String,
    spawn_error: Option<String>,
}

fn read_limited(reader: impl Read, limit: usize) -> String {
    let mut buf = Vec::new();
    let _ = reader.take(limit as u64).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).to_string()
}

#[cfg(unix)]
fn kill_child_group(child: &mut std::process::Child) {
    let pid = child.id() as i32;
    if pid > 0 {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        unsafe {
            kill(-pid, 9);
        }
    }
    let _ = child.kill();
}

#[cfg(not(unix))]
fn kill_child_group(child: &mut std::process::Child) {
    let _ = child.kill();
}

fn wait_child_output(rx: &mpsc::Receiver<String>, deadline: Instant) -> Option<String> {
    let now = Instant::now();
    if now >= deadline {
        return match rx.try_recv() {
            Ok(s) => Some(s),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(String::new()),
        };
    }
    match rx.recv_timeout(deadline.saturating_duration_since(now)) {
        Ok(s) => Some(s),
        Err(mpsc::RecvTimeoutError::Timeout) => None,
        Err(mpsc::RecvTimeoutError::Disconnected) => Some(String::new()),
    }
}

fn run_child(
    command: &str,
    args: &[String],
    cwd: &Path,
    envs: &[(String, String)],
    stdin_text: &str,
    timeout: Duration,
    cancel: Option<&Path>,
) -> ChildOutput {
    let started = Instant::now();
    let cancelled = || cancel.is_some_and(|marker| marker.exists());
    if cancelled() {
        return ChildOutput {
            exit_code: None,
            success: false,
            timed_out: false,
            stdout: String::new(),
            stderr: String::new(),
            spawn_error: Some("run cancelled".to_string()),
        };
    }
    let mut next_cancel_check = started;
    let mut cmd = Command::new(command);
    cmd.args(args)
        .current_dir(cwd)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return ChildOutput {
                exit_code: None,
                success: false,
                timed_out: false,
                stdout: String::new(),
                stderr: String::new(),
                spawn_error: Some(format!("spawn {command}: {e}")),
            };
        }
    };
    // Feed stdin on its own thread: a command that ignores a large prompt must
    // not block the timeout loop before it starts.
    if let Some(mut stdin) = child.stdin.take() {
        let data = stdin_text.to_string();
        std::thread::spawn(move || {
            let _ = stdin.write_all(data.as_bytes());
        });
    }
    let (out_tx, out_rx) = mpsc::channel::<String>();
    if let Some(pipe) = child.stdout.take() {
        std::thread::spawn(move || {
            let _ = out_tx.send(read_limited(pipe, 8 * 1024 * 1024));
        });
    }
    let (err_tx, err_rx) = mpsc::channel::<String>();
    if let Some(pipe) = child.stderr.take() {
        std::thread::spawn(move || {
            let _ = err_tx.send(read_limited(pipe, 2 * 1024 * 1024));
        });
    }
    let deadline = started + timeout;
    let mut timed_out = false;
    let (exit_code, success) = loop {
        match child.try_wait() {
            Ok(Some(status)) => break (status.code(), status.success()),
            Ok(None) => {
                let now = Instant::now();
                let stop = now >= next_cancel_check && cancelled();
                if now >= next_cancel_check {
                    next_cancel_check = now + Duration::from_millis(250);
                }
                if stop {
                    kill_child_group(&mut child);
                    let _ = child.wait();
                    break (None, false);
                }
                if now >= deadline {
                    timed_out = true;
                    kill_child_group(&mut child);
                    let status = child.wait().ok();
                    break (status.and_then(|s| s.code()), false);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                kill_child_group(&mut child);
                return ChildOutput {
                    exit_code: None,
                    success: false,
                    timed_out: false,
                    stdout: String::new(),
                    stderr: String::new(),
                    spawn_error: Some(format!("wait {command}: {e}")),
                };
            }
        }
    };
    // A background child can keep the output pipes open after the main child
    // exits. Give it a short grace period bounded by the timeout, then stop the
    // whole process group instead of waiting for EOF indefinitely.
    let output_deadline = if timed_out {
        Instant::now() + Duration::from_millis(800)
    } else {
        deadline.min(Instant::now() + Duration::from_secs(2))
    };
    let mut stdout = wait_child_output(&out_rx, output_deadline);
    let mut stderr = wait_child_output(&err_rx, output_deadline);
    let mut background_stopped = false;
    if stdout.is_none() || stderr.is_none() {
        background_stopped = true;
        kill_child_group(&mut child);
        let grace = Instant::now() + Duration::from_millis(500);
        if stdout.is_none() {
            stdout = wait_child_output(&out_rx, grace);
        }
        if stderr.is_none() {
            stderr = wait_child_output(&err_rx, grace);
        }
    }
    let mut stderr = stderr.unwrap_or_default();
    if background_stopped {
        if !stderr.is_empty() && !stderr.ends_with('\n') {
            stderr.push('\n');
        }
        stderr.push_str("[uh] the child left a background process or pipe open; it was stopped.\n");
    }
    ChildOutput {
        exit_code,
        success,
        timed_out,
        stdout: stdout.unwrap_or_default(),
        stderr,
        spawn_error: None,
    }
}

fn timeout_from_config(config: &Value, default_secs: u64) -> Duration {
    let secs = config
        .get("timeoutSec")
        .or_else(|| config.get("timeout_secs"))
        .and_then(|v| v.as_u64())
        .unwrap_or(default_secs);
    Duration::from_secs(secs.max(1))
}

fn filtered_extra_args(config: &Value, denied: &[&str]) -> Vec<String> {
    config
        .get("extraArgs")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .filter(|arg| {
                    let key = arg.split('=').next().unwrap_or(arg);
                    !denied.contains(&key) && !denied.contains(arg)
                })
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn previous_session(input: &AdapterInput<'_>) -> Option<String> {
    input.task?;
    input
        .state
        .runs
        .iter()
        .filter(|r| {
            r.id != input.run.id
                && r.agent_id == input.agent.id
                && r.task_id == input.run.task_id
                && r.harness == input.agent.harness.kind
                && r.status == RunStatus::Completed
        })
        .max_by_key(|r| r.finished_ms.unwrap_or(r.created_ms))
        .and_then(|r| r.session_id.clone())
}

fn first_nonempty_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string()
}

fn tail_chars(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    text.chars().skip(count - max).collect()
}

// ------------------------------- Claude Code -------------------------------

#[derive(Default)]
struct ClaudeParsed {
    session_id: Option<String>,
    model: Option<String>,
    api_key_source: Option<String>,
    summary: Option<String>,
    is_error: bool,
    cost_usd: Option<f64>,
    usage_by_message: HashMap<String, (u64, u64, u64, u64)>,
    result_usage: Option<(u64, u64, u64, u64)>,
    records: usize,
    last_text: Option<String>,
}

fn parse_claude_stream(stdout: &str) -> ClaudeParsed {
    let mut p = ClaudeParsed::default();
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        p.records += 1;
        if let Some(id) = v.get("session_id").and_then(|v| v.as_str()) {
            p.session_id = Some(id.to_string());
        }
        match v.get("type").and_then(|v| v.as_str()).unwrap_or("") {
            "system" => {
                if v.get("subtype").and_then(|v| v.as_str()) == Some("init") {
                    if let Some(m) = v.get("model").and_then(|v| v.as_str()) {
                        p.model = Some(m.to_string());
                    }
                    if let Some(s) = v.get("apiKeySource").and_then(|v| v.as_str()) {
                        p.api_key_source = Some(s.to_string());
                    }
                }
            }
            "assistant" => {
                if let Some(message) = v.get("message") {
                    if let Some(m) = message.get("model").and_then(|v| v.as_str()) {
                        if !m.starts_with('<') {
                            p.model = Some(m.to_string());
                        }
                    }
                    let usage = message.get("usage").unwrap_or(&Value::Null);
                    let input = usage
                        .get("input_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let output = usage
                        .get("output_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let cached = usage
                        .get("cache_read_input_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let cache_write = usage
                        .get("cache_creation_input_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let id = message
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("line-{}", p.records));
                    let entry = p.usage_by_message.entry(id).or_default();
                    entry.0 = entry.0.max(input);
                    entry.1 = entry.1.max(output);
                    entry.2 = entry.2.max(cached);
                    entry.3 = entry.3.max(cache_write);
                    if let Some(blocks) = message.get("content").and_then(|v| v.as_array()) {
                        for block in blocks {
                            if block.get("type").and_then(|v| v.as_str()) == Some("text") {
                                if let Some(text) = block.get("text").and_then(|v| v.as_str()) {
                                    if !text.trim().is_empty() {
                                        p.last_text = Some(text.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
            "result" => {
                p.is_error = v.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false);
                if let Some(result) = v.get("result").and_then(|v| v.as_str()) {
                    if !result.trim().is_empty() {
                        p.summary = Some(result.to_string());
                    }
                }
                if let Some(cost) = v.get("total_cost_usd").and_then(|v| v.as_f64()) {
                    p.cost_usd = Some(cost);
                }
                if let Some(usage) = v.get("usage") {
                    let input = usage
                        .get("input_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let output = usage
                        .get("output_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let cached = usage
                        .get("cache_read_input_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let cache_write = usage
                        .get("cache_creation_input_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    p.result_usage = Some((input, output, cached, cache_write));
                } else if let Some(model_usage) = v.get("modelUsage").and_then(|v| v.as_object()) {
                    let mut totals = (0u64, 0u64, 0u64, 0u64);
                    for u in model_usage.values() {
                        totals.0 += u.get("inputTokens").and_then(|v| v.as_u64()).unwrap_or(0);
                        totals.1 += u.get("outputTokens").and_then(|v| v.as_u64()).unwrap_or(0);
                        totals.2 += u
                            .get("cacheReadInputTokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);
                        totals.3 += u
                            .get("cacheCreationInputTokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);
                    }
                    if totals != (0, 0, 0, 0) {
                        p.result_usage = Some(totals);
                    }
                }
            }
            _ => {}
        }
    }
    if p.summary.is_none() {
        p.summary = p.last_text.clone();
    }
    p
}

fn claude_usage(p: &ClaudeParsed) -> (u64, u64, u64, u64) {
    if !p.usage_by_message.is_empty() {
        let mut t = (0u64, 0u64, 0u64, 0u64);
        for (a, b, c, d) in p.usage_by_message.values() {
            t.0 = t.0.saturating_add(*a);
            t.1 = t.1.saturating_add(*b);
            t.2 = t.2.saturating_add(*c);
            t.3 = t.3.saturating_add(*d);
        }
        return t;
    }
    p.result_usage.unwrap_or((0, 0, 0, 0))
}

fn build_claude_args(
    config: &Value,
    system_prompt: &str,
    resume: bool,
    mcp_config_path: &str,
) -> Vec<String> {
    let mut args = vec![
        "-p".to_string(),
        "--output-format".to_string(),
        "stream-json".to_string(),
        "--verbose".to_string(),
    ];
    if resume {
        if let Some(id) = config.get("_resume_id").and_then(|v| v.as_str()) {
            args.push("--resume".to_string());
            args.push(id.to_string());
        }
    } else if !system_prompt.trim().is_empty() {
        args.push("--append-system-prompt".to_string());
        args.push(system_prompt.to_string());
    }
    let mode = config
        .get("permissionMode")
        .or_else(|| config.get("permission_mode"))
        .and_then(|v| v.as_str())
        .unwrap_or("acceptEdits");
    args.push("--permission-mode".to_string());
    args.push(mode.to_string());
    if mode == "bypassPermissions" {
        args.push("--dangerously-skip-permissions".to_string());
    }
    if let Some(model) = config.get("model").and_then(|v| v.as_str()) {
        if !model.trim().is_empty() {
            args.push("--model".to_string());
            args.push(model.to_string());
        }
    }
    if let Some(effort) = config.get("effort").and_then(|v| v.as_str()) {
        if !effort.trim().is_empty() {
            args.push("--effort".to_string());
            args.push(effort.to_string());
        }
    }
    if let Some(turns) = config
        .get("maxTurns")
        .or_else(|| config.get("max_turns"))
        .and_then(|v| v.as_u64())
    {
        if turns > 0 {
            args.push("--max-turns".to_string());
            args.push(turns.to_string());
        }
    }
    if let Some(budget) = config
        .get("maxBudgetUsd")
        .or_else(|| config.get("max_budget_usd"))
        .and_then(|v| v.as_f64())
    {
        if budget > 0.0 {
            args.push("--max-budget-usd".to_string());
            args.push(format!("{budget}"));
        }
    }
    let code_access = config
        .get("codeAccess")
        .or_else(|| config.get("code_access"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut allowed = vec!["mcp__flywheel".to_string()];
    if code_access {
        for t in ["Bash", "Read", "Edit", "Write", "Glob", "Grep"] {
            allowed.push(t.to_string());
        }
    }
    args.push("--allowedTools".to_string());
    args.push(allowed.join(","));
    let mut denied: Vec<String> = Vec::new();
    if !code_access {
        denied.push("Bash".to_string());
    }
    if let Some(extra_denied) = config.get("toolsDenied").and_then(|v| v.as_array()) {
        for t in extra_denied.iter().filter_map(|v| v.as_str()) {
            if !denied.iter().any(|d| d == t) {
                denied.push(t.to_string());
            }
        }
    }
    if !denied.is_empty() {
        args.push("--disallowedTools".to_string());
        args.push(denied.join(","));
    }
    args.push("--mcp-config".to_string());
    args.push(mcp_config_path.to_string());
    args.push("--strict-mcp-config".to_string());
    args.push("--setting-sources".to_string());
    args.push("project".to_string());
    args.extend(filtered_extra_args(
        config,
        &[
            "--mcp-config",
            "--strict-mcp-config",
            "--append-system-prompt",
            "--permission-mode",
            "--dangerously-skip-permissions",
            "--setting-sources",
            "--resume",
        ],
    ));
    args
}

fn execute_claude(input: &AdapterInput<'_>, config: &Value) -> HarnessOutcome {
    let Some(binary) = resolve_claude_binary(config) else {
        return HarnessOutcome {
            ok: false,
            failure_code: Some("configuration".into()),
            failure_message: Some(
                "claude CLI not found (config.command, ~/.claude/local/claude, or PATH)".into(),
            ),
            ..Default::default()
        };
    };
    let mcp_path = match write_mcp_config(input) {
        Ok(p) => p.to_string_lossy().to_string(),
        Err(e) => {
            return HarnessOutcome {
                ok: false,
                failure_code: Some("configuration".into()),
                failure_message: Some(e),
                ..Default::default()
            };
        }
    };
    let previous = previous_session(input);
    let timeout = timeout_from_config(config, 900);
    let mut extra_env = Vec::new();
    let use_api_key = config
        .get("useApiKeyFromEnvironment")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if use_api_key {
        if let Some(key) = crate::credentials::env_or_stored("ANTHROPIC_API_KEY") {
            extra_env.push(("ANTHROPIC_API_KEY".to_string(), key));
        }
    }
    extra_env.push((
        "CLAUDE_CODE_DISABLE_AUTO_MEMORY".to_string(),
        "1".to_string(),
    ));
    let envs = merged_env(input, extra_env);

    let run_once = |resume_id: Option<&str>| {
        let mut cfg = config.clone();
        if let Some(id) = resume_id {
            if let Some(obj) = cfg.as_object_mut() {
                obj.insert("_resume_id".into(), json!(id));
            }
        }
        let args = build_claude_args(&cfg, input.system_prompt, resume_id.is_some(), &mcp_path);
        let child = run_child(
            &binary,
            &args,
            input.workdir,
            &envs,
            input.prompt,
            timeout,
            Some(&input.store.cancel_marker(&input.run.id)),
        );
        let parsed = parse_claude_stream(&child.stdout);
        (child, parsed)
    };

    let mut attempt = run_once(previous.as_deref());
    if previous.is_some() && attempt.0.exit_code.unwrap_or(1) != 0 && attempt.1.records == 0 {
        attempt = run_once(None);
    }
    let (child, parsed) = attempt;
    if let Some(err) = child.spawn_error {
        return HarnessOutcome {
            ok: false,
            failure_code: Some("adapter_failed".into()),
            failure_message: Some(err),
            provider: Some("anthropic".into()),
            ..Default::default()
        };
    }
    let (input_tokens, output_tokens, cached_tokens, cache_write_tokens) = claude_usage(&parsed);
    let billing = if let Some(b) = config.get("billing").and_then(|v| v.as_str()) {
        Some(b.to_string())
    } else {
        match parsed.api_key_source.as_deref() {
            Some("none") => Some("subscription".to_string()),
            Some(_) => Some("api".to_string()),
            None => None,
        }
    };
    let model = config
        .get("model")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or_else(|| parsed.model.clone());
    let usage = RunUsage {
        input_tokens,
        output_tokens,
        cached_tokens,
        cache_write_tokens,
        provider: Some("anthropic".into()),
        model: model.clone(),
        billing: billing.clone(),
    };
    if child.timed_out {
        return HarnessOutcome {
            ok: false,
            failure_code: Some("deadline".into()),
            failure_message: Some("claude CLI timed out".into()),
            usage,
            billing,
            session_id: parsed.session_id.clone(),
            provider: Some("anthropic".into()),
            model,
            ..Default::default()
        };
    }
    let failed = !child.success || parsed.is_error || child.exit_code.is_none();
    let failure_message = if failed {
        let detail = if let Some(summary) = &parsed.summary {
            summary.clone()
        } else if !child.stderr.trim().is_empty() {
            first_nonempty_line(&child.stderr)
        } else {
            format!("claude exited {:?}", child.exit_code)
        };
        Some(detail)
    } else {
        None
    };
    HarnessOutcome {
        ok: !failed,
        summary: parsed.summary.clone().or(Some(String::new())),
        failure_code: failed.then(|| "adapter_failed".to_string()),
        failure_message,
        usage,
        cost_usd: None,
        cost_cents: parsed.cost_usd.map(|usd| usd * 100.0),
        cost_status: parsed.cost_usd.map(|_| "reported".to_string()),
        billing,
        session_id: parsed.session_id.clone(),
        provider: Some("anthropic".into()),
        model,
    }
}

// --------------------------------- Codex ---------------------------------

fn codex_mcp_overrides(input: &AdapterInput<'_>) -> Vec<String> {
    let key = input.key.unwrap_or("");
    let env_obj = json!({ "UH_COMPANY_API_KEY": key });
    let command = company_binary(input.agent);
    let args = json!([
        "company",
        "mcp",
        "--run",
        input.run.id,
        "--home",
        input.store.home.to_string_lossy()
    ]);
    let env_json = env_obj.to_string();
    let args_json = args.to_string();
    vec![
        "-c".to_string(),
        format!("mcp_servers.flywheel.command={}", json!(command)),
        "-c".to_string(),
        format!("mcp_servers.flywheel.args={args_json}"),
        "-c".to_string(),
        format!("mcp_servers.flywheel.env={env_json}"),
    ]
}

fn build_codex_args(input: &AdapterInput<'_>, config: &Value, resume: bool) -> Vec<String> {
    let mut args = vec![
        "exec".to_string(),
        "--json".to_string(),
        "--skip-git-repo-check".to_string(),
        "--ignore-user-config".to_string(),
        "-C".to_string(),
        input.workdir.to_string_lossy().to_string(),
        "-c".to_string(),
        "approval_policy=\"never\"".to_string(),
    ];
    let bypass = config
        .get("bypassApprovalsAndSandbox")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let sandbox = config
        .get("sandbox")
        .and_then(|v| v.as_str())
        .unwrap_or("workspace-write");
    if bypass {
        args.push("--dangerously-bypass-approvals-and-sandbox".to_string());
    } else {
        args.push("-s".to_string());
        args.push(sandbox.to_string());
        let network = config
            .get("networkAccess")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        if sandbox == "workspace-write" && network {
            args.push("-c".to_string());
            args.push("sandbox_workspace_write.network_access=true".to_string());
        }
        if sandbox == "workspace-write" {
            if let Some(shared) = input.shared_dir {
                args.push("-c".to_string());
                args.push(format!(
                    "sandbox_workspace_write.writable_roots={}",
                    json!([shared.to_string_lossy()])
                ));
            }
        }
    }
    if let Some(model) = config.get("model").and_then(|v| v.as_str()) {
        if !model.trim().is_empty() {
            args.push("-m".to_string());
            args.push(model.to_string());
        }
    }
    let effort = config
        .get("reasoningEffort")
        .and_then(|v| v.as_str())
        .or_else(|| config.get("effort").and_then(|v| v.as_str()))
        .map(|e| match e {
            "xhigh" | "max" => "high",
            other => other,
        });
    let effort = effort.or_else(|| {
        (config.get("model").and_then(|v| v.as_str()) == Some("gpt-6-astra")).then_some("medium")
    });
    if let Some(effort) = effort {
        args.push("-c".to_string());
        args.push(format!("model_reasoning_effort=\"{effort}\""));
    }
    args.extend(codex_mcp_overrides(input));
    args.extend(filtered_extra_args(
        config,
        &[
            "--json",
            "-C",
            "-c",
            "--config",
            "-s",
            "--sandbox",
            "--dangerously-bypass-approvals-and-sandbox",
            "resume",
        ],
    ));
    if resume {
        args.push("resume".to_string());
        if let Some(id) = config.get("_resume_id").and_then(|v| v.as_str()) {
            args.push(id.to_string());
        }
    }
    args.push("-".to_string());
    args
}

#[derive(Default)]
struct CodexParsed {
    session_id: Option<String>,
    summary: Option<String>,
    is_error: bool,
    failure_message: Option<String>,
    usage: Option<(u64, u64, u64)>,
    model: Option<String>,
}

fn parse_codex_stream(stdout: &str) -> CodexParsed {
    let mut p = CodexParsed::default();
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let kind = v.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if let Some(id) = v
            .get("thread_id")
            .or_else(|| v.get("session_id"))
            .and_then(|v| v.as_str())
        {
            p.session_id = Some(id.to_string());
        }
        match kind {
            "thread.started" | "session.configured" => {
                if let Some(id) = v
                    .get("thread_id")
                    .or_else(|| v.get("session_id"))
                    .and_then(|v| v.as_str())
                {
                    p.session_id = Some(id.to_string());
                }
            }
            "item.completed" | "item.updated" => {
                if let Some(item) = v.get("item") {
                    let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    if matches!(item_type, "agent_message" | "assistant_message" | "message") {
                        if let Some(text) = item
                            .get("text")
                            .or_else(|| item.get("content"))
                            .and_then(|v| v.as_str())
                        {
                            if !text.trim().is_empty() {
                                p.summary = Some(text.to_string());
                            }
                        }
                    }
                }
            }
            "assistant" | "assistant_message" | "response.output_text" => {
                if let Some(text) = v
                    .get("text")
                    .or_else(|| v.get("message"))
                    .and_then(|v| v.as_str())
                {
                    p.summary = Some(text.to_string());
                }
                if let Some(model) = v.get("model").and_then(|v| v.as_str()) {
                    p.model = Some(model.to_string());
                }
            }
            "turn.completed" | "result" => {
                if let Some(usage) = v
                    .get("usage")
                    .or_else(|| v.get("message").and_then(|m| m.get("usage")))
                {
                    let input = usage
                        .get("input_tokens")
                        .or_else(|| usage.get("inputTokens"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let output = usage
                        .get("output_tokens")
                        .or_else(|| usage.get("outputTokens"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let cached = usage
                        .get("cached_input_tokens")
                        .or_else(|| usage.get("cachedInputTokens"))
                        .or_else(|| usage.get("cache_read_input_tokens"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    p.usage = Some((input, output, cached));
                }
                if let Some(text) = v
                    .get("result")
                    .or_else(|| v.get("summary"))
                    .and_then(|v| v.as_str())
                {
                    if !text.trim().is_empty() {
                        p.summary = Some(text.to_string());
                    }
                }
                if v.get("is_error").and_then(|v| v.as_bool()) == Some(true)
                    || v.get("status").and_then(|v| v.as_str()) == Some("failed")
                {
                    p.is_error = true;
                    p.failure_message = v
                        .get("error")
                        .and_then(|e| e.get("message").or(Some(e)))
                        .and_then(|m| m.as_str().map(str::to_string))
                        .or_else(|| Some("codex run failed".to_string()));
                }
            }
            "error" | "turn.failed" => {
                p.is_error = true;
                p.failure_message = v
                    .get("message")
                    .or_else(|| v.get("error").and_then(|e| e.get("message")))
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .or_else(|| Some("codex run failed".to_string()));
            }
            _ => {}
        }
    }
    p
}

fn codex_billing(
    config: &Value,
    binary: &str,
    envs: &[(String, String)],
    timeout: Duration,
) -> Option<String> {
    if let Some(b) = config.get("billing").and_then(|v| v.as_str()) {
        return Some(b.to_string());
    }
    let probe_timeout = timeout.min(Duration::from_secs(2));
    let out = run_child(
        binary,
        &["login".to_string(), "status".to_string()],
        Path::new("."),
        envs,
        "",
        probe_timeout,
        None,
    );
    if out.spawn_error.is_some() || out.timed_out {
        return None;
    }
    let text = format!("{}\n{}", out.stdout, out.stderr);
    let line = text
        .lines()
        .find(|l| l.to_ascii_lowercase().contains("logged in"))?;
    let lower = line.to_ascii_lowercase();
    if lower.contains("api key") {
        Some("api".to_string())
    } else if lower.contains("chatgpt") {
        Some("subscription".to_string())
    } else {
        None
    }
}

fn execute_codex(input: &AdapterInput<'_>, config: &Value) -> HarnessOutcome {
    let Some(binary) = resolve_codex_binary(config) else {
        return HarnessOutcome {
            ok: false,
            failure_code: Some("configuration".into()),
            failure_message: Some("codex CLI not found (config.command or PATH)".into()),
            ..Default::default()
        };
    };
    let timeout = timeout_from_config(config, 900);
    let mut extra_env = Vec::new();
    if let Some(key) = config.get("api_key").and_then(|v| v.as_str()) {
        extra_env.push(("CODEX_API_KEY".to_string(), key.to_string()));
    }
    if let Ok(key) = std::env::var("CODEX_API_KEY") {
        if !key.trim().is_empty() {
            extra_env.push(("CODEX_API_KEY".to_string(), key));
        }
    }
    let envs = merged_env(input, extra_env);
    let billing = codex_billing(config, &binary, &envs, timeout);
    let previous = previous_session(input);
    let resume = previous.is_some();
    let mut cfg = config.clone();
    if let Some(id) = &previous {
        if let Some(obj) = cfg.as_object_mut() {
            obj.insert("_resume_id".into(), json!(id));
        }
    }
    let args = build_codex_args(input, &cfg, resume);
    let prompt = if resume || input.system_prompt.trim().is_empty() {
        input.prompt.to_string()
    } else {
        format!("{}\n\n{}", input.system_prompt, input.prompt)
    };
    let child = run_child(
        &binary,
        &args,
        input.workdir,
        &envs,
        &prompt,
        timeout,
        Some(&input.store.cancel_marker(&input.run.id)),
    );
    if let Some(err) = child.spawn_error {
        return HarnessOutcome {
            ok: false,
            failure_code: Some("adapter_failed".into()),
            failure_message: Some(err),
            provider: Some("openai".into()),
            ..Default::default()
        };
    }
    let parsed = parse_codex_stream(&child.stdout);
    let (input_tokens, output_tokens, cached_tokens) = parsed.usage.unwrap_or((0, 0, 0));
    let model = config
        .get("model")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or(parsed.model.clone());
    let usage = RunUsage {
        input_tokens,
        output_tokens,
        cached_tokens,
        cache_write_tokens: 0,
        provider: Some("openai".into()),
        model: model.clone(),
        billing: billing.clone(),
    };
    if child.timed_out {
        return HarnessOutcome {
            ok: false,
            failure_code: Some("deadline".into()),
            failure_message: Some("codex CLI timed out".into()),
            usage,
            billing,
            session_id: parsed.session_id.clone(),
            provider: Some("openai".into()),
            model,
            ..Default::default()
        };
    }
    let failed = !child.success || parsed.is_error || child.exit_code.is_none();
    let failure_message = if failed {
        Some(
            parsed
                .failure_message
                .clone()
                .or_else(|| {
                    (!child.stderr.trim().is_empty()).then(|| first_nonempty_line(&child.stderr))
                })
                .unwrap_or_else(|| format!("codex exited {:?}", child.exit_code)),
        )
    } else {
        None
    };
    HarnessOutcome {
        ok: !failed,
        summary: parsed.summary.clone().or(Some(String::new())),
        failure_code: failed.then(|| "adapter_failed".to_string()),
        failure_message,
        usage,
        cost_usd: None,
        cost_cents: None,
        cost_status: None,
        billing,
        session_id: parsed.session_id.clone(),
        provider: Some("openai".into()),
        model,
    }
}

// -------------------------------- Process --------------------------------

fn process_args(config: &Value) -> Vec<String> {
    match config.get("args") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        Some(Value::String(s)) => s.split_whitespace().map(str::to_string).collect(),
        _ => Vec::new(),
    }
}

fn execute_process(input: &AdapterInput<'_>, config: &Value) -> HarnessOutcome {
    let command_raw = config
        .get("command")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let Some(command) = find_on_path(command_raw) else {
        return HarnessOutcome {
            ok: false,
            failure_code: Some("configuration".into()),
            failure_message: Some(format!("process command not found: {command_raw}")),
            ..Default::default()
        };
    };
    let command_path = if Path::new(&command).is_absolute() {
        PathBuf::from(&command)
    } else if command.contains('/') {
        std::env::current_dir()
            .map(|d| d.join(&command))
            .unwrap_or_else(|_| PathBuf::from(&command))
    } else {
        PathBuf::from(&command)
    };
    let args = process_args(config);
    let mut cwd = input.workdir.to_path_buf();
    let rel_cwd = config.get("cwd").and_then(|v| v.as_str());
    if let Some(rel) = rel_cwd {
        let p = Path::new(rel);
        if p.is_absolute()
            || p.components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return HarnessOutcome {
                ok: false,
                failure_code: Some("configuration".into()),
                failure_message: Some("process cwd must be relative to the task workdir".into()),
                ..Default::default()
            };
        }
        cwd = input.workdir.join(p);
    }
    let timeout_secs = config
        .get("timeoutSec")
        .or_else(|| config.get("timeout_secs"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let timeout = if timeout_secs == 0 {
        Duration::from_secs(86_400)
    } else {
        Duration::from_secs(timeout_secs)
    };

    let mode_override = match config
        .get("sandbox")
        .or_else(|| config.get("sandboxMode"))
        .and_then(|v| v.as_str())
    {
        Some(raw) => match SandboxMode::parse(raw) {
            Ok(mode) => Some(mode),
            Err(e) => {
                return HarnessOutcome {
                    ok: false,
                    failure_code: Some("configuration".into()),
                    failure_message: Some(e),
                    ..Default::default()
                };
            }
        },
        None => None,
    };
    let mut policy = SandboxPolicy::default();
    if let Some(mode) = mode_override {
        policy.mode = mode;
    }
    if let Some(net) = config
        .get("network")
        .or_else(|| config.get("sandboxNetwork"))
        .and_then(|v| v.as_bool())
    {
        policy.network = net;
    }
    if let Some(writable) = config.get("sandboxWritable").and_then(|v| v.as_array()) {
        let list: Vec<String> = writable
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        if !list.is_empty() {
            policy.writable = list;
        }
    }
    // Root the sandbox at the task workdir (also the start directory). The rest
    // of the company home holds budgets, claims and other agents' keys, so it
    // is hidden; company tools are served over a socket instead.
    let mut sandbox = match ResolvedSandbox::resolve(&policy, None, None, input.workdir) {
        Ok(s) => s,
        Err(e) => {
            return HarnessOutcome {
                ok: false,
                failure_code: Some("configuration".into()),
                failure_message: Some(format!("process harness sandbox: {e}")),
                ..Default::default()
            };
        }
    };
    if sandbox.backend == SandboxMode::None
        && mode_override != Some(SandboxMode::None)
        && !allow_unsandboxed(config)
    {
        return HarnessOutcome {
            ok: false,
            failure_code: Some("configuration".into()),
            failure_message: Some(
                "process harness resolved sandbox=none; install bubblewrap/sandbox-exec or explicitly set config.sandbox=\"none\" / config.allowUnsandboxed=true"
                    .into(),
            ),
            ..Default::default()
        };
    }
    let company_home =
        std::fs::canonicalize(&input.store.home).unwrap_or_else(|_| input.store.home.clone());
    let mut hidden_roots: Vec<PathBuf> = vec![company_home.clone()];
    sandbox.hidden.push(company_home);
    if let Some(home) = home_dir() {
        hidden_roots.push(std::fs::canonicalize(&home).unwrap_or(home));
    }
    let harness_home = crate::util::harness_home();
    hidden_roots.push(std::fs::canonicalize(&harness_home).unwrap_or(harness_home));
    // The uh binary and the command may live under a hidden root: expose them
    // read-only. Use the containing folder so helper scripts work, but only the
    // file itself when that folder would uncover a hidden root again.
    let mut files: Vec<PathBuf> = Vec::new();
    for file in [std::env::current_exe().ok(), Some(command_path.clone())]
        .into_iter()
        .flatten()
    {
        // The path as invoked (it may be a symlink, e.g. a venv's python) and
        // what it points to.
        if let (Some(dir), Some(name)) = (file.parent(), file.file_name()) {
            files.extend(std::fs::canonicalize(dir).ok().map(|d| d.join(name)));
        }
        files.extend(std::fs::canonicalize(&file).ok());
    }
    for file in files {
        if !hidden_roots.iter().any(|root| file.starts_with(root)) {
            continue;
        }
        let bind = match file.parent() {
            Some(dir) if !hidden_roots.iter().any(|root| root.starts_with(dir)) => {
                dir.to_path_buf()
            }
            _ => file,
        };
        if !sandbox.read_only_binds.iter().any(|(src, _)| src == &bind) {
            sandbox.read_only_binds.push((bind.clone(), bind));
        }
    }
    if let Some(shared) = input.shared_dir {
        if shared.is_dir() {
            let shared = std::fs::canonicalize(shared).unwrap_or_else(|_| shared.to_path_buf());
            if !sandbox.writable.iter().any(|p| p == &shared) {
                sandbox.writable.push(shared);
            }
        }
    }

    let mut shell_cmd = String::new();
    if let Some(rel) = rel_cwd.filter(|r| !r.trim().is_empty() && *r != ".") {
        shell_cmd.push_str(&format!("cd -- {} && ", shell_quote(rel)));
    }
    shell_cmd.push_str("exec ");
    shell_cmd.push_str(&shell_quote(&command_path.to_string_lossy()));
    for arg in &args {
        shell_cmd.push(' ');
        shell_cmd.push_str(&shell_quote(arg));
    }

    let scratch = std::env::temp_dir().join(format!(
        "uhc-{}-{}",
        std::process::id(),
        crate::util::unix_millis()
    ));
    if let Err(e) = std::fs::create_dir_all(&scratch) {
        return HarnessOutcome {
            ok: false,
            failure_code: Some("configuration".into()),
            failure_message: Some(format!("process harness scratch: {e}")),
            ..Default::default()
        };
    }
    // Sandbox rules match real paths (/var is a symlink on macOS).
    let scratch = std::fs::canonicalize(&scratch).unwrap_or(scratch);
    crate::company::store::ensure_private_dir(&scratch).ok();
    let mut envs = merged_env(input, Vec::new());
    #[cfg(unix)]
    let broker = match crate::company::mcp::broker::Broker::start(
        input.store,
        &input.run.id,
        scratch.join("s"),
    ) {
        Ok(b) => {
            sandbox.unix_socket = Some(b.socket.clone());
            envs.push((
                crate::company::mcp::SOCKET_VAR.to_string(),
                b.socket.to_string_lossy().to_string(),
            ));
            Some(b)
        }
        Err(e) => {
            // The command still runs; only the company tools are missing.
            let _ = input.store.append_run_event(
                &input.run.id,
                &json!({"type": "company_tools_unavailable", "error": e}),
            );
            None
        }
    };
    #[cfg(not(unix))]
    let broker = ();
    let wrapped = sandbox.wrap_command(
        input.workdir,
        &shell_cmd,
        true,
        &envs,
        Some(scratch.as_path()),
    );
    let (program, wargs, extra_env) = match wrapped {
        Ok(v) => v,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&scratch);
            return HarnessOutcome {
                ok: false,
                failure_code: Some("configuration".into()),
                failure_message: Some(format!("process harness sandbox: {e}")),
                ..Default::default()
            };
        }
    };
    for (k, v) in extra_env {
        if let Some(existing) = envs.iter_mut().find(|(name, _)| name == &k) {
            existing.1 = v;
        } else {
            envs.push((k, v));
        }
    }
    let _ = &cwd;
    let child = run_child(
        &program,
        &wargs,
        input.workdir,
        &envs,
        input.prompt,
        timeout,
        Some(&input.store.cancel_marker(&input.run.id)),
    );
    drop(broker);
    let _ = std::fs::remove_dir_all(&scratch);
    if let Some(err) = child.spawn_error {
        return HarnessOutcome {
            ok: false,
            failure_code: Some("adapter_failed".into()),
            failure_message: Some(err),
            ..Default::default()
        };
    }
    if child.timed_out {
        return HarnessOutcome {
            ok: false,
            failure_code: Some("deadline".into()),
            failure_message: Some(format!("process timed out after {timeout_secs}s")),
            ..Default::default()
        };
    }
    let summary = tail_chars(child.stdout.trim(), 2000);
    if !child.success {
        let detail = if !child.stderr.trim().is_empty() {
            first_nonempty_line(&child.stderr)
        } else if !summary.is_empty() {
            first_nonempty_line(&summary)
        } else {
            format!("process exited {:?}", child.exit_code)
        };
        return HarnessOutcome {
            ok: false,
            summary: (!summary.is_empty()).then_some(summary),
            failure_code: Some("adapter_failed".into()),
            failure_message: Some(detail),
            ..Default::default()
        };
    }
    HarnessOutcome {
        ok: true,
        summary: Some(summary),
        ..Default::default()
    }
}

// ---------------------------------- HTTP ----------------------------------

fn http_headers(config: &Value) -> Result<Vec<(String, String)>, String> {
    let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    if let Some(obj) = config.get("headers").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            let Some(s) = v.as_str() else {
                return Err(format!("http header `{k}` must be a string"));
            };
            headers.retain(|(name, _)| !name.eq_ignore_ascii_case(k));
            headers.push((k.clone(), s.to_string()));
        }
    }
    Ok(headers)
}

fn execute_http(input: &AdapterInput<'_>, config: &Value) -> HarnessOutcome {
    let url = config.get("url").and_then(|v| v.as_str()).unwrap_or("");
    let method = config
        .get("method")
        .and_then(|v| v.as_str())
        .unwrap_or("POST")
        .to_ascii_uppercase();
    let headers = match http_headers(config) {
        Ok(h) => h,
        Err(e) => {
            return HarnessOutcome {
                ok: false,
                failure_code: Some("configuration".into()),
                failure_message: Some(e),
                ..Default::default()
            };
        }
    };
    let timeout = timeout_from_config(config, 600);
    let body = json!({
        "runId": input.run.id,
        "companyId": input.state.company.slug,
        "agentId": input.agent.id,
        "taskId": input.task.map(|t| t.id.clone()),
        "prompt": input.prompt,
        "systemPrompt": input.system_prompt,
        "api": {
            "url": std::env::var("UH_COMPANY_API_URL").unwrap_or_default(),
            "key": input.key.unwrap_or(""),
            "runIdHeader": "x-uh-company-run-id"
        }
    });
    let resp = match crate::http::request(&method, url, &headers, Some(&body.to_string()), timeout)
    {
        Ok(r) => r,
        Err(e) => {
            return HarnessOutcome {
                ok: false,
                failure_code: Some("transient_upstream".into()),
                failure_message: Some(format!("http request failed: {e}")),
                provider: Some("http".into()),
                ..Default::default()
            };
        }
    };
    if resp.status == 429 {
        let retry = resp.header("retry-after").unwrap_or("60");
        return HarnessOutcome {
            ok: false,
            failure_code: Some("provider_quota".into()),
            failure_message: Some(format!("http harness rate limited; retry after {retry}s")),
            provider: Some("http".into()),
            ..Default::default()
        };
    }
    if resp.status >= 500 {
        return HarnessOutcome {
            ok: false,
            failure_code: Some("transient_upstream".into()),
            failure_message: Some(format!("http harness answered HTTP {}", resp.status)),
            provider: Some("http".into()),
            ..Default::default()
        };
    }
    if !(200..300).contains(&resp.status) {
        return HarnessOutcome {
            ok: false,
            failure_code: Some("adapter_failed".into()),
            failure_message: Some(format!("http harness answered HTTP {}", resp.status)),
            provider: Some("http".into()),
            ..Default::default()
        };
    }
    let text = resp.body.trim();
    if text.is_empty() {
        return HarnessOutcome {
            ok: true,
            summary: Some(format!("HTTP {method} {url}")),
            provider: Some("http".into()),
            ..Default::default()
        };
    }
    let parsed: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => {
            return HarnessOutcome {
                ok: false,
                failure_code: Some("adapter_failed".into()),
                failure_message: Some("malformed http harness response (invalid JSON)".into()),
                provider: Some("http".into()),
                ..Default::default()
            };
        }
    };
    let Some(obj) = parsed.as_object() else {
        return HarnessOutcome {
            ok: false,
            failure_code: Some("adapter_failed".into()),
            failure_message: Some("malformed http harness response (not an object)".into()),
            provider: Some("http".into()),
            ..Default::default()
        };
    };
    let summary = match obj.get("summary") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Null) | None => Some(format!("HTTP {method} {url}")),
        _ => {
            return HarnessOutcome {
                ok: false,
                failure_code: Some("adapter_failed".into()),
                failure_message: Some("malformed http harness response (summary)".into()),
                provider: Some("http".into()),
                ..Default::default()
            };
        }
    };
    let mut usage = RunUsage {
        provider: Some("http".into()),
        ..Default::default()
    };
    if let Some(u) = obj.get("usage") {
        let Some(uo) = u.as_object() else {
            return HarnessOutcome {
                ok: false,
                failure_code: Some("adapter_failed".into()),
                failure_message: Some("malformed http harness response (usage)".into()),
                provider: Some("http".into()),
                ..Default::default()
            };
        };
        let Some(input_tokens) = uo.get("inputTokens").and_then(|v| v.as_u64()) else {
            return HarnessOutcome {
                ok: false,
                failure_code: Some("adapter_failed".into()),
                failure_message: Some("malformed http harness response (usage.inputTokens)".into()),
                provider: Some("http".into()),
                ..Default::default()
            };
        };
        let Some(output_tokens) = uo.get("outputTokens").and_then(|v| v.as_u64()) else {
            return HarnessOutcome {
                ok: false,
                failure_code: Some("adapter_failed".into()),
                failure_message: Some(
                    "malformed http harness response (usage.outputTokens)".into(),
                ),
                provider: Some("http".into()),
                ..Default::default()
            };
        };
        let cached = uo
            .get("cachedInputTokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        usage.input_tokens = input_tokens;
        usage.output_tokens = output_tokens;
        usage.cached_tokens = cached;
    }
    let cost_cents = match obj.get("costCents") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_f64() {
            Some(c) if c >= 0.0 && c.is_finite() => Some(c),
            _ => {
                return HarnessOutcome {
                    ok: false,
                    failure_code: Some("adapter_failed".into()),
                    failure_message: Some("malformed http harness response (costCents)".into()),
                    provider: Some("http".into()),
                    ..Default::default()
                };
            }
        },
    };
    if let Some(res) = obj.get("result") {
        if !res.is_object() && !res.is_null() {
            return HarnessOutcome {
                ok: false,
                failure_code: Some("adapter_failed".into()),
                failure_message: Some("malformed http harness response (result)".into()),
                provider: Some("http".into()),
                ..Default::default()
            };
        }
    }
    HarnessOutcome {
        ok: true,
        summary,
        usage,
        cost_cents,
        cost_status: cost_cents.map(|_| "reported".to_string()),
        provider: Some("http".into()),
        ..Default::default()
    }
}

// ------------------------------- dispatch --------------------------------

pub fn run_adapter(input: &AdapterInput<'_>) -> HarnessOutcome {
    let config = &input.agent.harness.config;
    match input.agent.harness.kind.as_str() {
        "claude_local" => execute_claude(input, config),
        "codex_local" => execute_codex(input, config),
        "process" => execute_process(input, config),
        "http" => execute_http(input, config),
        other => HarnessOutcome {
            ok: false,
            failure_code: Some("configuration".into()),
            failure_message: Some(format!("unknown harness `{other}`")),
            ..Default::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_and_supported_kinds() {
        assert!(validate_config("uh_local", &json!({})).is_ok());
        assert!(validate_config("claude_local", &json!({})).is_err());
        assert!(validate_config("claude_local", &json!({"allowUnsandboxed": true})).is_ok());
        assert!(validate_config("process", &json!({})).is_err());
        assert!(validate_config("process", &json!({"command":"/bin/echo"})).is_ok());
        assert!(validate_config("http", &json!({"url":"ftp://x"})).is_err());
        assert!(validate_config("http", &json!({"url":"http://127.0.0.1:1/hook"})).is_ok());
        assert!(validate_config("bogus", &json!({})).is_err());
        for kind in supported_kinds() {
            assert!(!kind.is_empty());
        }
    }

    #[test]
    fn claude_args_resume_permissions_and_mcp() {
        let cfg = json!({
            "model": "claude-test",
            "permissionMode": "acceptEdits",
            "maxTurns": 4,
            "maxBudgetUsd": 1.5,
            "codeAccess": false
        });
        let fresh = build_claude_args(&cfg, "System charter", false, "/tmp/mcp.json");
        assert!(fresh.contains(&"-p".to_string()));
        assert!(fresh.contains(&"stream-json".to_string()));
        assert!(fresh.contains(&"--append-system-prompt".to_string()));
        assert!(fresh.contains(&"System charter".to_string()));
        assert!(fresh.contains(&"--max-turns".to_string()));
        assert!(fresh.contains(&"--max-budget-usd".to_string()));
        assert!(fresh.contains(&"--mcp-config".to_string()));
        assert!(fresh.contains(&"--strict-mcp-config".to_string()));
        assert!(fresh.contains(&"--setting-sources".to_string()));
        assert!(fresh.contains(&"project".to_string()));
        let allowed = fresh
            .iter()
            .position(|a| a == "--allowedTools")
            .map(|i| fresh[i + 1].clone())
            .unwrap();
        assert!(allowed.contains("mcp__flywheel"));
        assert!(!allowed.contains("Bash"));
        let denied = fresh
            .iter()
            .position(|a| a == "--disallowedTools")
            .map(|i| fresh[i + 1].clone())
            .unwrap();
        assert!(denied.contains("Bash"));
        let resume = build_claude_args(
            &json!({"_resume_id":"sess-1","codeAccess":true}),
            "System charter",
            true,
            "/tmp/mcp.json",
        );
        assert!(resume.contains(&"--resume".to_string()));
        assert!(resume.contains(&"sess-1".to_string()));
        assert!(!resume.contains(&"--append-system-prompt".to_string()));
        let allowed = resume
            .iter()
            .position(|a| a == "--allowedTools")
            .map(|i| resume[i + 1].clone())
            .unwrap();
        assert!(allowed.contains("Bash") && allowed.contains("Write"));
    }

    #[test]
    fn codex_args_include_mcp_sandbox_model_and_resume() {
        let store = CompanyStore::new(std::env::temp_dir().join("uh-codex-args-test"));
        let state = CompanyState::default();
        let agent = Agent {
            id: "agt_1".into(),
            name: "Ada".into(),
            harness: crate::company::model::AgentHarness {
                kind: "codex_local".into(),
                config: json!({}),
            },
            claims: crate::company::claims::standard_claims(),
            ..Default::default()
        };
        let run = Run {
            id: "run_1".into(),
            agent_id: "agt_1".into(),
            harness: "codex_local".into(),
            ..Default::default()
        };
        let input = AdapterInput {
            store: &store,
            state: &state,
            run: &run,
            agent: &agent,
            task: None,
            prompt: "do it",
            system_prompt: "sys",
            workdir: Path::new("/tmp/work"),
            shared_dir: Some(Path::new("/tmp/shared")),
            key: Some("key123"),
        };
        let args = build_codex_args(
            &input,
            &json!({"model":"gpt-test","reasoningEffort":"high","_resume_id":"thr-1"}),
            true,
        );
        assert_eq!(args[0], "exec");
        assert!(args.contains(&"--json".to_string()));
        assert!(args.contains(&"--ignore-user-config".to_string()));
        assert!(args.contains(&"approval_policy=\"never\"".to_string()));
        assert!(args.contains(&"workspace-write".to_string()));
        assert!(args.contains(&"sandbox_workspace_write.network_access=true".to_string()));
        assert!(
            args.iter()
                .any(|a| a.starts_with("sandbox_workspace_write.writable_roots="))
        );
        assert!(args.contains(&"-m".to_string()) && args.contains(&"gpt-test".to_string()));
        assert!(args.iter().any(|a| a == "model_reasoning_effort=\"high\""));
        assert!(
            args.iter()
                .any(|a| a.starts_with("mcp_servers.flywheel.command="))
        );
        assert!(
            args.iter()
                .any(|a| a.starts_with("mcp_servers.flywheel.args="))
        );
        assert!(
            args.iter()
                .any(|a| a.starts_with("mcp_servers.flywheel.env="))
        );
        assert!(args.contains(&"resume".to_string()) && args.contains(&"thr-1".to_string()));
        assert_eq!(args.last().unwrap(), "-");
        let no_resume = build_codex_args(
            &input,
            &json!({"sandbox":"read-only","networkAccess":false,"bypassApprovalsAndSandbox":true}),
            false,
        );
        assert!(no_resume.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()));
        assert!(!no_resume.contains(&"resume".to_string()));
    }

    #[test]
    fn claude_parser_reads_usage_session_and_cost() {
        let raw = r#"{"type":"system","subtype":"init","session_id":"s1","model":"claude-x","apiKeySource":"none"}
{"type":"assistant","session_id":"s1","message":{"id":"m1","model":"claude-x","usage":{"input_tokens":10,"output_tokens":4,"cache_read_input_tokens":3,"cache_creation_input_tokens":2},"content":[{"type":"text","text":"hello"}]}}
{"type":"result","session_id":"s1","result":"done","total_cost_usd":0.25,"is_error":false}"#;
        let p = parse_claude_stream(raw);
        assert_eq!(p.session_id.as_deref(), Some("s1"));
        assert_eq!(p.model.as_deref(), Some("claude-x"));
        assert_eq!(p.api_key_source.as_deref(), Some("none"));
        assert_eq!(p.summary.as_deref(), Some("done"));
        assert!(!p.is_error);
        assert!((p.cost_usd.unwrap() - 0.25).abs() < 1e-9);
        assert_eq!(claude_usage(&p), (10, 4, 3, 2));
        assert!(p.records >= 3);
    }

    #[test]
    fn codex_parser_reads_thread_message_usage() {
        let raw = r#"{"type":"thread.started","thread_id":"t1"}
{"type":"item.completed","item":{"type":"agent_message","text":"codex done"}}
{"type":"turn.completed","usage":{"input_tokens":50,"cached_input_tokens":5,"output_tokens":9}}"#;
        let p = parse_codex_stream(raw);
        assert_eq!(p.session_id.as_deref(), Some("t1"));
        assert_eq!(p.summary.as_deref(), Some("codex done"));
        assert_eq!(p.usage, Some((50, 9, 5)));
        assert!(!p.is_error);
    }

    #[test]
    fn env_allowlist_and_run_identity() {
        let store = CompanyStore::new(std::env::temp_dir().join("uh-env-test"));
        let state = CompanyState::default();
        let agent = Agent {
            id: "agt_9".into(),
            name: "Ada".into(),
            claims: vec!["discovery:tasks:read".into()],
            ..Default::default()
        };
        let run = Run {
            id: "run_9".into(),
            agent_id: "agt_9".into(),
            wake_reason: "manual".into(),
            ..Default::default()
        };
        let input = AdapterInput {
            store: &store,
            state: &state,
            run: &run,
            agent: &agent,
            task: None,
            prompt: "p",
            system_prompt: "s",
            workdir: Path::new("."),
            shared_dir: None,
            key: Some("secret-key"),
        };
        let envs = merged_env(&input, Vec::new());
        let get = |k: &str| envs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(get("UH_COMPANY_RUN_ID").as_deref(), Some("run_9"));
        assert_eq!(get("FLYWHEEL_AGENT_ID").as_deref(), Some("agt_9"));
        assert_eq!(get("FLYWHEEL_API_KEY").as_deref(), Some("secret-key"));
        assert!(get("UH_COMPANY_AGENT_ID").is_some());
        assert!(get("ANTHROPIC_API_KEY").is_none());
        assert!(get("OPENAI_API_KEY").is_none());
    }

    #[test]
    fn is_configured_checks_harness_availability() {
        let agent = |kind: &str, config: Value| Agent {
            id: "agt_cfg".into(),
            name: "Cfg".into(),
            harness: crate::company::model::AgentHarness {
                kind: kind.into(),
                config,
            },
            ..Default::default()
        };
        assert!(is_configured(&agent("uh_local", json!({}))));
        assert!(is_configured(&agent(
            "http",
            json!({"url": "http://127.0.0.1:1/hook"})
        )));
        assert!(!is_configured(&agent("http", json!({"url": "ftp://bad"}))));
        assert!(is_configured(&agent(
            "process",
            json!({"command": "/bin/sh"})
        )));
        assert!(!is_configured(&agent(
            "process",
            json!({"command": "definitely-not-a-real-binary-xyz"})
        )));
        assert!(!is_configured(&agent(
            "claude_local",
            json!({"command": "/nonexistent/claude-xyz"})
        )));
        assert!(!is_configured(&agent(
            "codex_local",
            json!({"command": "/nonexistent/codex-xyz"})
        )));
    }
    #[test]
    fn run_child_timeout_kills_background_grandchildren() {
        let args: Vec<String> = vec!["-c".into(), "sleep 15 & sleep 15".into()];
        let start = Instant::now();
        let out = run_child(
            "/bin/sh",
            &args,
            Path::new("."),
            &[],
            "",
            Duration::from_secs(1),
            None,
        );
        assert!(out.timed_out, "stderr={} stdout={}", out.stderr, out.stdout);
        assert!(out.spawn_error.is_none());
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "timeout took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn run_child_timeout_does_not_block_on_unread_stdin() {
        let args: Vec<String> = vec!["-c".into(), "sleep 15".into()];
        let big = "x".repeat(4 * 1024 * 1024);
        let start = Instant::now();
        let out = run_child(
            "/bin/sh",
            &args,
            Path::new("."),
            &[],
            &big,
            Duration::from_secs(1),
            None,
        );
        assert!(out.timed_out);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "timeout took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn run_child_stops_background_process_after_quick_exit() {
        let args: Vec<String> = vec!["-c".into(), "sleep 15 & echo started".into()];
        let start = Instant::now();
        let out = run_child(
            "/bin/sh",
            &args,
            Path::new("."),
            &[],
            "",
            Duration::from_secs(10),
            None,
        );
        assert_eq!(out.exit_code, Some(0));
        assert!(!out.timed_out);
        assert_eq!(out.stdout, "started\n");
        assert!(out.stderr.contains("background process"), "{}", out.stderr);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "background child kept pipes open for {:?}",
            start.elapsed()
        );
    }
}
