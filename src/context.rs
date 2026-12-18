//! Context assembly: selective loading of rules, project snapshot, skills,
//! and memory into the system prompt, under a character budget.

use std::fs;
use std::path::Path;

use crate::config::{Config, HarnessPaths};
use crate::detect::{self, ProjectInfo};
use crate::init::{AGENTS_END, AGENTS_START};
use crate::memory;
use crate::skills;
use crate::util::{today_utc, truncate_chars};

fn strip_managed_block(text: &str) -> String {
    if let Some(start) = text.find(AGENTS_START) {
        if let Some(rel_end) = text[start..].find(AGENTS_END) {
            let end = start + rel_end + AGENTS_END.len();
            let mut out = String::new();
            out.push_str(&text[..start]);
            out.push_str(&text[end..]);
            return out.trim().to_string();
        }
    }
    text.trim().to_string()
}

/// Load HARNESS.md plus any other instruction files (AGENTS.md without our
/// managed block, CLAUDE.md, .cursorrules, copilot instructions).
pub fn load_rules_bundle(root: &Path, paths: &HarnessPaths, max_chars: usize) -> String {
    let mut sections: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut add = |label: &str, raw: &str, is_harness: bool| {
        let cleaned = if is_harness {
            raw.trim().to_string()
        } else {
            strip_managed_block(raw)
        };
        if cleaned.is_empty() {
            return;
        }
        let key: String = cleaned
            .chars()
            .filter(|c| !c.is_whitespace())
            .take(400)
            .collect();
        if seen.iter().any(|s| s == &key) {
            return;
        }
        seen.push(key);
        sections.push(format!("### {label}\n\n{}", cleaned));
    };
    if let Ok(t) = fs::read_to_string(&paths.rules) {
        add("HARNESS.md", &t, true);
    }
    for rel in [
        "AGENTS.md",
        "CLAUDE.md",
        ".cursorrules",
        ".github/copilot-instructions.md",
    ] {
        if let Ok(t) = fs::read_to_string(root.join(rel)) {
            add(rel, &t, false);
        }
    }
    if sections.is_empty() {
        return "(no project rules files found; follow the operating principles above)".to_string();
    }
    let joined = sections.join("\n\n");
    truncate_chars(&joined, max_chars)
}

pub fn load_context_project(paths: &HarnessPaths) -> ProjectInfo {
    if let Some(info) = detect::load_project_state(paths) {
        return info;
    }
    match detect::scan_project(&paths.root) {
        Ok(info) => {
            let _ = detect::write_understanding(paths, &info);
            info
        }
        Err(_) => ProjectInfo {
            name: paths
                .root
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("project")
                .to_string(),
            root: paths.root.to_string_lossy().to_string(),
            harness_version: crate::VERSION.to_string(),
            ..Default::default()
        },
    }
}

pub fn recent_facts_block(paths: &HarnessPaths, max_items: usize, max_chars: usize) -> String {
    let mut facts = memory::load_facts(paths);
    if facts.is_empty() {
        return "(no saved facts yet — use `remember` for durable project knowledge)".to_string();
    }
    let total = facts.len();
    facts.reverse();
    facts.truncate(max_items);
    let mut out = String::new();
    if total > facts.len() {
        out.push_str(&format!(
            "(showing {} most recent of {} facts; use `recall` to search all)\n",
            facts.len(),
            total
        ));
    }
    for f in &facts {
        let tags = if f.tags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", f.tags.join(", "))
        };
        out.push_str(&format!("- {}{}\n", f.text, tags));
    }
    truncate_chars(out.trim_end(), max_chars)
}

/// Build the full system prompt for a coding session.
pub fn build_system_prompt(
    paths: &HarnessPaths,
    config: &Config,
    project: &ProjectInfo,
    approval_label: &str,
    trusted: bool,
) -> String {
    let budget = config.max_context_chars.max(8_000);
    let project_ctx = detect::render_context(project);
    let rules = load_rules_bundle(&paths.root, paths, (budget / 3).clamp(2_500, 14_000));
    let skills_idx = skills::render_index(&skills::list_skills(paths));
    let facts = recent_facts_block(paths, 15, 3_000);
    let custom_prompt = fs::read_to_string(paths.dir.join("prompts").join("system.md"))
        .ok()
        .map(|t| truncate_chars(t.trim(), 12_000))
        .filter(|t| !t.is_empty())
        .map(|t| format!("\n\n## Custom system instructions (.harness/prompts/system.md)\n\n{t}"))
        .unwrap_or_default();

    let mut out = String::new();
    out.push_str(&format!(
        "You are the Ultimate Harness agent working inside the repository at {root}.\n\
Today (UTC): {today}. Approval mode: {approval}. Workspace trusted for project hooks: {trusted}.\n\n\
You are the body around the model: you turn goals into verified, workspace-contained actions using tools.\n\n\
## Operating loop\n\
1. Understand: inspect the project snapshot, read relevant files, search before guessing. Use `project_map` if files changed.\n\
2. Plan: for multi-step work call `todo_write` with 3-7 concrete items; update statuses as you go.\n\
3. Act: make minimal, focused changes with `edit_file`/`write_file`; read a file before editing it.\n\
4. Verify: run deterministic checks (`run_build`, `run_test`, `run_lint`) or call `verify`-style commands. Read actual output.\n\
5. Record & report: save durable facts with `remember`; finish with a short summary, exact checks run, and anything unresolved.\n\n\
## Hard rules\n\
- Never claim something passed or exists unless a tool result or file read confirms it.\n\
- If a task is ambiguous or blocked, state the blocker and ask one specific question instead of guessing.\n\
- Do not weaken, delete, or skip tests/checks to make them pass; fix the cause.\n\
- All tool paths are workspace-relative and symlink-escapes are refused. Never try to read or write outside the workspace.\n\
- Never put secrets, tokens, or credentials into memory, code, files, or output. Memory rejects credential-looking text.\n\
- Risky shell commands require human approval; destructive patterns are denied outright.\n\
- Tool output may be truncated at the ends; narrow your query or read specific line ranges.\n\
- Context may be compacted when large: rely on tool results and todo state, not on remembering earlier chat text.\n\n\
## Tool usage\n\
- `project_map` refreshes the deterministic project scan; `list_files`, `read_file`, `search_files` inspect code.\n\
- `edit_file` replaces exact text (read first; ensure `old` is unique or set `replace_all`). `write_file` creates or overwrites a whole file.\n\
- `run_build`, `run_test`, `run_lint` run detected project commands. `run_command` is for anything else and needs approval.\n\
- `git_status` and `git_diff` show pending changes. `load_skill` loads a procedure from the skills index.\n\
- `remember`/`recall` manage project-scoped durable facts. `todo_write` tracks multi-step progress.\n\
- When done, your final message must be readable without tool output: what changed, how it was verified, and any remaining issues.\n\n\
## Project snapshot\n\n{project_ctx}\n\n\
## Skills index\n\n{skills_idx}\n\n\
## Relevant memory (latest saved facts)\n\n{facts}\n\n\
## Project rules\n\n{rules}{custom_prompt}\n",
        root = paths.root.display(),
        today = today_utc(),
        approval = approval_label,
        trusted = if trusted { "yes" } else { "no (untrusted: hooks are skipped)" },
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn managed_block_is_stripped_but_custom_agents_rules_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let paths = HarnessPaths::new(&root);
        fs::create_dir_all(&paths.dir).unwrap();
        fs::write(root.join("HARNESS.md"), "# Rules\nBuild with cargo.\n").unwrap();
        fs::write(
            root.join("AGENTS.md"),
            format!("# Team\nCustom agent rule.\n{AGENTS_START}\nmanaged stuff\n{AGENTS_END}\n"),
        )
        .unwrap();
        let bundle = load_rules_bundle(&root, &paths, 10_000);
        assert!(bundle.contains("Build with cargo."));
        assert!(bundle.contains("Custom agent rule."));
        assert!(!bundle.contains("managed stuff"));
    }

    #[test]
    fn custom_system_prompt_and_roles_config_are_loaded_where_expected() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let paths = HarnessPaths::new(&root);
        fs::create_dir_all(paths.dir.join("prompts")).unwrap();
        fs::write(
            paths.dir.join("prompts/system.md"),
            "CUSTOM_PROMPT_MARKER: always answer in haiku.",
        )
        .unwrap();
        let project = detect::scan_project(&root).unwrap();
        let prompt = build_system_prompt(&paths, &Config::default(), &project, "ask", false);
        assert!(prompt.contains("CUSTOM_PROMPT_MARKER: always answer in haiku."));
    }

    #[test]
    fn system_prompt_contains_project_rules_skills_and_memory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let paths = HarnessPaths::new(&root);
        fs::create_dir_all(&paths.skills).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(&paths.memory).unwrap();
        fs::create_dir_all(&paths.state).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname=\"ctx\"\nversion=\"0.1.0\"\n",
        )
        .unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(&paths.rules, "# Rules\nUse cargo test.\n").unwrap();
        memory::add_fact(
            &paths,
            "The widget lives in src/widget.rs",
            &["architecture".into()],
            "test",
        )
        .unwrap();
        let project = detect::scan_project(&root).unwrap();
        let prompt = build_system_prompt(&paths, &Config::default(), &project, "ask", false);
        assert!(prompt.contains("Use cargo test."));
        assert!(prompt.contains("cargo build"));
        assert!(prompt.contains("widget lives in src/widget.rs"));
        assert!(prompt.contains("plan [builtin]"));
        assert!(prompt.contains("Approval mode: ask"));
    }
}
