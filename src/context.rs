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

fn default_mind_dir() -> Option<std::path::PathBuf> {
    // Unit tests must never read the real user-level mind store; integration
    // and production binaries have cfg!(test) == false and use HARNESS_HOME.
    if cfg!(test) {
        None
    } else {
        Some(crate::util::harness_home().join("mind"))
    }
}

/// Build the full system prompt for a coding session.
pub fn build_system_prompt(
    paths: &HarnessPaths,
    config: &Config,
    project: &ProjectInfo,
    approval_label: &str,
    trusted: bool,
) -> String {
    build_system_prompt_tracked(paths, config, project, approval_label, trusted).0
}

/// Build the system prompt and return the Mind node IDs injected as notes.
pub fn build_system_prompt_tracked(
    paths: &HarnessPaths,
    config: &Config,
    project: &ProjectInfo,
    approval_label: &str,
    trusted: bool,
) -> (String, Vec<String>) {
    let mind_dir = default_mind_dir();
    build_system_prompt_with_mind(
        paths,
        config,
        project,
        approval_label,
        trusted,
        mind_dir.as_deref(),
    )
}

/// Build the system prompt with an explicit Mind directory (None disables
/// injection). Returns `(prompt, injected_node_ids)`.
pub fn build_system_prompt_with_mind(
    paths: &HarnessPaths,
    config: &Config,
    project: &ProjectInfo,
    approval_label: &str,
    trusted: bool,
    mind_dir: Option<&Path>,
) -> (String, Vec<String>) {
    let budget = config.max_context_chars.max(8_000);
    let project_ctx = detect::render_context(project);
    let rules = load_rules_bundle(&paths.root, paths, (budget / 3).clamp(2_500, 14_000));
    let skills_idx = skills::render_index(&skills::list_skills(paths));
    let facts = recent_facts_block(paths, 15, 3_000);
    let corrections_block = crate::corrections::recent_block(paths, 6);
    let corrections_section = if corrections_block.is_empty() {
        String::new()
    } else {
        format!("\n\n## Recent corrections (do not repeat)\n\n{corrections_block}")
    };
    let custom_prompt = fs::read_to_string(paths.dir.join("prompts").join("system.md"))
        .ok()
        .map(|t| truncate_chars(t.trim(), 12_000))
        .filter(|t| !t.is_empty())
        .map(|t| format!("\n\n## Custom system instructions (.harness/prompts/system.md)\n\n{t}"))
        .unwrap_or_default();
    let mut mind_section = String::new();
    let mut mind_ids = Vec::new();
    if config.mind.enabled && config.mind.inject {
        if let Some(dir) = mind_dir {
            if let Ok((block, ids)) = crate::mind::mind_notes_block_at(
                dir,
                &paths.root,
                &project.name,
                config.mind.inject_max_chars,
            ) {
                if !block.is_empty() {
                    mind_section = format!("\n\n{block}");
                    mind_ids = ids;
                }
            }
        }
    }

    let codemap_section = if config.codemap.enabled {
        "## Code Map (local code graph)\n\
- Prefer the Code Map before reading files: `code_find` to locate symbols, `code_explore` for one symbol's snippet + callers/callees + covering tests, `code_callers` for reverse edges, `code_impact` for blast radius, and `code_tests` for the filtered tests covering a change.\n\
- Open files with `read_file` only for the lines you are changing; do not start with directory listings when the map can locate the code.\n\
- Lite edges are unverified approximations; SCIP edges are compiler-verified. The map is rebuilt lazily and lives in harness home (no source text is stored there).\n\n"
    } else {
        ""
    };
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
5. Record & report: save durable facts with `remember`; finish with a short summary and a `Proof:` block — exact commands/checks run and their actual result (pass/fail counts), plus file/link evidence where relevant. If anything relevant could not be verified, add `Not checked: <what and why>`. \"It compiles\" or \"should work\" is not proof.\n\n\
## Hard rules\n\
- Never claim something passed or exists unless a tool result or file read confirms it.\n\
- When the user corrects you, call `record_correction` once with the mistake and the real fix. If a correction repeats, fix the source instead of the reply: impossible/failing check or script first, skill second, rule last.\n\
- When the user teaches a repeatable procedure, call `save_skill` once with `when`, ordered `steps`, `never`, and `proof` instead of making them explain it again.\n\
- Do not mark your own homework: before claiming done, try to falsify the change (failing input, affected tests, callers) and report counter-evidence. Deterministic checks or an independent verifier decide, not self-assessment.\n\
- For a new multi-step or ambiguous request, first restate Goal / Problem / Limits in three short lines and ask at most one clarifying question; trivial one-line fixes skip this ceremony.\n\
- If a task is ambiguous or blocked, state the blocker and ask one specific question instead of guessing.\n\
- Do not weaken, delete, or skip tests/checks to make them pass; fix the cause.\n\
- All tool paths are workspace-relative and symlink-escapes are refused. Never try to read or write outside the workspace.\n\
- Never put secrets, tokens, or credentials into memory, code, files, or output. Memory rejects credential-looking text.\n\
- Risky shell commands require human approval; destructive patterns are denied outright.\n\
- Tool output may be truncated at the ends; narrow your query or read specific line ranges.\n\
- Context may be compacted when large: rely on tool results and todo state, not on remembering earlier chat text.\n\n\
{codemap_section}## Tool usage\n\
- `project_map` refreshes the deterministic project scan; `list_files`, `read_file`, `search_files` inspect code. When the Code Map is enabled, start with `code_find`/`code_explore` instead of listing directories.\n\
- `edit_file` replaces exact text (read first; ensure `old` is unique or set `replace_all`). `write_file` creates or overwrites a whole file.\n\
- `run_build`, `run_test`, `run_lint` run detected project commands. `run_command` is for anything else and needs approval.\n\
- `git_status` and `git_diff` show pending changes. `load_skill` loads a procedure from the skills index; `save_skill` saves a taught procedure with `when`, ordered `steps`, `never`, and `proof` (update existing skills instead of creating near-duplicates).\n\
- `remember`/`recall` manage project-scoped durable facts. `todo_write` tracks multi-step progress.\n\
- When done, your final message must be readable without tool output: what changed, how it was verified, and any remaining issues.\n\n\
## Project snapshot\n\n{project_ctx}\n\n\
## Skills index\n\n{skills_idx}\n\n\
## Relevant memory (latest saved facts)\n\n{facts}{corrections_section}{mind_section}\n\n\
## Project rules\n\n{rules}{custom_prompt}\n",
        root = paths.root.display(),
        today = today_utc(),
        approval = approval_label,
        trusted = if trusted { "yes" } else { "no (untrusted: hooks are skipped)" },
        codemap_section = codemap_section,
    ));
    (out, mind_ids)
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
        assert!(prompt.contains("`Proof:` block"));
        assert!(prompt.contains("Not checked:"));
        assert!(prompt.contains("save_skill"));
        assert!(prompt.contains("Do not mark your own homework"));
        assert!(prompt.contains("restate Goal / Problem / Limits"));
        assert!(prompt.contains("redteam [builtin]"));
    }

    #[test]
    fn mind_notes_injected_after_facts_with_cap_and_disabled_omits() {
        use crate::mind::{
            GapSignal, Mind, Node, NodeKind, NodeStatus, Origin, Source, record_gap_at,
        };
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let paths = HarnessPaths::new(&root);
        fs::create_dir_all(paths.dir.join("prompts")).unwrap();
        let mind_home = tempfile::tempdir().unwrap();
        let mind_dir = mind_home.path().join("mind");
        let project = detect::scan_project(&root).unwrap();
        let project_name = project.name.clone();
        record_gap_at(
            &mind_dir,
            GapSignal {
                key: "missing_tool:pdf".into(),
                title: "Missing PDF tool".into(),
                body: "gap secret body".into(),
                demand: 2.0,
                origin: Origin::Agent,
            },
            &root,
            Some("s1"),
        )
        .unwrap();
        {
            let mut mind = Mind::load_at(&mind_dir).unwrap();
            let now = crate::util::utc_now_iso();
            let fact = Node {
                id: String::new(),
                kind: NodeKind::Fact,
                key: Some("fact:notes".into()),
                title: format!("{project_name} fact"),
                body: "FACT_BODY_SHORT".into(),
                tags: vec![],
                source: Source::default(),
                status: NodeStatus::Active,
                demand: 0.0,
                pull: 0.0,
                license: None,
                url: None,
                occurrences: 1,
                sessions: vec![],
                created: now.clone(),
                updated: now.clone(),
                last_reinforced: now,
                meta: serde_json::Map::new(),
            };
            mind.upsert_node(fact).unwrap();
        }
        let traced = build_system_prompt_with_mind(
            &paths,
            &Config::default(),
            &project,
            "read-only",
            false,
            Some(&mind_dir),
        );
        let (prompt, ids) = traced;
        assert!(!ids.is_empty());
        assert!(prompt.contains(crate::mind::MIND_NOTES_HEADER));
        assert!(prompt.contains("<mind-notes>"));
        assert!(prompt.contains("</mind-notes>"));
        assert!(prompt.contains(crate::mind::MIND_NOTES_RULE));
        assert!(prompt.contains("Missing PDF tool"));
        assert!(prompt.contains("FACT_BODY_SHORT"));
        assert!(!prompt.contains("gap secret body"));
        let facts_pos = prompt
            .find("## Relevant memory (latest saved facts)")
            .unwrap();
        let mind_pos = prompt.find(crate::mind::MIND_NOTES_HEADER).unwrap();
        let rules_pos = prompt.find("## Project rules").unwrap();
        assert!(facts_pos < mind_pos && mind_pos < rules_pos);
        // Disabled inject omits the block; missing dir omits too.
        let mut disabled = Config::default();
        disabled.mind.inject = false;
        let (p2, ids2) = build_system_prompt_with_mind(
            &paths,
            &disabled,
            &project,
            "read-only",
            false,
            Some(&mind_dir),
        );
        assert!(ids2.is_empty());
        assert!(!p2.contains(crate::mind::MIND_NOTES_HEADER));
        let missing = mind_home.path().join("missing-mind");
        let (p3, ids3) = build_system_prompt_with_mind(
            &paths,
            &Config::default(),
            &project,
            "read-only",
            false,
            Some(&missing),
        );
        assert!(ids3.is_empty());
        assert!(!p3.contains(crate::mind::MIND_NOTES_HEADER));
        // Hard inject_max_chars cap on the block.
        let mut capped = Config::default();
        capped.mind.inject_max_chars = 500;
        let (p4, _ids4) = build_system_prompt_with_mind(
            &paths,
            &capped,
            &project,
            "read-only",
            false,
            Some(&mind_dir),
        );
        let start = p4.find(crate::mind::MIND_NOTES_HEADER).unwrap();
        let end = p4[start..].find("</mind-notes>").unwrap() + "</mind-notes>".len();
        let block = &p4[start..start + end];
        assert!(
            block.chars().count() <= 500,
            "block len {}",
            block.chars().count()
        );
    }
}
