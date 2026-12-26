//! Deterministic weak/trivial test detection (proof hygiene).
//!
//! Rule 11 ("no proof, not done"): a green test command is only proof when the
//! tests actually assert behavior. This module finds Python and Rust test files
//! whose tests are empty or assert only constants (`assert True`, `assert_eq!(1, 1)`).
//! Files that mix trivial and real tests are not flagged — only files where every
//! discovered test is weak. No model calls; safe to run after any verify pass.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WeakTestFile {
    pub file: String,
    pub tests: Vec<String>,
    pub reason: String,
}

const SKIP_DIRS: &[&str] = &[
    ".git",
    ".harness",
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".tox",
    "dist",
    "build",
    "vendor",
    ".next",
    "coverage",
    "site-packages",
];

const MAX_FILES: usize = 4000;
const MAX_FILE_CHARS: usize = 512 * 1024;

/// Scan workspace test files for files whose tests are all trivial/empty.
/// Deterministic, bounded, and read-only.
pub fn scan_workspace(root: &Path) -> Vec<WeakTestFile> {
    let mut files = Vec::new();
    collect_files(root, 0, &mut files);
    files.sort();
    let mut out = Vec::new();
    for path in files {
        if out.len() >= 50 {
            break;
        }
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let lower = rel.to_ascii_lowercase();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.len() as usize > MAX_FILE_CHARS {
            continue;
        }
        if lower.ends_with(".py")
            && is_python_test_path(&lower)
            && let Ok(text) = fs::read_to_string(&path)
            && let Some(finding) = check_python_file(&rel, &text)
        {
            out.push(finding);
        } else if lower.ends_with(".rs")
            && let Ok(text) = fs::read_to_string(&path)
            && let Some(finding) = check_rust_file(&rel, &text)
        {
            out.push(finding);
        }
    }
    out
}

/// One-line human summary suitable for Constructor verify feedback.
pub fn summarize(findings: &[WeakTestFile]) -> String {
    findings
        .iter()
        .map(|f| format!("{}: {}", f.file, f.reason))
        .collect::<Vec<_>>()
        .join("; ")
}

fn collect_files(dir: &Path, depth: usize, out: &mut Vec<std::path::PathBuf>) {
    if depth > 8 || out.len() >= MAX_FILES {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if out.len() >= MAX_FILES {
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            let name = entry.file_name().to_string_lossy().to_string();
            if SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            collect_files(&path, depth + 1, out);
        } else if ft.is_file() {
            out.push(path);
        }
    }
}

fn is_python_test_path(rel_lower: &str) -> bool {
    rel_lower
        .rsplit('/')
        .next()
        .map(|name| {
            name.ends_with(".py")
                && (name.starts_with("test_") || name.ends_with("_test.py") || name == "tests.py")
        })
        .unwrap_or(false)
}

fn check_python_file(rel: &str, text: &str) -> Option<WeakTestFile> {
    let tests = python_test_functions(text);
    if tests.is_empty() {
        return None;
    }
    let mut weak_names = Vec::new();
    let mut reasons = Vec::new();
    for (name, body) in &tests {
        if let Some(reason) = classify_python_body(body) {
            weak_names.push(name.clone());
            if !reasons.contains(&reason) {
                reasons.push(reason);
            }
        }
    }
    if weak_names.len() == tests.len() {
        return Some(WeakTestFile {
            file: rel.to_string(),
            tests: weak_names,
            reason: reasons.join("; "),
        });
    }
    None
}

fn indent_of(line: &str) -> usize {
    line.chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

/// Extract `def test_*` functions with their indented bodies.
fn python_test_functions(text: &str) -> Vec<(String, String)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < lines.len() {
        let trimmed = lines[i].trim_start();
        let indent = indent_of(lines[i]);
        let rest = trimmed
            .strip_prefix("def ")
            .or_else(|| trimmed.strip_prefix("async def "))
            .or_else(|| trimmed.strip_prefix("async  def "));
        if let Some(rest) = rest {
            let name: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if name == "test" || name.starts_with("test_") {
                let mut body_lines = Vec::new();
                let mut j = i + 1;
                let mut saw_body = false;
                while j < lines.len() {
                    let line = lines[j];
                    if !line.trim().is_empty() && indent_of(line) <= indent {
                        break;
                    }
                    if !line.trim().is_empty() {
                        saw_body = true;
                    }
                    body_lines.push(line);
                    j += 1;
                }
                let body = if saw_body {
                    body_lines.join("\n")
                } else {
                    // Single-line `def test_x(): ...` form.
                    rest.split_once(':')
                        .map(|(_, b)| b.to_string())
                        .unwrap_or_default()
                };
                out.push((name, body));
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn strip_hash_comment(line: &str) -> String {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut out = String::new();
    for ch in line.chars() {
        if let Some(q) = quote {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
        } else if ch == '\'' || ch == '"' {
            quote = Some(ch);
            out.push(ch);
        } else if ch == '#' {
            break;
        } else {
            out.push(ch);
        }
    }
    out
}

/// Strip Python docstring lines and comments, returning meaningful body lines.
fn python_body_lines(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_doc: Option<String> = None;
    for raw in body.lines() {
        let line = strip_hash_comment(raw);
        let trimmed = line.trim();
        if let Some(delim) = &in_doc {
            if trimmed.contains(delim.as_str()) {
                in_doc = None;
            }
            continue;
        }
        if trimmed.starts_with("\"\"\"") || trimmed.starts_with("'''") {
            let delim = if trimmed.starts_with("\"\"\"") {
                "\"\"\""
            } else {
                "'''"
            };
            let rest = &trimmed[3..];
            if !rest.contains(delim) {
                in_doc = Some(delim.to_string());
            }
            continue;
        }
        if trimmed.is_empty() || trimmed == "pass" || trimmed == "..." || trimmed == "return" {
            continue;
        }
        out.push(trimmed.to_string());
    }
    out
}

fn literal_token(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    if matches!(t, "True" | "False" | "true" | "false") {
        return true;
    }
    if t.parse::<i64>().is_ok() || t.parse::<f64>().is_ok() {
        return true;
    }
    (t.len() >= 2 && t.starts_with('"') && t.ends_with('"'))
        || (t.len() >= 2 && t.starts_with('\'') && t.ends_with('\''))
}

fn trivial_assert_expr(expr: &str) -> bool {
    let expr = expr.trim();
    if matches!(expr, "True" | "true" | "1") {
        return true;
    }
    // Drop an inline assertion message: `assert expr, "message"`.
    let expr = split_top_level_comma(expr).0.trim();
    if let Some((l, r)) = expr.split_once("==").or_else(|| expr.split_once("!=")) {
        let (l, r) = (l.trim(), r.trim());
        if literal_token(l) && literal_token(r) && l == r {
            return true;
        }
        if (l == "1" && r == "1") || (l == "0" && r == "0") {
            return true;
        }
    }
    false
}

fn split_top_level_comma(s: &str) -> (&str, &str) {
    let mut quote: Option<char> = None;
    let mut depth = 0i32;
    let mut escaped = false;
    for (i, ch) in s.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
        } else {
            match ch {
                '\'' | '"' => quote = Some(ch),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                ',' if depth <= 0 => return (&s[..i], &s[i + 1..]),
                _ => {}
            }
        }
    }
    (s, "")
}

fn classify_python_body(body: &str) -> Option<String> {
    let lines = python_body_lines(body);
    if lines.is_empty() {
        return Some("empty test body".to_string());
    }
    let mut saw_real_assert = false;
    let mut saw_trivial_assert = false;
    for line in &lines {
        let trimmed = line.trim();
        if let Some(expr) = trimmed.strip_prefix("assert ") {
            if trivial_assert_expr(expr) {
                saw_trivial_assert = true;
            } else {
                saw_real_assert = true;
            }
        } else if trimmed.starts_with("assert(") {
            // `assert(...)` is unusual but treat as a real assertion unless literal True.
            if !trivial_assert_expr(
                trimmed
                    .trim_start_matches("assert")
                    .trim_matches(|c| c == '(' || c == ')'),
            ) {
                saw_real_assert = true;
            } else {
                saw_trivial_assert = true;
            }
        } else {
            // Any non-assert statement (call, assignment, with, etc.) is treated
            // as potentially meaningful to avoid false positives.
            saw_real_assert = true;
        }
    }
    if saw_real_assert {
        None
    } else if saw_trivial_assert {
        Some("trivial assertions only".to_string())
    } else {
        Some("empty test body".to_string())
    }
}

fn check_rust_file(rel: &str, text: &str) -> Option<WeakTestFile> {
    let tests = rust_test_functions(text);
    if tests.is_empty() {
        return None;
    }
    let mut weak_names = Vec::new();
    let mut reasons = Vec::new();
    for (name, body) in &tests {
        if let Some(reason) = classify_rust_body(body) {
            weak_names.push(name.clone());
            if !reasons.contains(&reason) {
                reasons.push(reason);
            }
        }
    }
    if weak_names.len() == tests.len() {
        return Some(WeakTestFile {
            file: rel.to_string(),
            tests: weak_names,
            reason: reasons.join("; "),
        });
    }
    None
}

fn is_test_attribute(attr: &str) -> bool {
    let inner = attr
        .trim()
        .strip_prefix("#[")
        .and_then(|s| s.strip_suffix(']'))
        .map(str::trim)
        .unwrap_or("");
    if inner.is_empty() {
        return false;
    }
    let head = inner.split('(').next().unwrap_or(inner).trim();
    head == "test"
        || head.ends_with("::test")
        || head == "rstest"
        || head.ends_with("::rstest")
        || head.starts_with("test_case")
}

/// Find attributed test functions and their brace-matched bodies.
fn rust_test_functions(text: &str) -> Vec<(String, String)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'#' && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            if let Some(end) = text[i..].find(']') {
                let attr = &text[i..i + end + 1];
                if is_test_attribute(attr) {
                    let after_attr = i + end + 1;
                    if let Some((name, body, next)) = rust_next_fn(text, after_attr) {
                        out.push((name, body));
                        i = next.max(after_attr);
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    out
}

/// Scan forward past other attributes/whitespace to a `fn name(...) { body }`.
fn rust_next_fn(text: &str, from: usize) -> Option<(String, String, usize)> {
    let mut pos = from;
    // Skip whitespace and additional attributes in the same attribute stack.
    loop {
        let rest = text[pos..].trim_start();
        pos = text.len() - rest.len();
        if rest.starts_with("#[") {
            let end = rest.find(']')?;
            pos += end + 1;
            continue;
        }
        if rest.starts_with("//") {
            let end = rest.find('\n').unwrap_or(rest.len());
            pos += end + 1;
            continue;
        }
        break;
    }
    let rest = &text[pos..];
    let fn_offset = rest.find("fn ")?;
    // Only accept a nearby `fn` (attribute immediately precedes the fn).
    let between = &rest[..fn_offset];
    if between.len() > 400
        || !between.chars().all(|c| {
            c.is_whitespace()
                || c == '#'
                || c == '['
                || c == ']'
                || c.is_alphanumeric()
                || c == '_'
                || c == ':'
        })
    {
        return None;
    }
    let name_start = pos + fn_offset + 3;
    let name: String = text[name_start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if name.is_empty() {
        return None;
    }
    let brace_rel = text[name_start..].find('{')?;
    let body_start = name_start + brace_rel;
    let body_end = match_brace(text, body_start)?;
    Some((
        name,
        text[body_start + 1..body_end].to_string(),
        body_end + 1,
    ))
}

/// Find matching brace for `{` at `start`, skipping strings/chars and comments.
fn match_brace(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut i = start;
    let mut state = "code"; // code | line_comment | block_comment | string | char | raw
    let mut raw_hashes = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();
        match state {
            "code" => {
                if b == b'/' && next == Some(b'/') {
                    state = "line_comment";
                    i += 2;
                    continue;
                }
                if b == b'/' && next == Some(b'*') {
                    state = "block_comment";
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    state = "string";
                    i += 1;
                    continue;
                }
                if b == b'\'' {
                    state = "char";
                    i += 1;
                    continue;
                }
                if b == b'r' {
                    // Raw string: r"..." or r#"..."#
                    let mut j = i + 1;
                    let mut hashes = 0usize;
                    while j < bytes.len() && bytes[j] == b'#' {
                        hashes += 1;
                        j += 1;
                    }
                    if j < bytes.len() && bytes[j] == b'"' {
                        raw_hashes = hashes;
                        state = "raw";
                        i = j + 1;
                        continue;
                    }
                }
                if b == b'{' {
                    depth += 1;
                } else if b == b'}' {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                i += 1;
            }
            "line_comment" => {
                if b == b'\n' {
                    state = "code";
                }
                i += 1;
            }
            "block_comment" => {
                if b == b'*' && next == Some(b'/') {
                    state = "code";
                    i += 2;
                    continue;
                }
                i += 1;
            }
            "string" => {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    state = "code";
                }
                i += 1;
            }
            "char" => {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == b'\'' {
                    state = "code";
                }
                i += 1;
            }
            "raw" => {
                if b == b'"' {
                    let mut j = i + 1;
                    let mut seen = 0usize;
                    while j < bytes.len() && bytes[j] == b'#' && seen < raw_hashes {
                        seen += 1;
                        j += 1;
                    }
                    if seen == raw_hashes {
                        state = "code";
                        i = j;
                        continue;
                    }
                }
                i += 1;
            }
            _ => unreachable!(),
        }
    }
    None
}

fn strip_rust_comments(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::new();
    let mut i = 0usize;
    let mut state = "code";
    let mut block_depth = 0i32;
    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();
        match state {
            "code" => {
                if b == b'/' && next == Some(b'/') {
                    state = "line_comment";
                    i += 2;
                    continue;
                }
                if b == b'/' && next == Some(b'*') {
                    state = "block_comment";
                    block_depth += 1;
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    state = "string";
                    out.push('"');
                    i += 1;
                    continue;
                }
                if b == b'\'' {
                    state = "char";
                    out.push('\'');
                    i += 1;
                    continue;
                }
                out.push(b as char);
                i += 1;
            }
            "line_comment" => {
                if b == b'\n' {
                    state = "code";
                    out.push('\n');
                }
                i += 1;
            }
            "block_comment" => {
                if b == b'/' && next == Some(b'*') {
                    block_depth += 1;
                    i += 2;
                } else if b == b'*' && next == Some(b'/') {
                    block_depth -= 1;
                    i += 2;
                    if block_depth <= 0 {
                        state = "code";
                    }
                } else {
                    i += 1;
                }
            }
            "string" => {
                out.push(b as char);
                if b == b'\\' {
                    if let Some(&n) = bytes.get(i + 1) {
                        out.push(n as char);
                    }
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    state = "code";
                }
                i += 1;
            }
            "char" => {
                out.push(b as char);
                if b == b'\\' {
                    if let Some(&n) = bytes.get(i + 1) {
                        out.push(n as char);
                    }
                    i += 2;
                    continue;
                }
                if b == b'\'' {
                    state = "code";
                }
                i += 1;
            }
            _ => unreachable!(),
        }
    }
    out
}

fn rust_literal(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    if matches!(t, "true" | "false") {
        return true;
    }
    let no_suffix = t.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '_');
    if !no_suffix.is_empty() && no_suffix.parse::<f64>().is_ok() {
        return true;
    }
    t.len() >= 2 && t.starts_with('"') && t.ends_with('"')
}

fn trivial_rust_macro(name: &str, args: &str) -> bool {
    let args = split_top_level_comma(args);
    match name {
        "assert" => {
            let expr = args.0.trim();
            expr == "true" || expr == "(true)" || trivial_assert_expr(expr)
        }
        "assert_eq" => {
            let (l, r) = (args.0.trim(), args.1.trim());
            if l.is_empty() || r.is_empty() {
                return false;
            }
            if l == r && rust_literal(l) {
                return true;
            }
            literal_token(l) && literal_token(r) && l == r
        }
        "assert_ne" => {
            let (l, r) = (args.0.trim(), args.1.trim());
            if l.is_empty() || r.is_empty() {
                return false;
            }
            let (ls, rs) = (
                l.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '_'),
                r.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '_'),
            );
            l != r && rust_literal(l) && rust_literal(r) && ls != rs
        }
        _ => false,
    }
}

/// Match a macro call `name!(...)` / `name![...]` / `name!{...}` starting at `i`.
/// Returns (inner args, end byte index after closing delimiter).
fn macro_call(text: &str, name: &str, i: usize) -> Option<(String, usize)> {
    let rest = text.get(i..)?;
    let after = rest.strip_prefix(name)?.strip_prefix('!')?;
    let trimmed = after.trim_start();
    let skip = after.len() - trimmed.len();
    let open = trimmed.chars().next()?;
    let close = match open {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        _ => return None,
    };
    let start_inner = i + name.len() + 1 + skip + 1;
    let mut depth = 0i32;
    let bytes = text.as_bytes();
    let mut j = start_inner;
    while j < bytes.len() {
        let b = bytes[j];
        if b == b'"' {
            // Skip string literal.
            j += 1;
            while j < bytes.len() {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'"' {
                    j += 1;
                    break;
                }
                j += 1;
            }
            continue;
        }
        if b == open as u8 {
            depth += 1;
        } else if b == close as u8 {
            if depth == 0 {
                return Some((text[start_inner..j].to_string(), j + 1));
            }
            depth -= 1;
        }
        j += 1;
    }
    None
}

fn classify_rust_body(body: &str) -> Option<String> {
    let cleaned = strip_rust_comments(body);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed.chars().all(|c| c == ';' || c.is_whitespace()) {
        return Some("empty test body".to_string());
    }
    let mut rest = trimmed.to_string();
    let mut saw_trivial = false;
    // Remove trivial assertion macro calls; leave anything else as meaningful.
    loop {
        let mut found = false;
        for name in [
            "debug_assert_eq",
            "debug_assert_ne",
            "debug_assert",
            "assert_eq",
            "assert_ne",
            "assert",
        ] {
            let mut search_from = 0usize;
            while let Some(rel) = rest[search_from..].find(&format!("{name}!")) {
                let at = search_from + rel;
                if let Some((args, end)) = macro_call(&rest, name, at) {
                    if trivial_rust_macro(name, &args) {
                        let mut next = String::new();
                        next.push_str(&rest[..at]);
                        next.push_str(&rest[end..]);
                        rest = next;
                        saw_trivial = true;
                        found = true;
                        break;
                    } else {
                        search_from = end.max(at + 1);
                    }
                } else {
                    search_from = at + 1;
                }
            }
            if found {
                break;
            }
        }
        if !found {
            break;
        }
    }
    let leftover: String = rest
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ';')
        .collect();
    if leftover.is_empty() && saw_trivial {
        Some("trivial assertions only".to_string())
    } else if leftover.is_empty() {
        Some("empty test body".to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn python_trivial_file_flagged_and_mixed_not_flagged() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("tests")).unwrap();
        fs::write(
            root.join("tests/test_smoke.py"),
            "def test_ok():\n    assert True\n\ndef test_other():\n    \"\"\"doc\"\"\"\n    pass\n",
        )
        .unwrap();
        let findings = scan_workspace(root);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert!(findings[0].file.ends_with("tests/test_smoke.py"));
        assert_eq!(findings[0].tests.len(), 2);
        assert!(findings[0].reason.contains("trivial"));

        // Mixed file keeps real tests unflagged.
        fs::write(
            root.join("tests/test_mixed.py"),
            "def test_real():\n    assert add(1, 2) == 3\n\ndef test_weak():\n    assert True\n",
        )
        .unwrap();
        let findings = scan_workspace(root);
        assert!(!findings.iter().any(|f| f.file.contains("test_mixed")));
    }

    #[test]
    fn rust_trivial_file_flagged_and_real_not_flagged() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/lib.rs"),
            "#[cfg(test)]\nmod tests {\n    #[test]\n    fn empty() {}\n\n    #[test]\n    fn constant() {\n        assert_eq!(1, 1);\n    }\n}\n",
        )
        .unwrap();
        let findings = scan_workspace(root);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].tests.len(), 2);
        assert!(findings[0].reason.contains("empty") || findings[0].reason.contains("trivial"));

        fs::write(
            root.join("src/lib.rs"),
            "#[cfg(test)]\nmod tests {\n    #[test]\n    fn real() {\n        let x = 2;\n        assert_eq!(add(x, 1), 3);\n    }\n\n    #[test]\n    fn weak() {\n        assert!(true);\n    }\n}\n",
        )
        .unwrap();
        assert!(scan_workspace(root).is_empty());
    }

    #[test]
    fn scan_skips_target_and_venv_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("target/debug/tests")).unwrap();
        fs::write(
            root.join("target/debug/tests/test_x.py"),
            "def test_ok():\n    assert True\n",
        )
        .unwrap();
        assert!(scan_workspace(root).is_empty());
    }
}
