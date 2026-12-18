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
use crate::util::{looks_like_secret, truncate_chars, unix_millis, utc_now_iso, write_atomic};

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
    let line = serde_json::to_string(&Value::Object(obj)).map_err(|e| e.to_string())?;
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
    fn invalid_session_ids_are_rejected() {
        let (_tmp, paths) = setup();
        assert!(session_path(&paths, "../evil").is_none());
        assert!(session_path(&paths, "a/b").is_none());
        assert!(session_path(&paths, "ok-id_1").is_some());
    }
}
