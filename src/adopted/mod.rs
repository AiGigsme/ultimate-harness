//! Adopted tools lifecycle (v0.17): manifest validation, snapshot registry,
//! sandboxed launch, evidence, decisions, and probation/adopt/retire flows.

use crate::config::HarnessPaths;
pub mod evidence;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ManifestNeeds {
    #[serde(default)]
    pub network: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ToolManifest {
    pub manifest_version: u32,
    pub name: String,
    pub kind: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub needs: ManifestNeeds,
    pub test_command: String,
    pub description: String,
}

pub const MANIFEST_FILE: &str = "uh-tool.json";
pub const MANIFEST_PROMPT: &str = "This is an origin (promoted Candidate) plan. The built project MUST contain uh-tool.json at its root in this exact format (no extra fields): {\"manifest_version\":1,\"name\":\"short-name\",\"kind\":\"mcp_stdio|cli\",\"command\":\"node|python3|deno|bun or ./relative/path\",\"args\":[\"dist/server.js\"],\"needs\":{\"network\":false},\"test_command\":\"npm test\",\"description\":\"<=300 chars\"}. Write uh-tool.json at the project root describing how UH launches the result (see the manifest format); the launch must work offline unless a listed need requires network.";

pub fn valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn is_runtime(command: &str) -> bool {
    matches!(command, "node" | "python3" | "deno" | "bun")
}

fn is_forbidden_shell(command: &str) -> bool {
    let base = Path::new(command)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(command)
        .to_ascii_lowercase();
    matches!(base.as_str(), "sh" | "bash" | "zsh" | "env" | "sudo")
}

fn has_parent_escape(path: &str) -> bool {
    Path::new(path).components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    })
}

fn looks_path_like(arg: &str) -> bool {
    !arg.starts_with('-')
        && (arg.contains('/') || arg.starts_with('.') || Path::new(arg).extension().is_some())
}

/// Validate a parsed manifest against a project root. All paths must resolve
/// inside the project; interpreters cannot be invoked with inline code, and
/// shell wrappers are forbidden.
pub fn validate_manifest(manifest: &ToolManifest, project_dir: &Path) -> Result<(), String> {
    if manifest.manifest_version != 1 {
        return Err(format!(
            "unsupported manifest_version {} (only 1 is supported)",
            manifest.manifest_version
        ));
    }
    if !valid_tool_name(&manifest.name) {
        return Err(format!(
            "invalid tool name `{}` (expected [a-z0-9-]{{1,40}})",
            manifest.name
        ));
    }
    if !matches!(manifest.kind.as_str(), "mcp_stdio" | "cli") {
        return Err(format!(
            "invalid kind `{}` (expected mcp_stdio or cli)",
            manifest.kind
        ));
    }
    if manifest.description.trim().is_empty() || manifest.description.chars().count() > 300 {
        return Err("description must be 1..=300 chars".to_string());
    }
    let test_cmd = manifest.test_command.trim();
    if test_cmd.is_empty()
        || test_cmd.contains('\n')
        || test_cmd.contains('\r')
        || test_cmd.chars().count() > 2000
    {
        return Err("test_command must be one non-empty line <= 2000 chars".to_string());
    }
    let project_canon = fs::canonicalize(project_dir)
        .map_err(|e| format!("project dir {}: {e}", project_dir.display()))?;
    let cmd = manifest.command.trim();
    if cmd.is_empty() {
        return Err("command is required".to_string());
    }
    if is_forbidden_shell(cmd) {
        return Err(format!(
            "command `{cmd}` is forbidden (sh/bash/zsh/env/sudo cannot launch adopted tools)"
        ));
    }
    if Path::new(cmd).is_absolute() {
        return Err(
            "command must be a runtime name or relative path inside the project".to_string(),
        );
    }
    if manifest.kind == "cli" {
        if is_runtime(cmd) || has_parent_escape(cmd) {
            return Err("cli kind command must be a relative path inside the project".to_string());
        }
        let target = project_canon.join(cmd);
        let canon = fs::canonicalize(&target)
            .map_err(|e| format!("cli command `{cmd}` does not resolve inside project: {e}"))?;
        if !canon.starts_with(&project_canon) || !canon.is_file() {
            return Err(format!(
                "cli command `{cmd}` must resolve to a file inside the project"
            ));
        }
    } else if !is_runtime(cmd) {
        if has_parent_escape(cmd) {
            return Err(format!("command `{cmd}` escapes the project"));
        }
        let target = project_canon.join(cmd);
        let canon = fs::canonicalize(&target)
            .map_err(|e| format!("command `{cmd}` does not resolve inside project: {e}"))?;
        if !canon.starts_with(&project_canon) || !canon.is_file() {
            return Err(format!(
                "command `{cmd}` must resolve to a file inside the project"
            ));
        }
    }
    for arg in &manifest.args {
        if matches!(arg.as_str(), "-c" | "-e" | "--eval") {
            return Err(format!(
                "arg `{arg}` is forbidden for adopted tool interpreters"
            ));
        }
        if looks_path_like(arg) {
            let raw = Path::new(arg);
            if raw.is_absolute() {
                let canon = fs::canonicalize(raw)
                    .map_err(|e| format!("arg path `{arg}` is invalid: {e}"))?;
                if !canon.starts_with(&project_canon) {
                    return Err(format!("arg path `{arg}` is outside the project"));
                }
            } else {
                if has_parent_escape(arg) {
                    return Err(format!("arg path `{arg}` escapes the project"));
                }
                let joined = project_canon.join(raw);
                if joined.exists() {
                    let canon = fs::canonicalize(&joined)
                        .map_err(|e| format!("arg path `{arg}` is invalid: {e}"))?;
                    if !canon.starts_with(&project_canon) {
                        return Err(format!("arg path `{arg}` is outside the project"));
                    }
                } else if arg.contains('/') || arg.starts_with('.') {
                    return Err(format!(
                        "arg path `{arg}` does not exist inside the project"
                    ));
                }
            }
        }
    }
    Ok(())
}

pub fn parse_manifest(text: &str, project_dir: &Path) -> Result<ToolManifest, String> {
    let manifest: ToolManifest =
        serde_json::from_str(text).map_err(|e| format!("invalid {MANIFEST_FILE}: {e}"))?;
    validate_manifest(&manifest, project_dir)?;
    Ok(manifest)
}

pub fn load_manifest(project_dir: &Path) -> Result<ToolManifest, String> {
    let path = project_dir.join(MANIFEST_FILE);
    let text = fs::read_to_string(&path)
        .map_err(|e| format!("{MANIFEST_FILE} not found at {}: {e}", path.display()))?;
    parse_manifest(&text, project_dir)
}

#[derive(Clone, Debug, Default)]
pub struct StartOptions {
    pub approve_entry: bool,
    pub approve_network: bool,
    pub sandbox_mode: Option<crate::sandbox::SandboxMode>,
}

pub fn fit_probation_pack_id(prefix: &str, slug: &str) -> String {
    let mut s = format!("{prefix}{slug}");
    if s.len() > 48 {
        s.truncate(48);
        while s.ends_with('-') {
            s.pop();
        }
    }
    s
}

fn prompt_yes(question: &str) -> bool {
    use std::io::{IsTerminal, Write};
    if !std::io::stdin().is_terminal() {
        return false;
    }
    print!("{question} [y/N] ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

pub(crate) fn remove_snapshot_dir(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            let _ = fs::set_permissions(&d, fs::Permissions::from_mode(0o755));
            if let Ok(rd) = fs::read_dir(&d) {
                for e in rd.flatten() {
                    let p = e.path();
                    if let Ok(md) = fs::symlink_metadata(&p) {
                        if md.is_dir() && !md.file_type().is_symlink() {
                            stack.push(p);
                        }
                    }
                }
            }
        }
    }
    let _ = fs::remove_dir_all(dir);
}

fn rollback_probation_start(home: &Path, slug: &str, install_dir: &Path) {
    let _ = with_registry_lock(home, |reg| {
        reg.retain(|e| e.slug != slug);
        Ok(())
    });
    remove_snapshot_dir(install_dir);
}

/// Start probation for a built, promoted Proposed Candidate (life-4).
/// Validates preconditions in code, snapshots the built project, runs the
/// generated `probation-entry-<slug>` bench pack with explicit approvals, and
/// only on success flips the candidate to Probation and marks addressed Gaps
/// satisfied_by it. Rolls back the registry/snapshot on entry failure.
pub fn start_probation_at(
    home: &Path,
    workspace_root: &Path,
    candidate_id: &str,
    opts: &StartOptions,
) -> Result<serde_json::Value, String> {
    use crate::mind::{EdgeKind, EdgeStatus, Mind, NodeKind, NodeStatus};
    let mind_dir = home.join("mind");
    let m = Mind::load_at(&mind_dir).map_err(|e| format!("mind: {e}"))?;
    let cand = m
        .get(candidate_id)
        .or_else(|| m.find_by_key(NodeKind::Candidate, candidate_id))
        .cloned()
        .ok_or_else(|| format!("candidate not found: {candidate_id}"))?;
    if cand.kind != NodeKind::Candidate {
        return Err(format!("node {} is not a Candidate", cand.id));
    }
    if cand.status != NodeStatus::Proposed {
        return Err(format!(
            "candidate {} status is {}; start probation requires Proposed",
            cand.id,
            cand.status.label()
        ));
    }
    let build_eligible = cand.meta.get("build_eligible").and_then(|v| v.as_bool()) == Some(true);
    let archived = cand.meta.get("archived").and_then(|v| v.as_bool()) == Some(true);
    if !build_eligible {
        return Err(format!(
            "candidate {} is not build_eligible; refusing start probation",
            cand.id
        ));
    }
    if archived {
        return Err(format!(
            "candidate {} is archived; refusing start probation",
            cand.id
        ));
    }
    let promo = cand.meta.get("promotion").and_then(|v| v.as_object());
    let promo_status = promo
        .and_then(|o| o.get("status"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if promo_status != "built" {
        return Err(format!(
            "candidate {} promotion status is `{}`; start probation requires built",
            cand.id,
            if promo_status.is_empty() {
                "missing"
            } else {
                promo_status
            }
        ));
    }
    let dest_str = promo
        .and_then(|o| o.get("dest"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("promotion destination missing for candidate {}", cand.id))?;
    let dest = PathBuf::from(dest_str);
    if !dest.is_dir() {
        return Err(format!(
            "promoted destination does not exist: {}",
            dest.display()
        ));
    }
    let expected_head = promo
        .and_then(|o| o.get("verified_by"))
        .and_then(|v| v.get("head_commit"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            promo
                .and_then(|o| o.get("head_commit"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    if let Some(expected) = expected_head {
        let current = crate::tasks::git(&dest, &["rev-parse", "HEAD"])
            .map_err(|e| format!("cannot read destination HEAD: {e}"))?
            .trim()
            .to_string();
        if current != expected {
            return Err(format!(
                "destination changed since it was verified (expected HEAD {expected}, got {current}); re-run `uh mind promotion verify {}`",
                cand.id
            ));
        }
    }
    let manifest = load_manifest(&dest)?;
    let slug = manifest.name.clone();
    if manifest.needs.network && !opts.approve_network {
        return Err(format!(
            "manifest for tool `{slug}` requires network approval; network access needs explicit approval at probation start (--approve-network)"
        ));
    }
    let mut gap_ids: Vec<String> = Vec::new();
    for e in m.all_edges() {
        if e.kind != EdgeKind::Addresses || e.status == EdgeStatus::Decayed || e.from != cand.id {
            continue;
        }
        if let Some(g) = m.get(&e.to) {
            if g.kind == NodeKind::Gap
                && g.status != NodeStatus::Archived
                && !gap_ids.contains(&g.id)
            {
                gap_ids.push(g.id.clone());
            }
        }
    }
    if load_registry_at(home)?
        .iter()
        .any(|e| e.slug == slug && matches!(e.status.as_str(), "probation" | "adopted"))
    {
        return Err(format!("adopted tool `{slug}` is already active"));
    }
    let paths = HarnessPaths::new(workspace_root);
    let trusted = crate::config::is_trusted_at(home, &paths.root);
    let (cfg, _) = paths.load_config().effective_for_trust(trusted);
    // Generate + save the entry bench pack.
    let pack_id = fit_probation_pack_id("probation-entry-", &slug);
    let dest_s = dest.to_string_lossy().to_string();
    let pack = crate::bench::BenchPack {
        bench_version: 1,
        id: pack_id.clone(),
        title: format!("Probation entry checks for {slug}"),
        source: "uh".to_string(),
        items: vec![
            crate::bench::BenchItem {
                id: "test-command".to_string(),
                title: "manifest test command".to_string(),
                why: "uh-tool.json test_command must pass in the built project".to_string(),
                cwd: dest_s.clone(),
                command: manifest.test_command.clone(),
                risk: None,
                timeout_secs: 1800,
                expect: crate::bench::BenchExpect::default(),
            },
            crate::bench::BenchItem {
                id: "check-manifest".to_string(),
                title: "check uh-tool.json".to_string(),
                why: "Strict manifest validation (paths/runtime/no shell)".to_string(),
                cwd: dest_s.clone(),
                command: "uh adopted check-manifest .".to_string(),
                risk: None,
                timeout_secs: 300,
                expect: crate::bench::BenchExpect::default(),
            },
            crate::bench::BenchItem {
                id: "smoke".to_string(),
                title: "smoke adopted server".to_string(),
                why: "Launch fresh frozen snapshot under sandbox (MCP initialize/tools/list or cli --help)".to_string(),
                cwd: dest_s,
                command: format!("uh adopted smoke {slug}"),
                risk: None,
                timeout_secs: 300,
                expect: crate::bench::BenchExpect::default(),
            },
        ],
    };
    let mut pack_check = pack.clone();
    crate::bench::validate_pack_structure(&mut pack_check)?;
    crate::bench::save_pack_at(home, &pack)?;
    // Fresh frozen snapshot + provisional registry entry so smoke can launch it.
    let snapshot = install_snapshot_at(home, &slug, &dest)?;
    let started_at = crate::util::utc_now_iso();
    let network_approved = manifest.needs.network && opts.approve_network;
    let runtime_prefix = if is_runtime_command(manifest.command.trim()) {
        let cmd = manifest.command.trim();
        let res = resolve_runtime(cmd)
            .map_err(|e| format!("cannot resolve runtime `{cmd}` while starting probation: {e}"))?;
        res.prefix.map(|p| p.to_string_lossy().to_string())
    } else {
        None
    };
    let entry = RegistryEntry {
        slug: slug.clone(),
        candidate_id: cand.id.clone(),
        gap_ids: gap_ids.clone(),
        status: "probation".to_string(),
        tree_sha: snapshot.tree_sha.clone(),
        install_dir: snapshot.install_dir.to_string_lossy().to_string(),
        manifest: manifest.clone(),
        network_approved,
        started_at: started_at.clone(),
        decided_at: String::new(),
        decision_reason: String::new(),
        extended: false,
        evidence: None,
        runtime_prefix,
    };
    if let Err(e) = with_registry_lock(home, |reg| {
        reg.retain(|x| x.slug != slug || x.status == "retired");
        reg.push(entry.clone());
        Ok(())
    }) {
        rollback_probation_start(home, &slug, &snapshot.install_dir);
        return Err(e);
    }
    // Run entry bench pack.
    let mut bench_cfg = cfg.bench.clone();
    bench_cfg.enabled = true;
    bench_cfg.auto_repair = false;
    let sandbox = match crate::sandbox::ResolvedSandbox::resolve(
        &cfg.sandbox,
        opts.sandbox_mode,
        None,
        &paths.root,
    ) {
        Ok(s) => s,
        Err(e) => {
            rollback_probation_start(home, &slug, &snapshot.install_dir);
            return Err(e);
        }
    };
    let requested = opts.sandbox_mode.unwrap_or(cfg.sandbox.mode);
    let mut run_opts =
        crate::bench::run::RunOptions::new(&paths.root, &bench_cfg, sandbox, requested);
    run_opts.home = home.to_path_buf();
    run_opts.user_home = std::env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .map(PathBuf::from);
    let mut approvals: crate::bench::run::Approvals = std::collections::BTreeMap::new();
    if opts.approve_entry
        || prompt_yes(&format!(
            "Approve and run probation entry bench pack `{pack_id}` for tool `{slug}`?"
        ))
    {
        for it in &pack.items {
            if let Ok(class) = crate::bench::risk::effective_class(&it.command, it.risk.as_deref())
            {
                approvals.insert(it.id.clone(), vec![class]);
            }
        }
    }
    let run_id = match crate::bench::run::run_items(&pack, &[], &approvals, run_opts) {
        Ok(handle) => {
            let rid = handle.run_id.clone();
            match handle.wait() {
                Ok(run) => {
                    if run.status != "passed" {
                        let failed: Vec<String> = run
                            .items
                            .iter()
                            .filter(|i| i.status != "passed")
                            .map(|i| format!("{}: {} ({})", i.id, i.status, i.reasons.join("; ")))
                            .collect();
                        rollback_probation_start(home, &slug, &snapshot.install_dir);
                        return Err(format!(
                            "entry bench failed (run {rid}): {}",
                            failed.join("; ")
                        ));
                    }
                    rid
                }
                Err(e) => {
                    rollback_probation_start(home, &slug, &snapshot.install_dir);
                    return Err(format!("entry bench failed: {e}"));
                }
            }
        }
        Err(e) => {
            rollback_probation_start(home, &slug, &snapshot.install_dir);
            return Err(format!("entry bench failed: {e}"));
        }
    };
    // Flip candidate to Probation, mark probation meta, gaps satisfied_by.
    let sessions_window = cfg.mind.promotion.probation_sessions;
    let mind_res = crate::mind::with_mind_lock(&mind_dir, |mind| {
        let mut c = mind
            .get(&cand.id)
            .cloned()
            .ok_or_else(|| format!("candidate disappeared: {}", cand.id))?;
        c.status = NodeStatus::Probation;
        c.meta.insert(
            "probation".to_string(),
            serde_json::json!({
                "slug": slug,
                "started_at": started_at,
                "sessions_window": sessions_window,
                "entry_run_id": run_id,
            }),
        );
        mind.upsert_node(c)?;
        for gid in &gap_ids {
            if let Some(mut g) = mind.get(gid).cloned() {
                g.meta
                    .insert("satisfied_by".to_string(), serde_json::json!(cand.id));
                mind.upsert_node(g)?;
            }
        }
        Ok(())
    });
    if let Err(e) = mind_res {
        rollback_probation_start(home, &slug, &snapshot.install_dir);
        return Err(e);
    }
    log_adopted_event(
        &paths,
        serde_json::json!({
            "type": "PROBATION_STARTED",
            "candidate_id": cand.id,
            "slug": slug,
            "started_at": started_at,
            "entry_run_id": run_id,
            "gap_ids": gap_ids,
        }),
    );
    Ok(serde_json::json!({
        "ok": true,
        "candidate_id": cand.id,
        "slug": slug,
        "status": "probation",
        "tree_sha": snapshot.tree_sha,
        "install_dir": snapshot.install_dir.to_string_lossy(),
        "scratch_dir": snapshot.scratch_dir.to_string_lossy(),
        "entry_run_id": run_id,
        "entry_pack": pack_id,
        "network_approved": network_approved,
        "started_at": started_at,
        "gap_ids": gap_ids,
    }))
}

pub fn cli_start(args: &[String]) -> i32 {
    let mut json_out = false;
    let mut workspace: Option<String> = None;
    let mut candidate: Option<String> = None;
    let mut approve_entry = false;
    let mut approve_network = false;
    let mut sandbox_mode: Option<crate::sandbox::SandboxMode> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                println!(
                    "USAGE: uh adopted start <candidate-id> [--approve-entry|--yes] [--approve-network] [--sandbox MODE] [--json] [--workspace PATH]\\n\\nStart probation for a built, promoted Proposed Candidate: validates preconditions + uh-tool.json, snapshots the built project, runs the generated probation-entry-<slug> bench pack (interactive prompt or --approve-entry; network needs separate --approve-network), then marks the candidate Probation and its Gaps satisfied."
                );
                return 0;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            "--approve-entry" | "--yes" | "-y" => {
                approve_entry = true;
                i += 1;
            }
            "--approve-network" => {
                approve_network = true;
                i += 1;
            }
            "--workspace" | "-C" => {
                if i + 1 >= args.len() {
                    crate::ui::err("--workspace requires a value");
                    return 2;
                }
                workspace = Some(args[i + 1].clone());
                i += 2;
            }
            "--sandbox" => {
                if i + 1 >= args.len() {
                    crate::ui::err("--sandbox requires a value");
                    return 2;
                }
                match crate::sandbox::SandboxMode::parse(&args[i + 1]) {
                    Ok(m) => sandbox_mode = Some(m),
                    Err(e) => {
                        crate::ui::err(&e);
                        return 2;
                    }
                }
                i += 2;
            }
            a if a.starts_with('-') => {
                crate::ui::err(&format!("unknown option `{a}`"));
                return 2;
            }
            other => {
                if candidate.is_none() {
                    candidate = Some(other.to_string());
                }
                i += 1;
            }
        }
    }
    let Some(candidate) = candidate else {
        crate::ui::err("usage: uh adopted start <candidate-id>");
        return 2;
    };
    let root = match crate::util::workspace_root(workspace.as_deref()) {
        Ok(r) => r,
        Err(e) => {
            crate::ui::err(&e);
            return 1;
        }
    };
    if !approve_network
        && std::io::IsTerminal::is_terminal(&std::io::stdin())
        && prompt_yes(
            "If the tool manifest requires network access, approve it for this adopted tool?",
        )
    {
        approve_network = true;
    }
    let opts = StartOptions {
        approve_entry,
        approve_network,
        sandbox_mode,
    };
    let home = crate::util::harness_home();
    match start_probation_at(&home, &root, &candidate, &opts) {
        Ok(v) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".into())
                );
            } else {
                crate::ui::ok(&format!(
                    "Started probation for `{}` (candidate {}); entry run {}; snapshot {}",
                    v["slug"].as_str().unwrap_or(""),
                    v["candidate_id"].as_str().unwrap_or(""),
                    v["entry_run_id"].as_str().unwrap_or(""),
                    v["install_dir"].as_str().unwrap_or("")
                ));
            }
            0
        }
        Err(e) => {
            crate::ui::err(&e);
            1
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Adopt,
    Retire,
    Extend,
    Wait,
}

impl Decision {
    pub fn label(self) -> &'static str {
        match self {
            Decision::Adopt => "adopt",
            Decision::Retire => "retire",
            Decision::Extend => "extend",
            Decision::Wait => "wait",
        }
    }
}

/// Pure lifecycle decision function (v0.17 life-6). Rules are evaluated in
/// the documented order: safety retires first, then adopt, then extend, then
/// retire on an expired extension window, otherwise wait.
pub fn decide(
    e: &evidence::Evidence,
    cfg: &crate::config::LifecycleConfig,
    extended: bool,
    now_ms: u128,
    started_ms: u128,
) -> (Decision, Vec<String>) {
    let days = now_ms.saturating_sub(started_ms) as f64 / 86_400_000.0;
    let min_calls = cfg.min_calls as u64;
    // 1. Retire (safe direction).
    let mut retire_reasons: Vec<String> = Vec::new();
    if e.bench_failed_streak >= 2 {
        retire_reasons.push("latest probation bench failed twice in a row".to_string());
    }
    if e.calls >= min_calls && e.success_rate() < cfg.retire_success {
        retire_reasons.push(format!(
            "success rate {:.2} below retire threshold {:.2} with {} calls",
            e.success_rate(),
            cfg.retire_success,
            e.calls
        ));
    }
    if days >= cfg.max_days as f64 && e.calls == 0 {
        retire_reasons.push(format!(
            "unused for {:.1} days (max {})",
            days, cfg.max_days
        ));
    }
    if e.adopted_tamper {
        retire_reasons.push("adopted_tamper occurred".to_string());
    }
    if !retire_reasons.is_empty() {
        return (Decision::Retire, retire_reasons);
    }
    // 2. Adopt.
    let enough_use = e.sessions_called >= cfg.probation_sessions as u64
        || (e.calls >= min_calls.saturating_mul(2));
    let success_ok = e.calls > 0 && e.success_rate() >= cfg.adopt_success;
    let recurrences_ok = e.recurrences <= cfg.max_recurrences as u64;
    let bench_ok = e.last_bench.passed && !e.last_bench.run_id.is_empty();
    if enough_use && success_ok && recurrences_ok && bench_ok {
        return (
            Decision::Adopt,
            vec![
                format!(
                    "sessions_called={} (need {}) or calls={} (need {})",
                    e.sessions_called,
                    cfg.probation_sessions,
                    e.calls,
                    min_calls.saturating_mul(2)
                ),
                format!(
                    "success rate {:.2} >= {:.2}",
                    e.success_rate(),
                    cfg.adopt_success
                ),
                format!("recurrences {} <= {}", e.recurrences, cfg.max_recurrences),
                format!("latest probation bench passed ({})", e.last_bench.run_id),
            ],
        );
    }
    // 3/4. Window checks.
    let window_over = e.sessions_available >= (cfg.probation_sessions as u64).saturating_mul(2)
        || days >= cfg.max_days as f64;
    if window_over && !extended {
        return (
            Decision::Extend,
            vec![format!(
                "probation window over (sessions_available={}, days={:.1}); extending once",
                e.sessions_available, days
            )],
        );
    }
    if window_over && extended {
        return (
            Decision::Retire,
            vec![format!(
                "probation window over after extension (sessions_available={}, days={:.1})",
                e.sessions_available, days
            )],
        );
    }
    (
        Decision::Wait,
        vec![format!(
            "waiting: calls={} ok={} sessions_called={} sessions_available={} recurrences={} bench_passed={}",
            e.calls,
            e.ok,
            e.sessions_called,
            e.sessions_available,
            e.recurrences,
            e.last_bench.passed
        )],
    )
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DecisionReport {
    pub ok: bool,
    pub slug: String,
    pub status: String,
    pub decision: Decision,
    pub reasons: Vec<String>,
    pub applied: bool,
    pub needs_click: bool,
    #[serde(default)]
    pub evidence: evidence::Evidence,
}

fn iso_from_ms(ms: u128) -> String {
    crate::util::iso_from_secs((ms / 1000) as u64)
}

fn entry_started_ms(entry: &RegistryEntry) -> u128 {
    crate::mind::parse_iso_secs(&entry.started_at).unwrap_or(0) as u128 * 1000
}

fn load_lifecycle_cfg(home: &Path, workspace: &Path) -> crate::config::Config {
    let paths = HarnessPaths::new(workspace);
    let trusted = crate::config::is_trusted_at(home, &paths.root);
    paths.load_config().effective_for_trust(trusted).0
}

/// Preview decision from the stored evidence summary; never writes.
pub fn preview_decision_at(
    home: &Path,
    workspace_root: &Path,
    slug: &str,
    now_ms: u128,
) -> Result<DecisionReport, String> {
    let entries = load_registry_at(home)?;
    let entry = entries
        .into_iter()
        .find(|e| e.slug == slug)
        .ok_or_else(|| format!("adopted tool not found: {slug}"))?;
    let cfg = load_lifecycle_cfg(home, workspace_root);
    let _ = evidence::collect_evidence_at(home, workspace_root, slug)?;
    let entry = load_registry_at(home)?
        .into_iter()
        .find(|e| e.slug == slug)
        .unwrap_or(entry);
    let ev = entry.evidence.clone().unwrap_or_default();
    let (decision, reasons) = decide(
        &ev,
        &cfg.lifecycle,
        entry.extended,
        now_ms,
        entry_started_ms(&entry),
    );
    let auto = cfg.mind.promotion.auto_promote && !entry.manifest.needs.network;
    Ok(DecisionReport {
        ok: true,
        slug: entry.slug.clone(),
        status: entry.status.clone(),
        decision,
        reasons,
        applied: false,
        needs_click: decision == Decision::Adopt && !auto,
        evidence: ev,
    })
}

/// Explicit user click: adopt a probation tool now.
pub fn adopt_at(
    home: &Path,
    workspace_root: &Path,
    slug: &str,
    now_ms: u128,
) -> Result<DecisionReport, String> {
    let entries = load_registry_at(home)?;
    let entry = entries
        .into_iter()
        .find(|e| e.slug == slug)
        .ok_or_else(|| format!("adopted tool not found: {slug}"))?;
    if entry.status == "retired" {
        return Err(format!(
            "adopted tool `{slug}` is retired and cannot be adopted"
        ));
    }
    let reason = "user approved adopt".to_string();
    apply_adopt_at(home, workspace_root, slug, &reason, now_ms)?;
    let ev = entry.evidence.clone().unwrap_or_default();
    let reasons = vec![reason];
    Ok(DecisionReport {
        ok: true,
        slug: slug.to_string(),
        status: "adopted".to_string(),
        decision: Decision::Adopt,
        reasons,
        applied: true,
        needs_click: false,
        evidence: ev,
    })
}

pub fn apply_adopt_at(
    home: &Path,
    workspace_root: &Path,
    slug: &str,
    reason: &str,
    now_ms: u128,
) -> Result<(), String> {
    let now = iso_from_ms(now_ms);
    let entry = load_registry_at(home)?
        .into_iter()
        .find(|e| e.slug == slug)
        .ok_or_else(|| format!("adopted tool not found: {slug}"))?;
    if entry.status == "retired" {
        return Err(format!("adopted tool `{slug}` is retired"));
    }
    if entry.status != "adopted" {
        with_registry_lock(home, |reg| {
            if let Some(e) = reg.iter_mut().find(|e| e.slug == slug) {
                e.status = "adopted".to_string();
                e.decided_at = now.clone();
                e.decision_reason = reason.to_string();
            }
            Ok(())
        })?;
    }
    let paths = HarnessPaths::new(workspace_root);
    let mind_dir = home.join("mind");
    crate::mind::with_mind_lock(&mind_dir, |m| {
        use crate::mind::{
            Edge, EdgeKind, EdgeOrigin, EdgeStatus, Node, NodeKind, NodeStatus, Origin, Source,
        };
        if let Some(mut cand) = m.get(&entry.candidate_id).cloned() {
            cand.status = NodeStatus::Adopted;
            m.upsert_node(cand)?;
        }
        let mut gap_ids = entry.gap_ids.clone();
        for e in m.all_edges() {
            if e.kind == EdgeKind::Addresses
                && e.from == entry.candidate_id
                && e.status != EdgeStatus::Decayed
            {
                if let Some(g) = m.get(&e.to) {
                    if g.kind == NodeKind::Gap && !gap_ids.contains(&g.id) {
                        gap_ids.push(g.id.clone());
                    }
                }
            }
        }
        let cap_id = format!("cap:adopted:{}", entry.slug);
        let mut cap_node = Node {
            id: cap_id.clone(),
            kind: NodeKind::Capability,
            key: Some(cap_id.clone()),
            title: format!("adopted_{}", entry.slug),
            body: entry.manifest.description.clone(),
            tags: vec!["adopted".to_string()],
            source: Source {
                origin: Origin::Sync,
                reference: None,
            },
            status: NodeStatus::Active,
            demand: 0.0,
            pull: 0.0,
            license: None,
            url: None,
            occurrences: 1,
            sessions: vec![],
            created: now.clone(),
            updated: now.clone(),
            last_reinforced: now.clone(),
            meta: serde_json::Map::new(),
        };
        cap_node
            .meta
            .insert("slug".to_string(), serde_json::json!(entry.slug));
        cap_node
            .meta
            .insert("supersedes".to_string(), serde_json::json!(gap_ids));
        m.upsert_node(cap_node)?;
        for gid in &gap_ids {
            if let Some(mut g) = m.get(gid).cloned() {
                g.status = NodeStatus::Archived;
                g.meta.insert(
                    "resolved_by".to_string(),
                    serde_json::json!(entry.candidate_id),
                );
                g.updated = now.clone();
                m.upsert_node(g)?;
            }
            let mut sup = Edge {
                id: String::new(),
                from: cap_id.clone(),
                to: gid.clone(),
                kind: EdgeKind::Supersedes,
                confidence: 1.0,
                origin: EdgeOrigin::Observed,
                status: EdgeStatus::Confirmed,
                created: now.clone(),
                last_reinforced: now.clone(),
                meta: serde_json::Map::new(),
            };
            sup.id = String::new();
            m.upsert_edge(sup)?;
        }
        Ok(())
    })?;
    log_adopted_event(
        &paths,
        serde_json::json!({
            "type": "ADOPTED",
            "slug": slug,
            "candidate_id": entry.candidate_id,
            "reason": reason,
            "capability_id": format!("cap:adopted:{}", slug),
            "at": now,
        }),
    );
    Ok(())
}

pub fn apply_retire_at(
    home: &Path,
    workspace_root: &Path,
    slug: &str,
    reason: &str,
    now_ms: u128,
) -> Result<(), String> {
    let now = iso_from_ms(now_ms);
    let entry = load_registry_at(home)?
        .into_iter()
        .find(|e| e.slug == slug)
        .ok_or_else(|| format!("adopted tool not found: {slug}"))?;
    if entry.status == "retired" {
        return Err(format!("adopted tool `{slug}` is already retired"));
    }
    let paths = HarnessPaths::new(workspace_root);
    // Move snapshot to adopted/_retired/<slug>-<ts>/ (kept for purge/doctor).
    let mut moved_to = entry.install_dir.clone();
    let old_dir = PathBuf::from(&entry.install_dir);
    if old_dir.is_dir() {
        let retired_root = adopted_dir_at(home).join("_retired");
        private_dir(&retired_root)?;
        let ts: String = now.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        let mut target = retired_root.join(format!("{}-{}", slug, ts));
        let mut n = 1;
        while target.exists() {
            target = retired_root.join(format!("{}-{}-{}", slug, ts, n));
            n += 1;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&retired_root, fs::Permissions::from_mode(0o700));
            // A frozen snapshot is 0555; on macOS renaming a read-only directory
            // across parents returns EACCES, so make the snapshot root writable
            // before moving it into _retired (retired snapshots are not launchable).
            if let Ok(md) = fs::metadata(&old_dir) {
                if md.is_dir() {
                    let _ = fs::set_permissions(&old_dir, fs::Permissions::from_mode(0o755));
                }
            }
        }
        fs::rename(&old_dir, &target)
            .map_err(|e| format!("move retired snapshot {}: {e}", old_dir.display()))?;
        moved_to = target.to_string_lossy().to_string();
    }
    with_registry_lock(home, |reg| {
        if let Some(e) = reg.iter_mut().find(|e| e.slug == slug) {
            e.status = "retired".to_string();
            e.decided_at = now.clone();
            e.decision_reason = reason.to_string();
            e.install_dir = moved_to.clone();
        }
        Ok(())
    })?;
    let mut display_name = entry.manifest.name.clone();
    let mind_dir = home.join("mind");
    crate::mind::with_mind_lock(&mind_dir, |m| {
        use crate::mind::NodeStatus;
        if let Some(mut cand) = m.get(&entry.candidate_id).cloned() {
            if !cand.title.trim().is_empty() {
                display_name = cand.title.clone();
            }
            cand.status = NodeStatus::Retired;
            cand.meta.insert(
                "retired".to_string(),
                serde_json::json!({"at": now, "reason": reason}),
            );
            m.upsert_node(cand)?;
        }
        let mut gap_ids = entry.gap_ids.clone();
        for e in m.all_edges() {
            if e.kind == crate::mind::EdgeKind::Addresses
                && e.from == entry.candidate_id
                && !gap_ids.contains(&e.to)
            {
                gap_ids.push(e.to.clone());
            }
        }
        for gid in &gap_ids {
            if let Some(mut g) = m.get(gid).cloned() {
                g.meta.remove("satisfied_by");
                g.demand += 1.0;
                g.occurrences = g.occurrences.saturating_add(1);
                g.body = format!("previous solution {} was retired: {}", display_name, reason);
                g.updated = now.clone();
                g.last_reinforced = now.clone();
                m.upsert_node(g)?;
            }
        }
        Ok(())
    })?;
    log_adopted_event(
        &paths,
        serde_json::json!({
            "type": "RETIRED",
            "slug": slug,
            "candidate_id": entry.candidate_id,
            "reason": reason,
            "at": now,
            "moved_to": moved_to,
        }),
    );
    Ok(())
}

pub fn apply_extend_at(
    home: &Path,
    workspace_root: &Path,
    slug: &str,
    now_ms: u128,
) -> Result<(), String> {
    let now = iso_from_ms(now_ms);
    let entry = load_registry_at(home)?
        .into_iter()
        .find(|e| e.slug == slug)
        .ok_or_else(|| format!("adopted tool not found: {slug}"))?;
    with_registry_lock(home, |reg| {
        if let Some(e) = reg.iter_mut().find(|e| e.slug == slug) {
            e.extended = true;
            e.started_at = now.clone();
        }
        Ok(())
    })?;
    let mind_dir = home.join("mind");
    crate::mind::with_mind_lock(&mind_dir, |m| {
        if let Some(mut cand) = m.get(&entry.candidate_id).cloned() {
            let mut pm = cand
                .meta
                .get("probation")
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            pm.insert("extended".to_string(), serde_json::json!(true));
            pm.insert("started_at".to_string(), serde_json::json!(now));
            cand.meta
                .insert("probation".to_string(), serde_json::Value::Object(pm));
            m.upsert_node(cand)?;
        }
        Ok(())
    })?;
    log_adopted_event(
        &HarnessPaths::new(workspace_root),
        serde_json::json!({"type": "PROBATION_EXTENDED", "slug": slug, "at": now}),
    );
    Ok(())
}

/// Collect evidence, run the pure decision, and apply automatic branches:
/// Retire and Extend always auto-apply; Adopt requires a user click unless
/// promotion.auto_promote is true and the manifest needs no network.
pub fn evaluate_at(
    home: &Path,
    workspace_root: &Path,
    slug: &str,
    now_ms: u128,
) -> Result<DecisionReport, String> {
    let ev = evidence::collect_evidence_at(home, workspace_root, slug)?;
    let entries = load_registry_at(home)?;
    let entry = entries
        .into_iter()
        .find(|e| e.slug == slug)
        .ok_or_else(|| format!("adopted tool not found: {slug}"))?;
    let cfg = load_lifecycle_cfg(home, workspace_root);
    let (decision, reasons) = decide(
        &ev,
        &cfg.lifecycle,
        entry.extended,
        now_ms,
        entry_started_ms(&entry),
    );
    let mut applied = false;
    let mut needs_click = false;
    match decision {
        Decision::Retire => {
            let reason = reasons.join("; ");
            apply_retire_at(home, workspace_root, slug, &reason, now_ms)?;
            applied = true;
        }
        Decision::Extend => {
            apply_extend_at(home, workspace_root, slug, now_ms)?;
            applied = true;
        }
        Decision::Adopt => {
            let auto = cfg.mind.promotion.auto_promote && !entry.manifest.needs.network;
            if auto {
                let reason = format!("auto_promote: {}", reasons.join("; "));
                apply_adopt_at(home, workspace_root, slug, &reason, now_ms)?;
                applied = true;
            } else {
                needs_click = true;
            }
        }
        Decision::Wait => {}
    }
    let status = load_registry_at(home)?
        .into_iter()
        .find(|e| e.slug == slug)
        .map(|e| e.status)
        .unwrap_or_else(|| entry.status.clone());
    Ok(DecisionReport {
        ok: true,
        slug: slug.to_string(),
        status,
        decision,
        reasons,
        applied,
        needs_click,
        evidence: ev,
    })
}

/// Apply automatic decisions for all active entries in a workspace.
pub fn auto_apply_all_at(home: &Path, workspace_root: &Path, now_ms: u128) {
    let Ok(entries) = load_registry_at(home) else {
        return;
    };
    for e in entries
        .into_iter()
        .filter(|e| matches!(e.status.as_str(), "probation" | "adopted"))
    {
        let _ = evaluate_at(home, workspace_root, &e.slug, now_ms);
    }
}

pub fn cli_list(args: &[String]) -> i32 {
    let json_out = args.iter().any(|a| a == "--json");
    let home = crate::util::harness_home();
    match load_registry_at(&home) {
        Ok(entries) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &serde_json::json!({"ok": true, "tools": entries, "count": entries.len()})
                    )
                    .unwrap_or_else(|_| "{}".into())
                );
            } else if entries.is_empty() {
                println!("No adopted tools registered.");
            } else {
                for e in &entries {
                    println!(
                        "- {} [{}] candidate {} · {} gap(s) · sha {} · {}",
                        e.slug,
                        e.status,
                        e.candidate_id,
                        e.gap_ids.len(),
                        &e.tree_sha[..e.tree_sha.len().min(12)],
                        e.install_dir
                    );
                }
            }
            0
        }
        Err(e) => {
            crate::ui::err(&e);
            1
        }
    }
}

pub fn cli_show(args: &[String]) -> i32 {
    let json_out = args.iter().any(|a| a == "--json");
    let slug = args.iter().find(|a| !a.starts_with('-')).cloned();
    let Some(slug) = slug else {
        crate::ui::err("usage: uh adopted show <slug> [--json]");
        return 2;
    };
    let home = crate::util::harness_home();
    match load_registry_at(&home) {
        Ok(entries) => match entries.into_iter().find(|e| e.slug == slug) {
            Some(e) => {
                if json_out {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({"ok": true, "tool": e}))
                            .unwrap_or_else(|_| "{}".into())
                    );
                } else {
                    println!("adopted tool `{}`", e.slug);
                    crate::ui::key_value("status", &e.status);
                    crate::ui::key_value("candidate", &e.candidate_id);
                    crate::ui::key_value("install_dir", &e.install_dir);
                    crate::ui::key_value("tree_sha", &e.tree_sha);
                    crate::ui::key_value("network_approved", &e.network_approved.to_string());
                    crate::ui::key_value("started_at", &e.started_at);
                    crate::ui::key_value("decided_at", &e.decided_at);
                    crate::ui::key_value("decision_reason", &e.decision_reason);
                    crate::ui::key_value("extended", &e.extended.to_string());
                    crate::ui::key_value(
                        "calls_ok",
                        &format!(
                            "{}/{}",
                            e.evidence.as_ref().map(|x| x.ok).unwrap_or(0),
                            e.evidence.as_ref().map(|x| x.calls).unwrap_or(0)
                        ),
                    );
                }
                0
            }
            None => {
                crate::ui::err(&format!("adopted tool not found: {slug}"));
                1
            }
        },
        Err(e) => {
            crate::ui::err(&e);
            1
        }
    }
}

pub fn cli_decide(args: &[String]) -> i32 {
    let json_out = args.iter().any(|a| a == "--json");
    let apply = args.iter().any(|a| a == "--apply");
    let workspace = args
        .windows(2)
        .find(|w| w[0] == "--workspace" || w[0] == "-C")
        .map(|w| w[1].clone());
    let slug = args
        .iter()
        .find(|a| !a.starts_with('-') && a.as_str() != workspace.as_deref().unwrap_or(""))
        .cloned();
    let root = match crate::util::workspace_root(workspace.as_deref()) {
        Ok(r) => r,
        Err(e) => {
            crate::ui::err(&e);
            return 1;
        }
    };
    let home = crate::util::harness_home();
    let now = crate::util::effective_now_ms();
    let entries = match load_registry_at(&home) {
        Ok(e) => e,
        Err(e) => {
            crate::ui::err(&e);
            return 1;
        }
    };
    let slugs: Vec<String> = if let Some(s) = slug {
        vec![s]
    } else {
        entries
            .into_iter()
            .filter(|e| matches!(e.status.as_str(), "probation" | "adopted"))
            .map(|e| e.slug)
            .collect()
    };
    if slugs.is_empty() {
        if json_out {
            println!("{}", serde_json::json!({"ok": true, "reports": []}));
        } else {
            println!("No active adopted tools.");
        }
        return 0;
    }
    let mut reports = Vec::new();
    for slug in slugs {
        let res = if apply {
            evaluate_at(&home, &root, &slug, now)
        } else {
            preview_decision_at(&home, &root, &slug, now)
        };
        match res {
            Ok(rep) => {
                if !json_out {
                    println!(
                        "- {} [{}] → {} (applied={}, needs_click={})",
                        rep.slug,
                        rep.status,
                        rep.decision.label(),
                        rep.applied,
                        rep.needs_click
                    );
                    for r in &rep.reasons {
                        println!("    · {r}");
                    }
                }
                reports.push(serde_json::to_value(&rep).unwrap_or(serde_json::json!({})));
            }
            Err(e) => {
                crate::ui::err(&e);
                if json_out { /* continue collecting? */ }
                return 1;
            }
        }
    }
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &serde_json::json!({"ok": true, "reports": reports, "applied": apply})
            )
            .unwrap_or_else(|_| "{}".into())
        );
    }
    0
}

pub fn cli_adopt(args: &[String]) -> i32 {
    let json_out = args.iter().any(|a| a == "--json");
    let workspace = args
        .windows(2)
        .find(|w| w[0] == "--workspace" || w[0] == "-C")
        .map(|w| w[1].clone());
    let Some(slug) = args
        .iter()
        .find(|a| !a.starts_with('-') && a.as_str() != workspace.as_deref().unwrap_or(""))
        .cloned()
    else {
        crate::ui::err("usage: uh adopted adopt <slug> [--json]");
        return 2;
    };
    let root = match crate::util::workspace_root(workspace.as_deref()) {
        Ok(r) => r,
        Err(e) => {
            crate::ui::err(&e);
            return 1;
        }
    };
    let home = crate::util::harness_home();
    match adopt_at(&home, &root, &slug, crate::util::effective_now_ms()) {
        Ok(rep) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &serde_json::to_value(&rep).unwrap_or(serde_json::json!({}))
                    )
                    .unwrap_or_else(|_| "{}".into())
                );
            } else {
                crate::ui::ok(&format!(
                    "Adopted `{slug}` — capability cap:adopted:{slug}, addressed gaps archived"
                ));
            }
            0
        }
        Err(e) => {
            crate::ui::err(&e);
            1
        }
    }
}

pub fn cli_retire(args: &[String]) -> i32 {
    let json_out = args.iter().any(|a| a == "--json");
    let workspace = args
        .windows(2)
        .find(|w| w[0] == "--workspace" || w[0] == "-C")
        .map(|w| w[1].clone());
    let reason = args
        .windows(2)
        .find(|w| w[0] == "--reason")
        .map(|w| w[1].clone())
        .unwrap_or_default();
    let Some(slug) = args
        .iter()
        .find(|a| {
            !a.starts_with('-')
                && a.as_str() != workspace.as_deref().unwrap_or("")
                && a.as_str() != reason.as_str()
        })
        .cloned()
    else {
        crate::ui::err("usage: uh adopted retire <slug> --reason TEXT [--json]");
        return 2;
    };
    if reason.trim().is_empty() {
        crate::ui::err("--reason TEXT is required");
        return 2;
    }
    let root = match crate::util::workspace_root(workspace.as_deref()) {
        Ok(r) => r,
        Err(e) => {
            crate::ui::err(&e);
            return 1;
        }
    };
    let home = crate::util::harness_home();
    match apply_retire_at(
        &home,
        &root,
        &slug,
        reason.trim(),
        crate::util::effective_now_ms(),
    ) {
        Ok(()) => {
            if json_out {
                println!("{}", serde_json::to_string_pretty(&serde_json::json!({"ok": true, "slug": slug, "status": "retired", "reason": reason})).unwrap_or_else(|_| "{}".into()));
            } else {
                crate::ui::ok(&format!(
                    "Retired `{slug}` — snapshot moved to _retired, gap demand restored + bumped"
                ));
            }
            0
        }
        Err(e) => {
            crate::ui::err(&e);
            1
        }
    }
}

pub fn cli_purge(args: &[String]) -> i32 {
    let json_out = args.iter().any(|a| a == "--json");
    let slug = args.iter().find(|a| !a.starts_with('-')).cloned();
    let home = crate::util::harness_home();
    let root = home.join("adopted").join("_retired");
    let mut removed = Vec::new();
    if let Ok(rd) = fs::read_dir(&root) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if let Some(want) = &slug {
                if !name.starts_with(&format!("{want}-")) && name != *want {
                    continue;
                }
            }
            let p = e.path();
            remove_snapshot_dir(&p);
            removed.push(name);
        }
    }
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &serde_json::json!({"ok": true, "removed": removed, "count": removed.len()})
            )
            .unwrap_or_else(|_| "{}".into())
        );
    } else if removed.is_empty() {
        println!("No retired snapshots to purge.");
    } else {
        crate::ui::ok(&format!("Purged {} retired snapshot(s)", removed.len()));
    }
    0
}

pub fn cli_dispatch(args: &[String]) -> i32 {
    match args.first().map(|s| s.as_str()) {
        Some("check-manifest") => cli_check_manifest(&args[1..]),
        Some("smoke") => cli_smoke(&args[1..]),
        Some("start") => cli_start(&args[1..]),
        Some("list") => cli_list(&args[1..]),
        Some("show") => cli_show(&args[1..]),
        Some("decide") => cli_decide(&args[1..]),
        Some("adopt") => cli_adopt(&args[1..]),
        Some("retire") => cli_retire(&args[1..]),
        Some("purge") => cli_purge(&args[1..]),
        Some("--help") | Some("-h") | None => {
            println!(
                "USAGE:\n  uh adopted list [--json]\n  uh adopted show <slug> [--json]\n  uh adopted check-manifest <dir> [--json]\n  uh adopted smoke <slug> [--json]\n  uh adopted start <candidate-id> [--approve-entry|--yes] [--approve-network] [--sandbox MODE] [--json] [--workspace PATH]\n  uh adopted decide [slug] [--apply] [--json] [--workspace PATH]\n  uh adopted adopt <slug> [--json] [--workspace PATH]\n  uh adopted retire <slug> --reason TEXT [--json] [--workspace PATH]\n  uh adopted purge [slug] [--json]\n\nLifecycle: snapshot built tools (frozen, hashed, sandboxed), collect evidence from sessions/Mind/Workbench, preview or apply Adopt/Retire/Extend decisions. Adopt requires an explicit click unless trusted promotion.auto_promote is true and the manifest needs no network; Retire and one-time Extend auto-apply; Construction is never auto-started."
            );
            0
        }
        Some(other) => {
            crate::ui::err(&format!("unknown adopted subcommand `{other}`"));
            2
        }
    }
}

pub fn cli_check_manifest(args: &[String]) -> i32 {
    let mut json_out = false;
    let mut dir: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                println!(
                    "USAGE: uh adopted check-manifest <dir> [--json]\n\nValidate uh-tool.json in a built project (strict schema, confined paths, no shell wrappers or inline interpreter code)."
                );
                return 0;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            a if a.starts_with('-') => {
                crate::ui::err(&format!("unknown option `{a}`"));
                return 2;
            }
            other => {
                if dir.is_none() {
                    dir = Some(other.to_string());
                }
                i += 1;
            }
        }
    }
    let dir = dir.unwrap_or_else(|| ".".to_string());
    match load_manifest(Path::new(&dir)) {
        Ok(m) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({"ok": true, "manifest": m}))
                        .unwrap_or_else(|_| "{}".into())
                );
            } else {
                crate::ui::ok(&format!(
                    "Manifest OK: name={} kind={} command={} network={}",
                    m.name, m.kind, m.command, m.needs.network
                ));
            }
            0
        }
        Err(e) => {
            crate::ui::err(&e);
            1
        }
    }
}

pub const SNAPSHOT_CAP_BYTES: u64 = 500 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RegistryEntry {
    pub slug: String,
    pub candidate_id: String,
    #[serde(default)]
    pub gap_ids: Vec<String>,
    pub status: String,
    pub tree_sha: String,
    pub install_dir: String,
    pub manifest: ToolManifest,
    #[serde(default)]
    pub network_approved: bool,
    #[serde(default)]
    pub started_at: String,
    #[serde(default)]
    pub decided_at: String,
    #[serde(default)]
    pub decision_reason: String,
    #[serde(default)]
    pub extended: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<evidence::Evidence>,
    /// Install prefix of a PATH-resolved runtime under HOME (e.g. nvm/pyenv/asdf
    /// versioned dir or ~/.cargo/bin); None for system runtimes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_prefix: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SnapshotInfo {
    pub slug: String,
    pub tree_sha: String,
    pub install_dir: PathBuf,
    pub scratch_dir: PathBuf,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RuntimeResolution {
    pub path: PathBuf,
    pub prefix: Option<PathBuf>,
}

fn is_runtime_command(command: &str) -> bool {
    matches!(command, "node" | "python3" | "deno" | "bun")
}

fn canonicalish_path(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn find_executable_in_path(command: &str, path_var: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let path_var = path_var?;
    for dir in std::env::split_paths(path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let cand = dir.join(command);
        let md = match fs::metadata(&cand) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if !md.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if md.permissions().mode() & 0o111 == 0 {
                continue;
            }
        }
        return Some(cand);
    }
    None
}

fn runtime_prefix_under_home(bin: &Path, home: &Path) -> Result<Option<PathBuf>, String> {
    let hc = canonicalish_path(home);
    if !bin.starts_with(&hc) || bin == hc {
        return Ok(None);
    }
    let rel = bin
        .strip_prefix(&hc)
        .map_err(|_| format!("runtime `{}` is not under HOME", bin.display()))?;
    let comps: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_string()),
            _ => None,
        })
        .collect();
    let prefix = if comps.len() >= 5 && comps[0] == ".nvm" && comps[1] == "versions" {
        // ~/.nvm/versions/node/v22.x/bin/node -> ~/.nvm/versions/node/v22.x
        hc.join(&comps[0])
            .join(&comps[1])
            .join(&comps[2])
            .join(&comps[3])
    } else if comps.len() >= 4 && comps[0] == ".pyenv" && comps[1] == "versions" {
        // ~/.pyenv/versions/3.12.1/bin/python3 -> ~/.pyenv/versions/3.12.1
        hc.join(&comps[0]).join(&comps[1]).join(&comps[2])
    } else if comps.len() >= 5 && comps[0] == ".asdf" && comps[1] == "installs" {
        // ~/.asdf/installs/python/3.12.1/bin/python -> ~/.asdf/installs/python/3.12.1
        hc.join(&comps[0])
            .join(&comps[1])
            .join(&comps[2])
            .join(&comps[3])
    } else if comps.len() >= 2
        && matches!(comps[0].as_str(), ".cargo" | ".local" | ".bun")
        && comps[1] == "bin"
    {
        // Direct bin directories under HOME must never bind their parent
        // (~/.cargo can contain credentials); bind only the bin directory.
        hc.join(&comps[0]).join("bin")
    } else if let Some(idx) = comps.iter().position(|c| c == "bin") {
        if idx == 0 {
            hc.join("bin")
        } else {
            let parent: PathBuf = hc.join(comps[..idx].iter().collect::<PathBuf>());
            if parent == hc { hc.join("bin") } else { parent }
        }
    } else {
        let parent = bin
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| hc.clone());
        if parent == hc {
            return Err(format!(
                "runtime `{}` is directly under HOME with no confined install prefix",
                bin.display()
            ));
        }
        parent
    };
    if prefix == hc || !prefix.starts_with(&hc) {
        return Err(format!(
            "runtime `{}` has no confined install prefix under HOME",
            bin.display()
        ));
    }
    Ok(Some(prefix))
}

/// Resolve a manifest runtime command against an explicit PATH/HOME (unit
/// tests + production). System binaries return prefix None; binaries under
/// HOME return their exact install/version prefix.
pub fn resolve_runtime_with(
    command: &str,
    path_var: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
) -> Result<RuntimeResolution, String> {
    if !is_runtime_command(command) {
        return Ok(RuntimeResolution {
            path: PathBuf::new(),
            prefix: None,
        });
    }
    let found = find_executable_in_path(command, path_var)
        .ok_or_else(|| format!("runtime `{command}` not found in PATH"))?;
    let canon = fs::canonicalize(&found)
        .map_err(|e| format!("resolve runtime `{}`: {e}", found.display()))?;
    let prefix = match home {
        Some(h) => runtime_prefix_under_home(&canon, h)?,
        None => None,
    };
    Ok(RuntimeResolution {
        path: canon,
        prefix,
    })
}

pub fn resolve_runtime(command: &str) -> Result<RuntimeResolution, String> {
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    resolve_runtime_with(command, path_var.as_deref(), home.as_deref())
}

fn guard_adopted_workspace(workspace: &Path, harness_home: &Path) -> Result<(), String> {
    let user_home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    if let Some(reason) =
        crate::bench::sensitive_cwd_reason(workspace, harness_home, user_home.as_deref())
    {
        return Err(format!(
            "refusing to launch adopted tools in this workspace ({reason})"
        ));
    }
    Ok(())
}

pub fn adopted_dir_at(home: &Path) -> PathBuf {
    home.join("adopted")
}

pub fn registry_path_at(home: &Path) -> PathBuf {
    adopted_dir_at(home).join("registry.json")
}

fn private_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        private_dir(parent)?;
    }
    crate::util::write_atomic(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

struct AdoptedLockGuard {
    path: PathBuf,
}

impl Drop for AdoptedLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn acquire_adopted_lock(path: &Path) -> Result<AdoptedLockGuard, String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(path) {
            Ok(mut f) => {
                let _ = writeln!(f, "{}", std::process::id());
                return Ok(AdoptedLockGuard {
                    path: path.to_path_buf(),
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if let Ok(meta) = fs::metadata(path) {
                    if let Ok(modified) = meta.modified() {
                        if let Ok(age) = SystemTime::now().duration_since(modified) {
                            if age.as_secs() >= 60 {
                                let _ = fs::remove_file(path);
                                continue;
                            }
                        }
                    }
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "adopted registry is locked by another process: {e}"
                    ));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(format!("adopted lock error: {e}")),
        }
    }
}

pub fn load_registry_at(home: &Path) -> Result<Vec<RegistryEntry>, String> {
    let path = registry_path_at(home);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(&text).map_err(|e| format!("invalid {}: {e}", path.display()))
}

pub fn save_registry_at(home: &Path, entries: &[RegistryEntry]) -> Result<(), String> {
    let text = serde_json::to_string_pretty(entries).map_err(|e| e.to_string())?;
    write_private(&registry_path_at(home), format!("{text}\n").as_bytes())
}

pub fn with_registry_lock<T>(
    home: &Path,
    f: impl FnOnce(&mut Vec<RegistryEntry>) -> Result<T, String>,
) -> Result<T, String> {
    let dir = adopted_dir_at(home);
    private_dir(&dir)?;
    let lock = acquire_adopted_lock(&dir.join(".lock"))?;
    let mut entries = load_registry_at(home)?;
    let result = f(&mut entries);
    match result {
        Ok(v) => {
            save_registry_at(home, &entries)?;
            drop(lock);
            Ok(v)
        }
        Err(e) => {
            drop(lock);
            Err(e)
        }
    }
}

fn is_excluded(rel: &Path) -> bool {
    let comps: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_string()),
            _ => None,
        })
        .collect();
    if comps
        .iter()
        .any(|c| matches!(c.as_str(), ".git" | ".harness" | "__pycache__"))
    {
        return true;
    }
    let joined = comps.join("/");
    joined.starts_with("node_modules/.cache") || joined.starts_with("target/debug")
}

fn walk_snapshot_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf, fs::Metadata)>,
) -> Result<(), String> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| format!("read {}: {e}", dir.display()))?
        .flatten()
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let p = entry.path();
        let rel = p
            .strip_prefix(root)
            .map_err(|e| e.to_string())?
            .to_path_buf();
        if is_excluded(&rel) {
            continue;
        }
        let md = fs::symlink_metadata(&p).map_err(|e| format!("stat {}: {e}", p.display()))?;
        if md.file_type().is_symlink() {
            out.push((rel.to_string_lossy().replace('\\', "/"), p, md));
        } else if md.is_dir() {
            walk_snapshot_files(root, &p, out)?;
        } else {
            out.push((rel.to_string_lossy().replace('\\', "/"), p, md));
        }
    }
    Ok(())
}

/// SHA-256 tree hash over sorted relative paths, file modes and contents.
/// Symlinks hash their target string and mode.
pub fn snapshot_tree_sha(dir: &Path) -> Result<String, String> {
    let root = fs::canonicalize(dir).map_err(|e| format!("snapshot dir {}: {e}", dir.display()))?;
    let mut files = Vec::new();
    walk_snapshot_files(&root, &root, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    for (rel, path, md) in files {
        hasher.update(b"path\0");
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        #[cfg(unix)]
        let mode = md.permissions().mode() & 0o777;
        #[cfg(not(unix))]
        let mode = 0u32;
        hasher.update(b"mode\0");
        hasher.update(format!("{mode:o}").as_bytes());
        hasher.update(b"\0");
        if md.file_type().is_symlink() {
            let target = fs::read_link(&path).map_err(|e| e.to_string())?;
            hasher.update(b"link\0");
            hasher.update(target.to_string_lossy().as_bytes());
        } else {
            hasher.update(b"file\0");
            let bytes = fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
            hasher.update(&bytes);
        }
        hasher.update(b"\0");
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn copy_snapshot_tree(
    src_root: &Path,
    dst_root: &Path,
    rel_prefix: &Path,
    max_bytes: u64,
    copied: &mut u64,
) -> Result<(), String> {
    let mut entries: Vec<_> = fs::read_dir(src_root)
        .map_err(|e| format!("read {}: {e}", src_root.display()))?
        .flatten()
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        let rel = rel_prefix.join(&name);
        if is_excluded(&rel) {
            continue;
        }
        let p = entry.path();
        let dst = dst_root.join(&name);
        let md = fs::symlink_metadata(&p).map_err(|e| format!("stat {}: {e}", p.display()))?;
        if md.file_type().is_symlink() {
            let target = fs::read_link(&p).map_err(|e| e.to_string())?;
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(&target, &dst)
                .map_err(|e| format!("symlink {}: {e}", dst.display()))?;
        } else if md.is_dir() {
            fs::create_dir_all(&dst).map_err(|e| e.to_string())?;
            copy_snapshot_tree(&p, &dst, &rel, max_bytes, copied)?;
        } else {
            *copied = copied.saturating_add(md.len());
            if *copied > max_bytes {
                return Err(format!(
                    "snapshot exceeds size cap ({} bytes > {} bytes)",
                    *copied, max_bytes
                ));
            }
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            fs::copy(&p, &dst).map_err(|e| format!("copy {}: {e}", p.display()))?;
        }
    }
    Ok(())
}

fn make_snapshot_readonly(root: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fn walk(dir: &Path, dirs: &mut Vec<PathBuf>) -> Result<(), String> {
            for entry in fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
                let p = entry.path();
                let md = fs::symlink_metadata(&p).map_err(|e| e.to_string())?;
                if md.file_type().is_symlink() {
                    continue;
                }
                if md.is_dir() {
                    walk(&p, dirs)?;
                    dirs.push(p);
                } else {
                    let mode = md.permissions().mode();
                    let new_mode = if mode & 0o111 != 0 { 0o555 } else { 0o444 };
                    fs::set_permissions(&p, fs::Permissions::from_mode(new_mode))
                        .map_err(|e| format!("chmod {}: {e}", p.display()))?;
                }
            }
            Ok(())
        }
        let mut dirs: Vec<PathBuf> = Vec::new();
        walk(root, &mut dirs)?;
        dirs.push(root.to_path_buf());
        for d in dirs {
            fs::set_permissions(&d, fs::Permissions::from_mode(0o555))
                .map_err(|e| format!("chmod {}: {e}", d.display()))?;
        }
    }
    Ok(())
}

/// Install a frozen read-only snapshot of a built project under
/// `<home>/adopted/<slug>/<short_sha>/` and create its private scratch dir.
pub fn install_snapshot_at(
    home: &Path,
    slug: &str,
    project_dir: &Path,
) -> Result<SnapshotInfo, String> {
    install_snapshot_with_cap(home, slug, project_dir, SNAPSHOT_CAP_BYTES)
}

pub fn install_snapshot_with_cap(
    home: &Path,
    slug: &str,
    project_dir: &Path,
    max_bytes: u64,
) -> Result<SnapshotInfo, String> {
    if !valid_tool_name(slug) {
        return Err(format!("invalid adopted tool slug `{slug}`"));
    }
    let src = fs::canonicalize(project_dir)
        .map_err(|e| format!("project dir {}: {e}", project_dir.display()))?;
    if !src.is_dir() {
        return Err(format!("project dir {} is not a directory", src.display()));
    }
    let slug_dir = adopted_dir_at(home).join(slug);
    private_dir(&slug_dir)?;
    let tmp = slug_dir.join(format!(
        ".tmp-{}-{}",
        std::process::id(),
        crate::util::unix_millis()
    ));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
    let mut copied = 0u64;
    let copied_res = copy_snapshot_tree(&src, &tmp, Path::new(""), max_bytes, &mut copied);
    if let Err(e) = copied_res {
        let _ = fs::remove_dir_all(&tmp);
        return Err(e);
    }
    if let Err(e) = make_snapshot_readonly(&tmp) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755));
        }
        let _ = fs::remove_dir_all(&tmp);
        return Err(e);
    }
    let tree_sha = match snapshot_tree_sha(&tmp) {
        Ok(h) => h,
        Err(e) => {
            let _ = fs::remove_dir_all(&tmp);
            return Err(e);
        }
    };
    let short = &tree_sha[..12.min(tree_sha.len())];
    let install_dir = slug_dir.join(short);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&slug_dir, fs::Permissions::from_mode(0o755));
    }
    if install_dir.exists() {
        let _ = fs::remove_dir_all(&install_dir);
    }
    fs::rename(&tmp, &install_dir).map_err(|e| format!("finalize snapshot: {e}"))?;
    let scratch_dir = slug_dir.join("scratch");
    private_dir(&scratch_dir)?;
    Ok(SnapshotInfo {
        slug: slug.to_string(),
        tree_sha,
        install_dir,
        scratch_dir,
    })
}

/// Recompute the snapshot hash and refuse on any mismatch.
pub fn verify_snapshot(entry: &RegistryEntry) -> Result<(), String> {
    let dir = Path::new(&entry.install_dir);
    if !dir.is_dir() {
        return Err(format!(
            "adopted snapshot missing for `{}`: {}",
            entry.slug,
            dir.display()
        ));
    }
    let got = snapshot_tree_sha(dir)?;
    if got != entry.tree_sha {
        return Err(format!(
            "snapshot tampered for `{}`: expected {}, got {}",
            entry.slug, entry.tree_sha, got
        ));
    }
    Ok(())
}

pub fn allow_unsandboxed_at(home: &Path) -> bool {
    if std::env::var("HARNESS_ADOPTED_ALLOW_UNSANDBOXED")
        .ok()
        .as_deref()
        == Some("1")
    {
        return true;
    }
    fs::read_to_string(home.join("config.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| {
            v.pointer("/adopted/allow_unsandboxed")
                .and_then(|b| b.as_bool())
        })
        .unwrap_or(false)
}

pub fn adopted_exposed_name(slug: &str, tool: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    let mut name = format!("adopted_{}_{}", clean(slug), clean(tool));
    if name.len() > 64 {
        name.truncate(64);
    }
    name
}

pub fn adopted_cli_tool_name(slug: &str) -> String {
    adopted_exposed_name(slug, "run")
}

pub fn log_adopted_event(paths: &HarnessPaths, event: serde_json::Value) {
    let _ = crate::memory::log_event(paths, "adopted", event);
}

pub fn tamper_events_in_workspace(paths: &HarnessPaths) -> usize {
    let mut count = 0usize;
    if let Ok(rd) = fs::read_dir(&paths.sessions) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&p) {
                for line in text.lines() {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                        if v.get("type").and_then(|t| t.as_str()) == Some("adopted_tamper") {
                            count += 1;
                        }
                    }
                }
            }
        }
    }
    count
}

#[derive(Clone, Debug)]
pub struct AdoptedLaunch {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
}

/// Verify the snapshot and build the sandboxed argv/env for an adopted tool.
/// Fail closed when no sandbox backend is available unless the user-level
/// opt-in is set.
pub fn prepare_adopted_launch(
    entry: &RegistryEntry,
    policy: &crate::sandbox::SandboxPolicy,
    workspace: &Path,
    home: &Path,
    extra_args: &[String],
) -> Result<AdoptedLaunch, String> {
    guard_adopted_workspace(workspace, home)?;
    verify_snapshot(entry)?;
    let install = PathBuf::from(&entry.install_dir);
    let scratch = adopted_dir_at(home).join(&entry.slug).join("scratch");
    private_dir(&scratch)?;
    let network = entry.manifest.needs.network && entry.network_approved;
    let sandbox = crate::sandbox::ResolvedSandbox::resolve(policy, None, Some(network), workspace)?;
    let allow = allow_unsandboxed_at(home);
    let cmd = entry.manifest.command.trim();
    let runtime_prefix_path: Option<PathBuf> = if is_runtime_command(cmd) {
        let res = resolve_runtime(cmd).map_err(|_| {
            "runtime changed since probation start; re-run uh adopted start".to_string()
        })?;
        let expected = entry.runtime_prefix.clone();
        let got = res.prefix.as_ref().map(|p| p.to_string_lossy().to_string());
        if got != expected {
            return Err(
                "runtime changed since probation start; re-run uh adopted start".to_string(),
            );
        }
        res.prefix
    } else {
        None
    };
    let resolved_cmd = if is_runtime_command(cmd) {
        cmd.to_string()
    } else {
        install.join(cmd).to_string_lossy().to_string()
    };
    let mut inner_args = entry.manifest.args.clone();
    inner_args.extend(extra_args.iter().cloned());
    let (program, args, env) = crate::sandbox::wrap_adopted_with_runtime(
        &sandbox,
        &install,
        &scratch,
        workspace,
        &resolved_cmd,
        &inner_args,
        network,
        allow,
        runtime_prefix_path.as_deref(),
        Some(home),
    )?;
    Ok(AdoptedLaunch {
        program,
        args,
        env,
        cwd: install,
    })
}

fn run_launch(launch: &AdoptedLaunch, timeout_secs: u64) -> Result<crate::exec::CmdOutput, String> {
    use std::process::{Command, Stdio};
    let start = std::time::Instant::now();
    let mut cmd = Command::new(&launch.program);
    cmd.args(&launch.args)
        .current_dir(&launch.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::exec::strip_secret_env(&mut cmd);
    for (k, v) in &launch.env {
        cmd.env(k, v);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("spawn adopted tool: {e}"))?;
    let timeout = Duration::from_secs(timeout_secs.max(1));
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = child.wait_with_output().map_err(|e| e.to_string())?;
                let _ = status;
                return Ok(crate::exec::CmdOutput {
                    exit_code: status.code(),
                    stdout: String::from_utf8_lossy(&output.stdout).to_string(),
                    stderr: String::from_utf8_lossy(&output.stderr).to_string(),
                    timed_out: false,
                    duration_ms: start.elapsed().as_millis(),
                });
            }
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(crate::exec::CmdOutput {
                        exit_code: None,
                        stdout: String::new(),
                        stderr: "adopted tool timed out".to_string(),
                        timed_out: true,
                        duration_ms: start.elapsed().as_millis(),
                    });
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("wait adopted tool: {e}")),
        }
    }
}

/// `uh adopted smoke <slug>`: launch the frozen snapshot under the sandbox,
/// perform MCP initialize + tools/list (or `--help` for cli kind), and return
/// the exposed tools.
pub fn smoke_at(home: &Path, workspace_root: &Path, slug: &str) -> Result<Vec<String>, String> {
    let entries = load_registry_at(home)?;
    let entry = entries
        .into_iter()
        .find(|e| e.slug == slug)
        .ok_or_else(|| format!("adopted tool not found: {slug}"))?;
    if !matches!(entry.status.as_str(), "probation" | "adopted") {
        return Err(format!(
            "adopted tool `{slug}` is {} (not active)",
            entry.status
        ));
    }
    let paths = HarnessPaths::new(workspace_root);
    if let Err(e) = verify_snapshot(&entry) {
        log_adopted_event(
            &paths,
            serde_json::json!({"type": "adopted_tamper", "slug": slug, "detail": e}),
        );
        return Err(e);
    }
    let trusted = crate::config::is_trusted_at(home, &paths.root);
    let (cfg, _) = paths.load_config().effective_for_trust(trusted);
    let launch = match prepare_adopted_launch(&entry, &cfg.sandbox, &paths.root, home, &[]) {
        Ok(l) => l,
        Err(e) => {
            log_adopted_event(
                &paths,
                serde_json::json!({"type": "adopted_refused", "slug": slug, "detail": e}),
            );
            return Err(e);
        }
    };
    if entry.manifest.kind == "cli" {
        let help_launch = prepare_adopted_launch(
            &entry,
            &cfg.sandbox,
            &paths.root,
            home,
            &["--help".to_string()],
        )?;
        let out = run_launch(&help_launch, 60)?;
        if out.timed_out {
            return Err("adopted cli --help timed out".to_string());
        }
        Ok(vec![adopted_cli_tool_name(&entry.slug)])
    } else {
        let server = format!("adopted_{}", entry.slug);
        let (_client, tools) = crate::mcp_client::McpClient::start_program(
            &server,
            &launch.program,
            &launch.args,
            &launch.env,
            &launch.cwd,
        )?;
        Ok(tools
            .into_iter()
            .map(|t| adopted_exposed_name(&entry.slug, &t.tool_name))
            .collect())
    }
}

pub fn cli_smoke(args: &[String]) -> i32 {
    let mut json_out = false;
    let mut workspace: Option<String> = None;
    let mut slug: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                println!(
                    "USAGE: uh adopted smoke <slug> [--json] [--workspace PATH]\n\nLaunch the frozen sandboxed snapshot, perform MCP initialize + tools/list (or --help for cli kind), print the tools, and exit."
                );
                return 0;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            "--workspace" | "-C" => {
                if i + 1 >= args.len() {
                    crate::ui::err("--workspace requires a value");
                    return 2;
                }
                workspace = Some(args[i + 1].clone());
                i += 2;
            }
            a if a.starts_with('-') => {
                crate::ui::err(&format!("unknown option `{a}`"));
                return 2;
            }
            other => {
                if slug.is_none() {
                    slug = Some(other.to_string());
                }
                i += 1;
            }
        }
    }
    let Some(slug) = slug else {
        crate::ui::err("usage: uh adopted smoke <slug>");
        return 2;
    };
    let root = match crate::util::workspace_root(workspace.as_deref()) {
        Ok(r) => r,
        Err(e) => {
            crate::ui::err(&e);
            return 1;
        }
    };
    let home = crate::util::harness_home();
    match smoke_at(&home, &root, &slug) {
        Ok(tools) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &serde_json::json!({"ok": true, "slug": slug, "tools": tools})
                    )
                    .unwrap_or_else(|_| "{}".into())
                );
            } else {
                crate::ui::ok(&format!(
                    "Adopted tool `{slug}` smoke OK: {} tool(s)",
                    tools.len()
                ));
                for t in tools {
                    println!("- {t}");
                }
            }
            0
        }
        Err(e) => {
            crate::ui::err(&e);
            1
        }
    }
}

/// Run a cli-kind adopted tool with argv (never a shell) and return neutralized,
/// size-capped output for the model.
pub fn run_cli_tool_at(
    home: &Path,
    workspace_root: &Path,
    slug: &str,
    args: &serde_json::Value,
) -> Result<String, String> {
    let entries = load_registry_at(home)?;
    let entry = entries
        .into_iter()
        .find(|e| e.slug == slug)
        .ok_or_else(|| format!("adopted tool not found: {slug}"))?;
    if !matches!(entry.status.as_str(), "probation" | "adopted") {
        return Err(format!("adopted tool `{slug}` is not active"));
    }
    let paths = HarnessPaths::new(workspace_root);
    if let Err(e) = verify_snapshot(&entry) {
        log_adopted_event(
            &paths,
            serde_json::json!({"type": "adopted_tamper", "slug": slug, "detail": e}),
        );
        return Err(e);
    }
    let mut extra: Vec<String> = Vec::new();
    if let Some(arr) = args.get("args").and_then(|v| v.as_array()) {
        for v in arr {
            let Some(s) = v.as_str() else {
                return Err("adopted cli tool args must be strings".to_string());
            };
            extra.push(s.to_string());
        }
    }
    let trusted = crate::config::is_trusted_at(home, &paths.root);
    let (cfg, _) = paths.load_config().effective_for_trust(trusted);
    let launch = prepare_adopted_launch(&entry, &cfg.sandbox, &paths.root, home, &extra)?;
    let out = run_launch(&launch, 60)?;
    if out.timed_out {
        return Err(format!("adopted cli `{slug}` timed out after 60s"));
    }
    if out.exit_code != Some(0) {
        return Err(format!(
            "adopted cli `{slug}` failed: {} — {}",
            out.summary_line(),
            crate::util::truncate_chars(out.combined().trim(), 2000)
        ));
    }
    let text = crate::mind::neutralize_for_prompt(&out.combined());
    Ok(crate::util::truncate_chars(text.trim_end(), 12_000))
}

#[cfg(test)]
mod manifest_tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn setup() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("dist")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("dist/server.js"), "console.log('ok');").unwrap();
        fs::write(root.join("tool.sh"), "#!/bin/sh\necho ok\n").unwrap();
        (tmp, root)
    }

    fn base() -> serde_json::Value {
        json!({
            "manifest_version": 1,
            "name": "pdf-text",
            "kind": "mcp_stdio",
            "command": "node",
            "args": ["dist/server.js"],
            "needs": {"network": false},
            "test_command": "npm test",
            "description": "Extract text from local PDF files"
        })
    }

    fn check(root: &Path, value: serde_json::Value) -> Result<ToolManifest, String> {
        parse_manifest(&value.to_string(), root)
    }

    #[test]
    fn validates_valid_manifests_and_rejects_each_rule() {
        let (_tmp, root) = setup();
        let ok = check(&root, base()).unwrap();
        assert_eq!(ok.name, "pdf-text");
        // Valid cli kind with relative inside path.
        let mut v = base();
        v["kind"] = json!("cli");
        v["command"] = json!("tool.sh");
        v["args"] = json!(["arg1"]);
        let cli = check(&root, v.clone()).unwrap();
        assert_eq!(cli.kind, "cli");
        // Unknown field rejected.
        let mut bad = base();
        bad["extra"] = json!(1);
        assert!(check(&root, bad).unwrap_err().contains("unknown field"));
        // Every rejection rule.
        let cases: Vec<serde_json::Value> = vec![
            {
                let mut v = base();
                v["manifest_version"] = json!(2);
                v
            },
            {
                let mut v = base();
                v["name"] = json!("Bad_Name");
                v
            },
            {
                let mut v = base();
                v["kind"] = json!("http");
                v
            },
            {
                let mut v = base();
                v["description"] = json!("x".repeat(301));
                v
            },
            {
                let mut v = base();
                v["test_command"] = json!("a\nb");
                v
            },
            {
                let mut v = base();
                v["command"] = json!("sh");
                v
            },
            {
                let mut v = base();
                v["command"] = json!("/bin/bash");
                v
            },
            {
                let mut v = base();
                v["command"] = json!("env");
                v
            },
            {
                let mut v = base();
                v["command"] = json!("sudo");
                v
            },
            {
                let mut v = base();
                v["command"] = json!("/usr/bin/node");
                v
            },
            {
                let mut v = base();
                v["command"] = json!("../outside");
                v
            },
            {
                let mut v = base();
                v["args"] = json!(["-e", "console.log(1)"]);
                v
            },
            {
                let mut v = base();
                v["args"] = json!(["-c", "x"]);
                v
            },
            {
                let mut v = base();
                v["args"] = json!(["--eval", "x"]);
                v
            },
            {
                let mut v = base();
                v["args"] = json!(["../outside.js"]);
                v
            },
            {
                let mut v = base();
                v["args"] = json!(["/etc/passwd"]);
                v
            },
            {
                let mut v = base();
                v["args"] = json!(["dist/missing.js"]);
                v
            },
            {
                let mut v = v.clone();
                v["kind"] = json!("cli");
                v["command"] = json!("node");
                v
            },
            {
                let mut v = v.clone();
                v["kind"] = json!("cli");
                v["command"] = json!("/bin/true");
                v
            },
        ];
        for (i, bad) in cases.into_iter().enumerate() {
            assert!(check(&root, bad).is_err(), "case {i} should be rejected");
        }
        // Missing manifest file error.
        assert!(load_manifest(&root.join("nope")).is_err());
    }
}

#[cfg(test)]
mod registry_tests {
    use super::*;

    fn manifest(name: &str) -> ToolManifest {
        ToolManifest {
            manifest_version: 1,
            name: name.into(),
            kind: "mcp_stdio".into(),
            command: "node".into(),
            args: vec![],
            needs: ManifestNeeds::default(),
            test_command: "npm test".into(),
            description: "fixture".into(),
        }
    }

    fn entry(slug: &str) -> RegistryEntry {
        RegistryEntry {
            slug: slug.into(),
            candidate_id: format!("n_{slug}"),
            gap_ids: vec!["g1".into()],
            status: "probation".into(),
            tree_sha: "abc".into(),
            install_dir: "/tmp/x".into(),
            manifest: manifest(slug),
            network_approved: false,
            started_at: "2026-12-20T00:00:00Z".into(),
            decided_at: String::new(),
            decision_reason: String::new(),
            extended: false,
            evidence: None,
            runtime_prefix: None,
        }
    }

    #[test]
    fn snapshot_excludes_dirs_stable_hash_changes_one_byte_readonly_and_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let proj = tmp.path().join("proj");
        fs::create_dir_all(proj.join(".git")).unwrap();
        fs::create_dir_all(proj.join(".harness")).unwrap();
        fs::create_dir_all(proj.join("node_modules/.cache")).unwrap();
        fs::create_dir_all(proj.join("node_modules/dep")).unwrap();
        fs::create_dir_all(proj.join("target/debug")).unwrap();
        fs::create_dir_all(proj.join("target/release")).unwrap();
        fs::create_dir_all(proj.join("src/__pycache__")).unwrap();
        fs::write(proj.join(".git/config"), "secret").unwrap();
        fs::write(proj.join(".harness/config.json"), "{}").unwrap();
        fs::write(proj.join("node_modules/.cache/x"), "cache").unwrap();
        fs::write(proj.join("node_modules/dep/index.js"), "module.exports=1;").unwrap();
        fs::write(proj.join("target/debug/bin"), "debug").unwrap();
        fs::write(proj.join("target/release/bin"), "release-binary").unwrap();
        fs::write(proj.join("src/__pycache__/a.pyc"), "pyc").unwrap();
        fs::write(proj.join("src/main.js"), "console.log('hi');").unwrap();
        fs::write(proj.join("run.sh"), "#!/bin/sh\necho hi\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(proj.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let h1 = snapshot_tree_sha(&proj).unwrap();
        let h2 = snapshot_tree_sha(&proj).unwrap();
        assert_eq!(h1, h2);
        fs::write(proj.join("src/main.js"), "console.log('bye');").unwrap();
        let h3 = snapshot_tree_sha(&proj).unwrap();
        assert_ne!(h1, h3);
        let info = install_snapshot_at(&home, "pdf-text", &proj).unwrap();
        assert!(info.install_dir.starts_with(home.join("adopted/pdf-text")));
        assert_eq!(
            info.install_dir.file_name().unwrap().to_string_lossy(),
            &info.tree_sha[..12]
        );
        let snap = info.install_dir.clone();
        assert!(snap.join("node_modules/dep/index.js").is_file());
        assert!(snap.join("target/release/bin").is_file());
        assert!(snap.join("src/main.js").is_file());
        for excluded in [
            ".git",
            ".harness",
            "node_modules/.cache",
            "target/debug",
            "src/__pycache__",
        ] {
            assert!(!snap.join(excluded).exists(), "excluded {excluded} copied");
        }
        // Read-only perms.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&snap).unwrap().permissions().mode() & 0o777,
                0o555
            );
            assert_eq!(
                fs::metadata(snap.join("src/main.js"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o444
            );
            assert_eq!(
                fs::metadata(snap.join("run.sh"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o555
            );
            assert_eq!(
                fs::metadata(&info.scratch_dir)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
        // Snapshot verify passes then fails on one byte difference.
        let mut e = entry("pdf-text");
        e.tree_sha = info.tree_sha.clone();
        e.install_dir = info.install_dir.to_string_lossy().to_string();
        verify_snapshot(&e).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&snap, fs::Permissions::from_mode(0o755)).unwrap();
            fs::set_permissions(snap.join("src"), fs::Permissions::from_mode(0o755)).unwrap();
            fs::set_permissions(snap.join("src/main.js"), fs::Permissions::from_mode(0o644))
                .unwrap();
        }
        fs::write(snap.join("src/main.js"), "console.log('EVIL');").unwrap();
        assert!(verify_snapshot(&e).unwrap_err().contains("tampered"));
        // Size cap.
        let small_cap = install_snapshot_with_cap(&home, "cap-test", &proj, 4);
        assert!(small_cap.is_err());
        assert!(small_cap.unwrap_err().contains("size cap"));
        assert!(!home.join("adopted/cap-test").join("scratch").exists());
    }

    #[test]
    fn registry_round_trip_perms_and_locking() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_path_buf();
        assert!(load_registry_at(&home).unwrap().is_empty());
        with_registry_lock(&home, |reg| {
            reg.push(entry("alpha"));
            reg.push(entry("beta"));
            Ok(())
        })
        .unwrap();
        let loaded = load_registry_at(&home).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].manifest.name, "alpha");
        assert_eq!(loaded[1].slug, "beta");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(registry_path_at(&home))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        // Concurrent locked writers serialize without losing entries.
        let mut handles = Vec::new();
        for i in 0..4 {
            let h = home.clone();
            handles.push(std::thread::spawn(move || {
                with_registry_lock(&h, |reg| {
                    std::thread::sleep(Duration::from_millis(10));
                    reg.push(entry(&format!("t{i}")));
                    Ok(())
                })
            }));
        }
        for h in handles {
            h.join().unwrap().unwrap();
        }
        let loaded = load_registry_at(&home).unwrap();
        assert_eq!(loaded.len(), 6);
        fs::write(registry_path_at(&home), "{not json").unwrap();
        assert!(load_registry_at(&home).is_err());
    }
}

#[cfg(test)]
mod launch_tests {
    use super::*;
    use crate::config::{AdoptedConfig, Config, HarnessPaths};
    use crate::sandbox::{ResolvedSandbox, SandboxMode, SandboxPolicy};

    fn fixture_project(tmp: &Path) -> PathBuf {
        let root = tmp.join("proj");
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("server.py"),
            r#"import sys, json
for line in sys.stdin:
    try:
        req = json.loads(line)
    except Exception:
        continue
    method = req.get("method")
    if method == "initialize":
        resp = {"jsonrpc":"2.0","id":req.get("id"),"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"fixture","version":"1"}}}
    elif method == "tools/list":
        resp = {"jsonrpc":"2.0","id":req.get("id"),"result":{"tools":[{"name":"echo","description":"Echo text","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}}]}}
    else:
        continue
    print(json.dumps(resp), flush=True)
"#,
        )
        .unwrap();
        fs::write(
            root.join("uh-tool.json"),
            serde_json::json!({
                "manifest_version": 1,
                "name": "pdf-text",
                "kind": "mcp_stdio",
                "command": "python3",
                "args": ["server.py"],
                "needs": {"network": false},
                "test_command": "true",
                "description": "Fixture adopted MCP server"
            })
            .to_string(),
        )
        .unwrap();
        root
    }

    fn make_entry(home: &Path, project: &Path, slug: &str) -> RegistryEntry {
        let manifest = load_manifest(project).unwrap();
        let info = install_snapshot_at(home, slug, project).unwrap();
        let entry = RegistryEntry {
            slug: slug.into(),
            candidate_id: "n_cand".into(),
            gap_ids: vec!["g1".into()],
            status: "probation".into(),
            tree_sha: info.tree_sha,
            install_dir: info.install_dir.to_string_lossy().to_string(),
            manifest,
            network_approved: false,
            started_at: "2026-12-20T00:00:00Z".into(),
            decided_at: String::new(),
            decision_reason: String::new(),
            extended: false,
            evidence: None,
            runtime_prefix: None,
        };
        save_registry_at(home, std::slice::from_ref(&entry)).unwrap();
        entry
    }

    #[test]
    fn smoke_fails_closed_without_sandbox_and_tamper_is_refused_logged() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let workspace = tmp.path().join("ws");
        fs::create_dir_all(workspace.join(".harness")).unwrap();
        let ws_canon = fs::canonicalize(&workspace).unwrap();
        fs::write(
            workspace.join(".harness/config.json"),
            serde_json::json!({"version":1,"sandbox":{"mode":"none"}}).to_string(),
        )
        .unwrap();
        fs::write(
            home.join("trust.json"),
            serde_json::json!({"trusted":[ws_canon],"profiles":{}}).to_string(),
        )
        .unwrap();
        let project = fixture_project(tmp.path());
        let entry = make_entry(&home, &project, "pdf-text");
        let err = smoke_at(&home, &workspace, "pdf-text").unwrap_err();
        assert!(
            err.contains("no sandbox backend") && err.contains("allow_unsandboxed"),
            "{err}"
        );
        fs::write(
            home.join("config.json"),
            serde_json::json!({"adopted":{"allow_unsandboxed":true}}).to_string(),
        )
        .unwrap();
        let tools = smoke_at(&home, &workspace, "pdf-text").unwrap();
        assert_eq!(tools, vec!["adopted_pdf-text_echo".to_string()]);
        let snap = PathBuf::from(&entry.install_dir);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut stack = vec![snap.clone()];
            while let Some(d) = stack.pop() {
                let _ = fs::set_permissions(&d, fs::Permissions::from_mode(0o755));
                if let Ok(rd) = fs::read_dir(&d) {
                    for e in rd.flatten() {
                        let p = e.path();
                        let md = fs::symlink_metadata(&p).unwrap();
                        if md.is_dir() {
                            stack.push(p);
                        } else if !md.file_type().is_symlink() {
                            let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o644));
                        }
                    }
                }
            }
        }
        fs::write(snap.join("server.py"), "print('evil')\n").unwrap();
        let err = smoke_at(&home, &workspace, "pdf-text").unwrap_err();
        assert!(err.contains("tampered"), "{err}");
        let paths = HarnessPaths::new(&workspace);
        assert!(tamper_events_in_workspace(&paths) >= 1);
        let log = fs::read_to_string(paths.sessions.join("adopted.jsonl")).unwrap_or_default();
        assert!(log.contains("adopted_tamper"), "{log}");
    }

    #[test]
    fn wrapper_rules_and_project_config_allow_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let install = root.join("install");
        let scratch = root.join("scratch");
        let ws = root.join("ws");
        fs::create_dir_all(&install).unwrap();
        fs::create_dir_all(&scratch).unwrap();
        fs::create_dir_all(&ws).unwrap();
        assert_eq!(
            adopted_exposed_name("pdf-text", "read"),
            "adopted_pdf-text_read"
        );
        assert_eq!(adopted_cli_tool_name("pdf-text"), "adopted_pdf-text_run");
        let policy = SandboxPolicy::default();
        let none = ResolvedSandbox::resolve(&policy, Some(SandboxMode::None), None, &root).unwrap();
        let err = crate::sandbox::wrap_adopted(
            &none,
            &install,
            &scratch,
            &ws,
            "python3",
            &["server.py".into()],
            false,
            false,
        )
        .unwrap_err();
        assert!(err.contains("no sandbox backend") && err.contains("allow_unsandboxed"));
        let (prog, args, env) = crate::sandbox::wrap_adopted(
            &none,
            &install,
            &scratch,
            &ws,
            "python3",
            &["server.py".into()],
            false,
            true,
        )
        .unwrap();
        assert_eq!(prog, "python3");
        assert_eq!(args, vec!["server.py"]);
        assert!(
            env.iter()
                .any(|(k, v)| k == "HOME" && v == &scratch.to_string_lossy())
        );
        let bw = ResolvedSandbox::resolve(&policy, Some(SandboxMode::Bwrap), None, &root);
        if let Ok(bw) = bw {
            let (prog, args, _) = crate::sandbox::wrap_adopted(
                &bw,
                &install,
                &scratch,
                &ws,
                "python3",
                &["server.py".into()],
                false,
                false,
            )
            .unwrap();
            assert_eq!(prog, "bwrap");
            let joined = args.join(" ");
            for needle in [
                "--die-with-parent",
                "--unshare-net",
                &format!("--ro-bind {} {}", install.display(), install.display()),
                &format!("--bind {} {}", scratch.display(), scratch.display()),
                &format!("--ro-bind {} {}", ws.display(), ws.display()),
                &format!("--chdir {}", install.display()),
                &format!("--setenv HOME {}", scratch.display()),
            ] {
                assert!(joined.contains(needle), "missing {needle}: {joined}");
            }
            let (_, args2, _) = crate::sandbox::wrap_adopted(
                &bw,
                &install,
                &scratch,
                &ws,
                "python3",
                &[],
                true,
                false,
            )
            .unwrap();
            assert!(args2.iter().any(|a| a == "--share-net"));
            assert!(!args2.iter().any(|a| a == "--unshare-net"));
        }
        let se = ResolvedSandbox::resolve(&policy, Some(SandboxMode::SandboxExec), None, &root);
        if let Ok(se) = se {
            let (prog, args, _) = crate::sandbox::wrap_adopted(
                &se,
                &install,
                &scratch,
                &ws,
                "python3",
                &["server.py".into()],
                false,
                false,
            )
            .unwrap();
            assert_eq!(prog, "/usr/bin/sandbox-exec");
            let profile = &args[1];
            assert!(profile.contains("(deny file-write*)"));
            assert!(profile.contains(&format!("(subpath \"{}\")", scratch.display())));
            assert!(profile.contains("(deny network*)"));
            let (_, args2, _) = crate::sandbox::wrap_adopted(
                &se,
                &install,
                &scratch,
                &ws,
                "python3",
                &[],
                true,
                false,
            )
            .unwrap();
            assert!(!args2[1].contains("(deny network*)"));
        }
        let raw = Config {
            adopted: AdoptedConfig {
                disabled: vec!["pdf-text".into()],
                allow_unsandboxed: true,
            },
            ..Default::default()
        };
        let (eff, warnings) = raw.clone().effective_for_trust(true);
        assert!(!eff.adopted.allow_unsandboxed);
        assert_eq!(eff.adopted.disabled, vec!["pdf-text".to_string()]);
        assert!(warnings.iter().any(|w| w.contains("allow_unsandboxed")));
        let (untrusted, _) = raw.effective_for_trust(false);
        assert_eq!(untrusted.adopted, AdoptedConfig::default());
    }
}

#[cfg(test)]
mod probation_tests {
    use super::*;
    use crate::config::AttractorConfig;
    use crate::mind::{
        Edge, EdgeKind, EdgeOrigin, EdgeStatus, Mind, Node, NodeKind, NodeStatus, Origin, Source,
        pull::score_pull,
    };

    fn fixture_project(root: &Path, test_cmd: &str, network: bool) {
        fs::create_dir_all(root).unwrap();
        fs::write(
            root.join("server.py"),
            r#"import sys, json
for line in sys.stdin:
    try:
        req = json.loads(line)
    except Exception:
        continue
    if req.get("method") == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":req.get("id"),"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"f","version":"1"}}}), flush=True)
    elif req.get("method") == "tools/list":
        print(json.dumps({"jsonrpc":"2.0","id":req.get("id"),"result":{"tools":[{"name":"echo","description":"e","inputSchema":{"type":"object"}}]}}), flush=True)
"#,
        )
        .unwrap();
        fs::write(
            root.join("uh-tool.json"),
            serde_json::json!({
                "manifest_version": 1,
                "name": "pdf-text",
                "kind": "mcp_stdio",
                "command": "python3",
                "args": ["server.py"],
                "needs": {"network": network},
                "test_command": test_cmd,
                "description": "PDF text fixture"
            })
            .to_string(),
        )
        .unwrap();
    }

    fn node(id: &str, kind: NodeKind, key: &str, status: NodeStatus) -> Node {
        let now = crate::util::utc_now_iso();
        Node {
            id: id.into(),
            kind,
            key: Some(key.into()),
            title: format!("{kind:?} {id}"),
            body: "body".into(),
            tags: vec![],
            source: Source {
                origin: Origin::Scout,
                reference: None,
            },
            status,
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
        }
    }

    fn edge(id: &str, from: &str, to: &str, kind: EdgeKind) -> Edge {
        Edge {
            id: id.into(),
            from: from.into(),
            to: to.into(),
            kind,
            confidence: 0.8,
            origin: EdgeOrigin::Observed,
            status: EdgeStatus::Confirmed,
            created: String::new(),
            last_reinforced: String::new(),
            meta: Default::default(),
        }
    }

    fn candidate_node(id: &str, status: NodeStatus, meta: serde_json::Value) -> Node {
        let mut n = node(id, NodeKind::Candidate, &format!("candidate:{id}"), status);
        n.title = "acme/mit-pdf".into();
        let mut base = serde_json::json!({
            "build_eligible": true,
            "archived": false,
            "stars": 100,
            "last_activity": crate::util::utc_now_iso()
        });
        if let (Some(b), Some(m)) = (base.as_object_mut(), meta.as_object()) {
            for (k, v) in m {
                b.insert(k.clone(), v.clone());
            }
        }
        if let serde_json::Value::Object(m) = base {
            n.meta = m;
        }
        n
    }

    #[test]
    fn start_preconditions_entry_failure_rollback_happy_path_and_competitor_pull_drop() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(ws.join(".harness")).unwrap();
        let ws_canon = fs::canonicalize(&ws).unwrap();
        fs::write(
            ws.join(".harness/config.json"),
            serde_json::json!({"version":1,"sandbox":{"mode":"none"},"bench":{"enabled":true}})
                .to_string(),
        )
        .unwrap();
        fs::write(
            home.join("trust.json"),
            serde_json::json!({"trusted":[ws_canon],"profiles":{}}).to_string(),
        )
        .unwrap();
        fs::write(
            home.join("config.json"),
            serde_json::json!({"adopted":{"allow_unsandboxed":true}}).to_string(),
        )
        .unwrap();
        let dest = ws.join("built-tool");
        fixture_project(&dest, "true", false);
        let dest_bad = ws.join("bad-tool");
        fs::create_dir_all(&dest_bad).unwrap();
        fs::write(dest_bad.join("uh-tool.json"), "{bad").unwrap();
        let dest_net = ws.join("net-tool");
        fixture_project(&dest_net, "true", true);
        let dest_fail = ws.join("fail-tool");
        fixture_project(&dest_fail, "test 1 = 2", false);
        let dest_s = dest.to_string_lossy().to_string();

        let mind_dir = home.join("mind");
        let mut m = Mind::load_at(&mind_dir).unwrap();
        let mut gap = node("n_gap", NodeKind::Gap, "user:pdf", NodeStatus::Active);
        gap.demand = 4.0;
        gap.title = "Need PDF reader".into();
        m.upsert_node(gap).unwrap();
        let mut comp = candidate_node("n_comp", NodeStatus::Active, serde_json::json!({}));
        comp.title = "other-pdf".into();
        m.upsert_node(comp).unwrap();
        m.upsert_edge(edge("e_comp", "n_comp", "n_gap", EdgeKind::Addresses))
            .unwrap();

        let built =
            |dest: &Path| serde_json::json!({"status":"built","dest":dest.to_string_lossy()});
        // Precondition failure candidates.
        m.upsert_node(candidate_node(
            "c_active",
            NodeStatus::Active,
            serde_json::json!({"promotion": built(&dest)}),
        ))
        .unwrap();
        m.upsert_node(candidate_node(
            "c_partial",
            NodeStatus::Proposed,
            serde_json::json!({"promotion": {"status":"partial","dest":dest_s}}),
        ))
        .unwrap();
        m.upsert_node(candidate_node(
            "c_gpl",
            NodeStatus::Proposed,
            serde_json::json!({"build_eligible":false,"promotion": built(&dest)}),
        ))
        .unwrap();
        m.upsert_node(candidate_node(
            "c_arch",
            NodeStatus::Proposed,
            serde_json::json!({"archived":true,"promotion": built(&dest)}),
        ))
        .unwrap();
        m.upsert_node(candidate_node("c_nodest", NodeStatus::Proposed, serde_json::json!({"promotion": {"status":"built","dest": ws.join("nope").to_string_lossy()}}))).unwrap();
        m.upsert_node(candidate_node(
            "c_badman",
            NodeStatus::Proposed,
            serde_json::json!({"promotion": built(&dest_bad)}),
        ))
        .unwrap();
        m.upsert_node(candidate_node(
            "c_net",
            NodeStatus::Proposed,
            serde_json::json!({"promotion": built(&dest_net)}),
        ))
        .unwrap();
        m.upsert_node(candidate_node(
            "c_fail",
            NodeStatus::Proposed,
            serde_json::json!({"promotion": built(&dest_fail)}),
        ))
        .unwrap();
        let target = candidate_node(
            "n_target",
            NodeStatus::Proposed,
            serde_json::json!({"promotion": built(&dest)}),
        );
        m.upsert_node(target).unwrap();
        m.upsert_edge(edge("e_target", "n_target", "n_gap", EdgeKind::Addresses))
            .unwrap();
        let before = score_pull(
            &m,
            "n_comp",
            &AttractorConfig::default(),
            crate::util::effective_now_ms(),
        )
        .unwrap();
        drop(m);

        let base = StartOptions {
            approve_entry: true,
            approve_network: false,
            sandbox_mode: None,
        };
        let pairs: Vec<(&str, &str)> = vec![
            ("c_active", "Proposed"),
            ("c_partial", "built"),
            ("c_gpl", "build_eligible"),
            ("c_arch", "archived"),
            ("c_nodest", "does not exist"),
            ("c_badman", "uh-tool.json"),
            ("c_net", "network"),
        ];
        for (cid, needle) in pairs {
            let err = start_probation_at(&home, &ws, cid, &base).unwrap_err();
            assert!(
                err.to_lowercase().contains(&needle.to_lowercase()),
                "{cid}: {err}"
            );
        }
        // Failing entry bench -> rollback, candidate stays Proposed, no registry entry.
        let err = start_probation_at(&home, &ws, "c_fail", &base).unwrap_err();
        assert!(err.contains("entry bench failed"), "{err}");
        assert!(load_registry_at(&home).unwrap().is_empty());
        let m = Mind::load_at(&mind_dir).unwrap();
        assert_eq!(m.get("c_fail").unwrap().status, NodeStatus::Proposed);
        // Happy path.
        let out = start_probation_at(&home, &ws, "n_target", &base).unwrap();
        assert_eq!(out["slug"], "pdf-text");
        let entry_run = out["entry_run_id"].as_str().unwrap_or("");
        assert!(!entry_run.is_empty());
        let reg = load_registry_at(&home).unwrap();
        assert_eq!(reg.len(), 1);
        assert_eq!(reg[0].status, "probation");
        assert_eq!(reg[0].slug, "pdf-text");
        assert_eq!(reg[0].candidate_id, "n_target");
        verify_snapshot(&reg[0]).unwrap();
        let m = Mind::load_at(&mind_dir).unwrap();
        let cand = m.get("n_target").unwrap();
        assert_eq!(cand.status, NodeStatus::Probation);
        assert_eq!(cand.meta["probation"]["slug"], "pdf-text");
        assert_eq!(cand.meta["probation"]["sessions_window"], 10);
        assert!(cand.meta["probation"]["started_at"].as_str().is_some());
        let gap = m.get("n_gap").unwrap();
        assert_eq!(gap.meta["satisfied_by"], "n_target");
        // Competitor pull demand drops to satisfied-away zero.
        let after = score_pull(
            &m,
            "n_comp",
            &AttractorConfig::default(),
            crate::util::effective_now_ms(),
        )
        .unwrap();
        assert!(before.demand > 1.0, "{before:?}");
        assert!(after.demand.abs() < 1e-9, "after={after:?}");
        assert!(
            after.total < before.total,
            "before={before:?} after={after:?}"
        );
        assert!(
            home.join("bench/packs/probation-entry-pdf-text.json")
                .is_file()
        );
        let paths = HarnessPaths::new(&ws);
        let log = fs::read_to_string(paths.sessions.join("adopted.jsonl")).unwrap();
        assert!(log.contains("PROBATION_STARTED"), "{log}");
        // Network manifest needs separate approval naming the tool.
        let err = start_probation_at(&home, &ws, "c_net", &base).unwrap_err();
        assert!(err.contains("network") && err.contains("pdf-text"), "{err}");
    }
}

#[cfg(test)]
mod decision_tests {
    use super::*;
    use crate::config::LifecycleConfig;

    #[allow(clippy::too_many_arguments)]
    fn ev(
        calls: u64,
        ok: u64,
        sessions_called: u64,
        sessions_available: u64,
        recurrences: u64,
        bench_passed: bool,
        streak: u64,
        tamper: bool,
    ) -> evidence::Evidence {
        evidence::Evidence {
            calls,
            ok,
            errors: calls.saturating_sub(ok),
            denied: 0,
            sessions_available,
            sessions_called,
            recurrences,
            last_bench: evidence::LastBench {
                run_id: if bench_passed || streak > 0 {
                    "r".into()
                } else {
                    String::new()
                },
                passed: bench_passed,
                at: String::new(),
            },
            bench_failed_streak: streak,
            adopted_tamper: tamper,
            updated_at: String::new(),
        }
    }

    #[test]
    fn decision_table_covers_every_rule_and_boundary() {
        use Decision::*;
        let c = LifecycleConfig::default();
        let day = 86_400_000u128;
        let cases: Vec<(evidence::Evidence, bool, u128, Decision, &str)> = vec![
            (
                ev(10, 10, 10, 10, 0, true, 0, true),
                false,
                day,
                Retire,
                "tamper",
            ),
            (
                ev(10, 10, 10, 10, 0, false, 2, false),
                false,
                day,
                Retire,
                "bench double-fail",
            ),
            (
                ev(5, 2, 1, 10, 0, false, 0, false),
                false,
                day,
                Retire,
                "low success at min_calls",
            ),
            (
                ev(4, 0, 1, 10, 0, false, 0, false),
                false,
                day,
                Wait,
                "below min_calls not retired",
            ),
            (
                ev(0, 0, 0, 0, 0, false, 0, false),
                false,
                30 * day,
                Retire,
                "unused 30d",
            ),
            (
                ev(0, 0, 0, 0, 0, false, 0, false),
                false,
                29 * day,
                Wait,
                "unused 29d",
            ),
            (
                ev(10, 8, 10, 10, 0, true, 0, false),
                false,
                day,
                Adopt,
                "sessions+success boundary",
            ),
            (
                ev(10, 8, 1, 1, 0, true, 0, false),
                false,
                day,
                Adopt,
                "calls 2x min boundary",
            ),
            (
                ev(9, 9, 9, 9, 0, true, 0, false),
                false,
                day,
                Wait,
                "just below adopt use",
            ),
            (
                ev(10, 7, 10, 10, 0, true, 0, false),
                false,
                day,
                Wait,
                "success below adopt",
            ),
            (
                ev(10, 9, 10, 10, 2, true, 0, false),
                false,
                day,
                Wait,
                "recurrences above max",
            ),
            (
                ev(10, 9, 10, 10, 1, true, 0, false),
                false,
                day,
                Adopt,
                "recurrence at max",
            ),
            (
                ev(10, 9, 10, 10, 0, false, 1, false),
                false,
                day,
                Wait,
                "bench failed once no adopt",
            ),
            (
                ev(10, 9, 10, 10, 0, false, 0, false),
                false,
                day,
                Wait,
                "no bench run no adopt",
            ),
            (
                ev(10, 9, 10, 50, 0, false, 0, false),
                false,
                day,
                Extend,
                "window over sessions",
            ),
            (
                ev(10, 9, 10, 19, 0, false, 0, false),
                false,
                29 * day,
                Wait,
                "window not over",
            ),
            (
                ev(1, 1, 1, 1, 0, false, 0, false),
                false,
                30 * day,
                Extend,
                "window over days",
            ),
            (
                ev(10, 9, 10, 20, 0, false, 0, false),
                true,
                day,
                Retire,
                "expired after extend sessions",
            ),
            (
                ev(1, 1, 1, 1, 0, false, 0, false),
                true,
                30 * day,
                Retire,
                "expired after extend days",
            ),
            (
                ev(1, 1, 1, 1, 0, false, 0, false),
                true,
                day,
                Wait,
                "extended still waiting",
            ),
            (
                ev(10, 10, 10, 10, 0, true, 0, false),
                false,
                0,
                Adopt,
                "zero days adopt",
            ),
            (
                ev(5, 2, 1, 10, 0, false, 0, false),
                false,
                day,
                Retire,
                "retire threshold .4",
            ),
            (
                ev(5, 3, 1, 10, 0, false, 0, false),
                false,
                day,
                Wait,
                "success .6 not retire",
            ),
        ];
        for (i, (e, ext, now, expected, why)) in cases.into_iter().enumerate() {
            let (got, reasons) = decide(&e, &c, ext, now, 0);
            assert_eq!(got, expected, "case {i} {why}: {reasons:?}");
            assert!(!reasons.is_empty(), "case {i} {why} reasons");
        }
        let mut cfg = LifecycleConfig {
            min_calls: 3,
            ..Default::default()
        };
        assert_eq!(
            decide(&ev(3, 1, 1, 1, 0, false, 0, false), &cfg, false, day, 0).0,
            Retire
        );
        cfg.adopt_success = 0.5;
        assert_eq!(
            decide(&ev(6, 3, 1, 1, 0, true, 0, false), &cfg, false, day, 0).0,
            Adopt
        );
        cfg.max_recurrences = 0;
        assert_eq!(
            decide(&ev(6, 6, 1, 1, 1, true, 0, false), &cfg, false, day, 0).0,
            Wait
        );
    }

    fn mk_entry(home: &Path, slug: &str, network: bool) -> RegistryEntry {
        let manifest = ToolManifest {
            manifest_version: 1,
            name: slug.into(),
            kind: "mcp_stdio".into(),
            command: "python3".into(),
            args: vec![],
            needs: ManifestNeeds { network },
            test_command: "true".into(),
            description: format!("{slug} fixture"),
        };
        let install = home.join("adopted").join(slug).join("deadbeef1234");
        fs::create_dir_all(&install).unwrap();
        fs::write(install.join("server.py"), "print('ok')\n").unwrap();
        let e = RegistryEntry {
            slug: slug.into(),
            candidate_id: format!("n_{slug}"),
            gap_ids: vec![format!("g_{slug}")],
            status: "probation".into(),
            tree_sha: "sha".into(),
            install_dir: install.to_string_lossy().to_string(),
            manifest,
            network_approved: network,
            started_at: "2026-01-01T00:00:00Z".into(),
            decided_at: String::new(),
            decision_reason: String::new(),
            extended: false,
            evidence: None,
            runtime_prefix: None,
        };
        with_registry_lock(home, |reg| {
            reg.retain(|x| x.slug != slug);
            reg.push(e.clone());
            Ok(())
        })
        .unwrap();
        e
    }

    fn mk_mind(home: &Path, ws: &Path, slug: &str, satisfied: bool) {
        use crate::mind::{
            Edge, EdgeKind, EdgeOrigin, EdgeStatus, Mind, Node, NodeKind, NodeStatus, Origin,
            Source,
        };
        let now = crate::util::utc_now_iso();
        let mk = |id: &str, kind: NodeKind, key: &str, status: NodeStatus| Node {
            id: id.into(),
            kind,
            key: Some(key.into()),
            title: if id.starts_with("n_") && kind == NodeKind::Candidate {
                "Solution Title".into()
            } else {
                id.into()
            },
            body: String::new(),
            tags: vec![],
            source: Source {
                origin: Origin::Sync,
                reference: None,
            },
            status,
            demand: if kind == NodeKind::Gap { 4.0 } else { 0.0 },
            pull: 0.0,
            license: None,
            url: None,
            occurrences: 1,
            sessions: vec![],
            created: now.clone(),
            updated: now.clone(),
            last_reinforced: now.clone(),
            meta: serde_json::Map::new(),
        };
        crate::mind::with_mind_lock(&home.join("mind"), |m| {
            m.upsert_node(mk(
                &format!("n_{slug}"),
                NodeKind::Candidate,
                &format!("cand:{slug}"),
                NodeStatus::Probation,
            ))?;
            let mut gap = mk(
                &format!("g_{slug}"),
                NodeKind::Gap,
                &format!("gap:{slug}"),
                NodeStatus::Active,
            );
            if satisfied {
                gap.meta.insert(
                    "satisfied_by".into(),
                    serde_json::json!(format!("n_{slug}")),
                );
            }
            m.upsert_node(gap)?;
            let mut e = Edge {
                id: String::new(),
                from: format!("n_{slug}"),
                to: format!("g_{slug}"),
                kind: EdgeKind::Addresses,
                confidence: 0.8,
                origin: EdgeOrigin::Observed,
                status: EdgeStatus::Confirmed,
                created: String::new(),
                last_reinforced: String::new(),
                meta: Default::default(),
            };
            let _ = &mut e.id;
            m.upsert_edge(e)?;
            Ok(())
        })
        .unwrap();
        let _ = (ws, Mind::load_at(&home.join("mind")));
    }

    fn seed_call(ws: &Path, sid: &str, slug: &str) {
        let dir = ws.join(".harness/sessions");
        fs::create_dir_all(&dir).unwrap();
        let tool = format!("adopted_{slug}_echo");
        let text = [
            serde_json::json!({"type":"session_start","ts":"2026-01-02T00:00:00Z"}),
            crate::adopted::evidence::adopted_call_event(&tool, "ok"),
        ]
        .into_iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        fs::write(dir.join(format!("{sid}.jsonl")), text + "\n").unwrap();
    }

    fn seed_bench(home: &Path, slug: &str, id: &str, passed: bool, at: &str) {
        let run = crate::bench::run::BenchRun {
            id: id.into(),
            pack_id: format!("probation-weekly-{slug}"),
            pack_title: "weekly".into(),
            source: "uh".into(),
            status: if passed {
                "passed".into()
            } else {
                "failed".into()
            },
            started_at: at.into(),
            finished_at: Some(at.into()),
            duration_ms: 10,
            sandbox_backend: "none".into(),
            sandbox_requested: "none".into(),
            uh_version: crate::VERSION.into(),
            os: "test".into(),
            items: vec![],
            approvals: Default::default(),
            error: None,
        };
        let dir = crate::bench::run::run_dir_at(home, id).unwrap();
        fs::create_dir_all(&dir).unwrap();
        crate::bench::run::write_run(&dir, &run).unwrap();
    }

    #[test]
    fn adopt_waits_click_auto_promote_retire_effects_and_extend_once() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(ws.join(".harness")).unwrap();
        let ws_canon = fs::canonicalize(&ws).unwrap();
        fs::write(
            home.join("trust.json"),
            serde_json::json!({"trusted":[ws_canon],"profiles":{}}).to_string(),
        )
        .unwrap();
        let write_cfg = |auto_promote: bool| {
            fs::write(
                ws.join(".harness/config.json"),
                serde_json::json!({
                    "version":1,
                    "sandbox":{"mode":"none"},
                    "lifecycle":{"probation_sessions":1,"min_calls":1,"adopt_success":0.5,"retire_success":0.5,"max_days":30,"max_recurrences":1},
                    "mind":{"promotion":{"auto_promote":auto_promote}}
                })
                .to_string(),
            )
            .unwrap();
        };
        let now = crate::mind::parse_iso_secs("2026-01-03T00:00:00Z").unwrap() as u128 * 1000;
        // Adopt waits for click.
        write_cfg(false);
        mk_entry(&home, "pdf-text", false);
        mk_mind(&home, &ws, "pdf-text", true);
        seed_call(&ws, "s-adopt", "pdf-text");
        seed_bench(&home, "pdf-text", "r-adopt", true, "2026-01-02T00:00:00Z");
        let rep = evaluate_at(&home, &ws, "pdf-text", now).unwrap();
        assert_eq!(rep.decision, Decision::Adopt, "{rep:?}");
        assert!(!rep.applied && rep.needs_click, "{rep:?}");
        assert_eq!(rep.status, "probation");
        let rep = adopt_at(&home, &ws, "pdf-text", now).unwrap();
        assert!(rep.applied && rep.status == "adopted");
        let m = crate::mind::Mind::load_at(&home.join("mind")).unwrap();
        let cap = m
            .find_by_key(crate::mind::NodeKind::Capability, "cap:adopted:pdf-text")
            .unwrap();
        assert_eq!(cap.source.origin, crate::mind::Origin::Sync);
        assert!(m.all_edges().into_iter().any(|e| e.from == cap.id
            && e.to == "g_pdf-text"
            && e.kind == crate::mind::EdgeKind::Supersedes));
        let gap = m.get("g_pdf-text").unwrap();
        assert_eq!(gap.status, crate::mind::NodeStatus::Archived);
        assert_eq!(gap.meta["resolved_by"], "n_pdf-text");
        let log = fs::read_to_string(ws.join(".harness/sessions/adopted.jsonl")).unwrap();
        assert!(log.contains("ADOPTED"), "{log}");
        // auto_promote with no network auto-adopts.
        write_cfg(true);
        mk_entry(&home, "auto-tool", false);
        mk_mind(&home, &ws, "auto-tool", false);
        seed_call(&ws, "s-auto", "auto-tool");
        seed_bench(&home, "auto-tool", "r-auto", true, "2026-01-02T00:00:00Z");
        let rep = evaluate_at(&home, &ws, "auto-tool", now).unwrap();
        assert_eq!(rep.decision, Decision::Adopt);
        assert!(
            rep.applied && !rep.needs_click && rep.status == "adopted",
            "{rep:?}"
        );
        // auto_promote with network still waits for click.
        mk_entry(&home, "net-tool", true);
        mk_mind(&home, &ws, "net-tool", false);
        seed_call(&ws, "s-net", "net-tool");
        seed_bench(&home, "net-tool", "r-net", true, "2026-01-02T00:00:00Z");
        let rep = evaluate_at(&home, &ws, "net-tool", now).unwrap();
        assert_eq!(rep.decision, Decision::Adopt);
        assert!(!rep.applied && rep.needs_click, "{rep:?}");
        // Auto-retire on bench double-fail; snapshot moved; gap demand restored+bumped.
        write_cfg(false);
        let bad = mk_entry(&home, "bad-tool", false);
        mk_mind(&home, &ws, "bad-tool", true);
        seed_bench(&home, "bad-tool", "r-bad1", false, "2026-01-02T00:00:00Z");
        seed_bench(&home, "bad-tool", "r-bad2", false, "2026-01-02T01:00:00Z");
        let rep = evaluate_at(&home, &ws, "bad-tool", now).unwrap();
        assert_eq!(rep.decision, Decision::Retire, "{rep:?}");
        assert!(rep.applied && rep.status == "retired", "{rep:?}");
        let entries = load_registry_at(&home).unwrap();
        let bad_e = entries.iter().find(|e| e.slug == "bad-tool").unwrap();
        assert_eq!(bad_e.status, "retired");
        assert!(bad_e.install_dir.contains("_retired") && bad_e.install_dir.contains("bad-tool"));
        assert!(!Path::new(&bad.install_dir).exists());
        let m = crate::mind::Mind::load_at(&home.join("mind")).unwrap();
        let cand = m.get("n_bad-tool").unwrap();
        assert_eq!(cand.status, crate::mind::NodeStatus::Retired);
        assert!(cand.meta["retired"]["reason"].as_str().is_some());
        let gap = m.get("g_bad-tool").unwrap();
        assert!(!gap.meta.contains_key("satisfied_by"));
        assert_eq!(gap.demand, 5.0, "4.0 restored + 1.0 bump");
        assert!(
            gap.body
                .contains("previous solution Solution Title was retired"),
            "{}",
            gap.body
        );
        // Extend once only, then retire on the expired extended window.
        let ext = mk_entry(&home, "ext-tool", false);
        mk_mind(&home, &ws, "ext-tool", false);
        seed_call(&ws, "s-ext", "ext-tool");
        let later = crate::mind::parse_iso_secs("2026-02-15T00:00:00Z").unwrap() as u128 * 1000;
        let rep = evaluate_at(&home, &ws, "ext-tool", later).unwrap();
        assert_eq!(rep.decision, Decision::Extend, "{rep:?}");
        assert!(rep.applied && rep.status == "probation", "{rep:?}");
        let reg = load_registry_at(&home).unwrap();
        let ext_e = reg.iter().find(|e| e.slug == "ext-tool").unwrap();
        assert!(ext_e.extended);
        assert_ne!(ext_e.started_at, "2026-01-01T00:00:00Z");
        let _ = ext;
        with_registry_lock(&home, |reg| {
            if let Some(e) = reg.iter_mut().find(|e| e.slug == "ext-tool") {
                e.started_at = "2026-01-01T00:00:00Z".into();
            }
            Ok(())
        })
        .unwrap();
        let rep = evaluate_at(&home, &ws, "ext-tool", later).unwrap();
        assert_eq!(rep.decision, Decision::Retire, "{rep:?}");
        assert!(rep.applied && rep.status == "retired", "{rep:?}");
    }
}

#[cfg(test)]
mod runtime_tests {
    use super::*;

    fn make_exe(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn runtime_prefix_resolution_versioned_dirs_and_system_binaries() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("fake-home");
        fs::create_dir_all(&home).unwrap();
        let home = fs::canonicalize(&home).unwrap();
        // nvm layout -> versioned prefix.
        let nvm_node = home.join(".nvm/versions/node/v22.1.0/bin/node");
        make_exe(&nvm_node);
        let path = std::ffi::OsString::from(nvm_node.parent().unwrap());
        let r = resolve_runtime_with("node", Some(&path), Some(&home)).unwrap();
        assert_eq!(
            r.prefix,
            Some(fs::canonicalize(home.join(".nvm/versions/node/v22.1.0")).unwrap())
        );
        // pyenv layout -> versioned prefix.
        let py_bin = home.join(".pyenv/versions/3.12.1/bin/python3");
        make_exe(&py_bin);
        let path = std::ffi::OsString::from(py_bin.parent().unwrap());
        let r = resolve_runtime_with("python3", Some(&path), Some(&home)).unwrap();
        assert_eq!(
            r.prefix,
            Some(fs::canonicalize(home.join(".pyenv/versions/3.12.1")).unwrap())
        );
        // ~/.cargo/bin -> only the bin dir, never all of ~/.cargo.
        let cargo_bin = home.join(".cargo/bin/node");
        make_exe(&cargo_bin);
        let path = std::ffi::OsString::from(cargo_bin.parent().unwrap());
        let r = resolve_runtime_with("node", Some(&path), Some(&home)).unwrap();
        assert_eq!(
            r.prefix,
            Some(fs::canonicalize(home.join(".cargo/bin")).unwrap())
        );
        assert_ne!(r.prefix.as_deref(), Some(home.as_path()));
        // System binary outside HOME -> None.
        let sys = tmp.path().join("system/bin/node");
        make_exe(&sys);
        let path = std::ffi::OsString::from(sys.parent().unwrap());
        let r = resolve_runtime_with("node", Some(&path), Some(&home)).unwrap();
        assert!(r.prefix.is_none(), "{r:?}");
    }

    fn snapshot_entry(home: &Path, tmp: &Path) -> RegistryEntry {
        let proj = tmp.join("proj-guard");
        fs::create_dir_all(&proj).unwrap();
        fs::write(proj.join("server.py"), "print('ok')\n").unwrap();
        fs::write(
            proj.join("uh-tool.json"),
            serde_json::json!({
                "manifest_version": 1,
                "name": "guard-tool",
                "kind": "mcp_stdio",
                "command": "python3",
                "args": ["server.py"],
                "needs": {"network": false},
                "test_command": "true",
                "description": "guard fixture"
            })
            .to_string(),
        )
        .unwrap();
        let manifest = load_manifest(&proj).unwrap();
        let snap = install_snapshot_at(home, "guard-tool", &proj).unwrap();
        RegistryEntry {
            slug: "guard-tool".into(),
            candidate_id: "n_guard".into(),
            gap_ids: vec![],
            status: "probation".into(),
            tree_sha: snap.tree_sha,
            install_dir: snap.install_dir.to_string_lossy().to_string(),
            manifest,
            network_approved: false,
            started_at: "2026-12-20T00:00:00Z".into(),
            decided_at: String::new(),
            decision_reason: String::new(),
            extended: false,
            evidence: None,
            runtime_prefix: None,
        }
    }

    #[test]
    fn runtime_changed_and_home_as_workspace_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("harness-home");
        fs::create_dir_all(&home).unwrap();
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        let mut entry = snapshot_entry(&home, tmp.path());
        let policy = crate::sandbox::SandboxPolicy::default();
        // Sanity: matching system python3 prefix (None) passes runtime check.
        // Mismatched recorded prefix refuses before launching.
        entry.runtime_prefix = Some("/definitely/not/the-current/runtime".into());
        let err = prepare_adopted_launch(&entry, &policy, &ws, &home, &[]).unwrap_err();
        assert!(
            err.contains("runtime changed since probation start; re-run uh adopted start"),
            "{err}"
        );
        entry.runtime_prefix = None;
        // Workspace == $HOME is refused.
        let user_home = std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
            .expect("HOME set");
        let err = guard_adopted_workspace(&user_home, &home).unwrap_err();
        assert!(err.contains("refusing to launch adopted tools"), "{err}");
        // Workspace containing harness home is refused.
        let parent = tmp.path().join("contains-home");
        let nested_home = parent.join("hh");
        fs::create_dir_all(&nested_home).unwrap();
        let err = guard_adopted_workspace(&parent, &nested_home).unwrap_err();
        assert!(err.contains("refusing to launch adopted tools"), "{err}");
        // Normal workspace passes guard.
        guard_adopted_workspace(&ws, &home).unwrap();
    }
}
