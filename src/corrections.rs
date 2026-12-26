//! Project-scoped corrections log (rule 10: fix the source on the second mistake).
//!
//! Corrections are durable, secret-checked entries in `.harness/corrections.jsonl`.
//! The first occurrence records the mistake and fix; a repeat increments the count
//! and returns an escalation hint so the harness/agent fixes the cause (check,
//! test, script, skill, rule) instead of apologizing again in chat.

use serde::{Deserialize, Serialize};
use std::fs;

use crate::config::HarnessPaths;
use crate::util::{looks_like_secret, truncate_chars, unix_millis, utc_now_iso, write_atomic};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Correction {
    pub id: String,
    pub date: String,
    pub mistake: String,
    #[serde(default)]
    pub fix: String,
    #[serde(default)]
    pub source: String,
    pub signature: String,
    #[serde(default = "one")]
    pub count: u32,
}

fn one() -> u32 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecordOutcome {
    pub correction: Correction,
    pub created: bool,
    pub repeat: bool,
    pub escalation: Option<String>,
}

/// Stable, punctuation/case-insensitive key used to count repeats.
pub fn signature(mistake: &str) -> String {
    let lowered = mistake.to_ascii_lowercase();
    let cleaned: String = lowered
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect();
    let joined = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(joined.trim(), 160).to_string()
}

pub fn load(paths: &HarnessPaths) -> Vec<Correction> {
    let Ok(text) = fs::read_to_string(&paths.corrections) else {
        return Vec::new();
    };
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Correction>(l).ok())
        .collect()
}

fn save(paths: &HarnessPaths, items: &[Correction]) -> Result<(), String> {
    let mut out = String::new();
    for c in items {
        let line = serde_json::to_string(c).map_err(|e| e.to_string())?;
        out.push_str(&line);
        out.push('\n');
    }
    write_atomic(&paths.corrections, out.as_bytes())
}

pub fn record(
    paths: &HarnessPaths,
    mistake: &str,
    fix: &str,
    source: &str,
) -> Result<RecordOutcome, String> {
    let mistake = mistake.trim();
    let fix = fix.trim();
    if mistake.is_empty() {
        return Err("correction mistake must not be empty".to_string());
    }
    if mistake.chars().count() > 500 {
        return Err("correction mistake is too long (max 500 chars)".to_string());
    }
    if fix.chars().count() > 1000 {
        return Err("correction fix is too long (max 1000 chars)".to_string());
    }
    if looks_like_secret(mistake) || looks_like_secret(fix) {
        return Err(
            "refusing to store what looks like a secret or credential in corrections".to_string(),
        );
    }
    let sig = signature(mistake);
    if sig.is_empty() {
        return Err("correction mistake has no searchable content".to_string());
    }
    let source = if source.trim().is_empty() {
        "user"
    } else {
        source.trim()
    };
    let mut items = load(paths);
    let now = utc_now_iso();
    let existing = items.iter_mut().find(|c| c.signature == sig);
    let (correction, created) = if let Some(c) = existing {
        c.count = c.count.saturating_add(1);
        c.date = now;
        if !fix.is_empty() {
            c.fix = fix.to_string();
        }
        if !source.is_empty() {
            c.source = source.to_string();
        }
        (c.clone(), false)
    } else {
        let c = Correction {
            id: format!("corr-{}-{}", unix_millis(), std::process::id()),
            date: now,
            mistake: mistake.to_string(),
            fix: fix.to_string(),
            source: source.to_string(),
            signature: sig,
            count: 1,
        };
        items.push(c.clone());
        (c, true)
    };
    save(paths, &items)?;
    let repeat = correction.count >= 2;
    let escalation = repeat.then(|| {
        format!(
            "Correction repeated {}× — fix the source, not the reply: make it impossible or add a failing check/test/script first, then update a skill, and only then a written rule.",
            correction.count
        )
    });
    Ok(RecordOutcome {
        correction,
        created,
        repeat,
        escalation,
    })
}

/// Corrections flagged as repeated (count >= 2), highest count first.
pub fn repeated(paths: &HarnessPaths) -> Vec<Correction> {
    let mut out: Vec<Correction> = load(paths).into_iter().filter(|c| c.count >= 2).collect();
    out.sort_by(|a, b| b.count.cmp(&a.count).then(b.date.cmp(&a.date)));
    out
}

/// A short, bounded block for the system prompt so agents stop repeating mistakes.
pub fn recent_block(paths: &HarnessPaths, max: usize) -> String {
    let mut items = load(paths);
    if items.is_empty() {
        return String::new();
    }
    items.sort_by(|a, b| b.count.cmp(&a.count).then(b.date.cmp(&a.date)));
    let mut out = String::new();
    for c in items.iter().take(max) {
        let fix = if c.fix.trim().is_empty() {
            "(no fix recorded yet)".to_string()
        } else {
            truncate_chars(c.fix.trim(), 160)
        };
        let repeat = if c.count >= 2 {
            format!(" [REPEATED {}× — fix the source]", c.count)
        } else {
            String::new()
        };
        out.push_str(&format!(
            "- {}{} → {}\n",
            truncate_chars(c.mistake.trim(), 160),
            repeat,
            fix
        ));
    }
    truncate_chars(out.trim_end(), 1400).to_string()
}

pub fn format_list(items: &[Correction]) -> String {
    if items.is_empty() {
        return "No corrections recorded yet.".to_string();
    }
    let mut out = String::new();
    for c in items {
        let fix = if c.fix.trim().is_empty() {
            "(no fix recorded)".to_string()
        } else {
            c.fix.trim().to_string()
        };
        out.push_str(&format!(
            "{}{} — {}\n  fix: {}  [source: {}, {}]\n",
            c.id,
            if c.count >= 2 {
                format!(" [×{}]", c.count)
            } else {
                String::new()
            },
            c.mistake,
            fix,
            if c.source.is_empty() {
                "user"
            } else {
                &c.source
            },
            c.date
        ));
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::init;

    fn paths() -> (tempfile::TempDir, HarnessPaths) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let _ = init::init_workspace(&root).unwrap();
        let paths = HarnessPaths::new(&root);
        (tmp, paths)
    }

    #[test]
    fn record_repeat_increments_and_flags_escalation() {
        let (_tmp, paths) = paths();
        let first = record(&paths, "Too long, again", "5 lines max", "user").unwrap();
        assert!(first.created);
        assert!(!first.repeat);
        assert!(first.escalation.is_none());
        let second = record(&paths, "too long again!", "Keep replies to 5 lines", "user").unwrap();
        assert!(!second.created);
        assert!(second.repeat);
        assert_eq!(second.correction.count, 2);
        assert!(
            second
                .escalation
                .as_deref()
                .unwrap()
                .contains("fix the source")
        );
        assert_eq!(load(&paths).len(), 1);
        let rep = repeated(&paths);
        assert_eq!(rep.len(), 1);
        assert_eq!(rep[0].fix, "Keep replies to 5 lines");
    }

    #[test]
    fn secret_corrections_rejected_and_prompt_block_bounded() {
        let (_tmp, paths) = paths();
        assert!(
            record(
                &paths,
                "token sk-abcdefghijklmnopqrstuvwxyz123456",
                "",
                "user"
            )
            .is_err()
        );
        record(&paths, "Wrong date format", "Use ISO dates", "user").unwrap();
        let block = recent_block(&paths, 6);
        assert!(block.contains("Wrong date format"));
        assert!(block.contains("Use ISO dates"));
    }
}
