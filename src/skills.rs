//! Skills: reusable procedural instructions loaded on demand.
//! Built-ins ship in the binary; project skills live in .harness/skills/*.md.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;

use crate::config::HarnessPaths;
use crate::util::{looks_like_secret, slugify, write_atomic};

/// Practical ceiling on total skills (built-ins + project) to keep the index small.
pub const SKILL_TOTAL_CEILING: usize = 100;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub body: String,
    pub source: String,
    #[serde(default)]
    pub when: String,
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub never: String,
    #[serde(default)]
    pub proof: String,
}

/// Input accepted by `uh skill add` and the `save_skill` agent tool.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SaveSkillInput {
    pub name: String,
    pub description: String,
    pub when: String,
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub never: String,
    #[serde(default)]
    pub proof: String,
    #[serde(default)]
    pub body: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SaveSkillOutcome {
    pub skill: Skill,
    pub path: String,
    pub overwritten: bool,
    pub overlapping: Vec<String>,
}

const PSTACK_POTETO_MODE: &str = include_str!("../vendor/pstack/UH-POTETO-MODE.md");

const BUILTINS: &[(&str, &str, &str)] = &[
    (
        "poteto-mode",
        "pstack rigorous engineering mode: pick a playbook, apply pstack principles, and prove the work against the real artifact.",
        PSTACK_POTETO_MODE,
    ),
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
        "redteam",
        "Adversarially verify a change or claim: try to falsify it instead of marking your own homework.",
        "1. State the claim or done criteria in one line and what evidence would prove it wrong.\n2. Read the diff and callers; look for the concrete failing input, broken invariant, or missing test.\n3. Prefer deterministic evidence: run the narrowest failing test or reproduction, or add a real assertion that fails without the change and passes with it.\n4. Report evidence for and against; never hide a counter-example. If you could not falsify it, list exactly what you checked and `Not checked: <what and why>`.\n5. A deterministic check, independent verifier, or human decides — not your own summary. If the verifier finds a hole, fix the cause and re-verify.",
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

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn unquote(v: &str) -> String {
    let t = v.trim();
    let quote = t.chars().next();
    if matches!(quote, Some('"') | Some('\'')) && t.len() >= 2 && t.ends_with(quote.unwrap()) {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

fn strip_list_marker(line: &str) -> &str {
    let t = line.trim();
    if let Some(r) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
        return r.trim();
    }
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !digits.is_empty() {
        let rest = &t[digits.len()..];
        if let Some(r) = rest.strip_prefix('.').or_else(|| rest.strip_prefix(')')) {
            return r.trim();
        }
    }
    t
}

fn extract_steps(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_steps = false;
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            let heading = trimmed.trim_start_matches('#').trim().to_ascii_lowercase();
            in_steps = heading == "steps";
            continue;
        }
        if !in_steps || trimmed.is_empty() {
            continue;
        }
        let cleaned = strip_list_marker(trimmed);
        if !cleaned.is_empty() {
            out.push(cleaned.to_string());
        }
        if out.len() >= 30 {
            break;
        }
    }
    out
}

fn builtin(name: &str, description: &str, body: &str) -> Skill {
    Skill {
        name: name.to_string(),
        description: description.to_string(),
        body: body.to_string(),
        source: "builtin".to_string(),
        when: String::new(),
        steps: Vec::new(),
        never: String::new(),
        proof: String::new(),
    }
}

pub fn builtin_skills() -> Vec<Skill> {
    BUILTINS.iter().map(|(n, d, b)| builtin(n, d, b)).collect()
}

fn parse_skill_file(name: &str, text: &str, source: &str) -> Skill {
    let mut desc = String::new();
    let mut body = text.trim().to_string();
    let mut skill_name = name.to_string();
    let mut when = String::new();
    let mut never = String::new();
    let mut proof = String::new();
    let mut front_steps: Vec<String> = Vec::new();
    if let Some(rest) = text.strip_prefix("---") {
        let rest = rest.strip_prefix('\n').unwrap_or(rest);
        if let Some(end) = rest.find("\n---") {
            let fm = &rest[..end];
            let mut after = &rest[end + 4..];
            after = after.strip_prefix('\n').unwrap_or(after);
            body = after.trim().to_string();
            for line in fm.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    let v = unquote(v);
                    let v = v.as_str();
                    match k.trim() {
                        "name" if !v.is_empty() => skill_name = v.to_string(),
                        "description" if !v.is_empty() => desc = v.to_string(),
                        "when" => when = v.to_string(),
                        "never" => never = v.to_string(),
                        "proof" => proof = v.to_string(),
                        "steps" if !v.is_empty() => {
                            front_steps = v
                                .split(';')
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                        }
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
    let steps = if front_steps.is_empty() {
        extract_steps(&body)
    } else {
        front_steps
    };
    Skill {
        name: skill_name,
        description: crate::util::truncate_chars(&desc, 200).replace('\n', " "),
        body,
        source: source.to_string(),
        when: one_line(&when),
        steps,
        never: one_line(&never),
        proof: one_line(&proof),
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
    let mut out = format!(
        "# Skill: {} ({})\n\n{}",
        skill.name, skill.source, skill.description
    );
    if !skill.when.is_empty() {
        out.push_str(&format!("\n\nWhen: {}", skill.when));
    }
    if !skill.never.is_empty() {
        out.push_str(&format!("\n\nNever: {}", skill.never));
    }
    if !skill.proof.is_empty() {
        out.push_str(&format!("\n\nProof: {}", skill.proof));
    }
    let body = skill.body.trim();
    let body_has_steps = body.lines().any(|l| {
        l.trim()
            .trim_start_matches('#')
            .trim()
            .eq_ignore_ascii_case("steps")
    });
    if !skill.steps.is_empty() && !body_has_steps {
        out.push_str("\n\n## Steps\n");
        for (i, step) in skill.steps.iter().enumerate() {
            out.push_str(&format!("{}. {}\n", i + 1, step));
        }
    }
    if !body.is_empty() {
        if body_has_steps || body.starts_with('#') {
            out.push_str("\n\n");
            out.push_str(body);
        } else {
            out.push_str("\n\n## Instructions\n\n");
            out.push_str(body);
        }
    }
    out
}

/// Create or update a project skill file with `when / steps / never / proof`
/// metadata. Validates size, secrets, the skill ceiling, and warns on overlap.
pub fn save_skill(
    paths: &HarnessPaths,
    input: &SaveSkillInput,
) -> Result<SaveSkillOutcome, String> {
    let slug = slugify(input.name.trim());
    if slug.is_empty() || slug.len() > 64 {
        return Err(
            "skill name must contain ASCII letters or digits (kebab-case, max 64 chars)"
                .to_string(),
        );
    }
    let description = one_line(&input.description);
    if description.is_empty() {
        return Err("skill description must not be empty".to_string());
    }
    if description.chars().count() > 200 {
        return Err("skill description is too long (max 200 chars)".to_string());
    }
    let when = one_line(&input.when);
    if when.is_empty() {
        return Err("skill `when` must say when to use it".to_string());
    }
    if when.chars().count() > 300 {
        return Err("skill `when` is too long (max 300 chars)".to_string());
    }
    let steps: Vec<String> = input
        .steps
        .iter()
        .map(|s| one_line(s))
        .filter(|s| !s.is_empty())
        .collect();
    if steps.is_empty() {
        return Err("skill needs at least one step".to_string());
    }
    if steps.len() > 20 {
        return Err("skill has too many steps (max 20)".to_string());
    }
    if steps.iter().any(|s| s.chars().count() > 500) {
        return Err("skill step is too long (max 500 chars each)".to_string());
    }
    let never = one_line(&input.never);
    let proof = one_line(&input.proof);
    if never.chars().count() > 500 || proof.chars().count() > 500 {
        return Err("skill `never`/`proof` is too long (max 500 chars each)".to_string());
    }
    let body = input.body.trim().to_string();
    if body.chars().count() > 8000 {
        return Err("skill body is too long (max 8000 chars)".to_string());
    }
    let combined = format!(
        "{description}\n{when}\n{}\n{never}\n{proof}\n{body}",
        steps.join("\n")
    );
    if looks_like_secret(&combined) {
        return Err(
            "refusing to store what looks like a secret or credential in a skill".to_string(),
        );
    }
    let existing_path = paths.skills.join(format!("{slug}.md"));
    let overwritten = existing_path.is_file();
    let current = list_skills(paths);
    if !overwritten && current.len() >= SKILL_TOTAL_CEILING {
        return Err(format!(
            "skill ceiling reached ({SKILL_TOTAL_CEILING}); merge or remove skills before adding more"
        ));
    }
    let desc_key = description.to_ascii_lowercase();
    let overlapping: Vec<String> = current
        .iter()
        .filter(|s| {
            s.source == "project"
                && s.name != slug
                && one_line(&s.description).to_ascii_lowercase() == desc_key
        })
        .map(|s| s.name.clone())
        .collect();
    let mut md = String::new();
    md.push_str("---\n");
    md.push_str(&format!("name: {slug}\n"));
    md.push_str(&format!("description: {description}\n"));
    md.push_str(&format!("when: {when}\n"));
    if !never.is_empty() {
        md.push_str(&format!("never: {never}\n"));
    }
    if !proof.is_empty() {
        md.push_str(&format!("proof: {proof}\n"));
    }
    md.push_str("---\n\n## Steps\n\n");
    for (i, step) in steps.iter().enumerate() {
        md.push_str(&format!("{}. {step}\n", i + 1));
    }
    if !body.is_empty() {
        md.push_str("\n## Notes\n\n");
        md.push_str(&body);
        md.push('\n');
    }
    fs::create_dir_all(&paths.skills)
        .map_err(|e| format!("create {}: {e}", paths.skills.display()))?;
    write_atomic(&existing_path, md.as_bytes())?;
    let skill = parse_skill_file(&slug, &md, "project");
    Ok(SaveSkillOutcome {
        skill,
        path: existing_path.to_string_lossy().to_string(),
        overwritten,
        overlapping,
    })
}

/// Remove a project skill by name/slug. Built-ins cannot be removed.
pub fn remove_skill(paths: &HarnessPaths, name: &str) -> Result<Skill, String> {
    let want = name.trim().to_ascii_lowercase();
    let want_slug = slugify(name);
    let Ok(rd) = fs::read_dir(&paths.skills) else {
        return Err(format!("no project skill named `{name}`"));
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        if path.extension().and_then(|x| x.to_str()) != Some("md") {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let text = fs::read_to_string(&path).unwrap_or_default();
        let skill = parse_skill_file(&stem, &text, "project");
        if skill.name.to_ascii_lowercase() == want
            || stem.to_ascii_lowercase() == want
            || stem == want_slug
        {
            fs::remove_file(&path).map_err(|e| format!("remove {}: {e}", path.display()))?;
            return Ok(skill);
        }
    }
    Err(format!(
        "no project skill named `{name}` (built-ins cannot be removed; run `uh skill list`)"
    ))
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
        let redteam = load_skill(&paths, "redteam").unwrap();
        assert_eq!(redteam.source, "builtin");
        assert!(redteam.description.to_ascii_lowercase().contains("falsify"));
    }

    #[test]
    fn save_skill_round_trips_metadata_overlap_and_secret_check() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let paths = HarnessPaths::new(&root);
        fs::create_dir_all(&paths.skills).unwrap();
        let saved = save_skill(
            &paths,
            &SaveSkillInput {
                name: "Weekly Report".into(),
                description: "Friday weekly metrics report".into(),
                when: "Friday 16:00 or when the user says \"send the report\"".into(),
                steps: vec![
                    "Pull numbers from the sheet".into(),
                    "Compare with last week".into(),
                    "Show the draft, then send".into(),
                ],
                never: "Never guess a missing number; ask first".into(),
                proof: "Link to the sheet and the sent message".into(),
                body: "Keep it to five lines, no tables.".into(),
            },
        )
        .unwrap();
        assert_eq!(saved.skill.name, "weekly-report");
        assert!(!saved.overwritten);
        assert!(saved.overlapping.is_empty());
        assert!(saved.path.ends_with("weekly-report.md"));
        let loaded = load_skill(&paths, "weekly-report").unwrap();
        assert_eq!(
            loaded.when,
            "Friday 16:00 or when the user says \"send the report\""
        );
        assert_eq!(loaded.steps.len(), 3);
        assert_eq!(loaded.never, "Never guess a missing number; ask first");
        assert_eq!(loaded.proof, "Link to the sheet and the sent message");
        assert_eq!(loaded.steps[2], "Show the draft, then send");
        let rendered = render_skill(&loaded);
        assert!(rendered.contains("When: Friday 16:00"));
        assert!(rendered.contains("Never: Never guess"));
        assert!(rendered.contains("Proof: Link to the sheet"));
        assert!(rendered.contains("## Steps"));
        assert!(rendered.contains("Keep it to five lines"));

        // Overlap warning for a different name with the same description.
        let overlap = save_skill(
            &paths,
            &SaveSkillInput {
                name: "friday-report".into(),
                description: "Friday weekly metrics report".into(),
                when: "Every Friday".into(),
                steps: vec!["Send the report".into()],
                never: String::new(),
                proof: String::new(),
                body: String::new(),
            },
        )
        .unwrap();
        assert_eq!(overlap.overlapping, vec!["weekly-report".to_string()]);
        // Overwrite keeps one file and reports overwritten.
        let again = save_skill(
            &paths,
            &SaveSkillInput {
                name: "weekly-report".into(),
                description: "Friday weekly metrics report".into(),
                when: "Friday 16:00".into(),
                steps: vec!["Send the report".into()],
                never: String::new(),
                proof: String::new(),
                body: String::new(),
            },
        )
        .unwrap();
        assert!(again.overwritten);
        assert_eq!(load_skill(&paths, "weekly-report").unwrap().steps.len(), 1);

        // Secrets are refused.
        let bad = save_skill(
            &paths,
            &SaveSkillInput {
                name: "leak".into(),
                description: "token sk-abcdefghijklmnopqrstuvwxyz123456".into(),
                when: "always".into(),
                steps: vec!["do it".into()],
                never: String::new(),
                proof: String::new(),
                body: String::new(),
            },
        );
        assert!(bad.is_err());

        // Removal only deletes project skills.
        let removed = remove_skill(&paths, "weekly-report").unwrap();
        assert_eq!(removed.name, "weekly-report");
        assert!(load_skill(&paths, "weekly-report").is_none());
        assert!(remove_skill(&paths, "plan").is_err());
        assert!(remove_skill(&paths, "missing").is_err());
        // friday-report still exists after removing weekly-report.
        assert!(load_skill(&paths, "friday-report").is_some());
    }

    #[test]
    fn save_skill_enforces_input_validation_and_ceiling() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let paths = HarnessPaths::new(&root);
        fs::create_dir_all(&paths.skills).unwrap();
        let base = SaveSkillInput {
            name: "x".into(),
            description: "desc".into(),
            when: "when".into(),
            steps: vec!["step".into()],
            ..Default::default()
        };
        let mut no_steps = base.clone();
        no_steps.steps.clear();
        assert!(save_skill(&paths, &no_steps).is_err());
        let mut no_when = base.clone();
        no_when.when = "   ".into();
        assert!(save_skill(&paths, &no_when).is_err());
        // Fill to the ceiling (list includes built-ins).
        let existing = list_skills(&paths).len();
        for i in existing..SKILL_TOTAL_CEILING {
            fs::write(
                paths.skills.join(format!("fill-{i:03}.md")),
                format!("---\nname: fill-{i:03}\ndescription: filler {i}\n---\nbody\n"),
            )
            .unwrap();
        }
        assert!(save_skill(&paths, &base).is_err());
    }
}
