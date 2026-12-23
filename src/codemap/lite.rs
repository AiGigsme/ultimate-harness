//! Line-level ("Lite") indexer for Rust, Python, TypeScript/JavaScript and Go.
//!
//! Lite always works and never stores source text. Definitions and references
//! are approximate; edges are marked `verified = false` until SCIP replaces
//! them.

use std::collections::{HashMap, HashSet};

use super::{Ref, Symbol};

pub fn language_for_path(path: &str) -> Option<&'static str> {
    let p = path.to_ascii_lowercase();
    if p.ends_with(".rs") {
        Some("rust")
    } else if p.ends_with(".py") {
        Some("python")
    } else if p.ends_with(".go") {
        Some("go")
    } else if [".ts", ".tsx", ".mts", ".cts"]
        .iter()
        .any(|s| p.ends_with(s))
    {
        Some("typescript")
    } else if [".js", ".jsx", ".mjs", ".cjs"]
        .iter()
        .any(|s| p.ends_with(s))
    {
        Some("javascript")
    } else {
        None
    }
}

pub fn is_test_file(path: &str) -> bool {
    let p = path.replace('\\', "/").to_ascii_lowercase();
    p.starts_with("tests/")
        || p.contains("/tests/")
        || p.contains("/__tests__/")
        || p.starts_with("test/")
        || p.contains("/test/")
        || p.ends_with("_test.rs")
        || p.ends_with("_test.py")
        || p.ends_with("_test.go")
        || p.ends_with("test.go")
        || p.contains(".test.")
        || p.contains(".spec.")
        || p.starts_with("test_")
        || p.contains("/test_")
}

#[allow(clippy::too_many_arguments)]
fn sym(
    name: &str,
    kind: &str,
    file: &str,
    start: usize,
    end: usize,
    container: &str,
    signature: &str,
    doc: &str,
    is_test: bool,
) -> Symbol {
    Symbol {
        id: String::new(),
        name: name.to_string(),
        kind: kind.to_string(),
        file: file.to_string(),
        start_line: start,
        end_line: end.max(start),
        container: container.to_string(),
        signature: super::clip_line(signature, 200),
        doc: super::clip_line(doc, 240),
        is_test,
    }
}

fn strip_code_comment<'a>(line: &'a str, marker: &str) -> &'a str {
    match line.find(marker) {
        Some(i) => &line[..i],
        None => line,
    }
}

fn ident_at(s: &str, mut i: usize) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    while i < bytes.len() && !(bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    if i >= bytes.len() || !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
        return None;
    }
    let start = i;
    i += 1;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    Some((s[start..i].to_string(), i))
}

fn word_at(s: &str, byte: usize) -> bool {
    let b = s.as_bytes();
    byte < b.len() && (b[byte].is_ascii_alphanumeric() || b[byte] == b'_')
}

fn find_word(s: &str, word: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = s[from..].find(word) {
        let at = from + i;
        let before_ok = at == 0 || !word_at(s, at - 1);
        let after = at + word.len();
        let after_ok = after >= s.len() || !word_at(s, after);
        if before_ok && after_ok {
            return Some(at);
        }
        from = at + 1;
    }
    None
}

fn after_word(s: &str, word: &str) -> Option<String> {
    let at = find_word(s, word)?;
    ident_at(s, at + word.len()).map(|(n, _)| n)
}

fn brace_end(lines: &[&str], start: usize, lang: &str) -> usize {
    let mut depth = 0i32;
    let mut saw_open = false;
    for (i, line) in lines.iter().enumerate().skip(start) {
        let code = if lang == "python" {
            *line
        } else {
            strip_code_comment(line, "//")
        };
        let mut in_str: Option<char> = None;
        let mut esc = false;
        for ch in code.chars() {
            if let Some(q) = in_str {
                if esc {
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == q {
                    in_str = None;
                }
                continue;
            }
            match ch {
                '"' | '\'' => in_str = Some(ch),
                '{' => {
                    depth += 1;
                    saw_open = true;
                }
                '}' => {
                    depth -= 1;
                    if saw_open && depth <= 0 {
                        return i + 1;
                    }
                }
                _ => {}
            }
        }
        if i == start && !saw_open {
            let t = code.trim_end();
            if t.ends_with(';') || t.ends_with(',') || t.ends_with(')') {
                return start + 1;
            }
        }
        if i > start + 200 && saw_open && depth <= 0 {
            return i + 1;
        }
    }
    lines.len().max(start + 1)
}

fn rust_impl_name(trim: &str) -> Option<String> {
    let t = trim.trim_start_matches("pub ").trim_start();
    let t = t.strip_prefix("unsafe ").unwrap_or(t).trim_start();
    let rest = t.strip_prefix("impl")?;
    if !rest.is_empty()
        && !rest.starts_with('<')
        && !rest.starts_with(' ')
        && !rest.starts_with('\t')
        && !rest.starts_with('{')
    {
        return None;
    }
    let mut body = rest.trim();
    if body.starts_with('<') {
        let mut depth = 0i32;
        let mut cut = None;
        for (i, ch) in body.char_indices() {
            match ch {
                '<' => depth += 1,
                '>' => {
                    depth -= 1;
                    if depth == 0 {
                        cut = Some(i + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        if let Some(c) = cut {
            body = body[c..].trim();
        }
    }
    if let Some(i) = find_word(body, "for") {
        body = body[i + 3..].trim();
    }
    body = body.split('{').next().unwrap_or(body).trim();
    // Drop generic arguments and lifetimes on the target type.
    if let Some(i) = body.find('<') {
        body = &body[..i];
    }
    let name = body
        .trim()
        .trim_end_matches("where")
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .rfind(|s| !s.is_empty())
        .unwrap_or("")
        .to_string();
    if name.is_empty() { None } else { Some(name) }
}

fn parse_rust(file: &str, content: &str, test_file: bool) -> Vec<Symbol> {
    let lines: Vec<&str> = content.lines().collect();
    let mut out = Vec::new();
    let mut pending_doc = String::new();
    let mut pending_test = false;
    let mut impl_name: Option<String> = None;
    let mut impl_depth = 0i32;
    let mut depth = 0i32;

    for (idx, raw) in lines.iter().enumerate() {
        let line_no = idx + 1;
        let trim = raw.trim();
        if trim.is_empty() {
            pending_doc.clear();
            pending_test = false;
            continue;
        }
        let code = strip_code_comment(raw, "//").trim();
        if trim.starts_with("///") || trim.starts_with("//!") {
            if pending_doc.is_empty() {
                pending_doc = trim.trim_start_matches('/').trim().to_string();
            }
            continue;
        }
        if trim.starts_with("//") || trim.starts_with("/*") || trim.starts_with('*') {
            continue;
        }
        if trim.starts_with("#[") {
            if trim.contains("test") {
                pending_test = true;
            }
            continue;
        }
        let line_start_depth = depth;
        if let Some(name) = rust_impl_name(trim) {
            impl_name = Some(name);
            impl_depth = line_start_depth;
        }
        let container = impl_name.clone().unwrap_or_default();
        let mut found: Option<(String, &'static str, String)> = None;

        // Visibility/qualifier prefixes before the item keyword.
        let mut item = trim;
        loop {
            let next = item
                .strip_prefix("pub")
                .and_then(|r| {
                    if r.starts_with('(') {
                        r.find(')').map(|i| r[i + 1..].trim_start())
                    } else if r.starts_with(' ') || r.starts_with('\t') {
                        Some(r.trim_start())
                    } else {
                        None
                    }
                })
                .or_else(|| item.strip_prefix("async ").map(str::trim_start))
                .or_else(|| item.strip_prefix("unsafe ").map(str::trim_start))
                .or_else(|| item.strip_prefix("const ").map(str::trim_start))
                .or_else(|| item.strip_prefix("default ").map(str::trim_start));
            match next {
                Some(n) if n != item => item = n,
                _ => break,
            }
        }
        if let Some(name) = after_word(item, "fn") {
            let kind = if impl_name.is_some() {
                "method"
            } else {
                "function"
            };
            found = Some((name, kind, container.clone()));
        } else if let Some(name) = after_word(item, "struct") {
            found = Some((name, "struct", String::new()));
        } else if let Some(name) = after_word(item, "enum") {
            found = Some((name, "enum", String::new()));
        } else if let Some(name) = after_word(item, "trait") {
            found = Some((name, "trait", String::new()));
        } else if let Some(name) = after_word(item, "mod") {
            found = Some((name, "module", String::new()));
        } else if let Some(name) = after_word(item, "type") {
            found = Some((name, "type", String::new()));
        } else if let Some(name) = after_word(item, "const") {
            found = Some((name, "const", String::new()));
        } else if let Some(name) = after_word(item, "static") {
            found = Some((name, "static", String::new()));
        } else if item.starts_with("macro_rules!") {
            if let Some((name, _)) = ident_at(item, "macro_rules!".len()) {
                found = Some((name, "macro", String::new()));
            }
        }

        if let Some((name, kind, cont)) = found {
            let end = if item.contains('{')
                || kind == "struct"
                || kind == "enum"
                || kind == "trait"
                || kind == "module"
                || kind == "impl"
            {
                brace_end(&lines, idx, "rust")
            } else {
                // Function signatures may put `{` on a following line.
                let mut end = brace_end(&lines, idx, "rust");
                if end == idx + 1 {
                    let mut j = idx + 1;
                    while j < lines.len().min(idx + 8) {
                        if lines[j].contains('{') {
                            end = brace_end(&lines, j, "rust");
                            break;
                        }
                        if lines[j].trim_end().ends_with(';') {
                            break;
                        }
                        j += 1;
                    }
                }
                end
            };
            let is_test = pending_test || (test_file && matches!(kind, "function" | "method"));
            out.push(sym(
                &name,
                kind,
                file,
                line_no,
                end,
                &cont,
                trim,
                &pending_doc,
                is_test,
            ));
            pending_doc.clear();
            pending_test = false;
        } else if !trim.starts_with("#[") {
            // A normal statement/expression clears docs but not an existing
            // attribute line's pending_test (handled above).
            if !trim.starts_with("impl") {
                pending_doc.clear();
            }
        }

        // Update brace depth for impl container tracking.
        let mut in_str: Option<char> = None;
        let mut esc = false;
        for ch in code.chars() {
            if let Some(q) = in_str {
                if esc {
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == q {
                    in_str = None;
                }
                continue;
            }
            match ch {
                '"' | '\'' => in_str = Some(ch),
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
        }
        if impl_name.is_some() && depth <= impl_depth {
            impl_name = None;
        }
    }
    out
}

fn indent_of(line: &str) -> usize {
    line.chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

fn python_doc(lines: &[&str], start: usize) -> String {
    for line in lines.iter().skip(start + 1).take(2) {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        for q in ["\"\"\"", "'''"] {
            if let Some(after) = t.strip_prefix(q) {
                let inner = after.split(q).next().unwrap_or("").trim();
                if !inner.is_empty() {
                    return inner.to_string();
                }
                break;
            }
        }
        break;
    }
    String::new()
}

fn python_block_end(lines: &[&str], start: usize, indent: usize) -> usize {
    let mut last = start + 1;
    for (i, line) in lines.iter().enumerate().skip(start + 1) {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if indent_of(line) <= indent {
            break;
        }
        last = i + 1;
    }
    last
}

fn parse_python(file: &str, content: &str, _test_file: bool) -> Vec<Symbol> {
    let lines: Vec<&str> = content.lines().collect();
    let mut out = Vec::new();
    let mut stack: Vec<(usize, String)> = Vec::new();
    for (idx, raw) in lines.iter().enumerate() {
        let trim = raw.trim();
        if trim.is_empty() || trim.starts_with('#') {
            continue;
        }
        if trim.starts_with('@') {
            // Decorators like @pytest.fixture / @pytest.mark are not tests
            // themselves; pytest/unittest tests are named test_* (or live in
            // Test* classes). Ignoring the decorator avoids turning fixtures
            // and helper class methods into bogus pytest node IDs.
            continue;
        }
        let ind = indent_of(raw);
        while stack.last().map(|(i, _)| *i >= ind).unwrap_or(false) {
            stack.pop();
        }
        let (keyword, rest) = if let Some(r) = trim.strip_prefix("async def ") {
            ("def", r)
        } else if let Some(r) = trim.strip_prefix("def ") {
            ("def", r)
        } else if let Some(r) = trim.strip_prefix("class ") {
            ("class", r)
        } else {
            continue;
        };
        let Some((name, _)) = ident_at(rest, 0) else {
            continue;
        };
        let container = stack.last().map(|(_, n)| n.clone()).unwrap_or_default();
        let kind = if keyword == "class" {
            "class"
        } else if container.is_empty() {
            "function"
        } else {
            "method"
        };
        let end = python_block_end(&lines, idx, ind);
        let is_test = (matches!(kind, "function" | "method")
            && (name.starts_with("test_") || name == "test"))
            || (kind == "class" && name.starts_with("Test"));
        out.push(sym(
            &name,
            kind,
            file,
            idx + 1,
            end,
            &container,
            trim,
            &python_doc(&lines, idx),
            is_test,
        ));
        stack.push((ind, name));
    }
    out
}

fn strip_js_prefixes(mut t: &str) -> &str {
    loop {
        let n = t
            .strip_prefix("export ")
            .or_else(|| t.strip_prefix("default "))
            .or_else(|| t.strip_prefix("async "))
            .or_else(|| t.strip_prefix("public "))
            .or_else(|| t.strip_prefix("private "))
            .or_else(|| t.strip_prefix("protected "))
            .or_else(|| t.strip_prefix("static "));
        match n {
            Some(x) if x != t => t = x.trim_start(),
            _ => break,
        }
    }
    t
}

fn js_class_container(trim: &str) -> Option<String> {
    let mut t = strip_js_prefixes(trim);
    if let Some(r) = t.strip_prefix("abstract ") {
        t = r.trim_start();
    }
    t.strip_prefix("class ")
        .and_then(|r| ident_at(r, 0))
        .map(|(n, _)| n)
}

fn parse_js(file: &str, content: &str, test_file: bool) -> Vec<Symbol> {
    let lines: Vec<&str> = content.lines().collect();
    let mut out = Vec::new();
    let mut class_name: Option<String> = None;
    let mut class_depth = 0i32;
    let mut depth = 0i32;
    let mut pending_doc = String::new();
    for (idx, raw) in lines.iter().enumerate() {
        let line_no = idx + 1;
        let trim = raw.trim();
        if trim.is_empty() {
            pending_doc.clear();
            continue;
        }
        if trim.starts_with("//") {
            if pending_doc.is_empty() {
                pending_doc = trim.trim_start_matches('/').trim().to_string();
            }
            continue;
        }
        if trim.starts_with("/*") || trim.starts_with('*') {
            if pending_doc.is_empty() {
                pending_doc = trim.trim_start_matches(['/', '*']).trim().to_string();
            }
            continue;
        }
        let code = strip_code_comment(raw, "//").trim();
        let t = strip_js_prefixes(code);
        let line_start_depth = depth;
        let mut found: Option<(String, &'static str, String)> = None;
        if let Some(name) = js_class_container(code) {
            found = Some((name.clone(), "class", String::new()));
            class_name = Some(name);
            class_depth = line_start_depth;
        } else if let Some(r) = t.strip_prefix("interface ") {
            if let Some((name, _)) = ident_at(r, 0) {
                found = Some((name, "interface", String::new()));
            }
        } else if let Some(r) = t.strip_prefix("type ") {
            if let Some((name, _)) = ident_at(r, 0) {
                found = Some((name, "type", String::new()));
            }
        } else if let Some(i) = find_word(t, "function") {
            if let Some((name, _)) = ident_at(t, i + "function".len()) {
                found = Some((name, "function", String::new()));
            }
        } else if t.starts_with("const ") || t.starts_with("let ") || t.starts_with("var ") {
            let rest = &t[6..];
            if let Some((name, after)) = ident_at(rest, 0) {
                let tail = rest[after..].trim_start();
                if tail.starts_with('=') && (tail.contains("=>") || tail.contains("function")) {
                    found = Some((name, "function", String::new()));
                }
            }
        } else if let Some(class) = class_name.as_ref() {
            // Class method: name(...) { ... } (skip control keywords).
            if let Some((name, after)) = ident_at(t, 0) {
                let tail = t[after..].trim_start();
                let skip = matches!(
                    name.as_str(),
                    "if" | "for" | "while" | "switch" | "catch" | "return" | "function"
                );
                if !skip && tail.starts_with('(') && (t.contains('{') || t.contains("=>")) {
                    found = Some((name, "method", class.clone()));
                }
            }
        }
        if let Some((name, kind, cont)) = found {
            let end = brace_end(&lines, idx, "js");
            let is_test = (test_file && matches!(kind, "function" | "method"))
                || name.starts_with("test")
                || (kind == "function" && trim.contains("describe("));
            out.push(sym(
                &name,
                kind,
                file,
                line_no,
                end,
                &cont,
                trim,
                &pending_doc,
                is_test,
            ));
            pending_doc.clear();
        } else {
            pending_doc.clear();
        }
        let mut in_str: Option<char> = None;
        let mut esc = false;
        for ch in code.chars() {
            if let Some(q) = in_str {
                if esc {
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == q {
                    in_str = None;
                }
                continue;
            }
            match ch {
                '"' | '\'' | '`' => in_str = Some(ch),
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
        }
        if class_name.is_some() && depth <= class_depth {
            class_name = None;
        }
    }
    out
}

fn go_receiver_type(recv: &str) -> String {
    let inner = recv.trim().trim_start_matches('(').trim_end_matches(')');
    inner
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .rfind(|s| !s.is_empty())
        .unwrap_or("")
        .to_string()
}

fn parse_go(file: &str, content: &str, test_file: bool) -> Vec<Symbol> {
    let lines: Vec<&str> = content.lines().collect();
    let mut out = Vec::new();
    let mut pending_doc = String::new();
    for (idx, raw) in lines.iter().enumerate() {
        let line_no = idx + 1;
        let trim = raw.trim();
        if trim.is_empty() {
            pending_doc.clear();
            continue;
        }
        if trim.starts_with("//") {
            if pending_doc.is_empty() {
                pending_doc = trim.trim_start_matches('/').trim().to_string();
            }
            continue;
        }
        let code = strip_code_comment(raw, "//").trim();
        let mut found: Option<(String, &'static str, String)> = None;
        if let Some(rest) = code.strip_prefix("func ") {
            let r = rest.trim_start();
            if r.starts_with('(') {
                if let Some(endp) = r.find(')') {
                    let recv = &r[..=endp];
                    if let Some((name, _)) = ident_at(r, endp + 1) {
                        found = Some((name, "method", go_receiver_type(recv)));
                    }
                }
            } else if let Some((name, _)) = ident_at(r, 0) {
                found = Some((name, "function", String::new()));
            }
        } else if let Some(rest) = code.strip_prefix("type ") {
            if let Some((name, after)) = ident_at(rest, 0) {
                let tail = rest[after..].trim();
                let kind = if tail.starts_with("struct") {
                    "struct"
                } else if tail.starts_with("interface") {
                    "interface"
                } else {
                    "type"
                };
                found = Some((name, kind, String::new()));
            }
        }
        if let Some((name, kind, cont)) = found {
            let end = brace_end(&lines, idx, "go");
            let is_test = test_file
                && (name.starts_with("Test")
                    || name.starts_with("Benchmark")
                    || name.starts_with("Example"));
            out.push(sym(
                &name,
                kind,
                file,
                line_no,
                end,
                &cont,
                trim,
                &pending_doc,
                is_test,
            ));
            pending_doc.clear();
        } else {
            pending_doc.clear();
        }
    }
    out
}

pub fn extract_symbols(file: &str, lang: &str, content: &str) -> Vec<Symbol> {
    let test_file = is_test_file(file);
    match lang {
        "rust" => parse_rust(file, content, test_file),
        "python" => parse_python(file, content, test_file),
        "typescript" | "javascript" => parse_js(file, content, test_file),
        "go" => parse_go(file, content, test_file),
        _ => Vec::new(),
    }
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == '$'
}
fn is_ident_continue(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$'
}

fn enclosing_symbol<'a>(
    file_syms: &'a [&'a Symbol],
    line: usize,
    exclude: &str,
) -> Option<&'a Symbol> {
    file_syms
        .iter()
        .copied()
        .filter(|s| {
            s.id != exclude
                && s.start_line <= line
                && line <= s.end_line.max(s.start_line)
                && !matches!(s.kind.as_str(), "module")
        })
        .min_by_key(|s| s.end_line.saturating_sub(s.start_line))
}

pub fn extract_refs(
    file: &str,
    lang: &str,
    content: &str,
    file_syms: &[&Symbol],
    name_index: &HashMap<String, Vec<usize>>,
    symbols: &[Symbol],
) -> Vec<Ref> {
    let mut out = Vec::new();
    let mut seen: HashSet<(String, String, String, usize)> = HashSet::new();
    let comment_marker = if lang == "python" { "#" } else { "//" };
    for (idx, raw) in content.lines().enumerate() {
        let line_no = idx + 1;
        let code = strip_code_comment(raw, comment_marker);
        let trimmed = code.trim();
        if trimmed.is_empty() {
            continue;
        }
        let bytes = code.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            let ch = bytes[i] as char;
            if !is_ident_start(ch) {
                i += 1;
                continue;
            }
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_continue(bytes[i] as char) {
                i += 1;
            }
            let tok = &code[start..i];
            if tok.len() < 2 {
                continue;
            }
            let Some(cands) = name_index.get(tok) else {
                continue;
            };
            let same_file: Vec<&Symbol> = cands
                .iter()
                .map(|&ix| &symbols[ix])
                .filter(|s| s.file == file)
                .collect();
            // Ambiguous generic names (e.g. `name`, `path`, `new`) with many
            // global definitions create only noise in the Lite graph; keep
            // same-file hits, and resolve cross-file only when unambiguous.
            if same_file.is_empty() && cands.len() > 4 {
                continue;
            }
            let targets: Vec<&Symbol> = if same_file.is_empty() {
                cands.iter().map(|&ix| &symbols[ix]).collect()
            } else {
                same_file
            };
            let after = &code[i..];
            let next_nonspace = after.trim_start().chars().next();
            let lower = trimmed.to_ascii_lowercase();
            let mut kind = if lower.starts_with("use ")
                || lower.starts_with("import ")
                || lower.starts_with("from ")
                || lower.contains("require(")
                || lower.starts_with("include ")
            {
                "imports"
            } else if lower.starts_with("extends ")
                || lower.contains(" extends ")
                || lower.contains(" implements ")
            {
                "implements"
            } else if next_nonspace == Some('(') {
                "calls"
            } else {
                "references"
            };
            if lang == "go"
                && (lower.starts_with("func ") || lower.starts_with("type "))
                && next_nonspace == Some('(')
            {
                kind = "references";
            }
            for target in targets {
                if target.file == file && target.start_line == line_no {
                    continue;
                }
                let from = enclosing_symbol(file_syms, line_no, &target.id)
                    .map(|s| s.id.clone())
                    .unwrap_or_else(|| format!("file:{file}"));
                if from == target.id {
                    continue;
                }
                // Do not count a reference to a type/function in its own
                // declaration line via its own name token; handled above.
                let key = (from.clone(), target.id.clone(), kind.to_string(), line_no);
                if seen.insert(key) {
                    out.push(Ref {
                        from,
                        to: target.id.clone(),
                        kind: kind.to_string(),
                        file: file.to_string(),
                        line: line_no,
                        verified: false,
                    });
                }
            }
        }
    }
    out
}
