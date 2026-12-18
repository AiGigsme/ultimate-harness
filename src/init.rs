//! Plug-and-play scaffolding: `uh init` (also auto-run by `uh launch`) creates
//! the complete project harness without overwriting user-owned files.

use serde_json::json;
use std::fs;
use std::path::Path;

use crate::VERSION;
use crate::config::{Config, HarnessPaths};
use crate::detect::{self, ProjectInfo, SNAPSHOT_END, SNAPSHOT_START, rules_snapshot};
use crate::skills;
use crate::util::{rel_display, write_atomic, write_new_file};

pub const AGENTS_START: &str = "<!-- ultimate-harness:start -->";
pub const AGENTS_END: &str = "<!-- ultimate-harness:end -->";

#[derive(Clone, Debug)]
pub struct InitOutcome {
    pub created: Vec<String>,
    pub kept: Vec<String>,
    pub project: ProjectInfo,
}

fn harness_md(info: &ProjectInfo) -> String {
    format!(
        r#"# Ultimate Harness — {name}

This repository is wired for **Ultimate Harness** (`uh`), a universal agent harness.
`uh` wraps any model with durable sessions, project understanding, deterministic
play graphs, skills, memory, hooks, guarded tools, and verification.

## Operating rules

- Read this file before working. Edit it freely; `uh init` never overwrites it.
- Prefer deterministic checks (`uh understand`, `uh build`, `uh verify`) before spending model tokens.
- Inspect files before editing. Make the smallest change that fixes the real cause.
- Never claim success without running the relevant build/test/lint and reading the result.
- Use `uh remember "durable fact"` for lasting project knowledge; never store secrets or credentials.
- Destructive or risky commands need explicit approval. Tools stay inside the workspace and refuse symlink escapes.
- Keep commits focused; do not revert unrelated user changes.
- Use `todo_write` for multi-step work and `load_skill` for repeatable procedures.

## Quick commands

| Goal | Command |
|---|---|
| Refresh this project map | `uh understand` |
| Build the project | `uh build` (agent repair: `uh build --fix`) |
| Run tests | `uh test` (agent repair: `uh test --fix`) |
| Build + test + lint | `uh verify` |
| Launch the interactive agent | `uh launch` (resume: `uh launch --resume`) |
| One-shot task | `uh launch "fix the failing tests"` |
| Inspect/run play graphs | `uh play list` / `uh play run <name>` |
| Add/search project memory | `uh remember "..."` / `uh recall "..."` |
| Expose tools to other agents via MCP | `uh mcp` |
| Enable trusted project hooks | `uh trust` |

The `.harness/` directory holds config, skills, memory, hooks, custom plays, and local
sessions/state. Local run state is git-ignored. Hooks in `.harness/hooks.json` run only
after the workspace is explicitly trusted (`uh trust`).

{SNAPSHOT_START}
{snapshot}{SNAPSHOT_END}

## Project-specific rules

- Add conventions, architecture notes, and pitfalls here. This section is yours.
"#,
        name = info.name,
        snapshot = rules_snapshot(info),
    )
}

fn agents_block() -> String {
    format!(
        r#"{AGENTS_START}
## Ultimate Harness (`uh`)

This repository uses Ultimate Harness. Read [`HARNESS.md`](HARNESS.md) before working.

- `uh understand` — refresh the deterministic project map (languages, stacks, commands, symbols, tests).
- `uh build` / `uh test` / `uh verify` — run detected checks; add `--fix` for a guarded agent repair loop.
- `uh launch` (or `uh run "task"`) — durable session with tools, approvals, skills, and memory.
- `uh remember "..."` / `uh recall "..."` — project-scoped durable memory.
- `uh mcp` — expose Ultimate Harness read tools over MCP (add `--allow-write` / `--allow-exec` deliberately).
- `uh play list` — deterministic play graphs; the model is called for decisions, not repeated mechanics.

Harness state lives in `.harness/`; sessions, state, and checkpoints are local and git-ignored.
Project hooks run only after `uh trust`. Never store secrets in memory, rules, or logs.
{AGENTS_END}
"#
    )
}

/// Add or append the managed Ultimate Harness block in AGENTS.md.
/// Returns true when the file was created or changed.
pub fn ensure_agents_block(root: &Path) -> Result<bool, String> {
    let path = root.join("AGENTS.md");
    if path.is_file() {
        let text = fs::read_to_string(&path).map_err(|e| format!("read AGENTS.md: {e}"))?;
        if text.contains(AGENTS_START) {
            return Ok(false);
        }
        let mut updated = text;
        if !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push('\n');
        updated.push_str(&agents_block());
        write_atomic(&path, updated.as_bytes())?;
        Ok(true)
    } else {
        let content = format!("# AGENTS.md\n\n{}", agents_block());
        write_atomic(&path, content.as_bytes())?;
        Ok(true)
    }
}

pub fn init_workspace(root: &Path) -> Result<InitOutcome, String> {
    let paths = HarnessPaths::new(root);
    fs::create_dir_all(&paths.dir).map_err(|e| format!("create {}: {e}", paths.dir.display()))?;
    for dir in [
        &paths.skills,
        &paths.memory,
        &paths.sessions,
        &paths.state,
        &paths.checkpoints,
    ] {
        fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }

    let mut created = Vec::new();
    let mut kept = Vec::new();
    let root = paths.root.clone();

    if !paths.config.is_file() {
        paths.save_config(&Config::default())?;
        created.push(rel_display(&root, &paths.config));
    } else {
        // Normalize older/partial configs without discarding unknown custom fields
        // is not necessary at v1; rewrite only if parsing failed would be destructive,
        // so leave existing config untouched.
        kept.push(rel_display(&root, &paths.config));
    }

    write_new_file(
        &paths.dir.join(".gitignore"),
        "sessions/\nstate/\ncheckpoints/\n",
        &mut created,
        &mut kept,
        &root,
    );
    write_new_file(
        &paths.hooks,
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&json!({"hooks": []})).unwrap()
        ),
        &mut created,
        &mut kept,
        &root,
    );
    write_new_file(
        &paths.plays,
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&json!({"plays": []})).unwrap()
        ),
        &mut created,
        &mut kept,
        &root,
    );
    write_new_file(
        &paths.dir.join("mcp.json"),
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "ultimate-harness": {
                        "command": "uh",
                        "args": ["mcp", "--workspace", "."]
                    }
                }
            }))
            .unwrap()
        ),
        &mut created,
        &mut kept,
        &root,
    );
    write_new_file(
        &paths.dir.join("mcp_servers.json"),
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&json!({"servers": []})).unwrap()
        ),
        &mut created,
        &mut kept,
        &root,
    );
    write_new_file(&paths.facts, "", &mut created, &mut kept, &root);

    // Deterministic understanding: scan + write state/UNDERSTANDING.md.
    let project = detect::refresh_and_save(&paths)?;

    // Rules file (user-owned after creation). Include the snapshot in one write
    // so a fresh file does not briefly contain empty markers.
    if !paths.rules.is_file() {
        write_atomic(&paths.rules, harness_md(&project).as_bytes())?;
        created.push(rel_display(&root, &paths.rules));
    } else {
        let _ = detect::update_rules_snapshot(&paths, &project);
        kept.push(rel_display(&root, &paths.rules));
    }

    // Auto-generated project skill, user-editable and never overwritten.
    let project_skill = paths.skills.join("project.md");
    if !project_skill.is_file() {
        let primary = project.primary();
        let build = primary.and_then(|s| s.build.as_deref());
        let test = primary.and_then(|s| s.test.as_deref());
        let md = skills::project_skill_markdown(&detect::render_context(&project), build, test);
        write_atomic(&project_skill, md.as_bytes())?;
        created.push(rel_display(&root, &project_skill));
    } else {
        kept.push(rel_display(&root, &project_skill));
    }

    if ensure_agents_block(&root)? {
        created.push("AGENTS.md (managed block)".to_string());
    } else {
        kept.push("AGENTS.md".to_string());
    }

    Ok(InitOutcome {
        created,
        kept,
        project,
    })
}

/// Render a compact onboarding summary for `uh init`.
pub fn render_init_summary(outcome: &InitOutcome) -> String {
    let p = &outcome.project;
    let mut out = String::new();
    out.push_str(&format!(
        "Ultimate Harness v{VERSION} initialized for {} ({})\n",
        p.name, p.root
    ));
    if let Some(s) = p.primary() {
        out.push_str(&format!(
            "Detected: {} ({}) — build: {} · test: {} · lint: {}\n",
            s.kind,
            s.manifest,
            s.build.as_deref().unwrap_or("none"),
            s.test.as_deref().unwrap_or("none"),
            s.lint.as_deref().unwrap_or("none"),
        ));
    } else {
        out.push_str("Detected: no recognized build manifest yet (add a custom play in .harness/plays.json).\n");
    }
    if !outcome.created.is_empty() {
        out.push_str(&format!("Created: {}\n", outcome.created.join(", ")));
    }
    if !outcome.kept.is_empty() {
        out.push_str(&format!("Kept: {}\n", outcome.kept.join(", ")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_creates_scaffold_and_is_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            root.join("src/main.rs"),
            "fn main() { println!(\"hi\"); }\n",
        )
        .unwrap();

        let first = init_workspace(&root).unwrap();
        assert!(
            first
                .created
                .iter()
                .any(|p| p.contains(".harness/config.json"))
        );
        assert!(first.created.iter().any(|p| p == "HARNESS.md"));
        assert!(first.created.iter().any(|p| p.contains("AGENTS.md")));
        assert!(root.join("HARNESS.md").is_file());
        assert!(root.join(".harness/UNDERSTANDING.md").is_file());
        assert!(root.join(".harness/skills/project.md").is_file());
        assert!(root.join(".harness/mcp.json").is_file());
        let rules = fs::read_to_string(root.join("HARNESS.md")).unwrap();
        assert!(rules.contains("cargo build"));
        assert!(rules.contains(SNAPSHOT_START));
        assert!(rules.contains(SNAPSHOT_END));

        // User edits rules and AGENTS.md, then re-runs init: nothing is overwritten.
        fs::write(
            root.join("HARNESS.md"),
            format!(
                "{}\nMY CUSTOM RULE\n",
                rules.replace(SNAPSHOT_START, &format!("MY CUSTOM RULE\n{SNAPSHOT_START}"))
            ),
        )
        .unwrap();
        let agents_before = fs::read_to_string(root.join("AGENTS.md")).unwrap();
        let second = init_workspace(&root).unwrap();
        assert!(
            second.created.is_empty(),
            "unexpected created files on second init: {:?}",
            second.created
        );
        let agents_after = fs::read_to_string(root.join("AGENTS.md")).unwrap();
        assert_eq!(agents_before, agents_after);
        assert_eq!(agents_after.matches(AGENTS_START).count(), 1);
        let rules_after = fs::read_to_string(root.join("HARNESS.md")).unwrap();
        assert!(rules_after.contains("MY CUSTOM RULE"));
    }

    #[test]
    fn init_preserves_existing_agents_md_and_appends_block_once() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::write(
            root.join("AGENTS.md"),
            "# Team rules\n\nAlways write tests.\n",
        )
        .unwrap();
        let out = init_workspace(&root).unwrap();
        assert!(out.created.iter().any(|p| p.contains("AGENTS.md")));
        let text = fs::read_to_string(root.join("AGENTS.md")).unwrap();
        assert!(text.starts_with("# Team rules"));
        assert!(text.contains("Always write tests."));
        assert_eq!(text.matches(AGENTS_START).count(), 1);
        assert_eq!(text.matches(AGENTS_END).count(), 1);
        init_workspace(&root).unwrap();
        let text2 = fs::read_to_string(root.join("AGENTS.md")).unwrap();
        assert_eq!(text, text2);
    }

    #[test]
    fn init_writes_empty_project_memory_and_local_gitignore() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let _ = init_workspace(&root).unwrap();
        let gi = fs::read_to_string(root.join(".harness/.gitignore")).unwrap();
        assert!(gi.contains("sessions/"));
        assert!(gi.contains("state/"));
        assert!(root.join(".harness/memory/facts.jsonl").is_file());
    }
}
