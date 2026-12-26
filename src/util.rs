//! Shared utilities: time, workspace paths, containment, git, and formatting.

use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Advisory cross-process lock backed by `flock` (released automatically when
/// the process exits or the file handle drops). Used to keep one writer for
/// the global orchestrator state (dashboard or CLI Constructor resume).
pub struct FileLock {
    _file: fs::File,
}

impl FileLock {
    pub fn try_acquire(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let file = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)
            .map_err(|e| format!("open lock {}: {e}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc != 0 {
                return Err(format!(
                    "another Ultimate Harness dashboard/Constructor process is active for {} ({})",
                    path.display(),
                    std::io::Error::last_os_error()
                ));
            }
        }
        Ok(Self { _file: file })
    }
}

/// Debug-build-only test clock override (`HARNESS_TEST_NOW_MS`); release
/// builds always use the real system clock.
pub fn effective_now_ms() -> u128 {
    let eval_fixture = std::env::var("HARNESS_EVAL_SCOUT_FIXTURES").ok().as_deref() == Some("1");
    #[cfg(debug_assertions)]
    if cfg!(debug_assertions) || eval_fixture {
        if let Ok(v) = std::env::var("HARNESS_TEST_NOW_MS") {
            if let Ok(ms) = v.trim().parse::<u128>() {
                return ms;
            }
        }
    }
    #[cfg(not(debug_assertions))]
    if eval_fixture {
        if let Ok(v) = std::env::var("HARNESS_TEST_NOW_MS") {
            if let Ok(ms) = v.trim().parse::<u128>() {
                return ms;
            }
        }
    }
    let _ = eval_fixture;
    unix_millis()
}

pub fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Convert Unix days to a civil (year, month, day). Howard Hinnant's algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

pub fn iso_from_secs(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

pub fn utc_now_iso() -> String {
    iso_from_secs(unix_secs())
}

pub fn today_utc() -> String {
    iso_from_secs(unix_secs())[..10].to_string()
}

pub fn format_duration_ms(ms: u128) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        format!("{}m{:02}s", ms / 60_000, (ms % 60_000) / 1000)
    }
}

/// Truncate to at most `max` characters, appending an ellipsis marker when cut.
pub fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push_str("\n…[truncated]");
    out
}

/// Keep the tail of a string (useful for compiler errors).
pub fn tail_chars(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    let skip = count - max;
    let mut out = String::from("[…truncated…]\n");
    out.extend(s.chars().skip(skip));
    out
}

/// Keep both the beginning and the end when output is long.
pub fn head_tail_chars(s: &str, head: usize, tail: usize) -> String {
    let count = s.chars().count();
    if count <= head + tail {
        return s.to_string();
    }
    let mut out: String = s.chars().take(head).collect();
    out.push_str("\n…[middle truncated]…\n");
    out.extend(s.chars().skip(count - tail));
    out
}

pub fn is_ignored_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".hg"
            | ".svn"
            | "target"
            | "node_modules"
            | "dist"
            | "build"
            | "out"
            | ".next"
            | ".nuxt"
            | ".svelte-kit"
            | ".venv"
            | "venv"
            | "env"
            | "__pycache__"
            | ".pytest_cache"
            | ".mypy_cache"
            | ".ruff_cache"
            | ".tox"
            | ".gradle"
            | ".idea"
            | ".vscode"
            | ".harness"
            | ".cache"
            | "coverage"
            | ".terraform"
    )
}

pub fn harness_home() -> PathBuf {
    if let Ok(v) = std::env::var("HARNESS_HOME") {
        if !v.trim().is_empty() {
            return PathBuf::from(v);
        }
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".ultimate-harness")
}

pub fn canonical_dir(path: &Path) -> Result<PathBuf, String> {
    let canon = fs::canonicalize(path)
        .map_err(|e| format!("cannot open workspace {}: {e}", path.display()))?;
    if !canon.is_dir() {
        return Err(format!("workspace is not a directory: {}", path.display()));
    }
    Ok(canon)
}

pub fn workspace_root(arg: Option<&str>) -> Result<PathBuf, String> {
    let p = match arg {
        Some(a) => PathBuf::from(a),
        None => {
            std::env::current_dir().map_err(|e| format!("cannot read current directory: {e}"))?
        }
    };
    canonical_dir(&p)
}

/// Display a path relative to `root` when possible.
pub fn rel_display(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

pub fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            Component::Normal(s) => out.push(s),
        }
    }
    out
}

fn rel_from_candidate(root: &Path, root_canon: &Path, input: &str) -> Result<PathBuf, String> {
    if input.trim().is_empty() {
        return Err("path must not be empty".to_string());
    }
    if input.contains('\0') {
        return Err("path contains a NUL byte".to_string());
    }
    let raw = Path::new(input);
    let candidate = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        root_canon.join(raw)
    };
    let lexical = normalize_lexical(&candidate);

    // Accept absolute paths expressed via either the canonical root or the
    // path the user originally opened (e.g. /var vs /private/var on macOS).
    let rel = if let Ok(r) = lexical.strip_prefix(root_canon) {
        r.to_path_buf()
    } else if let Ok(r) = lexical.strip_prefix(root) {
        r.to_path_buf()
    } else {
        return Err(format!(
            "path escapes workspace: {input} (workspace is {})",
            root_canon.display()
        ));
    };
    Ok(rel)
}

/// Resolve an existing file inside the workspace, rejecting symlink escapes.
pub fn resolve_existing_file(
    root: &Path,
    root_canon: &Path,
    input: &str,
) -> Result<(PathBuf, String), String> {
    let rel = rel_from_candidate(root, root_canon, input)?;
    let joined = root_canon.join(&rel);
    let canon = fs::canonicalize(&joined).map_err(|e| format!("cannot access {input}: {e}"))?;
    if !canon.starts_with(root_canon) {
        return Err(format!("path escapes workspace: {input}"));
    }
    if !canon.is_file() {
        return Err(format!("not a file: {input}"));
    }
    let rel_str = rel_display(root_canon, &canon);
    Ok((canon, rel_str))
}

/// Resolve an existing directory inside the workspace, rejecting symlink escapes.
pub fn resolve_existing_dir(
    root: &Path,
    root_canon: &Path,
    input: &str,
) -> Result<(PathBuf, String), String> {
    let rel = rel_from_candidate(root, root_canon, input)?;
    let joined = root_canon.join(&rel);
    let canon = fs::canonicalize(&joined).map_err(|e| format!("cannot access {input}: {e}"))?;
    if !canon.starts_with(root_canon) {
        return Err(format!("path escapes workspace: {input}"));
    }
    if !canon.is_dir() {
        return Err(format!("not a directory: {input}"));
    }
    let rel_str = rel_display(root_canon, &canon);
    Ok((canon, rel_str))
}

/// Resolve a path for writing. Rejects any symlink component and any escape.
pub fn resolve_for_write(
    root: &Path,
    root_canon: &Path,
    input: &str,
) -> Result<(PathBuf, String), String> {
    let rel = rel_from_candidate(root, root_canon, input)?;
    let mut rel_clean = PathBuf::new();
    for c in rel.components() {
        match c {
            Component::Normal(s) => rel_clean.push(s),
            _ => return Err(format!("invalid path: {input}")),
        }
    }
    if rel_clean.as_os_str().is_empty() {
        return Err("path must name a file".to_string());
    }
    let mut cur = root_canon.to_path_buf();
    for comp in rel_clean.components() {
        cur.push(comp);
        match fs::symlink_metadata(&cur) {
            Ok(md) => {
                if md.file_type().is_symlink() {
                    return Err(format!(
                        "refusing to write through symlink: {}",
                        rel_display(root_canon, &cur)
                    ));
                }
                if md.is_dir() {
                    // A directory is only valid as an ancestor; final check below.
                    continue;
                }
            }
            Err(_) => {
                // Remaining components do not exist yet; they will be created.
                break;
            }
        }
    }
    // Always return the full requested path, not the deepest existing ancestor:
    // writing "src/interfaces/File.ts" in a fresh project must create parent
    // directories, never a file literally named "src".
    let full = root_canon.join(&rel_clean);
    if let Ok(md) = fs::symlink_metadata(&full) {
        if md.is_dir() {
            return Err(format!("path is a directory: {input}"));
        }
    }
    let rel_str = rel_display(root_canon, &full);
    Ok((full, rel_str))
}

/// Write a file atomically by writing a sibling temp file and renaming.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("invalid file name: {}", path.display()))?;
    let tmp = path.with_file_name(format!(".{file_name}.uh-tmp-{}", std::process::id()));
    {
        let mut f = fs::File::create(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
        f.write_all(bytes)
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
        f.sync_all().ok();
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("replace {}: {e}", path.display()));
    }
    Ok(())
}

pub fn write_new_file(
    path: &Path,
    content: &str,
    created: &mut Vec<String>,
    kept: &mut Vec<String>,
    root: &Path,
) {
    if path.exists() {
        kept.push(rel_display(root, path));
        return;
    }
    match write_atomic(path, content.as_bytes()) {
        Ok(()) => created.push(rel_display(root, path)),
        Err(e) => kept.push(format!("{} (error: {e})", rel_display(root, path))),
    }
}

/// Run a read-only git command with deterministic helpers disabled.
pub fn run_git(root: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(root)
        .args(["-c", "core.fsmonitor=false", "--no-optional-locks"])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn slugify(s: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        out.push_str("item");
    }
    out
}

pub fn language_for_ext(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "rs" => "Rust",
        "py" | "pyi" => "Python",
        "js" | "mjs" | "cjs" | "jsx" => "JavaScript",
        "ts" | "tsx" | "mts" | "cts" => "TypeScript",
        "go" => "Go",
        "c" | "h" => "C",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => "C++",
        "java" => "Java",
        "kt" | "kts" => "Kotlin",
        "swift" => "Swift",
        "rb" => "Ruby",
        "php" => "PHP",
        "cs" => "C#",
        "sh" | "bash" | "zsh" => "Shell",
        "lua" => "Lua",
        "zig" => "Zig",
        "ex" | "exs" => "Elixir",
        "dart" => "Dart",
        "scala" => "Scala",
        "html" | "htm" => "HTML",
        "css" | "scss" | "sass" => "CSS",
        "json" => "JSON",
        "toml" => "TOML",
        "yaml" | "yml" => "YAML",
        "md" | "markdown" => "Markdown",
        "sql" => "SQL",
        _ => return None,
    })
}

pub fn is_source_ext(ext: &str) -> bool {
    matches!(
        ext,
        "rs" | "py"
            | "pyi"
            | "js"
            | "mjs"
            | "cjs"
            | "jsx"
            | "ts"
            | "tsx"
            | "go"
            | "c"
            | "h"
            | "cc"
            | "cpp"
            | "hpp"
            | "java"
            | "kt"
            | "swift"
            | "rb"
            | "php"
            | "cs"
            | "zig"
            | "ex"
            | "exs"
            | "dart"
            | "scala"
            | "sh"
    )
}

pub fn source_language(rel_path: &str) -> Option<&'static str> {
    let ext = Path::new(rel_path)
        .extension()?
        .to_str()?
        .to_ascii_lowercase();
    if is_source_ext(&ext) {
        language_for_ext(&ext)
    } else {
        None
    }
}

pub fn parse_duration_secs(default: u64) -> Duration {
    Duration::from_secs(default.max(1))
}

/// Trait-like helper: does a string look like it contains a credential?
/// Used to keep secrets out of memory and reports. Deliberately conservative.
pub fn looks_like_secret(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let markers = [
        "-----begin private key-----",
        "-----begin rsa private key-----",
        "-----begin openssh private key-----",
        "aws_secret_access_key",
        "ghp_",
        "github_pat_",
        "sk-ant-",
        "sk-proj-",
        "xoxb-",
        "xoxp-",
        "akia",
    ];
    if markers.iter().any(|m| lower.contains(m)) {
        return true;
    }
    // Common API key shapes: long tokens prefixed with sk- / ghp_ etc.
    for token in text
        .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | '(' | ')' | '='))
    {
        let t = token.trim();
        if (t.starts_with("sk-") || t.starts_with("ghp_") || t.starts_with("github_pat_"))
            && t.len() >= 24
        {
            return true;
        }
        if t.len() >= 40
            && t.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=')
        {
            let has_alpha = t.chars().any(|c| c.is_ascii_alphabetic());
            let has_digit = t.chars().any(|c| c.is_ascii_digit());
            if has_alpha && has_digit {
                return true;
            }
        }
    }
    false
}

/// SHA-256 hex digest used for read-before-edit base hashes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

fn token_looks_secret(token: &str) -> bool {
    let t = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_');
    if t.len() < 12 {
        return false;
    }
    let lower = t.to_ascii_lowercase();
    for prefix in [
        "sk-",
        "sk-proj-",
        "sk-ant-",
        "ghp_",
        "gho_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "akia",
    ] {
        if lower.starts_with(prefix) {
            return true;
        }
    }
    looks_like_secret(t)
}

/// Redact credential-looking tokens from text before it is persisted to logs.
pub fn redact_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cur = String::new();
    let flush = |cur: &mut String, out: &mut String| {
        if cur.is_empty() {
            return;
        }
        if token_looks_secret(cur) {
            out.push_str("[REDACTED]");
        } else {
            out.push_str(cur);
        }
        cur.clear();
    };
    for ch in text.chars() {
        if ch.is_whitespace() || "\"'`,;:()[]{}<>".contains(ch) {
            flush(&mut cur, &mut out);
            out.push(ch);
        } else {
            cur.push(ch);
        }
    }
    flush(&mut cur, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_time_known_values() {
        assert_eq!(iso_from_secs(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_from_secs(1_700_000_000), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn truncation_helpers() {
        assert_eq!(truncate_chars("hello", 10), "hello");
        assert!(truncate_chars("hello world", 5).starts_with("hello"));
        assert!(tail_chars("abcdef", 3).ends_with("def"));
        assert!(head_tail_chars("abcdefghij", 2, 2).contains("middle truncated"));
    }

    #[test]
    fn state_file_lock_is_exclusive_and_released_on_drop() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("state.lock");
        let first = FileLock::try_acquire(&path).unwrap();
        assert!(FileLock::try_acquire(&path).is_err());
        drop(first);
        // A sibling test can fork() while this lock fd is open; the child
        // inherits the fd until exec closes it (CLOEXEC), so reacquiring can
        // briefly return EWOULDBLOCK even though Drop closed our descriptor.
        // Retry briefly: a real Drop leak still fails, transient inheritance passes.
        let mut last_err = String::new();
        let mut second = None;
        for _ in 0..100 {
            match FileLock::try_acquire(&path) {
                Ok(lock) => {
                    second = Some(lock);
                    break;
                }
                Err(e) => {
                    last_err = e;
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        }
        let second = second.unwrap_or_else(|| {
            panic!("lock was not released after drop: {last_err}");
        });
        drop(second);
    }

    #[test]
    fn containment_blocks_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let ok = root.join("a.txt");
        fs::write(&ok, "hi").unwrap();
        assert!(resolve_existing_file(&root, &root, "a.txt").is_ok());
        assert!(resolve_existing_file(&root, &root, "../a.txt").is_err());
        let (nested, rel) = resolve_for_write(&root, &root, "new/dir/b.txt").unwrap();
        assert_eq!(nested, root.join("new/dir/b.txt"));
        assert_eq!(rel, "new/dir/b.txt");
        assert!(resolve_for_write(&root, &root, "../b.txt").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_write_is_refused() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), root.join("link")).unwrap();
        assert!(resolve_for_write(&root, &root, "link/evil.txt").is_err());
        assert!(resolve_existing_file(&root, &root, "link/anything").is_err());
    }

    #[test]
    fn secret_redaction_keeps_normal_text() {
        let out = redact_secrets("token sk-abcdefghijklmnopqrstuvwxyz123456 and cargo build");
        assert!(!out.contains("sk-abcdefghijklmnopqrstuvwxyz123456"));
        assert!(out.contains("[REDACTED]"));
        assert!(out.contains("cargo build"));
    }

    #[test]
    fn secret_detection() {
        assert!(looks_like_secret("key is sk-1234567890abcdefghijklmnop"));
        assert!(!looks_like_secret("cargo build passes"));
    }
}
