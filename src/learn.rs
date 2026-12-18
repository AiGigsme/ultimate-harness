//! Deterministic session distillation: synthesize a learned skill + memory fact
//! from a durable session's observed goal, files, tools, and verification.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;

use crate::config::HarnessPaths;
use crate::memory;
use crate::util::{slugify, truncate_chars, write_atomic};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DistillOutcome {
    pub session_id: String,
    pub skill_name: String,
    pub skill_path: String,
    pub fact_id: Option<String>,
    pub fact_created: bool,
    pub files_touched: Vec<String>,
    pub tools_used: Vec<String>,
}

fn short_id(session_id: &str) -> String {
    let digits: String = session_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let tail = if digits.len() > 8 {
        &digits[digits.len() - 8..]
    } else {
        &digits
    };
    if tail.is_empty() {
        "session".to_string()
    } else {
        tail.to_string()
    }
}

/// Distill a session log into `.harness/skills/learned-<short>.md` plus a
/// deduplicated project fact in `.harness/memory/facts.jsonl`. Deterministic,
/// offline, and secret-checked (facts go through `memory::add_fact`).
pub fn distill_session(paths: &HarnessPaths, session_id: &str) -> Result<DistillOutcome, String> {
    if !memory::session_exists(paths, session_id) {
        return Err(format!("session not found: {session_id}"));
    }
    let events = memory::read_session_events(paths, session_id);
    if events.is_empty() {
        return Err(format!("session {session_id} has no events"));
    }
    let mut first_user: Option<String> = None;
    let mut last_assistant: Option<String> = None;
    let mut files_touched: Vec<String> = Vec::new();
    let mut tools_used: Vec<String> = Vec::new();
    let mut steps: Vec<String> = Vec::new();
    let mut model_tokens = 0u64;
    let mut tool_calls = 0usize;

    for e in &events {
        match e.get("type").and_then(|t| t.as_str()).unwrap_or("") {
            "message" => {
                let role = e.get("role").and_then(|r| r.as_str()).unwrap_or("");
                let content = e.get("content").and_then(|c| c.as_str()).unwrap_or("");
                if role == "user" && first_user.is_none() && !content.trim().is_empty() {
                    first_user = Some(truncate_chars(content.trim(), 300).replace('\n', " "));
                }
                if role == "assistant" && !content.trim().is_empty() {
                    last_assistant = Some(truncate_chars(content.trim(), 500).replace('\n', " "));
                }
                if role == "assistant" {
                    if let Some(calls) = e.get("tool_calls").and_then(|c| c.as_array()) {
                        for c in calls {
                            let name = c
                                .pointer("/function/name")
                                .and_then(|n| n.as_str())
                                .unwrap_or("");
                            if name.is_empty() {
                                continue;
                            }
                            tool_calls += 1;
                            if !tools_used.contains(&name.to_string()) {
                                tools_used.push(name.to_string());
                            }
                            let args = c
                                .pointer("/function/arguments")
                                .and_then(|a| a.as_str())
                                .unwrap_or("");
                            if matches!(name, "write_file" | "edit_file") {
                                if let Ok(v) = serde_json::from_str::<Value>(args) {
                                    if let Some(p) = v.get("path").and_then(|p| p.as_str()) {
                                        if !files_touched.contains(&p.to_string()) {
                                            files_touched.push(p.to_string());
                                        }
                                    }
                                }
                            }
                            if matches!(name, "run_build" | "run_test" | "run_lint" | "run_command")
                            {
                                steps
                                    .push(format!("used `{name}` ({})", truncate_chars(args, 120)));
                            }
                        }
                    }
                }
            }
            "model_call" => {
                model_tokens += e.get("total_tokens").and_then(|t| t.as_u64()).unwrap_or(0);
            }
            _ => {}
        }
    }

    let outcome_text = last_assistant
        .clone()
        .unwrap_or_else(|| "(no final assistant message)".to_string());
    let goal = first_user
        .clone()
        .unwrap_or_else(|| "(no user goal recorded)".to_string());
    let skill_name = format!("learned-{}", short_id(session_id));
    let description = truncate_chars(
        &format!("Workflow distilled from session {session_id}: {goal}").replace('\n', " "),
        180,
    );
    let files_section = if files_touched.is_empty() {
        "- (no files touched)".to_string()
    } else {
        files_touched
            .iter()
            .map(|f| format!("- `{f}`"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let tools_section = if tools_used.is_empty() {
        "- (no tools used)".to_string()
    } else {
        tools_used.join(", ")
    };
    let mut body = String::new();
    body.push_str("---\n");
    body.push_str(&format!("name: {skill_name}\n"));
    body.push_str(&format!(
        "description: \"{}\"\n",
        description.replace('"', "'")
    ));
    body.push_str("---\n\n");
    body.push_str(&format!("## Goal (session {session_id})\n\n{goal}\n\n"));
    body.push_str("## Files touched\n\n");
    body.push_str(&files_section);
    body.push_str("\n\n## Tools used\n\n");
    body.push_str(&format!(
        "{tools_section} ({tool_calls} tool call(s), {model_tokens} token(s))\n\n"
    ));
    body.push_str("## Observed steps\n\n");
    if steps.is_empty() {
        body.push_str("1. Inspect the repository and relevant files.\n2. Apply minimal edits, then verify.\n\n");
    } else {
        for (i, s) in steps.iter().take(12).enumerate() {
            body.push_str(&format!("{}. {s}\n", i + 1));
        }
        body.push('\n');
    }
    body.push_str(&format!("## Outcome\n\n{outcome_text}\n\n"));
    body.push_str("## Reuse checklist\n\n- Read the files above before editing.\n- Re-run the project's build/test/lint checks and compare results.\n- Record any new durable correction with `uh remember`.\n");

    fs::create_dir_all(&paths.skills)
        .map_err(|e| format!("create {}: {e}", paths.skills.display()))?;
    let skill_path = paths.skills.join(format!("{skill_name}.md"));
    write_atomic(&skill_path, body.as_bytes())?;

    // Distilled fact (deduplicated by exact text; secret-looking text is skipped).
    let mut files_note = if files_touched.is_empty() {
        "no files".to_string()
    } else {
        files_touched.join(", ")
    };
    if files_note.len() > 240 {
        files_note.truncate(240);
    }
    let fact_text = format!(
        "Session {session_id} distilled ({skill_name}): goal \"{}\"; files: {files_note}; outcome: {}",
        truncate_chars(&goal, 140),
        truncate_chars(&outcome_text, 200)
    );
    let existing = memory::load_facts(paths);
    let mut fact_id = None;
    let mut fact_created = false;
    if !existing.iter().any(|f| f.text == fact_text) && !crate::util::looks_like_secret(&fact_text)
    {
        if let Ok(f) = memory::add_fact(
            paths,
            &fact_text,
            &["distilled".to_string(), "session".to_string()],
            "learn",
        ) {
            fact_id = Some(f.id);
            fact_created = true;
        }
    } else if let Some(f) = existing.iter().find(|f| f.text == fact_text) {
        fact_id = Some(f.id.clone());
    }

    Ok(DistillOutcome {
        session_id: session_id.to_string(),
        skill_name,
        skill_path: skill_path.to_string_lossy().to_string(),
        fact_id,
        fact_created,
        files_touched,
        tools_used,
    })
}

/// Resolve `latest` or a session id.
pub fn resolve_session_arg(paths: &HarnessPaths, arg: Option<&str>) -> Result<String, String> {
    match arg {
        None | Some("latest") => {
            memory::latest_session_id(paths).ok_or_else(|| "no sessions yet".to_string())
        }
        Some(id) => {
            if memory::session_exists(paths, id) {
                Ok(id.to_string())
            } else {
                Err(format!("session not found: {id}"))
            }
        }
    }
}

pub fn slug_for(s: &str) -> String {
    slugify(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory;
    use serde_json::json;

    #[test]
    fn distills_skill_and_fact_deduplicated() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let paths = HarnessPaths::new(&root);
        fs::create_dir_all(&paths.dir).unwrap();
        let id = memory::new_session_id(&paths);
        memory::log_session_start(&paths, &id, "m", false).unwrap();
        memory::log_event(
            &paths,
            &id,
            json!({"type":"message","role":"user","content":"Fix the failing test"}),
        )
        .unwrap();
        memory::log_event(&paths, &id, json!({"type":"message","role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"edit_file","arguments":"{\"path\":\"src/lib.rs\",\"old\":\"a-b\",\"new\":\"a+b\"}"}}]})).unwrap();
        memory::log_event(&paths, &id, json!({"type":"message","role":"tool","tool_call_id":"c1","content":"Edited src/lib.rs"})).unwrap();
        memory::log_event(&paths, &id, json!({"type":"message","role":"assistant","content":"Fixed src/lib.rs and tests pass."})).unwrap();
        let out = distill_session(&paths, &id).unwrap();
        assert!(out.skill_name.starts_with("learned-"));
        assert!(std::path::Path::new(&out.skill_path).is_file());
        assert_eq!(out.files_touched, vec!["src/lib.rs".to_string()]);
        assert!(out.fact_created);
        let skill_text = fs::read_to_string(&out.skill_path).unwrap();
        assert!(skill_text.contains("Fix the failing test"));
        assert!(skill_text.contains("src/lib.rs"));
        let facts = memory::load_facts(&paths).len();
        assert_eq!(facts, 1);
        // Re-distill overwrites same skill and dedupes the fact.
        let out2 = distill_session(&paths, &id).unwrap();
        assert!(!out2.fact_created);
        assert_eq!(memory::load_facts(&paths).len(), 1);
    }
}
