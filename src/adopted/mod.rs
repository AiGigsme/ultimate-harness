//! Adopted tools lifecycle (v0.17): manifest validation, snapshot registry,
//! sandboxed launch, evidence, decisions, and probation/adopt/retire flows.

use crate::config::HarnessPaths;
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

pub fn cli_dispatch(args: &[String]) -> i32 {
    match args.first().map(|s| s.as_str()) {
        Some("check-manifest") => cli_check_manifest(&args[1..]),
        Some("smoke") => cli_smoke(&args[1..]),
        Some("--help") | Some("-h") | None => {
            println!(
                "USAGE: uh adopted check-manifest <dir> [--json]\n\nAdopted tool lifecycle commands (see `uh adopted --help` in v0.17)."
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
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SnapshotInfo {
    pub slug: String,
    pub tree_sha: String,
    pub install_dir: PathBuf,
    pub scratch_dir: PathBuf,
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
    verify_snapshot(entry)?;
    let install = PathBuf::from(&entry.install_dir);
    let scratch = adopted_dir_at(home).join(&entry.slug).join("scratch");
    private_dir(&scratch)?;
    let network = entry.manifest.needs.network && entry.network_approved;
    let sandbox = crate::sandbox::ResolvedSandbox::resolve(policy, None, Some(network), workspace)?;
    let allow = allow_unsandboxed_at(home);
    let cmd = entry.manifest.command.trim();
    let resolved_cmd = if matches!(cmd, "node" | "python3" | "deno" | "bun") {
        cmd.to_string()
    } else {
        install.join(cmd).to_string_lossy().to_string()
    };
    let mut inner_args = entry.manifest.args.clone();
    inner_args.extend(extra_args.iter().cloned());
    let (program, args, env) = crate::sandbox::wrap_adopted(
        &sandbox,
        &install,
        &scratch,
        workspace,
        &resolved_cmd,
        &inner_args,
        network,
        allow,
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
