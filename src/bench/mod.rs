//! Workbench (v0.16): bench packs, pack store, and cwd confinement.
//!
//! A bench pack is untrusted input. Structural validation happens on import;
//! cwd confinement and risk re-classification happen again at run time.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

pub mod repair;
pub mod report;
pub mod risk;
pub mod run;
pub mod suggest;

use crate::config::BenchConfig;
use crate::util::{harness_home, write_atomic};

pub const MAX_ITEMS: usize = 50;
pub const MAX_COMMAND_CHARS: usize = 2000;
pub const DEFAULT_TIMEOUT_SECS: u64 = 300;
pub const MIN_TIMEOUT_SECS: u64 = 5;
pub const MAX_TIMEOUT_SECS: u64 = 3600;

fn default_exit_code() -> i32 {
    0
}

fn default_timeout_secs() -> u64 {
    DEFAULT_TIMEOUT_SECS
}

fn default_source() -> String {
    "user".to_string()
}

/// A bench pack file. Unknown fields are rejected by serde.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BenchPack {
    pub bench_version: u32,
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default = "default_source")]
    pub source: String,
    pub items: Vec<BenchItem>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BenchItem {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub why: String,
    pub cwd: String,
    pub command: String,
    #[serde(default)]
    pub risk: Option<String>,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub expect: BenchExpect,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BenchExpect {
    #[serde(default = "default_exit_code")]
    pub exit_code: i32,
    #[serde(default)]
    pub stdout_contains: Vec<String>,
    #[serde(default)]
    pub stdout_not_contains: Vec<String>,
    #[serde(default)]
    pub json: Vec<BenchJsonCheck>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BenchJsonCheck {
    pub path: String,
    pub op: String,
    #[serde(default)]
    pub value: Option<Value>,
}

/// Which declared risk strings are accepted. Kept here so pack validation can
/// reject unknown declarations before `risk::RiskClass` exists at parse time.
pub fn valid_declared_risk(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().replace('-', "_").as_str(),
        "read_only" | "readonly" | "build" | "writes" | "network"
    )
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Validate a dot-separated JSON path containing keys and `[n]` indices.
pub fn valid_json_path(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let bytes = path.as_bytes();
    let mut i = 0usize;
    let mut expect_key = true;
    while i < bytes.len() {
        let b = bytes[i];
        if expect_key {
            if b == b'[' {
                // A leading index is allowed (arrays at root).
                let start = i + 1;
                let mut j = start;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j == start || j >= bytes.len() || bytes[j] != b']' {
                    return false;
                }
                i = j + 1;
                expect_key = false;
                continue;
            }
            if !(b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
                return false;
            }
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
            {
                i += 1;
            }
            if i == start {
                return false;
            }
            expect_key = false;
            continue;
        }
        match b {
            b'.' => {
                i += 1;
                if i >= bytes.len() {
                    return false;
                }
                expect_key = true;
            }
            b'[' => {
                let start = i + 1;
                let mut j = start;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j == start || j >= bytes.len() || bytes[j] != b']' {
                    return false;
                }
                i = j + 1;
            }
            _ => return false,
        }
    }
    !expect_key
}

/// Validate pack structure and normalize timeout clamps. Does not touch the
/// filesystem; cwd confinement is validated separately with [`validate_pack_cwds`].
pub fn validate_pack_structure(pack: &mut BenchPack) -> Result<(), String> {
    if pack.bench_version != 1 {
        return Err(format!(
            "unsupported bench_version {} (only 1 is supported)",
            pack.bench_version
        ));
    }
    if !valid_id(&pack.id) {
        return Err(format!(
            "invalid pack id `{}` (expected [a-z0-9-]{{1,48}})",
            pack.id
        ));
    }
    if !matches!(pack.source.as_str(), "claude" | "uh" | "user") {
        return Err(format!(
            "invalid source `{}` (expected claude, uh, or user)",
            pack.source
        ));
    }
    if pack.items.len() > MAX_ITEMS {
        return Err(format!(
            "pack has {} items; at most {MAX_ITEMS} are allowed",
            pack.items.len()
        ));
    }
    let mut seen = HashSet::new();
    for item in pack.items.iter_mut() {
        if !valid_id(&item.id) {
            return Err(format!(
                "invalid item id `{}` (expected [a-z0-9-]{{1,48}})",
                item.id
            ));
        }
        if !seen.insert(item.id.clone()) {
            return Err(format!("duplicate item id `{}`", item.id));
        }
        if item.title.trim().is_empty() {
            return Err(format!("item `{}`: title is required", item.id));
        }
        if item.cwd.trim().is_empty() {
            return Err(format!("item `{}`: cwd is required", item.id));
        }
        let cmd = item.command.trim();
        if cmd.is_empty() {
            return Err(format!("item `{}`: command is required", item.id));
        }
        if cmd.chars().count() > MAX_COMMAND_CHARS {
            return Err(format!(
                "item `{}`: command exceeds {MAX_COMMAND_CHARS} chars",
                item.id
            ));
        }
        if item.command.contains('\n') || item.command.contains('\r') {
            return Err(format!(
                "item `{}`: command must be a single line (use && instead of newlines)",
                item.id
            ));
        }
        if let Some(risk) = &item.risk {
            if !valid_declared_risk(risk) {
                return Err(format!(
                    "item `{}`: invalid risk `{risk}` (expected read_only, build, writes, or network)",
                    item.id
                ));
            }
        }
        item.timeout_secs = item.timeout_secs.clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS);
        for chk in &item.expect.json {
            if !valid_json_path(&chk.path) {
                return Err(format!(
                    "item `{}`: invalid JSON path `{}`",
                    item.id, chk.path
                ));
            }
            if !matches!(
                chk.op.as_str(),
                "eq" | "ne" | "gt" | "gte" | "lt" | "lte" | "contains" | "exists"
            ) {
                return Err(format!(
                    "item `{}`: invalid JSON op `{}` (expected eq|ne|gt|gte|lt|lte|contains|exists)",
                    item.id, chk.op
                ));
            }
            if chk.op != "exists" && chk.value.is_none() {
                return Err(format!(
                    "item `{}`: JSON op `{}` requires a value",
                    item.id, chk.op
                ));
            }
        }
    }
    Ok(())
}

/// Extract the first fenced ```bench block from a markdown document.
pub fn extract_bench_block(markdown: &str) -> Result<String, String> {
    let mut lines = markdown.lines();
    while let Some(line) = lines.next() {
        let t = line.trim();
        if t == "```bench" || t.starts_with("```bench ") {
            let mut body = String::new();
            let mut closed = false;
            for inner in lines.by_ref() {
                if inner.trim() == "```" {
                    closed = true;
                    break;
                }
                body.push_str(inner);
                body.push('\n');
            }
            if !closed {
                return Err("unterminated ```bench block".to_string());
            }
            return Ok(body);
        }
    }
    Err("no ```bench fenced block found".to_string())
}

/// Parse pack JSON or markdown containing a ```bench block.
pub fn parse_pack_text(text: &str) -> Result<BenchPack, String> {
    let trimmed = text.trim_start();
    let json_text = if trimmed.starts_with('{') {
        trimmed.to_string()
    } else {
        extract_bench_block(text)?
    };
    serde_json::from_str::<BenchPack>(&json_text).map_err(|e| format!("invalid bench pack: {e}"))
}

pub fn parse_pack_file(path: &Path) -> Result<BenchPack, String> {
    let text =
        fs::read_to_string(path).map_err(|e| format!("read bench pack {}: {e}", path.display()))?;
    parse_pack_text(&text)
}

// ---------------------------------------------------------------------------
// Allowed roots and cwd confinement
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct AllowedRoots {
    pub roots: Vec<PathBuf>,
    pub harness_home: PathBuf,
    pub user_home: Option<PathBuf>,
}

fn canonicalish(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn user_home_from_env() -> Option<PathBuf> {
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .map(PathBuf::from)
}

/// Expand a leading `~` or `~/` using the supplied home directory.
pub fn expand_tilde(raw: &str, home: Option<&Path>) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return home
            .map(|h| h.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("~"));
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return home
            .map(|h| h.join(rest))
            .unwrap_or_else(|| PathBuf::from(rest));
    }
    PathBuf::from(trimmed)
}

/// H-1-style sensitive-location check for bench cwds / roots.
pub fn sensitive_cwd_reason(
    cwd: &Path,
    harness_home: &Path,
    user_home: Option<&Path>,
) -> Option<String> {
    let cwd = canonicalish(cwd);
    let harness = canonicalish(harness_home);
    if cwd == harness || harness.starts_with(&cwd) {
        return Some("harness home".to_string());
    }
    if cwd != harness && cwd.starts_with(&harness) {
        return Some("harness home".to_string());
    }
    if let Some(home) = user_home {
        let home = canonicalish(home);
        if cwd == home || home.starts_with(&cwd) {
            return Some("home directory".to_string());
        }
        for (rel, label) in [
            (".ssh", "~/.ssh"),
            (".gnupg", "~/.gnupg"),
            (".aws", "~/.aws"),
            (".config/gcloud", "~/.config/gcloud"),
            (".docker", "~/.docker"),
            (".kube", "~/.kube"),
            (".netrc", "~/.netrc"),
        ] {
            let loc = canonicalish(&home.join(rel));
            if cwd == loc || loc.starts_with(&cwd) || cwd.starts_with(&loc) {
                return Some(label.to_string());
            }
        }
    }
    None
}

fn root_is_allowed_root(root: &Path, harness_home: &Path, user_home: Option<&Path>) -> bool {
    let r = canonicalish(root);
    if !r.is_dir() {
        return false;
    }
    if r.parent().is_none() {
        return false; // filesystem root
    }
    if sensitive_cwd_reason(&r, harness_home, user_home).is_some() {
        return false;
    }
    // A root must never be HOME or an ancestor of HOME/harness home.
    if let Some(home) = user_home {
        let home = canonicalish(home);
        if home.starts_with(&r) {
            return false;
        }
    }
    let harness = canonicalish(harness_home);
    !harness.starts_with(&r)
}

/// Build the set of allowed cwd roots: workspace root, `~/uh-constructs`
/// (if it exists), and `bench.roots` (already trust-reset by config loading).
pub fn allowed_roots(
    workspace_root: &Path,
    bench: &BenchConfig,
    harness_home: &Path,
    user_home: Option<&Path>,
) -> AllowedRoots {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if root_is_allowed_root(&p, harness_home, user_home) {
            let c = canonicalish(&p);
            if !roots.iter().any(|r| r == &c) {
                roots.push(c);
            }
        }
    };
    push(workspace_root.to_path_buf());
    let home = user_home
        .map(|h| h.to_path_buf())
        .or_else(user_home_from_env);
    if let Some(home) = &home {
        push(home.join("uh-constructs"));
        for raw in &bench.roots {
            let expanded = expand_tilde(raw, Some(home));
            push(expanded);
        }
    } else {
        for raw in &bench.roots {
            push(expand_tilde(raw, None));
        }
    }
    AllowedRoots {
        roots,
        harness_home: harness_home.to_path_buf(),
        user_home: home,
    }
}

/// Expand + canonicalize an item/pack cwd and require it to exist, be a
/// directory, not be sensitive, and be inside an allowed root.
pub fn confine_cwd(raw: &str, allowed: &AllowedRoots) -> Result<PathBuf, String> {
    let expanded = expand_tilde(raw, allowed.user_home.as_deref());
    if !expanded.exists() {
        return Err(format!(
            "refused: cwd `{raw}` does not exist ({})",
            expanded.display()
        ));
    }
    let canon = fs::canonicalize(&expanded)
        .map_err(|e| format!("refused: cwd `{raw}` cannot be canonicalized: {e}"))?;
    if !canon.is_dir() {
        return Err(format!("refused: cwd `{raw}` is not a directory"));
    }
    if let Some(which) =
        sensitive_cwd_reason(&canon, &allowed.harness_home, allowed.user_home.as_deref())
    {
        return Err(format!(
            "refused: cwd `{raw}` is a sensitive location ({which}) and is not allowed"
        ));
    }
    if !allowed
        .roots
        .iter()
        .any(|root| canon == *root || canon.starts_with(root))
    {
        return Err(format!("refused: cwd `{raw}` is outside the allowed roots"));
    }
    Ok(canon)
}

/// Validate every item cwd against allowed roots.
pub fn validate_pack_cwds(pack: &BenchPack, allowed: &AllowedRoots) -> Result<(), String> {
    for item in &pack.items {
        confine_cwd(&item.cwd, allowed).map_err(|e| format!("item `{}`: {e}", item.id))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Store (0600 pack files; runs under bench/runs/<run-id>/)
// ---------------------------------------------------------------------------

pub fn bench_dir_at(home: &Path) -> PathBuf {
    home.join("bench")
}

pub fn packs_dir_at(home: &Path) -> PathBuf {
    bench_dir_at(home).join("packs")
}

pub fn runs_dir_at(home: &Path) -> PathBuf {
    bench_dir_at(home).join("runs")
}

pub fn pack_path_at(home: &Path, id: &str) -> Result<PathBuf, String> {
    if !valid_id(id) {
        return Err(format!("invalid pack id `{id}`"));
    }
    Ok(packs_dir_at(home).join(format!("{id}.json")))
}

fn set_private_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn write_private_file(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        set_private_dir(parent)?;
    }
    write_atomic(path, text.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn save_pack_at(home: &Path, pack: &BenchPack) -> Result<PathBuf, String> {
    let path = pack_path_at(home, &pack.id)?;
    let text =
        serde_json::to_string_pretty(pack).map_err(|e| format!("serialize bench pack: {e}"))?;
    write_private_file(&path, &format!("{text}\n"))?;
    Ok(path)
}

pub fn load_pack_at(home: &Path, id: &str) -> Result<BenchPack, String> {
    let path = pack_path_at(home, id)?;
    let text =
        fs::read_to_string(&path).map_err(|e| format!("bench pack `{id}` not found: {e}"))?;
    let mut pack = serde_json::from_str::<BenchPack>(&text)
        .map_err(|e| format!("invalid stored bench pack `{id}`: {e}"))?;
    validate_pack_structure(&mut pack)?;
    Ok(pack)
}

pub fn list_packs_at(home: &Path) -> Result<Vec<BenchPack>, String> {
    let dir = packs_dir_at(home);
    let mut ids = Vec::new();
    if let Ok(rd) = fs::read_dir(&dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    if valid_id(stem) {
                        ids.push(stem.to_string());
                    }
                }
            }
        }
    }
    ids.sort();
    let mut out = Vec::new();
    for id in ids {
        if let Ok(pack) = load_pack_at(home, &id) {
            out.push(pack);
        }
    }
    Ok(out)
}

pub fn delete_pack_at(home: &Path, id: &str) -> Result<bool, String> {
    let path = pack_path_at(home, id)?;
    if !path.exists() {
        return Ok(false);
    }
    fs::remove_file(&path).map_err(|e| format!("remove bench pack `{id}`: {e}"))?;
    Ok(true)
}

/// Parse, structurally validate, confine cwds, and store a pack.
pub fn import_pack_text_at(
    home: &Path,
    roots: &AllowedRoots,
    text: &str,
) -> Result<BenchPack, String> {
    let mut pack = parse_pack_text(text)?;
    validate_pack_structure(&mut pack)?;
    validate_pack_cwds(&pack, roots)?;
    save_pack_at(home, &pack)?;
    Ok(pack)
}

/// Convenience wrapper using the current harness home and allowed roots.
pub fn import_pack_text(root: &Path, bench: &BenchConfig, text: &str) -> Result<BenchPack, String> {
    let home = harness_home();
    let roots = allowed_roots(root, bench, &home, user_home_from_env().as_deref());
    import_pack_text_at(&home, &roots, text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use serde_json::json;

    fn valid_json() -> String {
        json!({
            "bench_version": 1,
            "id": "v016-review",
            "title": "v0.16 review checks",
            "source": "claude",
            "items": [{
                "id": "fmt-clippy",
                "title": "fmt + clippy",
                "why": "Style and lint gate",
                "cwd": "~/proj",
                "command": "cargo fmt --check && cargo clippy --all-targets -- -D warnings",
                "risk": "build",
                "timeout_secs": 900,
                "expect": {
                    "exit_code": 0,
                    "stdout_contains": ["ok"],
                    "stdout_not_contains": ["FAILED"],
                    "json": [
                        {"path": "ok", "op": "eq", "value": true},
                        {"path": "items[0].name", "op": "exists"}
                    ]
                }
            }]
        })
        .to_string()
    }

    #[test]
    fn parses_and_validates_valid_and_markdown_fenced_packs() {
        let mut pack = parse_pack_text(&valid_json()).unwrap();
        validate_pack_structure(&mut pack).unwrap();
        assert_eq!(pack.id, "v016-review");
        assert_eq!(pack.items[0].timeout_secs, 900);
        assert_eq!(pack.items[0].expect.json.len(), 2);
        let md = format!(
            "# Spec\n\nSome prose\n\n```bench\n{}\n```\n\ntrailing\n",
            valid_json()
        );
        let mut fenced = parse_pack_text(&md).unwrap();
        validate_pack_structure(&mut fenced).unwrap();
        assert_eq!(fenced, pack);
        assert_eq!(fenced.items[0].expect.exit_code, 0);
        // timeout clamps
        let mut small = parse_pack_text(&json!({"bench_version":1,"id":"p","items":[{"id":"a","title":"t","cwd":".","command":"echo hi","timeout_secs":1}]}).to_string()).unwrap();
        validate_pack_structure(&mut small).unwrap();
        assert_eq!(small.items[0].timeout_secs, 5);
        let mut big = parse_pack_text(&json!({"bench_version":1,"id":"p","items":[{"id":"a","title":"t","cwd":".","command":"echo hi","timeout_secs":99999}]}).to_string()).unwrap();
        validate_pack_structure(&mut big).unwrap();
        assert_eq!(big.items[0].timeout_secs, 3600);
        // default timeout and expect
        assert_eq!(big.items[0].timeout_secs, 3600);
        let mut d = parse_pack_text(&json!({"bench_version":1,"id":"p","items":[{"id":"a","title":"t","cwd":".","command":"echo hi"}]}).to_string()).unwrap();
        validate_pack_structure(&mut d).unwrap();
        assert_eq!(d.items[0].timeout_secs, 300);
        assert_eq!(d.items[0].expect.exit_code, 0);
        assert_eq!(d.source, "user");
    }

    #[test]
    fn rejects_invalid_packs_and_every_validation_rule() {
        // unknown fields (pack, item, expect, json check)
        for bad in [
            json!({"bench_version":1,"id":"p","items":[],"extra":1}),
            json!({"bench_version":1,"id":"p","items":[{"id":"a","title":"t","cwd":".","command":"echo","extra":1}]}),
            json!({"bench_version":1,"id":"p","items":[{"id":"a","title":"t","cwd":".","command":"echo","expect":{"x":1}}]}),
            json!({"bench_version":1,"id":"p","items":[{"id":"a","title":"t","cwd":".","command":"echo","expect":{"json":[{"path":"a","op":"eq","value":1,"x":2}]}}]}),
        ] {
            assert!(parse_pack_text(&bad.to_string()).is_err(), "{bad}");
        }
        let bad_packs = [
            json!({"bench_version":2,"id":"p","items":[]}),
            json!({"bench_version":1,"id":"Bad_ID","items":[]}),
            json!({"bench_version":1,"id":"p","source":"evil","items":[]}),
            json!({"bench_version":1,"id":"p","items":[{"id":"a","title":"t","cwd":".","command":"echo","risk":"root"}]}),
            json!({"bench_version":1,"id":"p","items":[{"id":"a","title":"t","cwd":".","command":"echo"},{"id":"a","title":"t2","cwd":".","command":"echo"}]}),
            json!({"bench_version":1,"id":"p","items":[{"id":"A","title":"t","cwd":".","command":"echo"}]}),
            json!({"bench_version":1,"id":"p","items":[{"id":"a","title":"t","cwd":".","command":"echo\nrm -rf /"}]}),
            json!({"bench_version":1,"id":"p","items":[{"id":"a","title":"t","cwd":".","command":"x".repeat(2001)}]}),
            json!({"bench_version":1,"id":"p","items":[{"id":"a","title":"t","cwd":".","command":"echo","expect":{"json":[{"path":"a..b","op":"eq","value":1}]}}]}),
            json!({"bench_version":1,"id":"p","items":[{"id":"a","title":"t","cwd":".","command":"echo","expect":{"json":[{"path":"a","op":"bogus","value":1}]}}]}),
            json!({"bench_version":1,"id":"p","items":[{"id":"a","title":"t","cwd":".","command":"echo","expect":{"json":[{"path":"a","op":"eq"}]}}]}),
            json!({"bench_version":1,"id":"p","items":[{"id":"a","title":"t","cwd":" ","command":"echo"}]}),
            json!({"bench_version":1,"id":"p","items":[{"id":"a","title":" ","cwd":".","command":"echo"}]}),
            json!({"bench_version":1,"id":"p","items":[{"id":"a","title":"t","cwd":".","command":" "}]}),
        ];
        for bad in bad_packs {
            let mut pack = match parse_pack_text(&bad.to_string()) {
                Ok(p) => p,
                Err(_) => continue,
            };
            assert!(
                validate_pack_structure(&mut pack).is_err(),
                "should reject {bad}"
            );
        }
        let mut many = parse_pack_text(&json!({
            "bench_version":1,"id":"p",
            "items": (0..51).map(|i| json!({"id":format!("i{i}"),"title":"t","cwd":".","command":"echo"})).collect::<Vec<_>>()
        }).to_string()).unwrap();
        assert!(
            validate_pack_structure(&mut many)
                .unwrap_err()
                .contains("at most 50")
        );
        assert!(extract_bench_block("no fence here").is_err());
        assert!(parse_pack_text("```bench\n{broken\n").is_err());
        assert!(!valid_json_path("a["));
        assert!(valid_json_path("items[0].name"));
        assert!(!valid_json_path(".a"));
        assert!(!valid_json_path("a."));
    }

    #[test]
    fn cwd_confinement_and_untrusted_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let home = base.join("home");
        let harness = home.join(".ultimate-harness");
        let ws = home.join("ws");
        let other = home.join("other");
        fs::create_dir_all(&harness).unwrap();
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::create_dir_all(home.join(".ssh")).unwrap();
        let bench = BenchConfig {
            roots: vec![home.join("other").to_string_lossy().to_string()],
            ..BenchConfig::default()
        };
        let roots = allowed_roots(&ws, &bench, &harness, Some(&home));
        assert!(confine_cwd(&ws.to_string_lossy(), &roots).unwrap() == ws);
        assert!(confine_cwd("~/ws", &roots).is_ok());
        assert!(confine_cwd(&other.to_string_lossy(), &roots).is_ok());
        for bad in [
            "/".to_string(),
            "~".to_string(),
            home.to_string_lossy().to_string(),
            harness.to_string_lossy().to_string(),
            home.join(".ssh").to_string_lossy().to_string(),
            base.to_string_lossy().to_string(),
            home.join("nope").to_string_lossy().to_string(),
        ] {
            let err = confine_cwd(&bad, &roots).unwrap_err();
            assert!(err.contains("refused"), "bad={bad} err={err}");
        }
        // Untrusted project config cannot add roots; trusted config can.
        let raw = Config {
            bench: BenchConfig {
                roots: vec![other.to_string_lossy().to_string()],
                auto_repair: true,
                ..BenchConfig::default()
            },
            ..Default::default()
        };
        let (eff, warnings) = raw.clone().effective_for_trust(false);
        assert_eq!(eff.bench, BenchConfig::default());
        assert!(warnings.iter().any(|w| w.contains("bench config")));
        let (trusted_eff, warnings) = raw.effective_for_trust(true);
        assert_eq!(trusted_eff.bench.roots.len(), 1);
        assert!(trusted_eff.bench.auto_repair);
        assert!(warnings.is_empty());
        // Store: 0600 and delete/list.
        let mut pack = parse_pack_text(&valid_json()).unwrap();
        pack.items[0].cwd = ws.to_string_lossy().to_string();
        validate_pack_structure(&mut pack).unwrap();
        validate_pack_cwds(&pack, &roots).unwrap();
        let saved = save_pack_at(&harness, &pack).unwrap();
        assert!(saved.ends_with("bench/packs/v016-review.json"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&saved).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert_eq!(list_packs_at(&harness).unwrap().len(), 1);
        assert_eq!(
            load_pack_at(&harness, "v016-review").unwrap().id,
            "v016-review"
        );
        assert!(delete_pack_at(&harness, "v016-review").unwrap());
        assert!(!delete_pack_at(&harness, "v016-review").unwrap());
        assert!(!load_pack_at(&harness, "../evil").is_ok());
        // import rejects hostile cwd and doesn't store
        let bad = json!({"bench_version":1,"id":"bad-cwd","items":[{"id":"a","title":"t","cwd":"/","command":"echo hi"}]}).to_string();
        let err = import_pack_text_at(&harness, &roots, &bad).unwrap_err();
        assert!(err.contains("refused"), "{err}");
        assert!(!packs_dir_at(&harness).join("bad-cwd.json").exists());
    }
}
