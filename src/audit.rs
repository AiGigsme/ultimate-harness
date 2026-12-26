//! Deterministic workspace audit (rule 12: one reviewer looks after the rest).
//!
//! Read-only report with the Monday-report shape — `Broke`, `Fixed`, `Noisy`,
//! `Merge`, `Ask` — built from local corrections, skills, weak tests, schedules,
//! and session token logs. It only suggests; it never changes files or schedules.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::config::HarnessPaths;
use crate::util::{truncate_chars, unix_millis, utc_now_iso};

pub const LEARNED_SKILL_SOFT_CAP: usize = 20;
pub const SKILL_TOTAL_CEILING: usize = 100;
const TOKEN_WINDOW_DAYS: u64 = 7;

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct AuditStats {
    pub skills: usize,
    pub learned_skills: usize,
    pub corrections: usize,
    pub repeated_corrections: usize,
    pub weak_test_files: usize,
    pub schedules: usize,
    pub sessions_last_7d: usize,
    pub tokens_last_7d: u64,
    pub plays_tracked: usize,
    pub plays_ready: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct AuditReport {
    pub generated_at: String,
    pub workspace: String,
    pub broke: Vec<String>,
    pub fixed: Vec<String>,
    pub noisy: Vec<String>,
    pub merge: Vec<String>,
    pub ask: Vec<String>,
    pub stats: AuditStats,
}

/// Audit using the active harness home.
pub fn run_audit(paths: &HarnessPaths) -> AuditReport {
    run_audit_at(paths, &crate::util::harness_home())
}

/// Audit with an explicit home (tests and isolated runs).
pub fn run_audit_at(paths: &HarnessPaths, home: &Path) -> AuditReport {
    let mut report = AuditReport {
        generated_at: utc_now_iso(),
        workspace: paths.root.to_string_lossy().to_string(),
        ..Default::default()
    };
    audit_corrections(paths, &mut report);
    audit_skills(paths, &mut report);
    audit_weak_tests(paths, &mut report);
    audit_schedules(paths, home, &mut report);
    audit_sessions(paths, &mut report);
    audit_trust_ladder(paths, &mut report);
    audit_model_diversity(paths, home, &mut report);
    report
}

/// Advisory: flag configured roles that share one model. A single model both
/// doing the work and judging it can miss the same blind spots; deterministic
/// checks remain the oracle, but a fresh-context/different verifier helps.
fn audit_model_diversity(paths: &HarnessPaths, home: &Path, report: &mut AuditReport) {
    let trusted = crate::config::is_trusted_at(home, &paths.root);
    let (cfg, _) = paths.load_config().effective_for_trust(trusted);
    let roles = [
        ("director", &cfg.hierarchy.director),
        ("manager", &cfg.hierarchy.manager),
        ("worker", &cfg.hierarchy.worker),
    ];
    let configured: Vec<(&str, String, String)> = roles
        .into_iter()
        .filter_map(|(label, role)| {
            let model = role.model.trim();
            if model.is_empty() {
                return None;
            }
            Some((label, role.provider.trim().to_string(), model.to_string()))
        })
        .collect();
    let mut already_reported: Vec<String> = Vec::new();
    for i in 0..configured.len() {
        for j in (i + 1)..configured.len() {
            let (a, ap, am) = &configured[i];
            let (b, bp, bm) = &configured[j];
            if !am.eq_ignore_ascii_case(bm) {
                continue;
            }
            if !ap.is_empty() && !bp.is_empty() && !ap.eq_ignore_ascii_case(bp) {
                continue;
            }
            let key = format!("{}|{}|{}|{}", a, b, ap, am);
            if already_reported.contains(&key) {
                continue;
            }
            already_reported.push(key);
            let label = if ap.is_empty() && bp.is_empty() {
                am.clone()
            } else {
                format!("{}:{}", if !ap.is_empty() { ap } else { bp }, am)
            };
            report.noisy.push(format!(
                "Roles `{a}` and `{b}` share model `{label}` — consider a different or fresh-context verifier to reduce shared blind spots"
            ));
            report.ask.push(format!(
                "Use a different/fresh-context verifier model instead of sharing `{am}` across `{a}` and `{b}`?"
            ));
        }
    }
}

fn audit_trust_ladder(paths: &HarnessPaths, report: &mut AuditReport) {
    let state = crate::trust_ladder::load(paths);
    report.stats.plays_tracked = state.plays.len();
    let ready = crate::trust_ladder::ready(paths);
    report.stats.plays_ready = ready.len();
    for (name, rec) in ready {
        report.ask.push(format!(
            "Play `{name}` has {} clean runs in a row — schedule/let go or keep watching? (`uh ladder promote {name}`)",
            rec.clean_streak
        ));
    }
}

fn audit_corrections(paths: &HarnessPaths, report: &mut AuditReport) {
    let items = crate::corrections::load(paths);
    report.stats.corrections = items.len();
    let mut repeated: Vec<_> = items.iter().filter(|c| c.count >= 2).collect();
    repeated.sort_by(|a, b| b.count.cmp(&a.count).then(b.date.cmp(&a.date)));
    report.stats.repeated_corrections = repeated.len();
    for c in repeated {
        let fix = if c.fix.trim().is_empty() {
            "(no fix recorded)".to_string()
        } else {
            truncate_chars(c.fix.trim(), 160)
        };
        report.broke.push(format!(
            "Correction repeated {}×: {} — {}",
            c.count,
            truncate_chars(c.mistake.trim(), 160),
            fix
        ));
        report.ask.push(format!(
            "Fix the source of repeated correction `{}` — check/test/script first, skill second, rule last?",
            truncate_chars(c.mistake.trim(), 120)
        ));
    }
    let mut fixed: Vec<_> = items.iter().filter(|c| !c.fix.trim().is_empty()).collect();
    fixed.sort_by(|a, b| b.date.cmp(&a.date));
    for c in fixed.into_iter().take(5) {
        report.fixed.push(format!(
            "Correction: {} → {}",
            truncate_chars(c.mistake.trim(), 120),
            truncate_chars(c.fix.trim(), 160)
        ));
    }
}

fn audit_skills(paths: &HarnessPaths, report: &mut AuditReport) {
    let skills = crate::skills::list_skills(paths);
    report.stats.skills = skills.len();
    let project_skills: Vec<_> = skills.iter().filter(|s| s.source == "project").collect();
    let learned: Vec<_> = project_skills
        .iter()
        .filter(|s| s.name.starts_with("learned-"))
        .collect();
    report.stats.learned_skills = learned.len();
    if learned.len() > LEARNED_SKILL_SOFT_CAP {
        report.noisy.push(format!(
            "{} auto-learned skills — merge or retire old ones (soft cap {})",
            learned.len(),
            LEARNED_SKILL_SOFT_CAP
        ));
        report
            .ask
            .push("Merge or retire overlapping auto-learned skills?".to_string());
    }
    if skills.len() > SKILL_TOTAL_CEILING {
        report.noisy.push(format!(
            "{} skills is above the practical ~{} ceiling — retire or merge overlap",
            skills.len(),
            SKILL_TOTAL_CEILING
        ));
    }
    let mut by_desc: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for s in &project_skills {
        let key = s
            .description
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        by_desc.entry(key).or_default().push(s.name.clone());
    }
    for (_key, mut names) in by_desc {
        if names.len() > 1 {
            names.sort();
            report.merge.push(format!(
                "Skills share the same description: {} — merge or retire one",
                names.join(", ")
            ));
            report.ask.push(format!(
                "Merge overlapping skills `{}`?",
                names.join("`, `")
            ));
        }
    }
}

fn audit_weak_tests(paths: &HarnessPaths, report: &mut AuditReport) {
    let weak = crate::testquality::scan_workspace(&paths.root);
    report.stats.weak_test_files = weak.len();
    for w in weak.iter().take(10) {
        report.broke.push(format!(
            "Weak/trivial tests: {} ({}) — {}",
            w.file,
            w.tests.join(", "),
            w.reason
        ));
    }
    if !weak.is_empty() {
        report.ask.push(format!(
            "Replace trivial tests in {} with assertions that exercise real behavior?",
            weak.iter()
                .take(3)
                .map(|w| w.file.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
}

fn push_plists_in(dir: &Path, out: &mut BTreeSet<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) == Some("plist") && path.is_file() {
            out.insert(path);
        }
    }
}

fn schedule_plists(dest: &Path, out: &mut BTreeSet<PathBuf>) {
    for sub in [
        "",
        "launchd",
        "LaunchAgents",
        "deploy",
        "scripts",
        "scheduler",
    ] {
        let dir = if sub.is_empty() {
            dest.to_path_buf()
        } else {
            dest.join(sub)
        };
        push_plists_in(&dir, out);
    }
}

fn plist_string_after(text: &str, key: &str) -> Option<String> {
    let marker = format!("<key>{key}</key>");
    let rest = &text[text.find(&marker)? + marker.len()..];
    let start = rest.find("<string>")? + "<string>".len();
    let end = rest[start..].find("</string>")?;
    Some(rest[start..start + end].trim().to_string())
}

fn plist_int_after(text: &str, key: &str) -> Option<u64> {
    let marker = format!("<key>{key}</key>");
    let rest = &text[text.find(&marker)? + marker.len()..];
    let start = rest.find("<integer>")? + "<integer>".len();
    let end = rest[start..].find("</integer>")?;
    rest[start..start + end].trim().parse::<u64>().ok()
}

/// Return a reason when a launchd plist schedules faster than hourly.
pub fn noisy_schedule_reason(plist_text: &str) -> Option<String> {
    if let Some(secs) = plist_int_after(plist_text, "StartInterval")
        && secs > 0
        && secs < 3600
    {
        let per_day = (86400 / secs).max(1);
        return Some(format!(
            "runs every {secs}s (~{per_day}/day) — faster than hourly"
        ));
    }
    let calendar_runs = plist_text.matches("<key>Hour</key>").count();
    if calendar_runs > 24 {
        return Some(format!(
            "{calendar_runs} calendar runs/day — faster than hourly"
        ));
    }
    None
}

fn audit_schedules(paths: &HarnessPaths, home: &Path, report: &mut AuditReport) {
    let mut plists = BTreeSet::new();
    schedule_plists(&paths.root, &mut plists);
    for b in crate::builds::load_at(home) {
        let dest = PathBuf::from(&b.dest);
        if dest.is_dir() {
            schedule_plists(&dest, &mut plists);
        }
    }
    let self_dir = home.join("self");
    if self_dir.is_dir() {
        push_plists_in(&self_dir, &mut plists);
    }
    report.stats.schedules = plists.len();
    for path in plists {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if let Some(reason) = noisy_schedule_reason(&text) {
            let label = plist_string_after(&text, "Label")
                .filter(|l| !l.is_empty())
                .unwrap_or_else(|| {
                    path.file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "schedule".to_string())
                });
            report.noisy.push(format!("Schedule `{label}`: {reason}"));
            report.ask.push(format!(
                "Cut or convert schedule `{label}` to an event/script (hourly max)?"
            ));
        }
    }
}

fn audit_sessions(paths: &HarnessPaths, report: &mut AuditReport) {
    let now_secs = (unix_millis() / 1000) as u64;
    let cutoff = now_secs.saturating_sub(TOKEN_WINDOW_DAYS * 86400);
    let Ok(rd) = fs::read_dir(&paths.sessions) else {
        return;
    };
    let mut sessions = 0usize;
    let mut tokens = 0u64;
    for e in rd.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) != Some("jsonl") {
            continue;
        }
        let modified = fs::metadata(&path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if modified < cutoff {
            continue;
        }
        sessions += 1;
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        for line in text.lines() {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            if v.get("type").and_then(|t| t.as_str()) == Some("model_call") {
                tokens = tokens
                    .saturating_add(v.get("total_tokens").and_then(|t| t.as_u64()).unwrap_or(0));
            }
        }
    }
    report.stats.sessions_last_7d = sessions;
    report.stats.tokens_last_7d = tokens;
}

impl AuditReport {
    pub fn needs_attention(&self) -> bool {
        !self.ask.is_empty()
    }
}

pub fn render_report(r: &AuditReport) -> String {
    let section = |name: &str, items: &[String]| -> String {
        let mut out = format!("{name}:\n");
        if items.is_empty() {
            out.push_str("  - none\n");
        } else {
            for item in items {
                out.push_str(&format!("  - {item}\n"));
            }
        }
        out
    };
    let mut out = String::new();
    out.push_str(&format!("Ultimate Harness audit — {}\n", r.workspace));
    out.push_str(&format!("{}\n", r.generated_at));
    out.push_str(&format!(
        "Scanned: {} skills ({} learned) · {} corrections ({} repeated) · {} weak test file(s) · {} schedule(s) · {} play(s) tracked ({} ready) · {} session(s), {} token(s) in {}d\n\n",
        r.stats.skills,
        r.stats.learned_skills,
        r.stats.corrections,
        r.stats.repeated_corrections,
        r.stats.weak_test_files,
        r.stats.schedules,
        r.stats.plays_tracked,
        r.stats.plays_ready,
        r.stats.sessions_last_7d,
        r.stats.tokens_last_7d,
        TOKEN_WINDOW_DAYS
    ));
    out.push_str(&section("Broke", &r.broke));
    out.push('\n');
    out.push_str(&section("Fixed", &r.fixed));
    out.push('\n');
    out.push_str(&section("Noisy", &r.noisy));
    out.push('\n');
    out.push_str(&section("Merge", &r.merge));
    out.push('\n');
    out.push_str(&section("Ask", &r.ask));
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HarnessPaths;
    use crate::init;

    #[test]
    fn noisy_schedule_reason_flags_sub_hourly_only() {
        let fast = "<dict><key>Label</key><string>a.b</string><key>StartInterval</key><integer>300</integer></dict>";
        let hourly = "<dict><key>Label</key><string>a.b</string><key>StartInterval</key><integer>3600</integer></dict>";
        let daily = "<dict><key>StartCalendarInterval</key><dict><key>Hour</key><integer>9</integer><key>Minute</key><integer>0</integer></dict></dict>";
        assert!(
            noisy_schedule_reason(fast)
                .unwrap()
                .contains("faster than hourly")
        );
        assert!(noisy_schedule_reason(hourly).is_none());
        assert!(noisy_schedule_reason(daily).is_none());
    }

    #[test]
    fn audit_reports_corrections_weak_tests_schedules_skills_and_tokens() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        init::init_workspace(&root).unwrap();
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let paths = HarnessPaths::new(&root);

        // Repeated correction + a single recorded fix.
        crate::corrections::record(&paths, "Wrong date format", "Use ISO dates", "user").unwrap();
        crate::corrections::record(&paths, "wrong date format!", "Use ISO dates", "user").unwrap();

        // Weak test file.
        fs::write(
            root.join("test_smoke.py"),
            "def test_ok():\n    assert True\n",
        )
        .unwrap();

        // Fast schedule plist in the workspace.
        fs::write(
            root.join("com.test.fast.plist"),
            "<plist><dict><key>Label</key><string>com.test.fast</string><key>StartInterval</key><integer>300</integer></dict></plist>",
        )
        .unwrap();

        // Overlapping skills + learned bloat.
        for name in ["alpha", "beta"] {
            fs::write(
                paths.skills.join(format!("{name}.md")),
                format!("---\nname: {name}\ndescription: same description\n---\nbody\n"),
            )
            .unwrap();
        }
        for i in 0..=LEARNED_SKILL_SOFT_CAP {
            fs::write(
                paths.skills.join(format!("learned-{i:02}.md")),
                format!("---\nname: learned-{i:02}\ndescription: unique {i}\n---\nbody\n"),
            )
            .unwrap();
        }

        // Session with token usage.
        fs::create_dir_all(&paths.sessions).unwrap();
        fs::write(
            paths.sessions.join("s1.jsonl"),
            "{\"type\":\"model_call\",\"total_tokens\":1234}\n",
        )
        .unwrap();

        // Trust ladder: three clean runs make a play ready.
        for _ in 0..3 {
            crate::trust_ladder::record_play_run(&paths, "understand", true).unwrap();
        }

        let report = run_audit_at(&paths, &home);
        assert!(
            report
                .broke
                .iter()
                .any(|b| b.contains("Correction repeated 2×"))
        );
        assert!(report.broke.iter().any(|b| b.contains("test_smoke.py")));
        assert!(report.noisy.iter().any(|b| b.contains("com.test.fast")));
        assert!(
            report
                .noisy
                .iter()
                .any(|b| b.contains("auto-learned skills"))
        );
        assert!(
            report
                .merge
                .iter()
                .any(|b| b.contains("Skills share the same description"))
        );
        assert!(report.ask.iter().any(|a| a.contains("repeated correction")));
        assert!(report.ask.iter().any(|a| a.contains("Play `understand`")));
        assert_eq!(report.stats.plays_tracked, 1);
        assert_eq!(report.stats.plays_ready, 1);
        assert!(report.stats.tokens_last_7d >= 1234);
        assert!(report.stats.sessions_last_7d >= 1);
        assert_eq!(report.stats.schedules, 1);

        // Same model for director + worker is flagged once (trusted config).
        let cfg = crate::config::Config {
            hierarchy: crate::config::HierarchyConfig {
                director: crate::config::RoleConfig {
                    provider: "xai".into(),
                    model: "grok-4".into(),
                    ..Default::default()
                },
                worker: crate::config::RoleConfig {
                    provider: "xai".into(),
                    model: "grok-4".into(),
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };
        paths.save_config(&cfg).unwrap();
        crate::config::set_trusted_at(&home, &root, true).unwrap();
        let report = run_audit_at(&paths, &home);
        assert!(
            report
                .noisy
                .iter()
                .any(|n| n.contains("share model `xai:grok-4`")),
            "{:?}",
            report.noisy
        );
        assert!(
            report
                .ask
                .iter()
                .any(|a| a.contains("fresh-context verifier")),
            "{:?}",
            report.ask
        );
        // Distinct models produce no diversity warning.
        let cfg2 = crate::config::Config {
            hierarchy: crate::config::HierarchyConfig {
                director: crate::config::RoleConfig {
                    provider: "xai".into(),
                    model: "grok-4".into(),
                    ..Default::default()
                },
                worker: crate::config::RoleConfig {
                    provider: "ollama".into(),
                    model: "qwen3-coder:30b".into(),
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };
        paths.save_config(&cfg2).unwrap();
        let report = run_audit_at(&paths, &home);
        assert!(
            !report.noisy.iter().any(|n| n.contains("share model")),
            "{:?}",
            report.noisy
        );
    }
}
