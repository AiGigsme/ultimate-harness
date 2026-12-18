//! Skills: reusable procedural instructions loaded on demand.
//! Built-ins ship in the binary; project skills live in .harness/skills/*.md.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;

use crate::config::HarnessPaths;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub body: String,
    pub source: String,
}

const BUILTINS: &[(&str, &str, &str)] = &[
    (
        "plan",
        "Turn a fuzzy request into a small, ordered, verifiable plan before editing.",
        "1. Restate the concrete outcome in one sentence.\n2. List the files/areas likely involved; read them before editing.\n3. Write a short todo list with `todo_write` (3-7 items, each independently verifiable).\n4. Identify the deterministic check that proves each item (build, test, search, diff).\n5. Execute one item at a time; update the todo list as you go.\n6. If new facts invalidate the plan, revise it explicitly instead of silently drifting.\nKeep the plan proportional: a one-line fix needs no ceremony.",
    ),
    (
        "debug",
        "Reproduce a failure, find the root cause, apply the smallest fix, and prove it.",
        "1. Reproduce the failure with the narrowest command/test available (`run_build`, `run_test`, or an approved command).\n2. Read the full error and the relevant code around the failing path; do not guess.\n3. Form one concrete hypothesis and check it with a read/search or a minimal diagnostic.\n4. Apply the smallest fix that addresses the cause (not the symptom).\n5. Re-run the failing check, then related checks.\n6. If the fix changes behavior or an assumption, record the durable fact with `remember`.\nNever claim fixed without running the reproduction.",
    ),
    (
        "verify",
        "Run the project's deterministic checks and report exactly what passed or failed.",
        "1. Call `project_map` if you have not seen current build commands.\n2. Run `run_build`, then `run_test` (and `run_lint` if configured).\n3. For each failure: read the actual output tail and fix the cause before re-running.\n4. Do not hide failures, skip tests silently, or weaken checks to get green.\n5. Final report must include: commands run, pass/fail, and anything not verified and why.",
    ),
    (
        "review",
        "Review pending changes like a careful senior engineer before shipping.",
        "1. Use `git_status` and `git_diff` to see exactly what changed.\n2. Read each changed file around the diff to understand surrounding invariants.\n3. Check for: broken callers, error handling gaps, security issues (secrets, path escapes, command injection), missing tests, stale docs.\n4. Prefer concrete, minimal fixes; verify them with build/test.\n5. Report findings ordered by severity with file paths and evidence; say clearly if none were found.",
    ),
    (
        "refactor",
        "Restructure code safely in small steps with verification between them.",
        "1. Capture the current passing checks first.\n2. Define the target structure and the public behavior that must not change.\n3. Make one mechanical move at a time; prefer renames and extraction over rewrites.\n4. Run the relevant checks after each step.\n5. Keep old interfaces as thin wrappers only when callers outside the change need them.\n6. Summarize behavior-preserving evidence (tests run, diffs reviewed).",
    ),
    (
        "ship",
        "Prepare a verified change for commit or handoff.",
        "1. Run `verify` and ensure build/test pass (or state precisely what is blocked).\n2. Review `git_diff` and `git_status` for stray files, debug output, and secrets.\n3. Update README/docs/HARNESS.md only where behavior or commands changed.\n4. Record durable facts or corrections in memory.\n5. Provide a concise summary: what changed, why, verification evidence, follow-ups.",
    ),
    (
        "onboard",
        "Understand an unfamiliar codebase quickly using deterministic scans.",
        "1. Call `project_map` to refresh languages, stacks, entrypoints, symbols, and tests.\n2. Read the README and the top entrypoints listed in the map.\n3. Follow one real execution path from entrypoint to its main callees; keep notes short.\n4. Record durable architecture facts with `remember` (tag them `architecture`).\n5. Report: purpose, how to build/test/run, key modules, and open questions.",
    ),
];

fn builtin(name: &str, description: &str, body: &str) -> Skill {
    Skill {
        name: name.to_string(),
        description: description.to_string(),
        body: body.to_string(),
        source: "builtin".to_string(),
    }
}

pub fn builtin_skills() -> Vec<Skill> {
    BUILTINS.iter().map(|(n, d, b)| builtin(n, d, b)).collect()
}

fn parse_skill_file(name: &str, text: &str, source: &str) -> Skill {
    let mut desc = String::new();
    let mut body = text.trim().to_string();
    let mut skill_name = name.to_string();
    if let Some(rest) = text.strip_prefix("---") {
        let rest = rest.strip_prefix('\n').unwrap_or(rest);
        if let Some(end) = rest.find("\n---") {
            let fm = &rest[..end];
            let mut after = &rest[end + 4..];
            after = after.strip_prefix('\n').unwrap_or(after);
            body = after.trim().to_string();
            for line in fm.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    let v = v.trim().trim_matches('"').trim_matches('\'');
                    match k.trim() {
                        "name" if !v.is_empty() => skill_name = v.to_string(),
                        "description" if !v.is_empty() => desc = v.to_string(),
                        _ => {}
                    }
                }
            }
        }
    }
    if desc.is_empty() {
        desc = body
            .lines()
            .find(|l| !l.trim().is_empty() && !l.starts_with('#'))
            .unwrap_or("Project skill")
            .trim()
            .to_string();
    }
    Skill {
        name: skill_name,
        description: crate::util::truncate_chars(&desc, 200).replace('\n', " "),
        body,
        source: source.to_string(),
    }
}

pub fn list_skills(paths: &HarnessPaths) -> Vec<Skill> {
    let mut map: BTreeMap<String, Skill> = BTreeMap::new();
    for s in builtin_skills() {
        map.insert(s.name.clone(), s);
    }
    if let Ok(rd) = fs::read_dir(&paths.skills) {
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let path = e.path();
            if path.extension().and_then(|x| x.to_str()) != Some("md") {
                continue;
            }
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("skill");
            let text = fs::read_to_string(&path).unwrap_or_default();
            let skill = parse_skill_file(stem, &text, "project");
            map.insert(skill.name.clone(), skill);
        }
    }
    map.into_values().collect()
}

pub fn load_skill(paths: &HarnessPaths, name: &str) -> Option<Skill> {
    let want = name.trim().to_ascii_lowercase();
    list_skills(paths)
        .into_iter()
        .find(|s| s.name.to_ascii_lowercase() == want)
}

pub fn render_index(skills: &[Skill]) -> String {
    if skills.is_empty() {
        return "(no skills)".to_string();
    }
    skills
        .iter()
        .map(|s| {
            format!(
                "- {} [{}]: {} (load with `load_skill`)",
                s.name, s.source, s.description
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn render_skill(skill: &Skill) -> String {
    format!(
        "# Skill: {} ({})\n\n{}\n\n## Instructions\n\n{}",
        skill.name, skill.source, skill.description, skill.body
    )
}

/// Generate the project-specific skill created at init / refreshed from scan.
pub fn project_skill_markdown(
    project_context: &str,
    build: Option<&str>,
    test: Option<&str>,
) -> String {
    let mut s = String::new();
    s.push_str("---\nname: project\ndescription: Project-specific map, commands, and verification flow for this repository\n---\n\n");
    s.push_str("Use this skill when you need a quick orientation for this repository or its verification commands.\n\n## Project snapshot\n\n```\n");
    s.push_str(project_context.trim());
    s.push_str("\n```\n\n## Verification workflow\n\n");
    if let Some(b) = build {
        s.push_str(&format!("1. Build: `{b}` (or call `run_build`)\n"));
    } else {
        s.push_str("1. Build: no build command detected yet — inspect the repository or add a custom play.\n");
    }
    if let Some(t) = test {
        s.push_str(&format!("2. Test: `{t}` (or call `run_test`)\n"));
    } else {
        s.push_str("2. Test: no test command detected — look for a test runner before editing extensively.\n");
    }
    s.push_str("3. After edits, report exact commands run and their results. Never claim unverified success.\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_and_project_override() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let paths = HarnessPaths::new(&root);
        fs::create_dir_all(&paths.skills).unwrap();
        let names: Vec<String> = list_skills(&paths).into_iter().map(|s| s.name).collect();
        for expected in [
            "plan", "debug", "verify", "review", "refactor", "ship", "onboard",
        ] {
            assert!(names.contains(&expected.to_string()));
        }
        fs::write(
            paths.skills.join("note.md"),
            "---\nname: note\ndescription: custom note skill\n---\nDo the thing.\n",
        )
        .unwrap();
        fs::write(
            paths.skills.join("plan.md"),
            "---\ndescription: overridden plan\n---\nProject plan override.\n",
        )
        .unwrap();
        let note = load_skill(&paths, "note").unwrap();
        assert_eq!(note.source, "project");
        assert_eq!(note.description, "custom note skill");
        assert_eq!(note.body, "Do the thing.");
        let plan = load_skill(&paths, "plan").unwrap();
        assert_eq!(plan.source, "project");
        assert!(plan.body.contains("Project plan override"));
        assert!(render_index(&list_skills(&paths)).contains("load_skill"));
        assert!(load_skill(&paths, "missing").is_none());
    }
}
