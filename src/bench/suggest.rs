//! UH-generated Workbench pack suggestions (v0.16 bench-7).
//!
//! Generated packs have `source: "uh"`, are stored like any other pack, and
//! are never auto-run. Generators only read/write JSON files.

use std::fs;
use std::path::{Path, PathBuf};

use super::risk::effective_class;
use super::{
    AllowedRoots, BenchExpect, BenchItem, BenchPack, confine_cwd, save_pack_at, valid_id,
    validate_pack_cwds, validate_pack_structure,
};
use crate::util::{looks_like_secret, slugify};

fn fit_id(prefix: &str, raw: &str) -> String {
    let mut slug = slugify(raw);
    if slug.is_empty() {
        slug = "item".to_string();
    }
    let budget = 48usize.saturating_sub(prefix.len());
    if slug.len() > budget {
        slug.truncate(budget);
        while slug.ends_with('-') {
            slug.pop();
        }
    }
    if slug.is_empty() {
        slug = "item".to_string();
    }
    format!("{prefix}{slug}")
}

fn item(
    id: &str,
    title: &str,
    why: &str,
    cwd: &Path,
    command: &str,
    timeout_secs: u64,
) -> BenchItem {
    BenchItem {
        id: id.to_string(),
        title: title.to_string(),
        why: why.to_string(),
        cwd: cwd.to_string_lossy().to_string(),
        command: command.to_string(),
        risk: None,
        timeout_secs,
        expect: BenchExpect::default(),
    }
}

/// Pack `job-<job-id>` with the job's verify chain steps at the destination.
pub fn constructor_job_pack(
    job_id: &str,
    dest: &Path,
    steps: &[(String, String)],
) -> Option<BenchPack> {
    let mut items = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (i, (name, command)) in steps.iter().enumerate() {
        let cmd = command.trim();
        if cmd.is_empty() {
            continue;
        }
        let fallback = format!("step-{}", i + 1);
        let mut id = fit_id(
            "",
            if name.trim().is_empty() {
                fallback.as_str()
            } else {
                name
            },
        );
        if id.is_empty() || !valid_id(&id) {
            id = format!("step-{}", i + 1);
        }
        if !seen.insert(id.clone()) {
            id = format!("{id}-{}", i + 1);
        }
        items.push(item(
            &id,
            &format!("verify: {}", name),
            "Constructor verify chain step (suggested by UH)",
            dest,
            cmd,
            1800,
        ));
    }
    if items.is_empty() {
        return None;
    }
    Some(BenchPack {
        bench_version: 1,
        id: fit_id("job-", job_id),
        title: format!("Constructor job {job_id} verify checks"),
        source: "uh".to_string(),
        items,
    })
}

/// Pack `try-<candidate-slug>` with the plan's test command at the built
/// destination.
pub fn try_pack(candidate_title: &str, dest: &Path, test_command: &str) -> Option<BenchPack> {
    let cmd = test_command.trim();
    if cmd.is_empty() {
        return None;
    }
    Some(BenchPack {
        bench_version: 1,
        id: fit_id("try-", candidate_title),
        title: format!("Try {candidate_title}"),
        source: "uh".to_string(),
        items: vec![item(
            "test",
            "run test command",
            "Built constructor plan test command (suggested by UH)",
            dest,
            cmd,
            1800,
        )],
    })
}

/// Pack `gap-<gap-id>` that re-runs the last failing command stored in a
/// `repeated_failure:*` Gap's meta. Secret-looking or missing commands are
/// skipped.
pub fn gap_pack(gap: &crate::mind::Node) -> Option<BenchPack> {
    if gap.kind != crate::mind::NodeKind::Gap {
        return None;
    }
    let key = gap.key.as_deref().unwrap_or("");
    if !key.starts_with("repeated_failure:") {
        return None;
    }
    let command = gap.meta.get("last_failing_command")?.as_str()?.trim();
    if command.is_empty() || command.contains('\n') || command.contains('\r') {
        return None;
    }
    if command.chars().count() > 2000 || looks_like_secret(command) {
        return None;
    }
    let cwd = gap.meta.get("last_failing_cwd")?.as_str()?.trim();
    if cwd.is_empty() {
        return None;
    }
    let raw_id: String = gap
        .id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    Some(BenchPack {
        bench_version: 1,
        id: fit_id("gap-", &raw_id),
        title: format!("Re-run failing check: {}", gap.title),
        source: "uh".to_string(),
        items: vec![item(
            "repro",
            "re-run last failing command",
            &truncate(&gap.body, 200),
            Path::new(cwd),
            command,
            600,
        )],
    })
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

/// Validate and store a generated pack only when its items and cwds are valid
/// and confined. Empty packs return `Ok(None)` without writing.
pub fn save_generated_pack(
    home: &Path,
    allowed: &AllowedRoots,
    mut pack: BenchPack,
) -> Result<Option<BenchPack>, String> {
    validate_pack_structure(&mut pack)?;
    if pack.items.is_empty() {
        return Ok(None);
    }
    validate_pack_cwds(&pack, allowed)?;
    save_pack_at(home, &pack)?;
    Ok(Some(pack))
}

pub fn save_constructor_job_pack(
    home: &Path,
    allowed: &AllowedRoots,
    job_id: &str,
    dest: &Path,
    steps: &[(String, String)],
) -> Result<Option<BenchPack>, String> {
    let Some(pack) = constructor_job_pack(job_id, dest, steps) else {
        return Ok(None);
    };
    save_generated_pack(home, allowed, pack)
}

pub fn save_try_pack(
    home: &Path,
    allowed: &AllowedRoots,
    candidate_title: &str,
    dest: &Path,
    test_command: &str,
) -> Result<Option<BenchPack>, String> {
    let Some(pack) = try_pack(candidate_title, dest, test_command) else {
        return Ok(None);
    };
    save_generated_pack(home, allowed, pack)
}

/// Scan the Mind for `repeated_failure:*` gaps with stored failing commands and
/// create/refresh their `gap-<id>` packs. Never executes anything.
pub fn refresh_gap_packs(home: &Path, allowed: &AllowedRoots) -> Result<usize, String> {
    let mind_dir = home.join("mind");
    let Ok(mind) = crate::mind::Mind::load_at(&mind_dir) else {
        return Ok(0);
    };
    let mut n = 0usize;
    for node in mind.all_nodes() {
        let Some(pack) = gap_pack(node) else { continue };
        if let Ok(Some(_)) = save_generated_pack(home, allowed, pack) {
            n += 1;
        }
    }
    Ok(n)
}

fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Pack `probation-weekly-<slug>` for a tool currently on probation. Runs the
/// manifest check against the frozen snapshot and a smoke launch; never auto-runs.
pub fn probation_pack(entry: &crate::adopted::RegistryEntry, cwd: &Path) -> Option<BenchPack> {
    if entry.status != "probation" {
        return None;
    }
    let slug = entry.slug.trim();
    if slug.is_empty() {
        return None;
    }
    let id = fit_id("probation-weekly-", slug);
    let check_cmd = format!(
        "uh adopted check-manifest {}",
        shell_single_quote(&entry.install_dir)
    );
    let smoke_cmd = format!("uh adopted smoke {}", shell_single_quote(slug));
    Some(BenchPack {
        bench_version: 1,
        id,
        title: format!("Weekly probation checks for {slug}"),
        source: "uh".to_string(),
        items: vec![
            item(
                "check-manifest",
                "check frozen manifest",
                "Probation weekly: strict uh-tool.json validation",
                cwd,
                &check_cmd,
                300,
            ),
            item(
                "smoke",
                "smoke adopted tool in sandbox",
                "Probation weekly: launch frozen snapshot under sandbox",
                cwd,
                &smoke_cmd,
                300,
            ),
        ],
    })
}

/// Scan the adopted registry for probation tools and create/refresh their
/// `probation-weekly-<slug>` packs. Never executes anything.
pub fn refresh_probation_packs(home: &Path, allowed: &AllowedRoots) -> usize {
    let Some(cwd) = allowed.roots.iter().find(|r| r.is_dir()) else {
        return 0;
    };
    let Ok(entries) = crate::adopted::load_registry_at(home) else {
        return 0;
    };
    let mut n = 0usize;
    for entry in entries {
        let Some(pack) = probation_pack(&entry, cwd) else {
            continue;
        };
        if let Ok(Some(_)) = save_generated_pack(home, allowed, pack) {
            n += 1;
        }
    }
    n
}

/// True if a stored pack id matches a generated prefix (`job-`, `try-`, `gap-`).
pub fn is_generated_source(pack: &BenchPack) -> bool {
    pack.source == "uh"
}

/// Convenience: validate an item's effective class (used by suggestion tests
/// and listings).
pub fn suggestion_class(item: &BenchItem) -> Option<super::risk::RiskClass> {
    effective_class(&item.command, item.risk.as_deref()).ok()
}

/// Expand a generated pack's cwd for tests/diagnostics.
pub fn confined_cwd(pack: &BenchPack, allowed: &AllowedRoots) -> Option<PathBuf> {
    pack.items
        .first()
        .and_then(|i| confine_cwd(&i.cwd, allowed).ok())
}

/// Read a stored pack's raw file path for diagnostics.
pub fn stored_pack_path(home: &Path, id: &str) -> PathBuf {
    home.join("bench").join("packs").join(format!("{id}.json"))
}

/// Remove a stored pack file (no-op if missing).
pub fn remove_stored_pack(home: &Path, id: &str) -> Result<bool, String> {
    let p = stored_pack_path(home, id);
    if p.exists() {
        fs::remove_file(&p).map_err(|e| e.to_string())?;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::{allowed_roots, list_packs_at, load_pack_at};
    use crate::config::BenchConfig;
    use crate::mind::{Mind, NodeKind, NodeStatus, Source};

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf, AllowedRoots) {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let home = base.join("home");
        let harness = home.join(".ultimate-harness");
        let ws = home.join("ws");
        let constructs = home.join("uh-constructs").join("project");
        fs::create_dir_all(&harness).unwrap();
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&constructs).unwrap();
        let roots = allowed_roots(&ws, &BenchConfig::default(), &harness, Some(&home));
        (tmp, home, harness, constructs, roots)
    }

    fn gap_node(id: &str, command: &str, cwd: &str) -> crate::mind::Node {
        let mut meta = serde_json::Map::new();
        meta.insert("last_failing_command".into(), serde_json::json!(command));
        meta.insert("last_failing_cwd".into(), serde_json::json!(cwd));
        crate::mind::Node {
            id: id.into(),
            kind: NodeKind::Gap,
            key: Some("repeated_failure:rust:test:failing".into()),
            title: "Repeated failure: rust test (failing)".into(),
            body: "error: boom".into(),
            tags: vec![],
            source: Source::default(),
            status: NodeStatus::Active,
            demand: 2.0,
            pull: 0.0,
            license: None,
            url: None,
            occurrences: 2,
            sessions: vec![],
            created: String::new(),
            updated: String::new(),
            last_reinforced: String::new(),
            meta,
        }
    }

    #[test]
    fn probation_pack_id_commands_and_source_are_generated() {
        let manifest = crate::adopted::ToolManifest {
            manifest_version: 1,
            name: "pdf-text".into(),
            kind: "mcp_stdio".into(),
            command: "python3".into(),
            args: vec![],
            needs: crate::adopted::ManifestNeeds::default(),
            test_command: "true".into(),
            description: "fixture".into(),
        };
        let entry = crate::adopted::RegistryEntry {
            slug: "pdf-text".into(),
            candidate_id: "n_c".into(),
            gap_ids: vec![],
            status: "probation".into(),
            tree_sha: "sha".into(),
            install_dir: "/tmp/snap pdf".into(),
            manifest,
            network_approved: false,
            started_at: "2026-01-01T00:00:00Z".into(),
            decided_at: String::new(),
            decision_reason: String::new(),
            extended: false,
            evidence: None,
            runtime_prefix: None,
        };
        let pack = probation_pack(&entry, Path::new("/tmp/ws")).expect("pack");
        assert_eq!(pack.id, "probation-weekly-pdf-text");
        assert_eq!(pack.source, "uh");
        assert_eq!(
            pack.items[0].command,
            "uh adopted check-manifest '/tmp/snap pdf'"
        );
        assert_eq!(pack.items[1].command, "uh adopted smoke 'pdf-text'");
        let mut done = entry.clone();
        done.status = "adopted".into();
        assert!(probation_pack(&done, Path::new("/tmp/ws")).is_none());
    }

    #[test]
    fn generators_create_valid_confined_source_uh_packs_and_never_run_anything() {
        let (_tmp, _home, harness, constructs, roots) = setup();
        let sentinel = harness.join("sentinel-must-not-exist");
        // Job pack
        let steps = vec![("test".to_string(), "cargo test".to_string())];
        let pack =
            save_constructor_job_pack(&harness, &roots, "construct-123", &constructs, &steps)
                .unwrap()
                .expect("job pack");
        assert_eq!(pack.source, "uh");
        assert_eq!(pack.id, "job-construct-123");
        assert!(pack.id.starts_with("job-"));
        let stored = load_pack_at(&harness, &pack.id).unwrap();
        assert_eq!(stored.items[0].command, "cargo test");
        assert_eq!(stored.items[0].cwd, constructs.to_string_lossy());
        assert!(confine_cwd(&stored.items[0].cwd, &roots).is_ok());
        assert!(!sentinel.exists());
        // Try pack
        let tryp = save_try_pack(
            &harness,
            &roots,
            "Acme PDF Reader",
            &constructs,
            "cargo test --all",
        )
        .unwrap()
        .expect("try pack");
        assert_eq!(tryp.source, "uh");
        assert_eq!(tryp.id, "try-acme-pdf-reader");
        assert_eq!(
            load_pack_at(&harness, &tryp.id).unwrap().items[0].command,
            "cargo test --all"
        );
        // Gap pack from repeated_failure meta: stored in mind + refreshed.
        let mind_dir = harness.join("mind");
        let mut m = Mind::load_at(&mind_dir).unwrap();
        let gaps = vec![
            gap_node("n_abc", "pytest -q", &constructs.to_string_lossy()),
            gap_node(
                "n_secret",
                "echo ghp_abcdefghijklmnopqrstuvwxyz0123456789",
                &constructs.to_string_lossy(),
            ),
        ];
        for g in &gaps {
            m.upsert_node(g.clone()).unwrap();
        }
        // Also a non-repeated gap is ignored.
        let mut other = gap_node("n_other", "cargo test", &constructs.to_string_lossy());
        other.key = Some("user:other".into());
        m.upsert_node(other).unwrap();
        let count = refresh_gap_packs(&harness, &roots).unwrap();
        // n_abc is offered; n_secret (secret-looking command) and non-repeated gaps are skipped.
        assert_eq!(count, 1);
        let gp = load_pack_at(&harness, "gap-n-abc").unwrap();
        assert_eq!(gp.source, "uh");
        assert_eq!(gp.items[0].command, "pytest -q");
        assert!(confine_cwd(&gp.items[0].cwd, &roots).is_ok());
        assert!(!harness.join("bench/packs/gap-n-secret.json").exists());
        // Secret gap's pack is skipped even if directly constructed.
        assert!(gap_pack(&gaps[1]).is_none());
        // Generated cwd outside roots is not stored.
        let outside = tempfile::tempdir().unwrap();
        let outside_pack = constructor_job_pack(
            "construct-out",
            outside.path(),
            &[("test".into(), "cargo test".into())],
        )
        .unwrap();
        assert!(save_generated_pack(&harness, &roots, outside_pack).is_err());
        assert!(!harness.join("bench/packs/job-construct-out.json").exists());
        // Listing includes generated packs; all source uh.
        let all = list_packs_at(&harness).unwrap();
        assert!(all.iter().filter(|p| p.source == "uh").count() >= 3);
        assert!(!sentinel.exists());
    }
}
