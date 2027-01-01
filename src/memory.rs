//! Layered, project-scoped memory: durable facts + append-only session logs.
//!
//! - Rules live in HARNESS.md (loaded by `context`).
//! - Facts live in .harness/memory/facts.jsonl and are searchable.
//! - Session events live in .harness/sessions/<id>.jsonl and are the durable
//!   source of truth for resume, replay, and traces.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::config::HarnessPaths;
use crate::util::{
    looks_like_secret, redact_secrets, truncate_chars, unix_millis, utc_now_iso, write_atomic,
};

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Fact {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub created_at: String,
    #[serde(default)]
    pub source: String,
}

fn next_id(prefix: &str) -> String {
    let n = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{}-{}-{n}", unix_millis(), std::process::id())
}

fn normalize_tags(tags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for t in tags {
        let t = t.trim().trim_start_matches('#').to_ascii_lowercase();
        if !t.is_empty() && t.len() <= 40 && !out.contains(&t) {
            out.push(t);
        }
        if out.len() >= 8 {
            break;
        }
    }
    out
}

pub fn add_fact(
    paths: &HarnessPaths,
    text: &str,
    tags: &[String],
    source: &str,
) -> Result<Fact, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("memory text must not be empty".to_string());
    }
    if text.chars().count() > 4000 {
        return Err("memory text is too long (max 4000 chars); store a concise fact".to_string());
    }
    if looks_like_secret(text) {
        return Err(
            "refusing to store what looks like a secret or credential in memory".to_string(),
        );
    }
    let fact = Fact {
        id: next_id("fact"),
        text: text.to_string(),
        tags: normalize_tags(tags),
        created_at: utc_now_iso(),
        source: source.to_string(),
    };
    fs::create_dir_all(&paths.memory)
        .map_err(|e| format!("create {}: {e}", paths.memory.display()))?;
    let line = serde_json::to_string(&fact).map_err(|e| e.to_string())?;
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&paths.facts)
        .map_err(|e| format!("open {}: {e}", paths.facts.display()))?;
    writeln!(f, "{line}").map_err(|e| format!("write {}: {e}", paths.facts.display()))?;
    Ok(fact)
}

pub fn load_facts(paths: &HarnessPaths) -> Vec<Fact> {
    let text = match fs::read_to_string(&paths.facts) {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Fact>(l).ok())
        .collect()
}

fn tokens(s: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "that", "this", "from", "into", "are", "was", "were", "have",
        "has", "had", "not", "but", "you", "your", "our", "its", "can", "will", "should", "how",
        "what", "when", "where", "who", "why", "does", "did", "use", "using", "about", "then",
        "than", "them", "they", "there", "here", "all", "any", "some", "one", "two", "also",
        "just",
    ];
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in s.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '-' {
            cur.push(ch.to_ascii_lowercase());
        } else if !cur.is_empty() {
            if cur.len() >= 2 && !STOP.contains(&cur.as_str()) {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if !cur.is_empty() && cur.len() >= 2 && !STOP.contains(&cur.as_str()) {
        out.push(cur);
    }
    out
}

/// Lexical, deterministic fact retrieval. Returns the most relevant facts.
pub fn search_facts(paths: &HarnessPaths, query: &str, limit: usize) -> Vec<Fact> {
    let facts = load_facts(paths);
    if facts.is_empty() {
        return Vec::new();
    }
    let q_lower = query.trim().to_ascii_lowercase();
    if q_lower.is_empty() {
        let mut recent = facts;
        recent.reverse();
        recent.truncate(limit);
        return recent;
    }
    let q_tokens: HashSet<String> = tokens(&q_lower).into_iter().collect();
    let mut scored: Vec<(f64, usize, Fact)> = Vec::new();
    for (idx, fact) in facts.into_iter().enumerate() {
        let hay = format!("{} {}", fact.text, fact.tags.join(" ")).to_ascii_lowercase();
        let f_tokens: HashSet<String> = tokens(&hay).into_iter().collect();
        let overlap = q_tokens.iter().filter(|t| f_tokens.contains(*t)).count() as f64;
        let mut score = overlap;
        if !q_lower.is_empty() && hay.contains(&q_lower) {
            score += 2.0;
        }
        for tag in &fact.tags {
            if q_lower == *tag || q_lower.split_whitespace().any(|w| w == tag) {
                score += 1.5;
            }
        }
        if score > 0.0 {
            scored.push((score, idx, fact));
        }
    }
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.1.cmp(&a.1))
    });
    scored.into_iter().take(limit).map(|(_, _, f)| f).collect()
}

pub fn format_facts(facts: &[Fact]) -> String {
    if facts.is_empty() {
        return "No matching facts.".to_string();
    }
    facts
        .iter()
        .map(|f| {
            let tags = if f.tags.is_empty() {
                String::new()
            } else {
                format!(" [{}]", f.tags.join(", "))
            };
            format!("- ({}) {}{}", f.id, f.text, tags)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Remove exact duplicate facts (normalized whitespace/case), keeping the first.
pub fn compact_facts(paths: &HarnessPaths) -> Result<(usize, usize), String> {
    let facts = load_facts(paths);
    let before = facts.len();
    let mut seen = HashSet::new();
    let mut kept = Vec::new();
    for f in facts {
        let key = f
            .text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();
        if seen.insert(key) {
            kept.push(f);
        }
    }
    let mut text = String::new();
    for f in &kept {
        text.push_str(&serde_json::to_string(f).map_err(|e| e.to_string())?);
        text.push('\n');
    }
    fs::create_dir_all(&paths.memory)
        .map_err(|e| format!("create {}: {e}", paths.memory.display()))?;
    write_atomic(&paths.facts, text.as_bytes())?;
    Ok((before - kept.len(), kept.len()))
}

fn rewrite_facts(paths: &HarnessPaths, facts: &[Fact]) -> Result<(), String> {
    fs::create_dir_all(&paths.memory)
        .map_err(|e| format!("create {}: {e}", paths.memory.display()))?;
    let mut text = String::new();
    for f in facts {
        text.push_str(&serde_json::to_string(f).map_err(|e| e.to_string())?);
        text.push('\n');
    }
    write_atomic(&paths.facts, text.as_bytes())
}

/// Edit an existing fact's text and optionally its tags; `created_at` is preserved.
pub fn update_fact(
    paths: &HarnessPaths,
    id: &str,
    text: &str,
    tags: Option<&[String]>,
) -> Result<Fact, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("memory text must not be empty".to_string());
    }
    if text.chars().count() > 4000 {
        return Err("memory text is too long (max 4000 chars); store a concise fact".to_string());
    }
    if looks_like_secret(text) {
        return Err(
            "refusing to store what looks like a secret or credential in memory".to_string(),
        );
    }
    let mut facts = load_facts(paths);
    let Some(fact) = facts.iter_mut().find(|f| f.id == id) else {
        return Err(format!("fact not found: {id}"));
    };
    fact.text = text.to_string();
    if let Some(t) = tags {
        fact.tags = normalize_tags(t);
    }
    let updated = fact.clone();
    rewrite_facts(paths, &facts)?;
    Ok(updated)
}

/// Remove a fact by id. Returns the removed fact.
pub fn forget_fact(paths: &HarnessPaths, id: &str) -> Result<Fact, String> {
    let mut facts = load_facts(paths);
    let Some(idx) = facts.iter().position(|f| f.id == id) else {
        return Err(format!("fact not found: {id}"));
    };
    let removed = facts.remove(idx);
    rewrite_facts(paths, &facts)?;
    Ok(removed)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PruneReport {
    pub retention_days: u64,
    pub dry_run: bool,
    pub sessions_removed: usize,
    pub checkpoints_removed: usize,
    pub bytes_freed: u64,
}

fn prune_tree(
    dir: &std::path::Path,
    cutoff_secs: u64,
    now_secs: u64,
    dry_run: bool,
    removed: &mut usize,
    bytes: &mut u64,
) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            prune_tree(&path, cutoff_secs, now_secs, dry_run, removed, bytes);
            if !dry_run {
                let _ = fs::remove_dir(&path);
            }
        } else if ft.is_file() {
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(now_secs);
            if now_secs.saturating_sub(mtime) >= cutoff_secs {
                *bytes += entry.metadata().map(|m| m.len()).unwrap_or(0);
                *removed += 1;
                if !dry_run {
                    let _ = fs::remove_file(&path);
                }
            }
        }
    }
}

/// Apply the retention policy to session logs and checkpoints older than
/// `retention_days` (0 removes all existing files; use `dry_run` to preview).
pub fn prune_old_files(
    paths: &HarnessPaths,
    retention_days: u64,
    dry_run: bool,
) -> Result<PruneReport, String> {
    let now_secs = crate::util::unix_secs();
    let cutoff_secs = retention_days.saturating_mul(86_400);
    let mut report = PruneReport {
        retention_days,
        dry_run,
        ..Default::default()
    };
    prune_tree(
        &paths.sessions,
        cutoff_secs,
        now_secs,
        dry_run,
        &mut report.sessions_removed,
        &mut report.bytes_freed,
    );
    prune_tree(
        &paths.checkpoints,
        cutoff_secs,
        now_secs,
        dry_run,
        &mut report.checkpoints_removed,
        &mut report.bytes_freed,
    );
    Ok(report)
}

/// Acquire an exclusive lock file for a session id. Stale locks whose PID is no
/// longer alive are removed once. Returns the lock path for later release.
pub fn acquire_session_lock(paths: &HarnessPaths, id: &str) -> Result<PathBuf, String> {
    let path = session_path(paths, id).ok_or_else(|| format!("invalid session id: {id}"))?;
    let lock = path.with_extension("lock");
    fs::create_dir_all(&paths.sessions)
        .map_err(|e| format!("create {}: {e}", paths.sessions.display()))?;
    for attempt in 0..2 {
        match OpenOptions::new().write(true).create_new(true).open(&lock) {
            Ok(mut f) => {
                let _ = writeln!(f, "{}", std::process::id());
                return Ok(lock);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let pid = fs::read_to_string(&lock)
                    .ok()
                    .and_then(|t| t.trim().parse::<u32>().ok());
                let alive = pid.map(pid_alive).unwrap_or(false);
                if !alive && attempt == 0 {
                    let _ = fs::remove_file(&lock);
                    continue;
                }
                return Err(format!(
                    "session {id} is already locked by another active process{} (lock: {})",
                    pid.map(|p| format!(" pid {p}")).unwrap_or_default(),
                    lock.display()
                ));
            }
            Err(e) => return Err(format!("create session lock {}: {e}", lock.display())),
        }
    }
    Err(format!("could not acquire session lock for {id}"))
}

pub fn release_session_lock(lock: &std::path::Path) {
    let _ = fs::remove_file(lock);
}

fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

// ---------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------

pub fn session_path(paths: &HarnessPaths, id: &str) -> Option<PathBuf> {
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        || id.len() > 80
    {
        return None;
    }
    Some(paths.sessions.join(format!("{id}.jsonl")))
}

pub fn session_exists(paths: &HarnessPaths, id: &str) -> bool {
    session_path(paths, id)
        .map(|p| p.is_file())
        .unwrap_or(false)
}

pub fn new_session_id(paths: &HarnessPaths) -> String {
    let iso = utc_now_iso();
    let compact: String = iso
        .chars()
        .filter(|c| c.is_ascii_digit())
        .take(14)
        .collect();
    let base = format!("{compact}-{}", std::process::id());
    let mut candidate = base.clone();
    let mut n = 1;
    while session_exists(paths, &candidate) {
        candidate = format!("{base}-{n}");
        n += 1;
    }
    candidate
}

pub fn log_event(paths: &HarnessPaths, session_id: &str, event: Value) -> Result<(), String> {
    let path = session_path(paths, session_id)
        .ok_or_else(|| format!("invalid session id: {session_id}"))?;
    fs::create_dir_all(&paths.sessions)
        .map_err(|e| format!("create {}: {e}", paths.sessions.display()))?;
    let mut obj = match event {
        Value::Object(map) => map,
        other => {
            let mut map = serde_json::Map::new();
            map.insert("data".into(), other);
            map
        }
    };
    obj.entry("ts")
        .or_insert_with(|| Value::String(utc_now_iso()));
    let line =
        redact_secrets(&serde_json::to_string(&Value::Object(obj)).map_err(|e| e.to_string())?);
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    writeln!(f, "{line}").map_err(|e| format!("write session log: {e}"))?;
    Ok(())
}

pub fn log_session_start(
    paths: &HarnessPaths,
    session_id: &str,
    model: &str,
    resumed: bool,
) -> Result<(), String> {
    log_event(
        paths,
        session_id,
        json!({
            "type": "session_start",
            "model": model,
            "workspace": paths.root.to_string_lossy(),
            "resumed": resumed,
        }),
    )
}

pub fn log_session_end(paths: &HarnessPaths, session_id: &str, reason: &str) {
    let _ = log_event(
        paths,
        session_id,
        json!({"type": "session_end", "reason": reason}),
    );
    // v0.17 life-5: incrementally refresh adopted tool evidence on session end.
    if session_id != "adopted" {
        let home = crate::util::harness_home();
        crate::adopted::evidence::refresh_all_at(&home, &paths.root);
        crate::adopted::auto_apply_all_at(&home, &paths.root, crate::util::effective_now_ms());
    }
}

pub fn read_session_events(paths: &HarnessPaths, id: &str) -> Vec<Value> {
    let Some(path) = session_path(paths, id) else {
        return Vec::new();
    };
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect()
}

/// Search persisted session JSONL events for a case-insensitive substring.
/// Returns matching raw event lines, newest session files first, truncated to
/// `max_results` (each at most 500 chars).
pub fn search_history(paths: &HarnessPaths, query: &str, max_results: usize) -> Vec<String> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() || max_results == 0 {
        return Vec::new();
    }
    let rd = match fs::read_dir(&paths.sessions) {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
        .collect();
    // Session IDs start with a millisecond timestamp, so reverse-numeric order
    // is newest-first (more reliable than filesystem mtime ordering).
    files.sort();
    files.reverse();
    let mut hits = Vec::new();
    for file in files {
        let text = match fs::read_to_string(&file) {
            Ok(t) => t,
            Err(_) => continue,
        };
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if line.to_lowercase().contains(&needle) {
                hits.push(truncate_chars(line, 500));
                if hits.len() >= max_results {
                    return hits;
                }
            }
        }
    }
    hits
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct SessionSummary {
    pub id: String,
    pub started_at: String,
    pub updated_at: String,
    pub model: String,
    pub messages: usize,
    pub user_messages: usize,
    pub preview: String,
    pub ended: bool,
    pub exit_reason: String,
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub cost_usd: Option<f64>,
}

pub fn list_sessions(paths: &HarnessPaths) -> Vec<SessionSummary> {
    let rd = match fs::read_dir(&paths.sessions) {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let text = fs::read_to_string(&path).unwrap_or_default();
        let mut s = SessionSummary {
            id: id.clone(),
            ..Default::default()
        };
        for line in text.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let ts = v
                .get("ts")
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string();
            if s.started_at.is_empty() && !ts.is_empty() {
                s.started_at = ts.clone();
            }
            if !ts.is_empty() {
                s.updated_at = ts;
            }
            match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                "session_start" => {
                    if let Some(m) = v.get("model").and_then(|m| m.as_str()) {
                        if s.model.is_empty() {
                            s.model = m.to_string();
                        }
                    }
                }
                "message" => {
                    s.messages += 1;
                    if v.get("role").and_then(|r| r.as_str()) == Some("user") {
                        s.user_messages += 1;
                        if s.preview.is_empty() {
                            let content = v.get("content").and_then(|c| c.as_str()).unwrap_or("");
                            s.preview = truncate_chars(&content.replace('\n', " "), 90);
                        }
                    }
                }
                "model_call" => {
                    let p = v.get("prompt_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                    let c = v
                        .get("completion_tokens")
                        .and_then(|x| x.as_u64())
                        .unwrap_or(0);
                    s.prompt_tokens += p;
                    s.completion_tokens += c;
                    s.total_tokens += v
                        .get("total_tokens")
                        .and_then(|x| x.as_u64())
                        .unwrap_or(p + c);
                    if let Some(cost) = v.get("cost_usd").and_then(|x| x.as_f64()) {
                        s.cost_usd = Some(s.cost_usd.unwrap_or(0.0) + cost);
                    }
                }
                "session_end" => {
                    s.ended = true;
                    s.exit_reason = v
                        .get("reason")
                        .and_then(|r| r.as_str())
                        .unwrap_or("")
                        .to_string();
                }
                _ => {}
            }
        }
        if s.started_at.is_empty() {
            s.started_at = s.id.clone();
        }
        out.push(s);
    }
    out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(b.id.cmp(&a.id)));
    out.truncate(200);
    out
}

pub fn latest_session_id(paths: &HarnessPaths) -> Option<String> {
    list_sessions(paths).into_iter().next().map(|s| s.id)
}

pub fn format_session_summaries(sessions: &[SessionSummary]) -> String {
    if sessions.is_empty() {
        return "No sessions yet. Run `uh launch` to start one.".to_string();
    }
    let mut out = String::new();
    for s in sessions {
        out.push_str(&format!(
            "- {} — {} message(s), model {}, {}{}{}{}{}\n",
            s.id,
            s.messages,
            if s.model.is_empty() { "?" } else { &s.model },
            if s.ended { "ended" } else { "resumable" },
            if s.exit_reason.is_empty() {
                String::new()
            } else {
                format!(" ({})", s.exit_reason)
            },
            if s.total_tokens > 0 {
                format!(
                    ", {} tok ({} in / {} out)",
                    s.total_tokens, s.prompt_tokens, s.completion_tokens
                )
            } else {
                String::new()
            },
            if let Some(c) = s.cost_usd {
                format!(" · ${c:.6}")
            } else {
                String::new()
            },
            if s.preview.is_empty() {
                String::new()
            } else {
                format!(" — \"{}\"", s.preview)
            }
        ));
    }
    out.trim_end().to_string()
}

/// Portable bundle exported by [`export_hub`] for sharing/importing memory
/// between workspaces (a "hub" snapshot). Facts are secret-redacted on export.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HubExport {
    pub version: u32,
    pub exported_at: String,
    pub workspace: String,
    pub facts: Vec<Fact>,
    pub sessions: Vec<SessionSummary>,
}

fn write_json_atomic(path: &std::path::Path, value: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
    }
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    write_atomic(path, format!("{text}\n").as_bytes())
}

/// True when `out` should be treated as a hub directory (anything that is not
/// a `.json` file path), e.g. `.harness/memory-hub`.
fn hub_out_is_dir(out: &std::path::Path) -> bool {
    if out.is_dir() {
        return true;
    }
    match out.extension().and_then(|e| e.to_str()) {
        Some(ext) => !ext.eq_ignore_ascii_case("json"),
        None => true,
    }
}

/// Export all facts and session summaries to `out` as pretty JSON (atomic write).
/// Returns the bundle that was written. Parent directories are created.
///
/// When `out` is a directory path (e.g. `.harness/memory-hub`), writes the
/// 4-file hub bundle instead: `chat.json` (`entries`), `skills.json`
/// (`skills`), `wiki.json` (`wiki`) and `code_graph.json` (`nodes`), all
/// secret-redacted. A `.json` file path keeps the legacy single-file bundle
/// understood by [`import_hub`].
pub fn export_hub(paths: &HarnessPaths, out: &std::path::Path) -> Result<HubExport, String> {
    let mind_dir = crate::util::harness_home().join("mind");
    let mind = crate::mind::Mind::load_at(&mind_dir).ok();
    export_hub_with_mind(paths, out, mind.as_ref())
}

/// Like [`export_hub`] but takes an explicit (possibly mock) Mind graph,
/// so tests and callers with an isolated Mind dir stay deterministic.
pub fn export_hub_with_mind(
    paths: &HarnessPaths,
    out: &std::path::Path,
    mind: Option<&crate::mind::Mind>,
) -> Result<HubExport, String> {
    let mut facts = load_facts(paths);
    for f in &mut facts {
        f.text = redact_secrets(&f.text);
    }
    let sessions = list_sessions(paths);
    let bundle = HubExport {
        version: 1,
        exported_at: utc_now_iso(),
        workspace: paths.root.to_string_lossy().to_string(),
        facts: facts.clone(),
        sessions: sessions.clone(),
    };
    if !hub_out_is_dir(out) {
        return write_json_atomic(
            out,
            &serde_json::to_value(&bundle).map_err(|e| e.to_string())?,
        )
        .map(|()| bundle);
    }
    fs::create_dir_all(out).map_err(|e| format!("create {}: {e}", out.display()))?;
    // chat.json — session summaries as chat entries.
    let entries: Vec<Value> = sessions
        .iter()
        .map(|s| {
            let mut s = s.clone();
            s.preview = redact_secrets(&s.preview);
            serde_json::to_value(&s).unwrap_or(Value::Null)
        })
        .collect();
    write_json_atomic(&out.join("chat.json"), &json!({ "entries": entries }))?;
    // skills.json — builtin + project skills.
    let skills: Vec<Value> = crate::skills::list_skills(paths)
        .iter()
        .map(|s| {
            let mut s = s.clone();
            s.description = redact_secrets(&s.description);
            s.body = redact_secrets(&s.body);
            serde_json::to_value(&s).unwrap_or(Value::Null)
        })
        .collect();
    write_json_atomic(&out.join("skills.json"), &json!({ "skills": skills }))?;
    // wiki.json — facts as wiki entries.
    let wiki: Vec<Value> = facts
        .iter()
        .map(|f| serde_json::to_value(f).unwrap_or(Value::Null))
        .collect();
    write_json_atomic(&out.join("wiki.json"), &json!({ "wiki": wiki }))?;
    // code_graph.json — Mind nodes (falling back to fact-derived nodes).
    let mut nodes: Vec<Value> = Vec::new();
    if let Some(mind) = mind {
        for n in mind.all_nodes() {
            let mut n = n.clone();
            n.title = redact_secrets(&n.title);
            n.body = redact_secrets(&n.body);
            nodes.push(serde_json::to_value(&n).unwrap_or(Value::Null));
        }
    }
    if nodes.is_empty() {
        for f in &facts {
            nodes.push(json!({
                "id": f.id, "kind": "fact", "title": f.text, "body": f.text,
                "tags": f.tags, "created": f.created_at, "updated": f.created_at,
            }));
        }
    }
    write_json_atomic(&out.join("code_graph.json"), &json!({ "nodes": nodes }))?;
    Ok(bundle)
}

/// Import facts from a hub bundle file, skipping ids/texts already present.
/// Returns `(added, skipped)`.
pub fn import_hub(paths: &HarnessPaths, src: &std::path::Path) -> Result<(usize, usize), String> {
    let text = fs::read_to_string(src).map_err(|e| format!("read {}: {e}", src.display()))?;
    let bundle: HubExport = serde_json::from_str(&text)
        .map_err(|e| format!("parse hub export {}: {e}", src.display()))?;
    if bundle.version != 1 {
        return Err(format!("unsupported hub export version {}", bundle.version));
    }
    let existing = load_facts(paths);
    let mut seen_ids: HashSet<String> = existing.iter().map(|f| f.id.clone()).collect();
    let mut seen_text: HashSet<String> = existing
        .iter()
        .map(|f| {
            f.text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase()
        })
        .collect();
    let (mut added, mut skipped) = (0usize, 0usize);
    for mut fact in bundle.facts {
        let key = fact
            .text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();
        if fact.text.trim().is_empty()
            || looks_like_secret(&fact.text)
            || seen_ids.contains(&fact.id)
            || !seen_text.insert(key)
        {
            skipped += 1;
            continue;
        }
        fact.text = redact_secrets(fact.text.trim());
        fact.tags = normalize_tags(&fact.tags);
        if fact.id.trim().is_empty() {
            fact.id = next_id("fact");
        }
        if fact.created_at.trim().is_empty() {
            fact.created_at = utc_now_iso();
        }
        seen_ids.insert(fact.id.clone());
        add_fact(paths, &fact.text, &fact.tags, "hub-import")?;
        added += 1;
    }
    Ok((added, skipped))
}

/// Load a knowledge-image JSON file, returning the parsed value only if it
/// is an object containing an `image` key.
pub fn load_knowledge_image(path: &str) -> Result<serde_json::Value, String> {
    let content = fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))?;
    let val: serde_json::Value =
        serde_json::from_str(&content).map_err(|e| format!("parse {path}: {e}"))?;
    if val.as_object().is_some_and(|obj| obj.contains_key("image")) {
        Ok(val)
    } else {
        Err("missing image key".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, HarnessPaths) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let paths = HarnessPaths::new(&root);
        fs::create_dir_all(&paths.dir).unwrap();
        (tmp, paths)
    }

    #[test]
    fn facts_roundtrip_search_and_secret_rejection() {
        let (_tmp, paths) = setup();
        let f = add_fact(
            &paths,
            "Build uses cargo and tests run with cargo test",
            &["rust".into(), "build".into()],
            "cli",
        )
        .unwrap();
        assert!(f.id.starts_with("fact-"));
        add_fact(
            &paths,
            "The API server lives in src/server.rs",
            &["api".into()],
            "cli",
        )
        .unwrap();
        let hits = search_facts(&paths, "where is the api server", 5);
        assert!(!hits.is_empty());
        assert!(hits.iter().any(|h| h.text.contains("src/server.rs")));
        let empty = search_facts(&paths, "nothing-matches-this-xyz", 5);
        assert!(empty.is_empty());
        assert!(
            add_fact(
                &paths,
                "token is sk-abcdefghijklmnopqrstuvwxyz123456",
                &[],
                "cli"
            )
            .is_err()
        );
        assert!(add_fact(&paths, "   ", &[], "cli").is_err());
    }

    #[test]
    fn compact_removes_exact_duplicates() {
        let (_tmp, paths) = setup();
        add_fact(&paths, "Use tabs for Go", &[], "cli").unwrap();
        add_fact(&paths, "use   tabs for go", &[], "cli").unwrap();
        add_fact(&paths, "Keep docs updated", &[], "cli").unwrap();
        let (removed, kept) = compact_facts(&paths).unwrap();
        assert_eq!(removed, 1);
        assert_eq!(kept, 2);
        assert_eq!(load_facts(&paths).len(), 2);
    }

    #[test]
    fn sessions_append_list_and_reload() {
        let (_tmp, paths) = setup();
        let id = new_session_id(&paths);
        log_session_start(&paths, &id, "model-x", false).unwrap();
        log_event(
            &paths,
            &id,
            json!({"type":"message","role":"user","content":"fix the build"}),
        )
        .unwrap();
        log_event(
            &paths,
            &id,
            json!({"type":"message","role":"assistant","content":"done"}),
        )
        .unwrap();
        assert!(session_exists(&paths, &id));
        let sessions = list_sessions(&paths);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].messages, 2);
        assert_eq!(sessions[0].user_messages, 1);
        assert_eq!(sessions[0].model, "model-x");
        assert_eq!(sessions[0].preview, "fix the build");
        assert!(!sessions[0].ended);
        log_session_end(&paths, &id, "exit");
        let sessions = list_sessions(&paths);
        assert!(sessions[0].ended);
        let events = read_session_events(&paths, &id);
        assert_eq!(events.len(), 4);
        assert_eq!(latest_session_id(&paths).as_deref(), Some(id.as_str()));
    }

    #[test]
    fn search_history_matches_events_newest_first() {
        let (_tmp, paths) = setup();
        fs::create_dir_all(&paths.sessions).unwrap();
        fs::write(
            paths.sessions.join("20270101000001-old.jsonl"),
            "{\"type\":\"message\",\"content\":\"old failure\"}\n{\"type\":\"message\",\"content\":\"ok\"}\n",
        )
        .unwrap();
        fs::write(
            paths.sessions.join("20270101000002-new.jsonl"),
            "{\"type\":\"message\",\"content\":\"FAIL again\"}\n{\"type\":\"message\",\"content\":\"unrelated\"}\n",
        )
        .unwrap();
        let hits = search_history(&paths, "fail", 10);
        assert_eq!(hits.len(), 2, "hits: {hits:?}");
        assert!(hits[0].contains("FAIL again"), "newest first: {hits:?}");
        assert!(hits[1].contains("old failure"));
        assert_eq!(search_history(&paths, "fail", 1).len(), 1);
        assert!(search_history(&paths, "   ", 5).is_empty());
        assert!(search_history(&paths, "never-present", 5).is_empty());
    }

    #[test]
    fn facts_can_be_edited_forgotten_and_logs_are_redacted() {
        let (_tmp, paths) = setup();
        let f = add_fact(&paths, "Old fact text", &["a".into()], "cli").unwrap();
        let updated = update_fact(&paths, &f.id, "New fact text", Some(&["b".into()])).unwrap();
        assert_eq!(updated.text, "New fact text");
        assert_eq!(updated.tags, vec!["b".to_string()]);
        assert_eq!(updated.created_at, f.created_at);
        assert!(
            update_fact(
                &paths,
                &f.id,
                "token sk-abcdefghijklmnopqrstuvwxyz123",
                None
            )
            .is_err()
        );
        let removed = forget_fact(&paths, &f.id).unwrap();
        assert_eq!(removed.id, f.id);
        assert!(load_facts(&paths).is_empty());
        assert!(forget_fact(&paths, &f.id).is_err());

        let id = new_session_id(&paths);
        log_event(&paths, &id, json!({"type":"message","role":"user","content":"my key sk-abcdefghijklmnopqrstuvwxyz123456 ok"})).unwrap();
        let raw = fs::read_to_string(session_path(&paths, &id).unwrap()).unwrap();
        assert!(
            !raw.contains("sk-abcdefghijklmnopqrstuvwxyz123456"),
            "{raw}"
        );
        assert!(raw.contains("[REDACTED]"), "{raw}");
        assert!(raw.contains(" ok"), "{raw}");
    }

    #[test]
    fn prune_and_session_lock_behaviour() {
        let (_tmp, paths) = setup();
        let id = new_session_id(&paths);
        log_session_start(&paths, &id, "m", false).unwrap();
        let lock = acquire_session_lock(&paths, &id).unwrap();
        let err = acquire_session_lock(&paths, &id).unwrap_err();
        assert!(err.contains("already locked"), "{err}");
        release_session_lock(&lock);
        let lock2 = acquire_session_lock(&paths, &id).unwrap();
        release_session_lock(&lock2);
        let dry = prune_old_files(&paths, 0, true).unwrap();
        assert_eq!(dry.sessions_removed, 1);
        assert!(session_exists(&paths, &id));
        let real = prune_old_files(&paths, 0, false).unwrap();
        assert_eq!(real.sessions_removed, 1);
        assert!(!session_exists(&paths, &id));
    }

    #[test]
    fn invalid_session_ids_are_rejected() {
        let (_tmp, paths) = setup();
        assert!(session_path(&paths, "../evil").is_none());
        assert!(session_path(&paths, "a/b").is_none());
        assert!(session_path(&paths, "ok-id_1").is_some());
    }
    #[test]
    fn test_export_hub_mock() {
        use crate::mind::{Mind, Node, NodeKind, NodeStatus, Origin, Source};

        let (_tmp, paths) = setup();
        // Mock memory data: a fact (wiki/code_graph fallback) and a session
        // (chat entries), mirroring the tempdir style of the tests above.
        add_fact(
            &paths,
            "Build uses cargo and tests run with cargo test",
            &["rust".into(), "build".into()],
            "mock",
        )
        .unwrap();
        let session_id = new_session_id(&paths);
        log_session_start(&paths, &session_id, "mock-model", false).unwrap();
        log_event(
            &paths,
            &session_id,
            json!({"type":"message","role":"user","content":"mock chat entry"}),
        )
        .unwrap();

        // Mock Mind graph in its own tempdir so export_hub_with_mind stays
        // deterministic and never touches the real harness home.
        let mind_tmp = tempfile::tempdir().unwrap();
        let mut mind = Mind::load_at(mind_tmp.path()).unwrap();
        mind.upsert_node(Node {
            id: "mock-node-1".into(),
            kind: NodeKind::Fact,
            key: Some("mock:export".into()),
            title: "Mock export node".into(),
            body: "Mock Mind node for export_hub".into(),
            tags: vec!["mock".into()],
            source: Source {
                origin: Origin::Memory,
                reference: None,
            },
            status: NodeStatus::Active,
            demand: 0.0,
            pull: 0.0,
            license: None,
            url: None,
            occurrences: 1,
            sessions: vec![],
            created: String::new(),
            updated: String::new(),
            last_reinforced: String::new(),
            meta: serde_json::Map::new(),
        })
        .unwrap();

        let out = paths.dir.join("memory-hub");
        let bundle = export_hub_with_mind(&paths, &out, Some(&mind)).unwrap();
        assert_eq!(bundle.facts.len(), 1);
        assert_eq!(bundle.sessions.len(), 1);

        // Exactly the 4 hub files, nothing more.
        let mut names: Vec<String> = fs::read_dir(&out)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "chat.json".to_string(),
                "code_graph.json".to_string(),
                "skills.json".to_string(),
                "wiki.json".to_string(),
            ],
            "hub dir must contain exactly the 4 export files: {names:?}"
        );

        // Each file is a JSON object with its expected top-level key.
        let read = |name: &str| -> Value {
            let text = fs::read_to_string(out.join(name)).unwrap();
            serde_json::from_str(&text).unwrap()
        };
        let chat = read("chat.json");
        assert!(chat.is_object(), "chat.json: {chat}");
        assert!(chat.get("entries").is_some_and(Value::is_array), "{chat}");
        assert_eq!(chat["entries"].as_array().unwrap().len(), 1);

        let skills = read("skills.json");
        assert!(skills.is_object(), "skills.json: {skills}");
        assert!(
            skills.get("skills").is_some_and(Value::is_array),
            "{skills}"
        );
        assert!(!skills["skills"].as_array().unwrap().is_empty());

        let wiki = read("wiki.json");
        assert!(wiki.is_object(), "wiki.json: {wiki}");
        // export_hub writes facts under "wiki"; accept "pages" as the
        // documented alias so the test tracks the hub contract, not a typo.
        let wiki_entries = wiki
            .get("wiki")
            .or_else(|| wiki.get("pages"))
            .expect("wiki.json must have top-level 'wiki' (or 'pages') key");
        assert!(wiki_entries.is_array(), "{wiki}");
        assert_eq!(wiki_entries.as_array().unwrap().len(), 1);

        let code_graph = read("code_graph.json");
        assert!(code_graph.is_object(), "code_graph.json: {code_graph}");
        let nodes = code_graph
            .get("nodes")
            .expect("code_graph.json must have top-level 'nodes' key");
        assert!(nodes.is_array(), "{code_graph}");
        let nodes = nodes.as_array().unwrap();
        assert_eq!(nodes.len(), 1, "mock Mind node must be exported: {nodes:?}");
        assert_eq!(nodes[0]["id"], "mock-node-1");
    }

    #[test]
    fn test_knowledge_image_load() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("sample.json");
        fs::write(&path, r#"{"image":"test.png"}"#).unwrap();
        let result = load_knowledge_image(path.to_str().unwrap());
        assert!(result.is_ok());
        let val = result.unwrap();
        assert!(val["image"].is_string());
    }
}
