//! Workbench runner (v0.16): sequential execution, streaming logs, code-
//! evaluated expectations, stop/control, and trace events.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::repair::{self, RepairHooks};
use super::risk::{RiskClass, effective_class};
use super::{
    AllowedRoots, BenchExpect, BenchJsonCheck, BenchPack, allowed_roots, confine_cwd, runs_dir_at,
    valid_id, validate_pack_structure,
};
use crate::config::{BenchConfig, HarnessPaths};
use crate::sandbox::{ResolvedSandbox, SandboxMode};
use crate::util::{harness_home, unix_millis, utc_now_iso, write_atomic};

pub const LOG_CAP_BYTES: usize = 2 * 1024 * 1024;

/// Neutralize git's repo-config-driven code execution (core.fsmonitor, hooks,
/// pager, upload-pack hooks) for every bench item and Constructor verify-chain
/// step. Command-line config overrides repo config.
///
/// `diff.external` is deliberately not overridden here: an empty value makes
/// git try to execute the empty program name and fail ordinary `git diff`
/// (`error: cannot run : No such file or directory`). UH's own diff callers
/// pass `--no-ext-diff` explicitly.
pub const HARDENED_GIT_ENV: &[(&str, &str)] = &[
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_COUNT", "4"),
    ("GIT_CONFIG_KEY_0", "core.fsmonitor"),
    ("GIT_CONFIG_VALUE_0", "false"),
    ("GIT_CONFIG_KEY_1", "core.hooksPath"),
    ("GIT_CONFIG_VALUE_1", "/dev/null"),
    ("GIT_CONFIG_KEY_2", "core.pager"),
    ("GIT_CONFIG_VALUE_2", "cat"),
    ("GIT_CONFIG_KEY_3", "uploadpack.packObjectsHook"),
    ("GIT_CONFIG_VALUE_3", ""),
    ("GIT_PAGER", "cat"),
    ("PAGER", "cat"),
    ("GIT_TERMINAL_PROMPT", "0"),
];

type ChunkCallback = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// Explicit approval classes per item id. Nothing runs unless the item's
/// effective class (or a higher class) is present here.
pub type Approvals = BTreeMap<String, Vec<RiskClass>>;

#[derive(Clone, Debug)]
pub struct RunOptions {
    pub home: PathBuf,
    pub workspace_root: PathBuf,
    pub bench: BenchConfig,
    pub sandbox: ResolvedSandbox,
    pub sandbox_requested: SandboxMode,
    pub user_home: Option<PathBuf>,
    pub repair: RepairHooks,
    /// True when the caller attempted --approve-safe while no sandbox backend
    /// was active (R-4): safe items are refused with a specific reason.
    pub batch_approve_safe_attempted: bool,
    /// Seconds to wait for another active run to finish (0 = fail at once,
    /// the Workbench default; the Constructor's verify steps wait).
    pub lock_wait_secs: u64,
}

impl RunOptions {
    pub fn new(
        workspace_root: &Path,
        bench: &BenchConfig,
        sandbox: ResolvedSandbox,
        sandbox_requested: SandboxMode,
    ) -> Self {
        Self {
            home: harness_home(),
            workspace_root: workspace_root.to_path_buf(),
            bench: bench.clone(),
            sandbox,
            sandbox_requested,
            user_home: std::env::var("HOME")
                .ok()
                .filter(|h| !h.trim().is_empty())
                .map(PathBuf::from),
            repair: RepairHooks::default(),
            batch_approve_safe_attempted: false,
            lock_wait_secs: 0,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ExpectationResult {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunItem {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub why: String,
    pub cwd: String,
    pub command: String,
    #[serde(default)]
    pub declared_risk: Option<String>,
    #[serde(default)]
    pub class: Option<RiskClass>,
    #[serde(default)]
    pub approved: bool,
    pub status: String,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub timed_out: bool,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default)]
    pub expectations: Vec<ExpectationResult>,
    #[serde(default)]
    pub repairs: Vec<Value>,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub finished_at: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BenchRun {
    pub id: String,
    pub pack_id: String,
    #[serde(default)]
    pub pack_title: String,
    #[serde(default)]
    pub source: String,
    pub status: String,
    pub started_at: String,
    #[serde(default)]
    pub finished_at: Option<String>,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub sandbox_backend: String,
    #[serde(default)]
    pub sandbox_requested: String,
    #[serde(default)]
    pub uh_version: String,
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub items: Vec<RunItem>,
    #[serde(default)]
    pub approvals: Approvals,
    #[serde(default)]
    pub error: Option<String>,
}

pub fn valid_run_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub fn run_dir_at(home: &Path, run_id: &str) -> Result<PathBuf, String> {
    if !valid_run_id(run_id) {
        return Err(format!("invalid run id `{run_id}`"));
    }
    Ok(runs_dir_at(home).join(run_id))
}

pub fn run_json_path(run_dir: &Path) -> PathBuf {
    run_dir.join("run.json")
}

pub fn load_run_at(home: &Path, run_id: &str) -> Result<BenchRun, String> {
    let dir = run_dir_at(home, run_id)?;
    let text = fs::read_to_string(run_json_path(&dir))
        .map_err(|e| format!("bench run `{run_id}` not found: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("parse bench run `{run_id}`: {e}"))
}

pub fn list_runs_at(home: &Path, limit: usize) -> Vec<BenchRun> {
    let dir = runs_dir_at(home);
    let mut ids: Vec<String> = Vec::new();
    if let Ok(rd) = fs::read_dir(&dir) {
        for entry in rd.flatten() {
            if entry.path().is_dir() {
                if let Some(name) = entry.file_name().to_str() {
                    if valid_run_id(name) {
                        ids.push(name.to_string());
                    }
                }
            }
        }
    }
    let mut runs: Vec<BenchRun> = ids
        .into_iter()
        .filter_map(|id| load_run_at(home, &id).ok())
        .collect();
    runs.sort_by(|a, b| {
        b.started_at
            .cmp(&a.started_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    if limit > 0 && runs.len() > limit {
        runs.truncate(limit);
    }
    runs
}

pub fn write_run(run_dir: &Path, run: &BenchRun) -> Result<(), String> {
    let text = serde_json::to_string_pretty(run).map_err(|e| e.to_string())?;
    write_atomic(&run_json_path(run_dir), format!("{text}\n").as_bytes())
}

/// Return `(slice, next_offset)` from `<item-id>.log`, starting at byte offset.
pub fn read_log_slice(
    run_dir: &Path,
    item_id: &str,
    offset: usize,
) -> Result<(String, usize), String> {
    if !valid_id(item_id) {
        return Err(format!("invalid item id `{item_id}`"));
    }
    let path = run_dir.join(format!("{item_id}.log"));
    let bytes = fs::read(&path).unwrap_or_default();
    let start = offset.min(bytes.len());
    let slice = &bytes[start..];
    let text = String::from_utf8_lossy(slice).to_string();
    Ok((text, bytes.len()))
}

/// Strip ANSI CSI/OSC escape sequences from a terminal chunk for log storage.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '\u{1b}' {
            if i + 1 < chars.len() {
                match chars[i + 1] {
                    '[' => {
                        // CSI: ESC [ params... final byte @..~
                        i += 2;
                        while i < chars.len() {
                            let b = chars[i];
                            i += 1;
                            if ('@'..='~').contains(&b) {
                                break;
                            }
                        }
                        continue;
                    }
                    ']' => {
                        // OSC: ESC ] ... BEL or ST
                        i += 2;
                        while i < chars.len() {
                            if chars[i] == '\u{0007}' {
                                i += 1;
                                break;
                            }
                            if chars[i] == '\u{1b}' && i + 1 < chars.len() && chars[i + 1] == '\\' {
                                i += 2;
                                break;
                            }
                            i += 1;
                        }
                        continue;
                    }
                    _ => {
                        i += 2;
                        continue;
                    }
                }
            } else {
                i += 1;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

struct LogSink {
    file: File,
    written: usize,
    truncated: bool,
}

impl LogSink {
    fn new(file: File) -> Self {
        Self {
            file,
            written: 0,
            truncated: false,
        }
    }

    fn append(&mut self, bytes: &[u8]) {
        if self.truncated {
            return;
        }
        let remaining = LOG_CAP_BYTES.saturating_sub(self.written);
        if bytes.len() > remaining {
            if remaining > 0 {
                let _ = self.file.write_all(&bytes[..remaining]);
                self.written += remaining;
            }
            let _ = self.file.write_all(b"\n...[output truncated at 2 MB]...\n");
            let _ = self.file.flush();
            self.truncated = true;
            return;
        }
        let _ = self.file.write_all(bytes);
        self.written += bytes.len();
        let _ = self.file.flush();
    }
}

fn json_path_get<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let bytes = path.as_bytes();
    let mut i = 0usize;
    let mut cur = root;
    while i < bytes.len() {
        match bytes[i] {
            b'.' => {
                i += 1;
            }
            b'[' => {
                let start = i + 1;
                let mut j = start;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j == start || j >= bytes.len() || bytes[j] != b']' {
                    return None;
                }
                let idx: usize = path[start..j].parse().ok()?;
                cur = cur.as_array()?.get(idx)?;
                i = j + 1;
            }
            _ => {
                let start = i;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
                {
                    i += 1;
                }
                if i == start {
                    return None;
                }
                cur = cur.as_object()?.get(&path[start..i])?;
            }
        }
    }
    Some(cur)
}

fn check_json_one(chk: &BenchJsonCheck, root: Option<&Value>) -> ExpectationResult {
    let name = format!(
        "json {} {} {}",
        chk.path,
        chk.op,
        chk.value
            .as_ref()
            .map(|v| v.to_string())
            .unwrap_or_default()
    )
    .trim()
    .to_string();
    let Some(root) = root else {
        return ExpectationResult {
            name,
            passed: false,
            detail: "stdout is not JSON".to_string(),
        };
    };
    let expected = chk.value.clone().unwrap_or(Value::Null);
    let found = json_path_get(root, &chk.path);
    if chk.op == "exists" {
        let passed = found.is_some();
        return ExpectationResult {
            name,
            passed,
            detail: if passed {
                format!("path `{}` exists", chk.path)
            } else {
                format!("path `{}` does not exist", chk.path)
            },
        };
    }
    let Some(actual) = found else {
        return ExpectationResult {
            name,
            passed: false,
            detail: format!("path `{}` does not exist (expected {})", chk.path, chk.op),
        };
    };
    let (passed, detail) = match chk.op.as_str() {
        "eq" => (
            *actual == expected,
            format!("actual {actual}, expected {}", expected),
        ),
        "ne" => (
            *actual != expected,
            format!("actual {actual}, expected != {}", expected),
        ),
        "gt" | "gte" | "lt" | "lte" => {
            let a = actual.as_f64();
            let e = expected.as_f64();
            match (a, e) {
                (Some(a), Some(e)) => {
                    let ok = match chk.op.as_str() {
                        "gt" => a > e,
                        "gte" => a >= e,
                        "lt" => a < e,
                        _ => a <= e,
                    };
                    (
                        ok,
                        format!("actual {actual}, expected {} {}", chk.op, expected),
                    )
                }
                _ => (
                    false,
                    format!("actual {actual} or expected {expected} is not a number"),
                ),
            }
        }
        "contains" => {
            let ok = match actual {
                Value::String(s) => expected.as_str().map(|e| s.contains(e)).unwrap_or(false),
                Value::Array(arr) => arr.iter().any(|v| v == &expected),
                _ => false,
            };
            (
                ok,
                format!("actual {actual}, expected contains {}", expected),
            )
        }
        other => (false, format!("unknown JSON op `{other}`")),
    };
    ExpectationResult {
        name,
        passed,
        detail,
    }
}

/// Evaluate all expectations in code and return `(results, failed_reasons)`.
/// PYTHONPATH for bench steps: `<root>/src` (when it exists) and `<root>`,
/// ahead of any inherited value.
pub fn python_path_for(root: &Path) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let src = root.join("src");
    if src.is_dir() {
        parts.push(src.to_string_lossy().to_string());
    }
    parts.push(root.to_string_lossy().to_string());
    if let Ok(old) = std::env::var("PYTHONPATH") {
        if !old.is_empty() {
            parts.push(old);
        }
    }
    Some(parts.join(":"))
}

/// Project-local executable dirs under `root` that exist (`.venv/bin`,
/// `node_modules/.bin`), in PATH priority order.
pub fn project_local_bin_dirs(root: &Path) -> Vec<String> {
    [".venv/bin", "node_modules/.bin"]
        .iter()
        .map(|rel| root.join(rel))
        .filter(|p| p.is_dir())
        .map(|p| p.to_string_lossy().to_string())
        .collect()
}

pub fn evaluate_expectations(
    expect: &BenchExpect,
    stdout: &str,
    exit_code: Option<i32>,
    timed_out: bool,
) -> (Vec<ExpectationResult>, Vec<String>) {
    let mut results = Vec::new();
    let mut reasons = Vec::new();
    let exit_ok = !timed_out && exit_code == Some(expect.exit_code);
    let exit_detail = if timed_out {
        "timed out".to_string()
    } else if exit_code == Some(expect.exit_code) {
        format!("exit {} (expected {})", expect.exit_code, expect.exit_code)
    } else {
        match exit_code {
            Some(c) => format!("exit {c} (expected {})", expect.exit_code),
            None => format!("terminated by signal (expected exit {})", expect.exit_code),
        }
    };
    results.push(ExpectationResult {
        name: "exit_code".to_string(),
        passed: exit_ok,
        detail: exit_detail.clone(),
    });
    if !exit_ok && !timed_out {
        reasons.push(exit_detail);
    }
    for needle in &expect.stdout_contains {
        let ok = stdout.contains(needle);
        results.push(ExpectationResult {
            name: format!("stdout_contains `{needle}`"),
            passed: ok,
            detail: if ok {
                "found in stdout".to_string()
            } else {
                format!("stdout does not contain `{needle}`")
            },
        });
        if !ok {
            reasons.push(format!("stdout does not contain `{needle}`"));
        }
    }
    for needle in &expect.stdout_not_contains {
        let ok = !stdout.contains(needle);
        results.push(ExpectationResult {
            name: format!("stdout_not_contains `{needle}`"),
            passed: ok,
            detail: if ok {
                "not found in stdout".to_string()
            } else {
                format!("stdout contains forbidden `{needle}`")
            },
        });
        if !ok {
            reasons.push(format!("stdout contains forbidden `{needle}`"));
        }
    }
    if !expect.json.is_empty() {
        let parsed: Result<Value, _> = serde_json::from_str(stdout.trim());
        let root = parsed.ok();
        for chk in &expect.json {
            let res = check_json_one(chk, root.as_ref());
            if !res.passed {
                reasons.push(format!("{}: {}", res.name, res.detail));
            }
            results.push(res);
        }
    }
    (results, reasons)
}

pub struct RunControl {
    run_id: String,
    run_dir: PathBuf,
    stop_flag: Arc<AtomicBool>,
}

impl RunControl {
    pub fn request_stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let _ = fs::write(self.run_dir.join("stop"), b"stop\n");
    }

    pub fn stop_requested(&self) -> bool {
        self.stop_flag.load(Ordering::SeqCst) || self.run_dir.join("stop").exists()
    }

    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    pub fn run_dir(&self) -> &Path {
        &self.run_dir
    }

    pub fn stop_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop_flag)
    }
}

pub struct RunHandle {
    pub run_id: String,
    pub run_dir: PathBuf,
    pub control: Arc<RunControl>,
    home: PathBuf,
    join: Option<JoinHandle<()>>,
}

impl RunHandle {
    pub fn stop(&self) {
        self.control.request_stop();
    }

    pub fn wait(mut self) -> Result<BenchRun, String> {
        if let Some(j) = self.join.take() {
            j.join()
                .map_err(|_| "bench runner thread panicked".to_string())?;
        }
        load_run_at(&self.home, &self.run_id)
    }
}

struct LockGuard {
    path: PathBuf,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Identifies this process image: Restart UH re-execs with the same pid, so
/// a lock left by the previous image must not look alive.
fn process_nonce() -> &'static str {
    static NONCE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NONCE.get_or_init(|| format!("{}-{}", std::process::id(), unix_millis()))
}

fn pid_alive(pid: u64) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// A lock whose owner is gone: unreadable, dead pid, an earlier image of this
/// process (before a restart), or older than 6 hours.
fn lock_is_stale(path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return true;
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return true;
    };
    let pid = v["pid"].as_u64().unwrap_or(0);
    if pid == 0 || !pid_alive(pid) {
        return true;
    }
    if pid == std::process::id() as u64 && v["nonce"].as_str() != Some(process_nonce()) {
        return true;
    }
    let age = fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    age > 6 * 3600
}

#[cfg(test)]
fn acquire_lock(home: &Path, run_id: &str) -> Result<LockGuard, String> {
    acquire_lock_waiting(home, run_id, std::time::Duration::from_secs(0))
}

fn acquire_lock_waiting(
    home: &Path,
    run_id: &str,
    wait: std::time::Duration,
) -> Result<LockGuard, String> {
    let dir = runs_dir_at(home);
    fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let path = dir.join(".lock");
    let deadline = std::time::Instant::now() + wait;
    loop {
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                let _ = write!(
                    f,
                    "{}",
                    json!({"run_id": run_id, "pid": std::process::id(), "nonce": process_nonce(), "at": utc_now_iso()})
                );
                let _ = f.flush();
                return Ok(LockGuard { path });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if lock_is_stale(&path) {
                    let _ = fs::remove_file(&path);
                    continue;
                }
                if std::time::Instant::now() >= deadline {
                    let owner = fs::read_to_string(&path).unwrap_or_default();
                    return Err(format!(
                        "another bench run is already active for this harness home (waited {}s; {})",
                        wait.as_secs(),
                        crate::util::truncate_chars(owner.trim(), 160)
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            Err(e) => return Err(format!("create bench run lock: {e}")),
        }
    }
}

fn new_run_id(run_dir_base: &Path) -> String {
    let stamp: String = utc_now_iso()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let suffix = unix_millis() % 100_000;
    let mut id = format!("bench-{stamp}-{suffix}");
    let mut n = 0u32;
    while run_dir_base.join(&id).exists() {
        n += 1;
        id = format!("bench-{stamp}-{suffix}-{n}");
    }
    id
}

/// Start a bench run in a background thread. At most one run may be active per
/// harness home. Unapproved items are marked `refused` without executing.
pub fn run_items(
    pack: &BenchPack,
    item_ids: &[String],
    approvals: &Approvals,
    opts: RunOptions,
) -> Result<RunHandle, String> {
    run_items_named(pack, item_ids, approvals, opts, None)
}

/// Like [`run_items`], with an optional explicit run id (used by Constructor
/// verify chains, e.g. `job-<id>-t<n>`). Existing run dirs for that id are
/// replaced while holding the per-home run lock.
pub fn run_items_named(
    pack: &BenchPack,
    item_ids: &[String],
    approvals: &Approvals,
    opts: RunOptions,
    run_id_override: Option<&str>,
) -> Result<RunHandle, String> {
    let mut validated_pack = pack.clone();
    validate_pack_structure(&mut validated_pack)?;
    let pack = &validated_pack;
    if !opts.bench.enabled {
        return Err("bench is disabled: set bench.enabled=true in trusted workspace config (or use the Workbench Bench ON toggle)".to_string());
    }
    // Select items in pack order; reject unknown ids.
    let known: HashSet<&str> = pack.items.iter().map(|i| i.id.as_str()).collect();
    for id in item_ids {
        if !known.contains(id.as_str()) {
            return Err(format!("unknown bench item `{id}`"));
        }
    }
    let selected: Vec<&super::BenchItem> = if item_ids.is_empty() {
        pack.items.iter().collect()
    } else {
        pack.items
            .iter()
            .filter(|it| item_ids.iter().any(|id| id == &it.id))
            .collect()
    };
    let run_base = runs_dir_at(&opts.home);
    let run_id = match run_id_override {
        Some(id) => {
            if !valid_run_id(id) {
                return Err(format!("invalid run id `{id}`"));
            }
            id.to_string()
        }
        None => new_run_id(&run_base),
    };
    let lock = acquire_lock_waiting(
        &opts.home,
        &run_id,
        std::time::Duration::from_secs(opts.lock_wait_secs),
    )?;
    let run_dir = run_base.join(&run_id);
    if run_id_override.is_some() && run_dir.exists() {
        let _ = fs::remove_dir_all(&run_dir);
    }
    fs::create_dir_all(&run_dir).map_err(|e| format!("create run dir: {e}"))?;
    let run_items: Vec<RunItem> = selected
        .iter()
        .map(|it| RunItem {
            id: it.id.clone(),
            title: it.title.clone(),
            why: it.why.clone(),
            cwd: it.cwd.clone(),
            command: it.command.clone(),
            declared_risk: it.risk.clone(),
            class: None,
            approved: false,
            status: "pending".to_string(),
            duration_ms: 0,
            exit_code: None,
            timed_out: false,
            reasons: Vec::new(),
            expectations: Vec::new(),
            repairs: Vec::new(),
            started_at: None,
            finished_at: None,
        })
        .collect();
    let run = BenchRun {
        id: run_id.clone(),
        pack_id: pack.id.clone(),
        pack_title: pack.title.clone(),
        source: pack.source.clone(),
        status: "running".to_string(),
        started_at: utc_now_iso(),
        finished_at: None,
        duration_ms: 0,
        sandbox_backend: opts.sandbox.backend.label().to_string(),
        sandbox_requested: opts.sandbox_requested.label().to_string(),
        uh_version: crate::VERSION.to_string(),
        os: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        items: run_items,
        approvals: approvals.clone(),
        error: None,
    };
    write_run(&run_dir, &run)?;
    let paths = HarnessPaths::new(&opts.workspace_root);
    let _ = crate::memory::log_session_start(&paths, &run_id, "bench", false);
    let selected_ids: Vec<String> = run.items.iter().map(|i| i.id.clone()).collect();
    let _ = crate::memory::log_event(
        &paths,
        &run_id,
        json!({"type": "bench_run", "phase": "start", "run_id": run_id, "pack_id": pack.id, "items": selected_ids, "approvals": approvals}),
    );
    let stop_flag = Arc::new(AtomicBool::new(false));
    let control = Arc::new(RunControl {
        run_id: run_id.clone(),
        run_dir: run_dir.clone(),
        stop_flag: Arc::clone(&stop_flag),
    });
    let stop_for_thread = Arc::clone(&stop_flag);
    let home = opts.home.clone();
    let task_pack = pack.clone();
    let task_approvals = approvals.clone();
    let join_run_dir = run_dir.clone();
    let join_run_id = run_id.clone();
    let control_for_thread = Arc::clone(&control);
    let join = thread::spawn(move || {
        let _lock = lock;
        run_thread(
            task_pack,
            task_approvals,
            opts,
            paths,
            join_run_id,
            join_run_dir,
            run,
            stop_for_thread,
            control_for_thread,
        );
    });
    Ok(RunHandle {
        run_id,
        run_dir,
        control,
        home,
        join: Some(join),
    })
}

#[allow(clippy::too_many_arguments)]
fn run_thread(
    _pack: BenchPack,
    _approvals: Approvals,
    opts: RunOptions,
    paths: HarnessPaths,
    run_id: String,
    run_dir: PathBuf,
    mut run: BenchRun,
    stop_flag: Arc<AtomicBool>,
    control: Arc<RunControl>,
) {
    let done = Arc::new(AtomicBool::new(false));
    let watcher_done = Arc::clone(&done);
    let watcher_stop = Arc::clone(&stop_flag);
    let watcher_dir = run_dir.clone();
    let watcher = thread::spawn(move || {
        while !watcher_done.load(Ordering::Relaxed) {
            if watcher_dir.join("stop").exists() {
                watcher_stop.store(true, Ordering::SeqCst);
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    });
    let started = std::time::Instant::now();
    let allowed = allowed_roots(
        &opts.workspace_root,
        &opts.bench,
        &opts.home,
        opts.user_home.as_deref(),
    );
    let mut stopped = false;
    for idx in 0..run.items.len() {
        if control.stop_requested() || stop_flag.load(Ordering::SeqCst) {
            stopped = true;
            for rest in run.items.iter_mut().skip(idx) {
                if rest.status == "pending" {
                    rest.status = "skipped".to_string();
                    rest.reasons.push("stopped by user".to_string());
                    rest.finished_at = Some(utc_now_iso());
                }
            }
            break;
        }
        let item = _pack
            .items
            .iter()
            .find(|i| i.id == run.items[idx].id)
            .cloned();
        let Some(item) = item else { continue };
        let result = run_one_item(
            &item,
            &run.items[idx],
            &run_dir,
            &allowed,
            &opts,
            &_approvals,
            &paths,
            &run_id,
            &stop_flag,
            &control,
        );
        run.items[idx] = result;
        let _ = write_run(&run_dir, &run);
        let _ = crate::memory::log_event(
            &paths,
            &run_id,
            json!({"type": "bench_item", "item_id": run.items[idx].id, "status": run.items[idx].status, "class": run.items[idx].class, "duration_ms": run.items[idx].duration_ms, "exit_code": run.items[idx].exit_code, "reasons": run.items[idx].reasons}),
        );
        if control.stop_requested() || stop_flag.load(Ordering::SeqCst) {
            stopped = true;
            for rest in run.items.iter_mut().skip(idx + 1) {
                if rest.status == "pending" {
                    rest.status = "skipped".to_string();
                    rest.reasons.push("stopped by user".to_string());
                    rest.finished_at = Some(utc_now_iso());
                }
            }
            break;
        }
    }
    for item in run.items.iter_mut() {
        if item.status == "pending" {
            item.status = "skipped".to_string();
            item.reasons.push("not run".to_string());
        }
    }
    let any_blocked = run.items.iter().any(|i| {
        matches!(
            i.status.as_str(),
            "failed" | "timed_out" | "refused" | "stopped"
        )
    });
    run.status = if stopped || run.items.iter().any(|i| i.status == "stopped") {
        "stopped".to_string()
    } else if any_blocked {
        "failed".to_string()
    } else {
        "passed".to_string()
    };
    run.finished_at = Some(utc_now_iso());
    run.duration_ms = started.elapsed().as_millis() as u64;
    let _ = write_run(&run_dir, &run);
    let _ = crate::memory::log_event(
        &paths,
        &run_id,
        json!({"type": "bench_run", "phase": "end", "run_id": run_id, "status": run.status, "duration_ms": run.duration_ms}),
    );
    crate::memory::log_session_end(&paths, &run_id, &run.status);
    done.store(true, Ordering::Relaxed);
    let _ = watcher.join();
}

/// Auto-repair applies only with an active (non-None) sandbox backend and a
/// safe resulting class (R-4: bench.auto_repair is ignored when backend=None).
fn auto_repair_allowed(bench_auto: bool, backend: SandboxMode, class: RiskClass) -> bool {
    bench_auto
        && backend != SandboxMode::None
        && matches!(class, RiskClass::ReadOnly | RiskClass::Build)
}

#[allow(clippy::too_many_arguments)]
fn run_one_item(
    item: &super::BenchItem,
    cur: &RunItem,
    run_dir: &Path,
    allowed: &AllowedRoots,
    opts: &RunOptions,
    approvals: &Approvals,
    paths: &HarnessPaths,
    run_id: &str,
    stop_flag: &Arc<AtomicBool>,
    control: &Arc<RunControl>,
) -> RunItem {
    let mut out_item = cur.clone();
    out_item.started_at = Some(utc_now_iso());
    out_item.status = "running".to_string();
    let original_class = match effective_class(&item.command, item.risk.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            out_item.status = "refused".to_string();
            out_item.reasons.push(format!("refused: {e}"));
            out_item.finished_at = Some(utc_now_iso());
            return out_item;
        }
    };
    out_item.class = Some(original_class);
    let approved = approvals
        .get(&item.id)
        .map(|v| v.iter().any(|c| *c >= original_class))
        .unwrap_or(false);
    out_item.approved = approved;
    if !approved {
        out_item.status = "refused".to_string();
        if opts.batch_approve_safe_attempted
            && opts.sandbox.backend == SandboxMode::None
            && matches!(original_class, RiskClass::ReadOnly | RiskClass::Build)
        {
            out_item.reasons.push(format!(
                "refused: no sandbox active: --approve-safe batch approval is disabled for {} items; approve items one by one",
                original_class.label()
            ));
        } else {
            out_item.reasons.push(format!(
                "refused: {} item requires explicit approval (approve {})",
                original_class.label(),
                original_class.label()
            ));
        }
        out_item.finished_at = Some(utc_now_iso());
        return out_item;
    }
    if opts.sandbox.backend == SandboxMode::None
        && opts.sandbox_requested == SandboxMode::Auto
        && original_class != RiskClass::ReadOnly
    {
        out_item.status = "refused".to_string();
        out_item.reasons.push(format!(
            "refused: sandbox auto fell back to none (auto→none): only read_only items may run; pass --sandbox none to allow {}",
            original_class.label()
        ));
        out_item.finished_at = Some(utc_now_iso());
        return out_item;
    }
    let log_path = run_dir.join(format!("{}.log", item.id));
    let file: File = match OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&log_path)
    {
        Ok(f) => f,
        Err(e) => {
            out_item.status = "refused".to_string();
            out_item
                .reasons
                .push(format!("cannot create log file: {e}"));
            out_item.finished_at = Some(utc_now_iso());
            return out_item;
        }
    };
    let sink = Arc::new(Mutex::new(LogSink::new(file)));
    let sink_cb = Arc::clone(&sink);
    let cb: ChunkCallback = Arc::new(move |chunk: &[u8]| {
        let text = String::from_utf8_lossy(chunk);
        let stripped = strip_ansi(&text);
        if let Ok(mut s) = sink_cb.lock() {
            s.append(stripped.as_bytes());
        }
    });

    let mut current_cwd_raw = item.cwd.clone();
    let mut current_command = item.command.clone();
    let mut current_class = original_class;
    let mut previous_commands: Vec<String> = vec![item.command.clone()];
    let mut repair_attempts: u32 = 0;
    let mut total_duration_ms: u64 = 0;
    let mut final_reasons: Vec<String> = Vec::new();
    let mut final_status: String;
    let mut final_expectations: Vec<ExpectationResult> = Vec::new();
    let mut final_exit: Option<i32> = None;
    let mut final_timed_out = false;
    let mut last_combined: String;

    loop {
        if control.stop_requested() || stop_flag.load(Ordering::SeqCst) {
            final_status = "stopped".to_string();
            final_reasons = vec!["stopped by user".to_string()];
            break;
        }
        let mut cwd_missing = false;
        let mut attempt_combined = String::new();
        match confine_cwd(&current_cwd_raw, allowed) {
            Err(e) if e.contains("does not exist") => {
                // Missing cwd is an environmental failure that can be repaired.
                cwd_missing = true;
                final_status = "failed".to_string();
                final_reasons = vec![e];
                final_expectations.clear();
                final_exit = None;
                final_timed_out = false;
            }
            Err(e) => {
                final_status = "refused".to_string();
                final_reasons = vec![e];
                final_expectations.clear();
                final_exit = None;
                final_timed_out = false;
                break;
            }
            Ok(root) => {
                if repair_attempts > 0 {
                    if let Ok(mut s) = sink.lock() {
                        s.append(
                            format!("\n--- repair attempt {repair_attempts} ---\n").as_bytes(),
                        );
                    }
                }
                let mut sandbox = opts.sandbox.clone();
                sandbox.network = current_class == RiskClass::Network;
                sandbox.build_network = false;
                // Test suites often start servers on 127.0.0.1; allow that
                // for build-class items only.
                sandbox.loopback = sandbox.build_loopback && current_class == RiskClass::Build;
                let exec_start = std::time::Instant::now();
                let exe_dir = std::env::current_exe()
                    .ok()
                    .map(|p| {
                        // Prefer the directory of a `uh` executable in the
                        // current exe's ancestor chain (cargo test binaries
                        // live under target/debug/build/.../out).
                        let mut dirs: Vec<String> = Vec::new();
                        let mut cur = p.parent().map(|d| d.to_path_buf());
                        for _ in 0..8 {
                            let Some(d) = cur else { break };
                            if d.join("uh").is_file() {
                                let ds = d.to_string_lossy().to_string();
                                if !dirs.contains(&ds) {
                                    dirs.push(ds);
                                }
                                break;
                            }
                            cur = d.parent().map(|x| x.to_path_buf());
                        }
                        if dirs.is_empty() {
                            if let Some(d) = p.parent() {
                                dirs.push(d.to_string_lossy().to_string());
                            }
                        }
                        dirs.join(":")
                    })
                    .unwrap_or_default();
                let old_path = std::env::var("PATH").unwrap_or_default();
                let path_env = if exe_dir.is_empty() {
                    old_path
                } else {
                    format!("{exe_dir}:{old_path}")
                };
                // Project-local tool dirs (.venv/bin, node_modules/.bin) come
                // first so `pytest`, `jest`, etc. installed by the Constructor's
                // dependency step resolve instead of exiting 127.
                let local_bins = project_local_bin_dirs(&root);
                let path_env = if local_bins.is_empty() {
                    path_env
                } else {
                    format!("{}:{path_env}", local_bins.join(":"))
                };
                let home_env = opts.home.to_string_lossy().to_string();
                let mut exec_env: Vec<(&str, &str)> = HARDENED_GIT_ENV.to_vec();
                exec_env.push(("PATH", path_env.as_str()));
                exec_env.push(("HARNESS_HOME", home_env.as_str()));
                // Keep test runs from littering the tree with __pycache__.
                exec_env.push(("PYTHONDONTWRITEBYTECODE", "1"));
                // src/ layout: let `python3 -c "import pkg"` and tests import
                // the project's packages without an editable install.
                let py_path = python_path_for(&root);
                if let Some(pp) = py_path.as_deref() {
                    exec_env.push(("PYTHONPATH", pp));
                }
                // `uh adopted smoke` launches the adopted tool inside its own
                // sandbox (bwrap/sandbox-exec). Nested sandbox-exec is denied
                // by macOS (sandbox_apply EPERM) and nested bwrap can fail, so
                // do not wrap this harness-internal command in a second outer
                // sandbox; the adopted launch still enforces confinement.
                let nested_adopted_smoke = current_command
                    .trim_start()
                    .starts_with("uh adopted smoke ");
                let run_sandbox = if nested_adopted_smoke && sandbox.backend != SandboxMode::None {
                    ResolvedSandbox::unsandboxed()
                } else {
                    sandbox.clone()
                };
                let cmd_out = crate::exec::run_shell_sandboxed_streaming(
                    &root,
                    &current_command,
                    item.timeout_secs,
                    false,
                    None,
                    &exec_env,
                    &run_sandbox,
                    Some(Arc::clone(&cb)),
                    Some(Arc::clone(stop_flag)),
                );
                let was_stopped = control.stop_requested() || stop_flag.load(Ordering::SeqCst);
                let dur = if cmd_out.duration_ms == 0 {
                    exec_start.elapsed().as_millis() as u64
                } else {
                    cmd_out.duration_ms.min(u64::MAX as u128) as u64
                };
                total_duration_ms = total_duration_ms.saturating_add(dur);
                attempt_combined = cmd_out.combined();
                let (expectations, mut reasons) = evaluate_expectations(
                    &item.expect,
                    &cmd_out.stdout,
                    cmd_out.exit_code,
                    cmd_out.timed_out,
                );
                final_expectations = expectations;
                final_exit = cmd_out.exit_code;
                final_timed_out = cmd_out.timed_out;
                if was_stopped {
                    final_status = "stopped".to_string();
                    final_reasons = vec!["stopped by user".to_string()];
                } else if cmd_out.timed_out {
                    final_status = "timed_out".to_string();
                    reasons.insert(0, format!("timed out after {}s", item.timeout_secs));
                    final_reasons = reasons;
                } else if reasons.is_empty() {
                    final_status = "passed".to_string();
                    final_reasons.clear();
                } else {
                    final_status = "failed".to_string();
                    final_reasons = std::mem::take(&mut reasons);
                }
            }
        }
        last_combined = attempt_combined;
        if final_status != "failed" {
            break;
        }
        if !repair::is_environmental_failure(final_exit, &last_combined, cwd_missing) {
            break;
        }
        if repair_attempts >= opts.bench.max_repairs {
            break;
        }
        if control.stop_requested() || stop_flag.load(Ordering::SeqCst) {
            final_status = "stopped".to_string();
            final_reasons = vec!["stopped by user".to_string()];
            break;
        }
        repair_attempts += 1;
        let attempt_no = repair_attempts;
        let old_cwd = current_cwd_raw.clone();
        let old_command = current_command.clone();
        let ctx = repair::RepairContext {
            workspace_root: opts.workspace_root.clone(),
            title: item.title.clone(),
            why: item.why.clone(),
            cwd: old_cwd.clone(),
            command: old_command.clone(),
            allowed_roots: allowed.roots.clone(),
            output_tail: last_combined.clone(),
            original_class,
        };
        let proposal = match &opts.repair.proposer {
            Some(f) => f(&ctx),
            None => repair::propose_repair(&ctx),
        };
        let proposal = match proposal {
            Ok(p) => p,
            Err(e) => {
                let entry = json!({
                    "attempt": attempt_no,
                    "at": utc_now_iso(),
                    "status": "rejected",
                    "applied": false,
                    "gate_passed": false,
                    "gate_detail": e,
                    "old_cwd": old_cwd,
                    "old_command": old_command,
                    "proposed_cwd": null,
                    "proposed_command": "",
                    "proposed_reason": "",
                    "proposed_class": null,
                });
                out_item.repairs.push(entry);
                let _ = crate::memory::log_event(
                    paths,
                    run_id,
                    json!({"type": "bench_repair", "item_id": item.id, "attempt": attempt_no, "applied": false, "status": "rejected", "detail": e}),
                );
                break;
            }
        };
        let proposed_class = repair::proposed_class_for_display(&proposal.command);
        match repair::gate_repair(
            &current_cwd_raw,
            &current_command,
            original_class,
            allowed,
            &proposal,
            &previous_commands,
        ) {
            Err(gate_err) => {
                let entry = json!({
                    "attempt": attempt_no,
                    "at": utc_now_iso(),
                    "status": "rejected",
                    "applied": false,
                    "gate_passed": false,
                    "gate_detail": gate_err,
                    "old_cwd": old_cwd,
                    "old_command": old_command,
                    "proposed_cwd": proposal.cwd,
                    "proposed_command": proposal.command,
                    "proposed_reason": proposal.reason,
                    "proposed_class": proposed_class,
                });
                out_item.repairs.push(entry);
                let _ = crate::memory::log_event(
                    paths,
                    run_id,
                    json!({"type": "bench_repair", "item_id": item.id, "attempt": attempt_no, "applied": false, "status": "rejected", "detail": gate_err}),
                );
                break;
            }
            Ok(gated) => {
                let auto =
                    auto_repair_allowed(opts.bench.auto_repair, opts.sandbox.backend, gated.class);
                let clicked = if !auto && !opts.repair.approve_repairs {
                    opts.repair
                        .decider
                        .as_ref()
                        .map(|d| d(&proposal, &gated))
                        .unwrap_or(false)
                } else {
                    false
                };
                let explicit = opts.repair.approve_repairs || clicked;
                if auto || explicit {
                    let status = if auto {
                        "applied_auto"
                    } else {
                        "applied_approved"
                    };
                    let entry = json!({
                        "attempt": attempt_no,
                        "at": utc_now_iso(),
                        "status": status,
                        "applied": true,
                        "gate_passed": true,
                        "gate_detail": "passed",
                        "old_cwd": old_cwd,
                        "old_command": old_command,
                        "proposed_cwd": proposal.cwd,
                        "proposed_command": proposal.command,
                        "proposed_reason": proposal.reason,
                        "proposed_class": gated.class,
                    });
                    out_item.repairs.push(entry);
                    let _ = crate::memory::log_event(
                        paths,
                        run_id,
                        json!({"type": "bench_repair", "item_id": item.id, "attempt": attempt_no, "applied": true, "status": status, "cwd": gated.cwd, "command": gated.command, "class": gated.class, "reason": gated.reason}),
                    );
                    current_cwd_raw = gated.cwd;
                    current_command = gated.command.clone();
                    current_class = gated.class;
                    previous_commands.push(gated.command);
                    continue;
                }
                let entry = json!({
                    "attempt": attempt_no,
                    "at": utc_now_iso(),
                    "status": "pending",
                    "applied": false,
                    "gate_passed": true,
                    "gate_detail": "passed (awaiting approval)",
                    "old_cwd": old_cwd,
                    "old_command": old_command,
                    "proposed_cwd": proposal.cwd,
                    "proposed_command": proposal.command,
                    "proposed_reason": proposal.reason,
                    "proposed_class": gated.class,
                });
                out_item.repairs.push(entry);
                let _ = crate::memory::log_event(
                    paths,
                    run_id,
                    json!({"type": "bench_repair", "item_id": item.id, "attempt": attempt_no, "applied": false, "status": "pending", "cwd": gated.cwd, "command": gated.command, "class": gated.class, "reason": gated.reason}),
                );
                break;
            }
        }
    }
    out_item.duration_ms = total_duration_ms;
    out_item.exit_code = final_exit;
    out_item.timed_out = final_timed_out;
    out_item.expectations = final_expectations;
    out_item.status = final_status;
    out_item.reasons = final_reasons;
    out_item.finished_at = Some(utc_now_iso());
    out_item
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_path_puts_src_layout_first() {
        let tmp = tempfile::tempdir().unwrap();
        let pp = python_path_for(tmp.path()).unwrap();
        assert!(pp.starts_with(&tmp.path().to_string_lossy().to_string()));
        std::fs::create_dir_all(tmp.path().join("src")).unwrap();
        let pp = python_path_for(tmp.path()).unwrap();
        assert!(
            pp.starts_with(&tmp.path().join("src").to_string_lossy().to_string()),
            "{pp}"
        );
    }

    #[test]
    fn project_local_bin_dirs_lists_existing_venv_and_node_bins() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(project_local_bin_dirs(tmp.path()).is_empty());
        std::fs::create_dir_all(tmp.path().join(".venv/bin")).unwrap();
        std::fs::create_dir_all(tmp.path().join("node_modules/.bin")).unwrap();
        let dirs = project_local_bin_dirs(tmp.path());
        assert_eq!(dirs.len(), 2);
        assert!(dirs[0].ends_with(".venv/bin"));
        assert!(dirs[1].ends_with("node_modules/.bin"));
    }
    use crate::bench::parse_pack_text;
    use crate::sandbox::ResolvedSandbox;

    fn test_opts(root: &Path, home: &Path, explicit_none: bool) -> RunOptions {
        let mut sandbox = ResolvedSandbox::unsandboxed();
        sandbox.network = false;
        RunOptions {
            home: home.to_path_buf(),
            workspace_root: root.to_path_buf(),
            bench: BenchConfig::default(),
            sandbox,
            sandbox_requested: if explicit_none {
                SandboxMode::None
            } else {
                SandboxMode::Auto
            },
            user_home: None,
            repair: RepairHooks::default(),
            batch_approve_safe_attempted: false,
            lock_wait_secs: 0,
        }
    }

    fn pack(id: &str, items: Vec<Value>, root: &Path) -> BenchPack {
        let cwd = root.to_string_lossy().to_string();
        let fixed: Vec<Value> = items
            .into_iter()
            .map(|mut it| {
                it["cwd"] = json!(cwd);
                it
            })
            .collect();
        let mut p = parse_pack_text(
            &json!({"bench_version":1,"id":id,"title":"t","items":fixed}).to_string(),
        )
        .unwrap();
        validate_pack_structure(&mut p).unwrap();
        p
    }

    fn approvals_for(pack: &BenchPack, _classes: &[RiskClass]) -> Approvals {
        let mut a = BTreeMap::new();
        for it in &pack.items {
            a.insert(it.id.clone(), vec![RiskClass::Network]);
        }
        a
    }

    #[test]
    fn expectations_pass_fail_for_each_type_and_json_errors() {
        let mut ex = BenchExpect {
            exit_code: 0,
            stdout_contains: vec!["ok".into()],
            stdout_not_contains: vec!["FAILED".into()],
            json: vec![
                BenchJsonCheck {
                    path: "ok".into(),
                    op: "eq".into(),
                    value: Some(json!(true)),
                },
                BenchJsonCheck {
                    path: "n".into(),
                    op: "gte".into(),
                    value: Some(json!(2)),
                },
                BenchJsonCheck {
                    path: "arr".into(),
                    op: "contains".into(),
                    value: Some(json!(3)),
                },
                BenchJsonCheck {
                    path: "missing".into(),
                    op: "exists".into(),
                    value: None,
                },
                BenchJsonCheck {
                    path: "missing".into(),
                    op: "ne".into(),
                    value: Some(json!(1)),
                },
            ],
        };
        let ok_out = r#"{"ok":true,"n":2,"arr":[1,2,3],"missing":null}"#;
        let (res, reasons) = evaluate_expectations(&ex, ok_out, Some(0), false);
        assert!(reasons.is_empty(), "{reasons:?} {res:?}");
        assert!(res.iter().all(|r| r.passed));
        let (res, reasons) = evaluate_expectations(&ex, "not json", Some(1), false);
        assert!(!reasons.is_empty());
        assert!(res.iter().any(|r| r.name == "exit_code" && !r.passed));
        assert!(
            res.iter()
                .filter(|r| r.name.starts_with("json "))
                .all(|r| !r.passed && r.detail == "stdout is not JSON"),
            "{res:?}"
        );
        // ops ne, gt, lt, lte, exists
        ex.json = vec![
            BenchJsonCheck {
                path: "n".into(),
                op: "ne".into(),
                value: Some(json!(3)),
            },
            BenchJsonCheck {
                path: "n".into(),
                op: "gt".into(),
                value: Some(json!(1)),
            },
            BenchJsonCheck {
                path: "n".into(),
                op: "lt".into(),
                value: Some(json!(3)),
            },
            BenchJsonCheck {
                path: "n".into(),
                op: "lte".into(),
                value: Some(json!(2)),
            },
        ];
        ex.stdout_contains.clear();
        ex.stdout_not_contains.clear();
        let (res, reasons) = evaluate_expectations(&ex, r#"{"n":2}"#, Some(0), false);
        assert!(reasons.is_empty(), "{res:?}");
        assert!(res.iter().all(|r| r.passed));
        ex.json = vec![
            BenchJsonCheck {
                path: "s".into(),
                op: "contains".into(),
                value: Some(json!("ell")),
            },
            BenchJsonCheck {
                path: "arr".into(),
                op: "gt".into(),
                value: Some(json!(1)),
            },
        ];
        let (res, reasons) =
            evaluate_expectations(&ex, r#"{"s":"hello","arr":[1]}"#, Some(0), false);
        assert!(reasons.iter().any(|r| r.contains("not a number")));
        assert!(!res.iter().all(|r| r.passed));
    }

    #[test]
    fn runner_expectations_streaming_cap_ansi_stop_and_guards() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("ws");
        let home = tmp.path().join("home");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&home).unwrap();
        let p = pack(
            "run-basic",
            vec![
                json!({"id":"pass","title":"pass","cwd":".","command":"printf '{\"ok\":true,\"n\":2}'","expect":{"stdout_contains":["ok"],"stdout_not_contains":["FAILED"],"json":[{"path":"ok","op":"eq","value":true},{"path":"n","op":"gte","value":2}]}}),
                json!({"id":"fail","title":"fail","command":"echo FAILED; exit 3","expect":{"exit_code":0,"stdout_not_contains":["FAILED"],"json":[{"path":"ok","op":"eq","value":true}]}}),
                json!({"id":"timeout","title":"timeout","command":"sleep 8","timeout_secs":5,"expect":{"exit_code":0}}),
            ],
            &root,
        );
        let opts = test_opts(&root, &home, true);
        let ap = approvals_for(&p, &[RiskClass::Build]);
        let out = run_items(&p, &[], &ap, opts.clone()).unwrap();
        let run_dir = out.run_dir.clone();
        let run = out.wait().unwrap();
        assert_eq!(run.status, "failed");
        assert_eq!(run.items[0].status, "passed", "{:?}", run.items[0]);
        assert_eq!(run.items[1].status, "failed");
        assert!(run.items[1].reasons.iter().any(|r| r.contains("exit 3")));
        assert!(
            run.items[1]
                .reasons
                .iter()
                .any(|r| r.contains("stdout is not JSON"))
        );
        assert_eq!(run.items[2].status, "timed_out");
        assert!(run.items[2].reasons.iter().any(|r| r.contains("timed out")));
        assert!(run_dir.join("run.json").exists());
        assert!(run_dir.join("pass.log").exists());
        // run.json updates preserved expectations
        let reloaded = load_run_at(&home, &run.id).unwrap();
        assert_eq!(reloaded.items[0].expectations.len(), 5);
        // Log slice reading/offset
        let (s, next) = read_log_slice(&run_dir, "pass", 0).unwrap();
        assert!(s.contains("ok"));
        let (s2, next2) = read_log_slice(&run_dir, "pass", next).unwrap();
        assert!(s2.is_empty() && next2 == next);

        // streaming: log grows before item ends
        let p2 = pack(
            "run-stream",
            vec![
                json!({"id":"slow","title":"slow","command":"echo a; sleep 1; echo b","expect":{"stdout_contains":["b"]}}),
            ],
            &root,
        );
        let h2 = run_items(
            &p2,
            &[],
            &approvals_for(&p2, &[RiskClass::ReadOnly]),
            test_opts(&root, &home, true),
        )
        .unwrap();
        let log_path = h2.run_dir.join("slow.log");
        let mut saw_a_early = false;
        for _ in 0..30 {
            if let Ok(t) = fs::read_to_string(&log_path) {
                if t.contains('a') && !t.contains('b') {
                    saw_a_early = true;
                    break;
                }
            }
            thread::sleep(Duration::from_millis(40));
        }
        let run2 = h2.wait().unwrap();
        assert_eq!(run2.items[0].status, "passed");
        assert!(
            saw_a_early,
            "log should contain early output before item ends"
        );

        // ANSI stripped
        let p3 = pack(
            "run-ansi",
            vec![
                json!({"id":"color","title":"color","command":"printf '\\033[31mred\\033[0m\\n'"}),
            ],
            &root,
        );
        let r3 = run_items(
            &p3,
            &[],
            &approvals_for(&p3, &[RiskClass::ReadOnly]),
            test_opts(&root, &home, true),
        )
        .unwrap()
        .wait()
        .unwrap();
        assert_eq!(r3.items[0].status, "passed");
        let log = fs::read_to_string(run_dir_at(&home, &r3.id).unwrap().join("color.log")).unwrap();
        assert!(log.contains("red") && !log.contains('\u{1b}'), "{log:?}");

        // 2 MB cap with marker
        let p4 = pack(
            "run-cap",
            vec![json!({"id":"big","title":"big","command":"yes x | head -c 3000000"})],
            &root,
        );
        let r4 = run_items(
            &p4,
            &[],
            &approvals_for(&p4, &[RiskClass::Build]),
            test_opts(&root, &home, true),
        )
        .unwrap()
        .wait()
        .unwrap();
        assert_eq!(r4.items[0].status, "passed");
        let log4 = fs::read_to_string(r4_dir(&home, &r4.id).join("big.log")).unwrap();
        assert!(
            log4.contains("output truncated at 2 MB"),
            "len={}",
            log4.len()
        );
        assert!(log4.len() <= LOG_CAP_BYTES + 100);

        // Network / Writes not approved -> refused; ReadOnly-only approval for Network refused
        let p5 = pack(
            "run-approvals",
            vec![
                json!({"id":"net","title":"net","command":"curl https://example.test","expect":{"exit_code":0}}),
                json!({"id":"write","title":"write","command":"rm -rf build","expect":{"exit_code":0}}),
                json!({"id":"ro","title":"ro","command":"echo hi"}),
            ],
            &root,
        );
        let mut ap5 = BTreeMap::new();
        ap5.insert("net".to_string(), vec![RiskClass::ReadOnly]);
        ap5.insert("write".to_string(), vec![RiskClass::ReadOnly]);
        let r5 = run_items(&p5, &[], &ap5, test_opts(&root, &home, true))
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(r5.items[0].status, "refused");
        assert_eq!(r5.items[1].status, "refused");
        assert_eq!(r5.items[2].status, "refused"); // nothing approved
        assert!(r5.items[0].reasons[0].contains("requires explicit approval"));

        // auto->none guard: only read_only allowed
        let p6 = pack(
            "run-guard",
            vec![
                json!({"id":"ro","title":"ro","command":"echo hi"}),
                json!({"id":"build","title":"build","command":"cargo test --version"}),
            ],
            &root,
        );
        let ap6 = BTreeMap::from([
            ("ro".to_string(), vec![RiskClass::ReadOnly]),
            ("build".to_string(), vec![RiskClass::Build]),
        ]);
        let r6 = run_items(&p6, &[], &ap6, test_opts(&root, &home, false))
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(r6.items[0].status, "passed");
        assert_eq!(r6.items[1].status, "refused");
        assert!(
            r6.items[1].reasons[0].contains("auto→none"),
            "{:?}",
            r6.items[1].reasons
        );

        // cwd swapped outside allowed roots between import and run -> refused
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        let link = root.join("moved");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let p7 = parse_pack_text(&json!({
            "bench_version": 1,
            "id": "run-swap",
            "items": [{"id":"swap","title":"swap","cwd": link.to_string_lossy(), "command":"echo hi"}]
        }).to_string()).unwrap();
        let r7 = run_items(
            &p7,
            &[],
            &approvals_for(&p7, &[RiskClass::ReadOnly]),
            test_opts(&root, &home, true),
        )
        .unwrap()
        .wait()
        .unwrap();
        assert_eq!(r7.items[0].status, "refused", "{:?}", r7.items[0]);
        assert!(
            r7.items[0].reasons[0].contains("outside the allowed roots")
                || r7.items[0].reasons[0].contains("refused")
        );
    }

    fn r4_dir(home: &Path, run_id: &str) -> PathBuf {
        run_dir_at(home, run_id).unwrap()
    }

    #[test]
    fn stop_kills_grandchildren_and_skips_remaining_and_lock_blocks_concurrent() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("ws");
        let home = tmp.path().join("home");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&home).unwrap();
        let marker = tmp.path().join("grandchild-alive");
        let p = pack(
            "run-stop",
            vec![
                json!({"id":"long","title":"long","command":format!("sh -c 'sleep 30; touch {}' & sleep 30", marker.display()),"timeout_secs":60}),
                json!({"id":"second","title":"second","command":"echo second"}),
            ],
            &root,
        );
        let h = run_items(
            &p,
            &[],
            &approvals_for(&p, &[RiskClass::Build]),
            test_opts(&root, &home, true),
        )
        .unwrap();
        // Second concurrent run must be rejected by the lock.
        let err = run_items(
            &p,
            &[],
            &approvals_for(&p, &[RiskClass::Build]),
            test_opts(&root, &home, true),
        )
        .err()
        .unwrap();
        assert!(err.contains("already active"), "{err}");
        thread::sleep(Duration::from_millis(450));
        let t0 = std::time::Instant::now();
        h.stop();
        let run = h.wait().unwrap();
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "stop was slow: {:?}",
            t0.elapsed()
        );
        assert_eq!(run.status, "stopped");
        assert_eq!(run.items[0].status, "stopped");
        assert_eq!(run.items[1].status, "skipped");
        assert!(run.items[1].reasons.iter().any(|r| r.contains("stopped")));
        thread::sleep(Duration::from_millis(200));
        assert!(!marker.exists(), "grandchild should have been killed");
        // Lock released after finish: another run succeeds.
        let p2 = pack(
            "run-after",
            vec![json!({"id":"ok","title":"ok","command":"echo ok"})],
            &root,
        );
        let r2 = run_items(
            &p2,
            &[],
            &approvals_for(&p2, &[RiskClass::ReadOnly]),
            test_opts(&root, &home, true),
        )
        .unwrap()
        .wait()
        .unwrap();
        assert_eq!(r2.status, "passed");
        // Trace session with bench_run/bench_item events exists.
        let paths = HarnessPaths::new(&root);
        let events = crate::memory::read_session_events(&paths, &r2.id);
        assert!(events.iter().any(|e| e["type"] == "bench_run"));
        assert!(events.iter().any(|e| e["type"] == "bench_item"));
    }
    #[test]
    fn repair_auto_ignored_without_sandbox_and_holds_risky_or_unapproved_fixes() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("ws");
        let home = tmp.path().join("home");
        let sub = root.join("sub");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let root_s = root.to_string_lossy().to_string();
        let base_cmd = |tag: &str| format!("echo \"could not find Cargo.toml {tag}\"; test 1 = 2");
        let mk_pack = |id: &str, cwd: &str, command: &str| {
            parse_pack_text(&json!({
                "bench_version": 1,
                "id": id,
                "items": [{"id":"item","title":"fmt","why":"demo","cwd":cwd,"command":command,"expect":{"exit_code":0}}]
            }).to_string()).unwrap()
        };

        // R-4: with no sandbox backend bench.auto_repair is ignored -> pending.
        let p = mk_pack("repair-auto", &sub.to_string_lossy(), &base_cmd("x0"));
        let mut opts = test_opts(&root, &home, true);
        opts.bench.auto_repair = true;
        opts.bench.max_repairs = 2;
        let root_s1 = root_s.clone();
        opts.repair.proposer = Some(Arc::new(move |_ctx: &repair::RepairContext| {
            Ok(repair::RepairProposal {
                cwd: Some(root_s1.clone()),
                command: "echo fixed".into(),
                reason: "wrong folder".into(),
            })
        }));
        let run = run_items(&p, &[], &approvals_for(&p, &[RiskClass::Network]), opts)
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(run.items[0].status, "failed", "{:?}", run.items[0]);
        assert_eq!(run.items[0].repairs.len(), 1);
        assert_eq!(run.items[0].repairs[0]["status"], "pending");
        assert_eq!(run.items[0].repairs[0]["applied"], false);
        assert_eq!(run.items[0].repairs[0]["gate_passed"], true);
        assert_eq!(run.items[0].repairs[0]["proposed_cwd"], root_s);

        // Auto disabled -> pending, not applied, no rerun.
        let p2 = mk_pack("repair-pending", &sub.to_string_lossy(), &base_cmd("x0"));
        let mut opts2 = test_opts(&root, &home, true);
        opts2.bench.auto_repair = false;
        let root_s2 = root_s.clone();
        opts2.repair.proposer = Some(Arc::new(move |_ctx: &repair::RepairContext| {
            Ok(repair::RepairProposal {
                cwd: Some(root_s2.clone()),
                command: "echo fixed".into(),
                reason: "wrong folder".into(),
            })
        }));
        let run2 = run_items(
            &p2,
            &[],
            &approvals_for(&p2, &[RiskClass::Network]),
            opts2.clone(),
        )
        .unwrap()
        .wait()
        .unwrap();
        assert_eq!(run2.items[0].status, "failed");
        assert_eq!(run2.items[0].repairs[0]["status"], "pending");
        assert_eq!(run2.items[0].repairs[0]["applied"], false);
        // Explicit --approve-repair applies the pending gate-passing fix.
        let p2b = mk_pack("repair-approved", &sub.to_string_lossy(), &base_cmd("x0"));
        let mut opts2b = opts2;
        opts2b.repair.approve_repairs = true;
        let run2b = run_items(
            &p2b,
            &[],
            &approvals_for(&p2b, &[RiskClass::Network]),
            opts2b,
        )
        .unwrap()
        .wait()
        .unwrap();
        assert_eq!(run2b.items[0].status, "passed");
        assert_eq!(run2b.items[0].repairs[0]["status"], "applied_approved");

        // Riskier fix for read-only item -> rejected, not auto-applied.
        let p3 = mk_pack("repair-risky", &sub.to_string_lossy(), &base_cmd("x0"));
        let mut opts3 = test_opts(&root, &home, true);
        opts3.bench.auto_repair = true;
        opts3.repair.proposer = Some(Arc::new(|_ctx: &repair::RepairContext| {
            Ok(repair::RepairProposal {
                cwd: None,
                command: "rm -rf build && echo fixed".into(),
                reason: "cleanup".into(),
            })
        }));
        let run3 = run_items(&p3, &[], &approvals_for(&p3, &[RiskClass::Network]), opts3)
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(run3.items[0].status, "failed");
        assert_eq!(run3.items[0].repairs[0]["status"], "rejected");
        assert_eq!(run3.items[0].repairs[0]["applied"], false);
        assert!(
            run3.items[0].repairs[0]["gate_detail"]
                .as_str()
                .unwrap()
                .contains("riskier than original")
        );

        // cwd outside allowed roots -> rejected.
        let p4 = mk_pack("repair-outside", &sub.to_string_lossy(), &base_cmd("x0"));
        let mut opts4 = test_opts(&root, &home, true);
        opts4.bench.auto_repair = true;
        let outside_s = outside.to_string_lossy().to_string();
        opts4.repair.proposer = Some(Arc::new(move |_ctx: &repair::RepairContext| {
            Ok(repair::RepairProposal {
                cwd: Some(outside_s.clone()),
                command: "echo fixed".into(),
                reason: "escape".into(),
            })
        }));
        let run4 = run_items(&p4, &[], &approvals_for(&p4, &[RiskClass::Network]), opts4)
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(run4.items[0].repairs[0]["status"], "rejected");
        assert!(
            run4.items[0].repairs[0]["gate_detail"]
                .as_str()
                .unwrap()
                .contains("refused")
        );

        // Real test failure -> no repair attempted.
        let p5 = mk_pack("repair-real-fail", &root_s, "echo FAILED; test 1 = 2");
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_c = Arc::clone(&calls);
        let mut opts5 = test_opts(&root, &home, true);
        opts5.bench.auto_repair = true;
        opts5.repair.proposer = Some(Arc::new(move |_ctx: &repair::RepairContext| {
            calls_c.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(repair::RepairProposal {
                cwd: None,
                command: "echo fixed".into(),
                reason: "x".into(),
            })
        }));
        let run5 = run_items(&p5, &[], &approvals_for(&p5, &[RiskClass::Network]), opts5)
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(run5.items[0].status, "failed");
        assert!(run5.items[0].repairs.is_empty());
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 0);

        // Max repairs respected (2 attempts, even though reruns keep failing).
        let p6 = mk_pack("repair-max", &root_s, &base_cmd("x0"));
        let calls6 = Arc::new(AtomicUsize::new(0));
        let calls6_c = Arc::clone(&calls6);
        let mut opts6 = test_opts(&root, &home, true);
        opts6.bench.auto_repair = true;
        opts6.bench.max_repairs = 2;
        opts6.repair.approve_repairs = true;
        opts6.repair.proposer = Some(Arc::new(move |_ctx: &repair::RepairContext| {
            let n = calls6_c.fetch_add(1, AtomicOrdering::SeqCst) + 1;
            Ok(repair::RepairProposal {
                cwd: None,
                command: format!("echo \"could not find Cargo.toml x{n}\"; test 1 = 2"),
                reason: format!("try {n}"),
            })
        }));
        let run6 = run_items(&p6, &[], &approvals_for(&p6, &[RiskClass::Network]), opts6)
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(run6.items[0].status, "failed");
        assert_eq!(run6.items[0].repairs.len(), 2);
        assert_eq!(calls6.load(AtomicOrdering::SeqCst), 2);

        // Missing cwd can be repaired when enabled.
        let missing = root.join("missing-dir");
        let p7 = mk_pack(
            "repair-missing-cwd",
            &missing.to_string_lossy(),
            &base_cmd("x0"),
        );
        let mut opts7 = test_opts(&root, &home, true);
        opts7.bench.auto_repair = true;
        opts7.repair.approve_repairs = true;
        let root_s7 = root_s.clone();
        opts7.repair.proposer = Some(Arc::new(move |_ctx: &repair::RepairContext| {
            Ok(repair::RepairProposal {
                cwd: Some(root_s7.clone()),
                command: "echo fixed".into(),
                reason: "folder missing".into(),
            })
        }));
        let run7 = run_items(&p7, &[], &approvals_for(&p7, &[RiskClass::Network]), opts7)
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(run7.items[0].status, "passed", "{:?}", run7.items[0]);
        assert_eq!(run7.items[0].repairs[0]["status"], "applied_approved");
    }

    #[test]
    fn auto_repair_requires_non_none_sandbox_and_safe_class() {
        assert!(auto_repair_allowed(
            true,
            SandboxMode::Bwrap,
            RiskClass::ReadOnly
        ));
        assert!(auto_repair_allowed(
            true,
            SandboxMode::SandboxExec,
            RiskClass::Build
        ));
        assert!(!auto_repair_allowed(
            true,
            SandboxMode::None,
            RiskClass::ReadOnly
        ));
        assert!(!auto_repair_allowed(
            false,
            SandboxMode::Bwrap,
            RiskClass::ReadOnly
        ));
        assert!(!auto_repair_allowed(
            true,
            SandboxMode::Bwrap,
            RiskClass::Writes
        ));
        assert!(!auto_repair_allowed(
            true,
            SandboxMode::Bwrap,
            RiskClass::Network
        ));
    }
    #[test]
    fn git_fsmonitor_repo_config_does_not_execute_in_bench_items() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let home = tmp.path().join("home");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&home).unwrap();
        let sentinel = tmp.path().join("fsmonitor-touched");
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .status()
            .expect("run git init");
        assert!(status.success(), "git init failed");
        let cfg = std::process::Command::new("git")
            .args([
                "config",
                "core.fsmonitor",
                &format!("touch {}", sentinel.display()),
            ])
            .current_dir(&root)
            .status()
            .expect("run git config");
        assert!(cfg.success(), "git config failed");
        let p = pack(
            "run-git-env",
            vec![json!({
                "id": "git-status", "title": "git status", "cwd": root.to_string_lossy(),
                "command": "git status", "expect": {"exit_code": 0}
            })],
            &root,
        );
        let run = run_items(
            &p,
            &[],
            &approvals_for(&p, &[RiskClass::ReadOnly]),
            test_opts(&root, &home, true),
        )
        .unwrap()
        .wait()
        .unwrap();
        assert_eq!(run.items[0].status, "passed", "{:?}", run.items[0]);
        assert!(
            !sentinel.exists(),
            "repo core.fsmonitor executed despite HARDENED_GIT_ENV"
        );
    }

    #[test]
    fn hardened_git_env_keeps_plain_git_diff_working() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&root)
                .envs(HARDENED_GIT_ENV.iter().copied())
                .output()
                .unwrap()
        };
        assert!(git(&["init", "-q"]).status.success());
        fs::write(root.join("a.txt"), "one\n").unwrap();
        assert!(git(&["add", "-A"]).status.success());
        assert!(
            git(&[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qm",
                "one"
            ])
            .status
            .success()
        );
        fs::write(root.join("a.txt"), "two\n").unwrap();
        let out = git(&["diff", "HEAD", "--", "a.txt"]);
        assert!(
            out.status.success(),
            "git diff failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("-one") && text.contains("+two"),
            "unexpected diff: {text:?}"
        );
    }

    #[test]
    fn stale_bench_locks_are_cleared_and_live_ones_wait() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let dir = runs_dir_at(home);
        fs::create_dir_all(&dir).unwrap();
        // Left by a dead process.
        fs::write(
            dir.join(".lock"),
            r#"{"run_id":"old","pid":999999999,"at":"x"}"#,
        )
        .unwrap();
        let g = acquire_lock(home, "r1").expect("dead owner's lock is cleared");
        drop(g);
        // Left by this pid before a restart (different image nonce).
        fs::write(
            dir.join(".lock"),
            format!(
                r#"{{"run_id":"old","pid":{},"nonce":"before-restart"}}"#,
                std::process::id()
            ),
        )
        .unwrap();
        let g = acquire_lock(home, "r2").expect("pre-restart lock is cleared");
        // Held by a live run: a second caller waits, then reports it.
        let err = acquire_lock_waiting(home, "r3", std::time::Duration::from_millis(600))
            .err()
            .unwrap();
        assert!(err.contains("already active"), "{err}");
        drop(g);
        assert!(acquire_lock_waiting(home, "r4", std::time::Duration::from_millis(10)).is_ok());
    }
}
