//! Code Map queries: find, explore, callers, impact, affected tests and the
//! compact Constructor context pack.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

use super::{CodeMap, Ref, Symbol, lite};

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct TestTarget {
    pub id: String,
    pub name: String,
    pub file: String,
    pub line: usize,
    #[serde(default)]
    pub container: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct AffectedTests {
    pub changed_files: Vec<String>,
    pub targets: Vec<String>,
    pub tests: Vec<TestTarget>,
    pub command: Option<String>,
    pub run_all: bool,
    pub reason: String,
}

fn norm_rel(path: &str) -> String {
    let p = path.trim().replace('\\', "/");
    let p = p.trim_start_matches("./");
    p.to_string()
}

fn sym_json(s: &Symbol, score: Option<i64>) -> Value {
    let mut v = json!({
        "id": s.id, "name": s.name, "kind": s.kind, "file": s.file,
        "line": s.start_line, "end_line": s.end_line,
        "container": s.container, "signature": s.signature, "doc": s.doc,
        "is_test": s.is_test,
    });
    if let Some(sc) = score {
        v["score"] = json!(sc);
    }
    v
}

fn score_symbol(s: &Symbol, ql: &str) -> i64 {
    let name = s.name.to_ascii_lowercase();
    let file = s.file.to_ascii_lowercase();
    let container = s.container.to_ascii_lowercase();
    let sig = format!("{} {}", s.signature, s.doc).to_ascii_lowercase();
    let mut score = 0i64;
    if name == ql {
        score += 200;
    } else if name.starts_with(ql) {
        score += 150;
    } else if name.contains(ql) {
        score += 100;
    }
    if file == ql || file.ends_with(&format!("/{ql}")) {
        score += 120;
    } else if file.contains(ql) {
        score += 50;
    }
    if container == ql {
        score += 80;
    } else if container.contains(ql) {
        score += 30;
    }
    if sig.contains(ql) {
        score += 25;
    }
    if s.kind.to_ascii_lowercase() == ql {
        score += 10;
    }
    if score > 0 && s.is_test {
        score -= 5;
    }
    score
}

pub fn find(map: &CodeMap, query: &str, limit: usize) -> Value {
    let q = query.trim();
    let ql = q.to_ascii_lowercase();
    let limit = limit.clamp(1, 50);
    let mut scored: Vec<(&Symbol, i64)> = map
        .symbols
        .iter()
        .filter_map(|s| {
            let mut sc = if ql.is_empty() {
                1
            } else {
                score_symbol(s, &ql)
            };
            if !ql.is_empty() && s.id.to_ascii_lowercase() == ql {
                sc += 500;
            }
            (ql.is_empty() || sc > 0).then_some((s, sc))
        })
        .collect();
    scored.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.file.cmp(&b.0.file))
            .then_with(|| a.0.start_line.cmp(&b.0.start_line))
            .then_with(|| a.0.name.cmp(&b.0.name))
    });
    scored.truncate(limit);
    let results: Vec<Value> = scored
        .into_iter()
        .map(|(s, sc)| sym_json(s, Some(sc)))
        .collect();
    json!({
        "query": q,
        "count": results.len(),
        "results": results,
        "map": {"git_head": map.meta.git_head, "indexed_at": map.meta.indexed_at},
    })
}

fn resolve_targets<'a>(map: &'a CodeMap, query: &str) -> Vec<&'a Symbol> {
    let q = query.trim();
    if q.is_empty() {
        return Vec::new();
    }
    if let Some(s) = map.symbols.iter().find(|s| s.id == q) {
        return vec![s];
    }
    let ql = q.to_ascii_lowercase();
    // Support "file:name" and "path:name" shorthand.
    if let Some((file, name)) = q.split_once(':') {
        let fl = norm_rel(file).to_ascii_lowercase();
        let nl = name.trim().to_ascii_lowercase();
        let hits: Vec<&Symbol> = map
            .symbols
            .iter()
            .filter(|s| {
                s.name.to_ascii_lowercase() == nl && s.file.to_ascii_lowercase().ends_with(&fl)
            })
            .collect();
        if !hits.is_empty() {
            return hits;
        }
    }
    let exact: Vec<&Symbol> = map
        .symbols
        .iter()
        .filter(|s| s.name.to_ascii_lowercase() == ql)
        .collect();
    if !exact.is_empty() {
        return exact.into_iter().take(10).collect();
    }
    // Fallback: best fuzzy find result(s).
    let mut best: Vec<(&Symbol, i64)> = map
        .symbols
        .iter()
        .filter_map(|s| {
            let sc = score_symbol(s, &ql);
            (sc > 0).then_some((s, sc))
        })
        .collect();
    best.sort_by_key(|a| std::cmp::Reverse(a.1));
    best.into_iter().take(3).map(|(s, _)| s).collect()
}

fn file_snippet(root: &Path, s: &Symbol, max_lines: usize) -> String {
    let Ok(text) = std::fs::read_to_string(root.join(&s.file)) else {
        return "(source unavailable)".to_string();
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = s.start_line.saturating_sub(1).min(lines.len());
    let end = s.end_line.max(s.start_line).min(lines.len());
    let end = (start + max_lines).min(end);
    lines[start..end]
        .iter()
        .enumerate()
        .map(|(i, l)| format!("{:>4}  {}", start + i + 1, l))
        .collect::<Vec<_>>()
        .join("\n")
}

fn symbol_refs<'a>(map: &'a CodeMap, id: &str) -> (Vec<&'a Ref>, Vec<&'a Ref>) {
    let mut incoming = Vec::new();
    let mut outgoing = Vec::new();
    for r in &map.refs {
        if r.to == id {
            incoming.push(r);
        }
        if r.from == id {
            outgoing.push(r);
        }
    }
    (incoming, outgoing)
}

fn refs_json(map: &CodeMap, refs: &[&Ref], direction: &str) -> Vec<Value> {
    refs.iter()
        .filter(|r| r.kind != "contains")
        .map(|r| {
            let other_id = if direction == "in" { &r.from } else { &r.to };
            let other = map.symbols.iter().find(|s| &s.id == other_id);
            json!({
                "symbol": other.map(|s| s.name.clone()).unwrap_or_else(|| other_id.clone()),
                "id": other_id,
                "kind": r.kind,
                "file": other.map(|s| s.file.clone()).unwrap_or_else(|| r.file.clone()),
                "line": r.line,
                "ref_file": r.file,
                "ref_line": r.line,
                "verified": r.verified,
            })
        })
        .collect()
}

pub fn explore(map: &CodeMap, root: &Path, query: &str) -> Value {
    let Some(s) = map
        .symbols
        .iter()
        .max_by_key(|s| {
            (
                score_symbol(s, &query.trim().to_ascii_lowercase()),
                !s.is_test,
            )
        })
        .filter(|s| score_symbol(s, &query.trim().to_ascii_lowercase()) > 0)
        .or_else(|| resolve_targets(map, query).into_iter().next())
    else {
        return json!({"query": query, "error": "symbol not found", "count": 0});
    };
    let (incoming, outgoing) = symbol_refs(map, &s.id);
    let callers = refs_json(map, &incoming, "in");
    let callees = refs_json(map, &outgoing, "out");
    let affected = tests_for_targets(map, root, std::slice::from_ref(&s.id), &[]);
    json!({
        "query": query,
        "symbol": sym_json(s, None),
        "snippet": file_snippet(root, s, 80),
        "callers": callers,
        "callees": callees,
        "blast_radius": affected_blast_radius(map, std::slice::from_ref(&s.id), 3),
        "covering_tests": affected.tests,
        "test_command": affected.command,
        "tests_run_all": affected.run_all,
        "test_reason": affected.reason,
    })
}

fn bfs_callers(map: &CodeMap, targets: &HashSet<String>, max_hops: usize) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen: HashSet<(usize, String)> = HashSet::new();
    let mut visited: HashSet<String> = targets.clone();
    let mut frontier: Vec<String> = targets.iter().cloned().collect();
    let reverse: HashMap<&str, Vec<&Ref>> = {
        let mut h: HashMap<&str, Vec<&Ref>> = HashMap::new();
        for r in &map.refs {
            if r.kind == "contains" {
                continue;
            }
            h.entry(r.to.as_str()).or_default().push(r);
        }
        h
    };
    for hop in 1..=max_hops {
        let mut next = Vec::new();
        for cur in &frontier {
            let Some(refs) = reverse.get(cur.as_str()) else {
                continue;
            };
            for r in refs {
                if !seen.insert((hop, r.from.clone())) {
                    continue;
                }
                let from_sym = map.symbols.iter().find(|s| s.id == r.from);
                out.push(json!({
                    "hop": hop,
                    "target": cur,
                    "symbol": from_sym.map(|s| s.name.clone()).unwrap_or_else(|| r.from.clone()),
                    "id": r.from,
                    "kind": r.kind,
                    "file": from_sym.map(|s| s.file.clone()).unwrap_or_else(|| r.file.clone()),
                    "line": from_sym.map(|s| s.start_line).unwrap_or(r.line),
                    "ref_file": r.file,
                    "ref_line": r.line,
                    "verified": r.verified,
                }));
                if from_sym.is_some() && visited.insert(r.from.clone()) {
                    next.push(r.from.clone());
                }
            }
        }
        frontier = next;
        if frontier.is_empty() {
            break;
        }
    }
    out
}

pub fn callers(map: &CodeMap, query: &str, hops: usize) -> Value {
    let targets = resolve_targets(map, query);
    let ids: HashSet<String> = targets.iter().map(|s| s.id.clone()).collect();
    let callers = bfs_callers(map, &ids, hops.clamp(1, 6));
    json!({
        "query": query,
        "max_hops": hops.clamp(1, 6),
        "targets": targets.iter().map(|s| sym_json(s, None)).collect::<Vec<_>>(),
        "count": callers.len(),
        "callers": callers,
    })
}

fn affected_blast_radius(map: &CodeMap, target_ids: &[String], depth: usize) -> usize {
    let ids: HashSet<String> = target_ids.iter().cloned().collect();
    let callers = bfs_callers(map, &ids, depth);
    let mut set: HashSet<String> = HashSet::new();
    for c in callers {
        if let Some(id) = c["id"].as_str() {
            set.insert(id.to_string());
        }
    }
    set.len()
}

pub fn impact(map: &CodeMap, root: &Path, query: &str, depth: usize) -> Value {
    let q = norm_rel(query);
    let file_match = map
        .files
        .iter()
        .find(|f| f.path == q || f.path.ends_with(&format!("/{q}")));
    let (targets, changed_files): (Vec<&Symbol>, Vec<String>) = if let Some(f) = file_match {
        let syms: Vec<&Symbol> = map.symbols.iter().filter(|s| s.file == f.path).collect();
        (syms, vec![f.path.clone()])
    } else {
        (resolve_targets(map, query), Vec::new())
    };
    let ids: HashSet<String> = targets.iter().map(|s| s.id.clone()).collect();
    let dependents = bfs_callers(map, &ids, depth.clamp(1, 6));
    // Also expose direct dependent files for file-level impact.
    let mut files: HashSet<String> = HashSet::new();
    for d in &dependents {
        if let Some(f) = d["file"].as_str() {
            files.insert(f.to_string());
        }
    }
    if !changed_files.is_empty() {
        let af = affected_tests(map, root, &changed_files);
        return json!({
            "query": query,
            "kind": "file",
            "file": changed_files[0],
            "symbols": targets.iter().map(|s| sym_json(s, None)).collect::<Vec<_>>(),
            "dependents": dependents,
            "dependents_count": dependents.len(),
            "dependent_files": files,
            "blast_radius": dependents.len(),
            "affected_tests": af.tests,
            "test_command": af.command,
            "tests_run_all": af.run_all,
            "test_reason": af.reason,
        });
    }
    let target_ids: Vec<String> = targets.iter().map(|s| s.id.clone()).collect();
    let af = tests_for_targets(map, root, &target_ids, &[]);
    json!({
        "query": query,
        "kind": "symbol",
        "symbols": targets.iter().map(|s| sym_json(s, None)).collect::<Vec<_>>(),
        "dependents": dependents,
        "dependents_count": dependents.len(),
        "blast_radius": dependents.len(),
        "affected_tests": af.tests,
        "test_command": af.command,
        "tests_run_all": af.run_all,
        "test_reason": af.reason,
    })
}

pub fn tests_query(map: &CodeMap, root: &Path, queries: &[String]) -> Value {
    let mut changed = Vec::new();
    let mut target_ids = Vec::new();
    for q in queries {
        let nq = norm_rel(q);
        if map.files.iter().any(|f| f.path == nq) {
            changed.push(nq);
            continue;
        }
        let syms = resolve_targets(map, q);
        if syms.is_empty() {
            changed.push(nq);
        } else {
            for s in syms {
                if !target_ids.contains(&s.id) {
                    target_ids.push(s.id.clone());
                }
            }
        }
    }
    let mut res = if changed.is_empty() {
        tests_for_targets(map, root, &target_ids, &[])
    } else {
        let mut r = affected_tests(map, root, &changed);
        if !target_ids.is_empty() && !r.run_all {
            let extra = tests_for_targets(map, root, &target_ids, &[]);
            if extra.run_all {
                return json!(extra);
            }
            for t in extra.tests {
                if !r.tests.iter().any(|x| x.id == t.id) {
                    r.tests.push(t);
                }
            }
            r.command = build_test_command(root, &r.tests);
            if r.command.is_none() {
                r.run_all = true;
                r.reason = "cannot build filtered test command".into();
            }
        } else if !target_ids.is_empty() && r.run_all {
            let extra = tests_for_targets(map, root, &target_ids, &[]);
            if !extra.run_all {
                r = extra;
            }
        }
        r
    };
    if res.changed_files.is_empty() && !changed.is_empty() {
        res.changed_files = changed;
    }
    serde_json::to_value(res)
        .unwrap_or_else(|_| json!({"run_all": true, "reason": "serialization failed"}))
}

pub fn tests(map: &CodeMap, root: &Path, query: &str) -> Value {
    tests_query(map, root, &[query.to_string()])
}

fn is_manifest_or_build_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    matches!(
        base,
        "cargo.toml"
            | "cargo.lock"
            | "package.json"
            | "package-lock.json"
            | "yarn.lock"
            | "pnpm-lock.yaml"
            | "pyproject.toml"
            | "setup.py"
            | "setup.cfg"
            | "go.mod"
            | "go.sum"
            | "build.rs"
            | "makefile"
            | "cmakelists.txt"
    ) || base.starts_with("requirements") && base.ends_with(".txt")
        || lower.starts_with(".cargo/")
        || lower.ends_with("/.cargo/config.toml")
        || lower.ends_with(".sql")
        || lower.ends_with(".proto")
        || lower.starts_with("migrations/")
}

fn test_symbol(s: &Symbol) -> bool {
    if s.file.ends_with(".py") {
        // Python test files contain fixtures and helper classes/methods too;
        // only pytest/unittest test functions (marked by the indexer) are
        // real pytest node IDs.
        return s.is_test && matches!(s.kind.as_str(), "function" | "method");
    }
    s.is_test || (lite::is_test_file(&s.file) && matches!(s.kind.as_str(), "function" | "method"))
}

fn tests_for_targets(
    map: &CodeMap,
    root: &Path,
    target_ids: &[String],
    changed_test_files: &[String],
) -> AffectedTests {
    let targets: HashSet<String> = target_ids.iter().cloned().collect();
    let reverse: HashMap<&str, Vec<&Ref>> = {
        let mut h: HashMap<&str, Vec<&Ref>> = HashMap::new();
        for r in &map.refs {
            if r.kind == "contains" {
                continue;
            }
            h.entry(r.to.as_str()).or_default().push(r);
        }
        h
    };
    let mut reachable: HashSet<String> = targets.clone();
    let mut queue: VecDeque<String> = targets.iter().cloned().collect();
    while let Some(cur) = queue.pop_front() {
        let Some(refs) = reverse.get(cur.as_str()) else {
            continue;
        };
        for r in refs {
            if r.from.starts_with("file:") {
                let p = r.from.trim_start_matches("file:").to_string();
                if lite::is_test_file(&p) && reachable.insert(r.from.clone()) {
                    // keep file marker only for test file hit detection
                }
                continue;
            }
            if reachable.insert(r.from.clone()) {
                queue.push_back(r.from.clone());
            }
        }
    }
    let mut tests: Vec<TestTarget> = Vec::new();
    let mut test_files: HashSet<String> = HashSet::new();
    for s in &map.symbols {
        if reachable.contains(&s.id) && test_symbol(s) {
            tests.push(TestTarget {
                id: s.id.clone(),
                name: s.name.clone(),
                file: s.file.clone(),
                line: s.start_line,
                container: s.container.clone(),
            });
        }
        if reachable.contains(&s.id) && lite::is_test_file(&s.file) {
            test_files.insert(s.file.clone());
        }
    }
    for f in changed_test_files {
        if lite::is_test_file(f) {
            test_files.insert(f.clone());
        }
        if let Some(file) = map.files.iter().find(|x| &x.path == f) {
            let _ = file;
        }
    }
    for f in &test_files {
        for s in &map.symbols {
            if &s.file == f && test_symbol(s) {
                let t = TestTarget {
                    id: s.id.clone(),
                    name: s.name.clone(),
                    file: s.file.clone(),
                    line: s.start_line,
                    container: s.container.clone(),
                };
                if !tests.iter().any(|x| x.id == t.id) {
                    tests.push(t);
                }
            }
        }
        if !tests.iter().any(|t| &t.file == f) {
            tests.push(TestTarget {
                id: format!("file:{f}"),
                name: f
                    .rsplit('/')
                    .next()
                    .unwrap_or(f)
                    .trim_end_matches(".rs")
                    .trim_end_matches(".py")
                    .trim_end_matches(".go")
                    .to_string(),
                file: f.clone(),
                line: 1,
                container: String::new(),
            });
        }
    }
    tests.sort_by(|a, b| {
        (a.file.as_str(), a.line, a.name.as_str()).cmp(&(b.file.as_str(), b.line, b.name.as_str()))
    });
    tests.dedup_by(|a, b| a.file == b.file && a.name == b.name && a.container == b.container);
    let mut out = AffectedTests {
        changed_files: changed_test_files.to_vec(),
        targets: target_ids.to_vec(),
        tests,
        command: None,
        run_all: false,
        reason: String::new(),
    };
    if out.tests.is_empty() {
        out.run_all = true;
        out.reason = "no covering tests found in the code map".into();
        return out;
    }
    out.command = build_test_command(root, &out.tests);
    if out.command.is_none() {
        out.run_all = true;
        out.reason = "cannot build a filtered test command for affected tests".into();
    } else {
        out.reason = format!(
            "{} covering test(s) selected from the code map",
            out.tests.len()
        );
    }
    out
}

pub fn affected_tests(map: &CodeMap, root: &Path, changed_files: &[String]) -> AffectedTests {
    let mut changed: Vec<String> = changed_files
        .iter()
        .map(|p| norm_rel(p))
        .filter(|p| !p.is_empty())
        .collect();
    changed.sort();
    changed.dedup();
    let mut out = AffectedTests {
        changed_files: changed.clone(),
        run_all: false,
        ..Default::default()
    };
    if changed.is_empty() {
        out.run_all = true;
        out.reason = "no changed files".into();
        return out;
    }
    let known: HashSet<&str> = map.files.iter().map(|f| f.path.as_str()).collect();
    for f in &changed {
        if is_manifest_or_build_file(f) {
            out.run_all = true;
            out.reason = format!("manifest/build file changed: {f}");
            return out;
        }
        if !known.contains(f.as_str()) {
            out.run_all = true;
            out.reason = format!("new or unknown source file: {f}");
            return out;
        }
    }
    let mut target_ids: Vec<String> = Vec::new();
    let mut test_files: Vec<String> = Vec::new();
    for f in &changed {
        let syms: Vec<&Symbol> = map.symbols.iter().filter(|s| &s.file == f).collect();
        if syms.is_empty() && !lite::is_test_file(f) && !map.files.iter().any(|x| &x.path == f) {
            out.run_all = true;
            out.reason = format!("no symbols mapped in {f}");
            return out;
        }
        if lite::is_test_file(f) {
            test_files.push(f.clone());
        }
        for s in syms {
            if !target_ids.contains(&s.id) {
                target_ids.push(s.id.clone());
            }
        }
    }
    if target_ids.is_empty() && test_files.is_empty() {
        out.run_all = true;
        out.reason = "no symbols mapped in changed files".into();
        return out;
    }
    let mut res = tests_for_targets(map, root, &target_ids, &test_files);
    res.changed_files = changed;
    res
}

fn shq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn rust_test_command(root: &Path, tests: &[TestTarget]) -> Option<String> {
    let mut cmds: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for t in tests {
        let mut cmd = if let Some(stem) = t
            .file
            .strip_prefix("tests/")
            .and_then(|x| x.strip_suffix(".rs"))
        {
            format!("cargo test --test {} {}", shq(stem), shq(&t.name))
        } else {
            format!("cargo test {}", shq(&t.name))
        };
        if seen.insert(cmd.clone()) {
            cmds.push(std::mem::take(&mut cmd));
        }
    }
    // If there are too many distinct filters, run the integration-test binary
    // or fall back to the full suite rather than an unwieldy command.
    if cmds.len() > 8 {
        return None;
    }
    let _ = root;
    Some(cmds.join(" && "))
}

fn python_test_command(root: &Path, tests: &[TestTarget]) -> Option<String> {
    let detected = crate::detect::scan_project(root)
        .ok()
        .and_then(|i| i.primary().and_then(|s| s.test.clone()))
        .unwrap_or_default();
    let use_unittest = detected.contains("unittest");
    if use_unittest {
        let mut files: Vec<String> = tests.iter().map(|t| t.file.clone()).collect();
        files.sort();
        files.dedup();
        let mut cmds = Vec::new();
        for f in files {
            let dir = f.rsplit_once('/').map(|(d, _)| d).unwrap_or(".");
            let base = f.rsplit('/').next().unwrap_or(&f);
            cmds.push(format!(
                "python3 -m unittest discover -s {} -p {}",
                shq(dir),
                shq(base)
            ));
        }
        return Some(cmds.join(" && "));
    }
    let mut nodes: Vec<String> = Vec::new();
    for t in tests {
        if !t.file.ends_with(".py") {
            continue;
        }
        let node = if t.id.starts_with("file:") {
            // Whole-file target: run the file itself, never `file.py::stem`.
            t.file.clone()
        } else if !t.container.is_empty() {
            format!("{}::{}::{}", t.file, t.container, t.name)
        } else {
            format!("{}::{}", t.file, t.name)
        };
        if !nodes.contains(&node) {
            nodes.push(node);
        }
    }
    nodes.sort();
    if nodes.is_empty() || nodes.len() > 50 {
        return None;
    }
    Some(format!("python3 -m pytest -q {}", nodes.join(" ")))
}

fn js_test_command(tests: &[TestTarget]) -> Option<String> {
    let mut files: Vec<String> = tests.iter().map(|t| t.file.clone()).collect();
    files.sort();
    files.dedup();
    if files.is_empty() || files.len() > 50 {
        return None;
    }
    Some(format!("npm test -- --runTestsByPath {}", files.join(" ")))
}

fn go_test_command(tests: &[TestTarget]) -> Option<String> {
    let mut by_dir: HashMap<String, Vec<String>> = HashMap::new();
    for t in tests {
        if t.name.starts_with("file:") || t.name.starts_with("Test") {
            let dir = t.file.rsplit_once('/').map(|(d, _)| d).unwrap_or(".");
            let pkg = if dir.is_empty() || dir == "." {
                ".".to_string()
            } else {
                format!("./{dir}")
            };
            by_dir.entry(pkg).or_default().push(t.name.clone());
        }
    }
    if by_dir.is_empty() {
        return None;
    }
    let mut cmds = Vec::new();
    for (pkg, names) in by_dir {
        let mut names: Vec<String> = names
            .into_iter()
            .filter(|n| !n.starts_with("file:"))
            .collect();
        names.sort();
        names.dedup();
        if names.is_empty() {
            cmds.push(format!("go test {pkg}"));
        } else if names.len() == 1 {
            cmds.push(format!("go test {pkg} -run {}", shq(&names[0])));
        } else {
            cmds.push(format!(
                "go test {pkg} -run {}",
                shq(&format!("^({})$", names.join("|")))
            ));
        }
    }
    Some(cmds.join(" && "))
}

fn build_test_command(root: &Path, tests: &[TestTarget]) -> Option<String> {
    let _ = root;
    let mut by_lang: HashMap<&'static str, Vec<TestTarget>> = HashMap::new();
    for t in tests {
        let ext = t.file.rsplit('.').next().unwrap_or("");
        let lang = match ext {
            "rs" => "rust",
            "py" => "python",
            "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" => "javascript",
            "go" => "go",
            _ => continue,
        };
        by_lang.entry(lang).or_default().push(t.clone());
    }
    if by_lang.is_empty() {
        return None;
    }
    let mut cmds = Vec::new();
    for (lang, ts) in by_lang {
        let cmd = match lang {
            "rust" => rust_test_command(root, &ts)?,
            "python" => python_test_command(root, &ts)?,
            "javascript" => js_test_command(&ts)?,
            "go" => go_test_command(&ts)?,
            _ => return None,
        };
        if !cmd.is_empty() {
            cmds.push(cmd);
        }
    }
    if cmds.is_empty() {
        None
    } else {
        Some(cmds.join(" && "))
    }
}

fn tokenize_task(task: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in task.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            cur.push(ch.to_ascii_lowercase());
        } else {
            if cur.len() >= 3 && !out.contains(&cur) {
                out.push(std::mem::take(&mut cur));
            }
            cur.clear();
        }
    }
    if cur.len() >= 3 && !out.contains(&cur) {
        out.push(cur);
    }
    // camelCase parts from raw task too.
    for piece in task.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        if piece.len() >= 4 {
            let mut part = String::new();
            for ch in piece.chars() {
                if ch.is_uppercase() && !part.is_empty() {
                    let p = part.to_ascii_lowercase();
                    if p.len() >= 3 && !out.contains(&p) {
                        out.push(p);
                    }
                    part.clear();
                }
                part.push(ch);
            }
            let p = part.to_ascii_lowercase();
            if p.len() >= 3 && !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

fn sig_line(s: &Symbol) -> String {
    let sig = if s.signature.trim().is_empty() {
        format!("{} {}", s.kind, s.name)
    } else {
        s.signature.trim().to_string()
    };
    let cont = if s.container.trim().is_empty() {
        String::new()
    } else {
        format!(" in {}", s.container)
    };
    format!(
        "- `{}`{cont} — {}:{}",
        super::clip_line(&sig, 180),
        s.file,
        s.start_line
    )
}

/// Estimate dependents for a task/goal text using the Code Map (used by the
/// Orchestrator plan so "small effort" is checked against real callers).
pub fn estimate_blast_radius(map: &CodeMap, text: &str) -> Option<(usize, usize)> {
    let terms = tokenize_task(text);
    if terms.is_empty() {
        return None;
    }
    let mut scored: Vec<(&Symbol, i64)> = map
        .symbols
        .iter()
        .filter(|s| !s.is_test)
        .filter_map(|s| {
            let mut sc = 0i64;
            for t in &terms {
                if s.name.to_ascii_lowercase() == *t {
                    sc += 50;
                } else if s.name.to_ascii_lowercase().contains(t) {
                    sc += 25;
                } else if s.file.to_ascii_lowercase().contains(t) {
                    sc += 12;
                }
            }
            (sc > 0).then_some((s, sc))
        })
        .collect();
    scored.sort_by_key(|a| std::cmp::Reverse(a.1));
    if scored.is_empty() {
        return None;
    }
    let ids: HashSet<String> = scored
        .into_iter()
        .take(4)
        .map(|(s, _)| s.id.clone())
        .collect();
    let callers = bfs_callers(map, &ids, 2);
    let mut files: HashSet<String> = HashSet::new();
    for c in &callers {
        if let Some(f) = c["file"].as_str() {
            files.insert(f.to_string());
        }
    }
    Some((callers.len(), files.len()))
}

pub fn context_pack(map: &CodeMap, task_text: &str, max_tokens: usize) -> String {
    let terms = tokenize_task(task_text);
    if map.symbols.is_empty() || terms.is_empty() {
        return String::new();
    }
    let mut scored: Vec<(&Symbol, i64)> = map
        .symbols
        .iter()
        .filter(|s| !s.is_test)
        .filter_map(|s| {
            let mut sc = 0i64;
            let ql = format!(
                "{} {} {} {} {}",
                s.name, s.file, s.container, s.signature, s.doc
            )
            .to_ascii_lowercase();
            for t in &terms {
                if s.name.to_ascii_lowercase() == *t {
                    sc += 60;
                } else if s.name.to_ascii_lowercase().contains(t) {
                    sc += 35;
                } else if s.file.to_ascii_lowercase().contains(t) {
                    sc += 20;
                } else if ql.contains(t) {
                    sc += 8;
                }
            }
            (sc > 0).then_some((s, sc))
        })
        .collect();
    scored.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.file.cmp(&b.0.file))
            .then_with(|| a.0.start_line.cmp(&b.0.start_line))
    });
    scored.truncate(12);
    if scored.is_empty() {
        return String::new();
    }
    let budget = max_tokens.max(200) * 4;
    let mut out = String::new();
    out.push_str(&format!(
        "## Code Map context (local graph; {} symbols, {:.0}% verified edges — read source on demand when editing)\n",
        map.symbols.len(),
        map.meta.verified_share * 100.0
    ));
    let push = |line: &str, out: &mut String| -> bool {
        if out.chars().count() + line.chars().count() + 1 > budget {
            return false;
        }
        out.push_str(line);
        out.push('\n');
        true
    };
    push("Symbols named or implied by this task:", &mut out);
    let mut selected = Vec::new();
    for (s, _) in &scored {
        if push(&sig_line(s), &mut out) {
            selected.push(*s);
        } else {
            break;
        }
    }
    // One-hop callers.
    let ids: HashSet<String> = selected.iter().map(|s| s.id.clone()).collect();
    let others = bfs_callers(map, &ids, 1);
    if !others.is_empty() && push("Callers (1 hop):", &mut out) {
        for c in others.into_iter().take(12) {
            let symbol = c["symbol"].as_str().unwrap_or("");
            let kind = c["kind"].as_str().unwrap_or("references");
            let file = c["file"].as_str().unwrap_or("");
            let line = c["line"].as_u64().unwrap_or(0);
            let verified = c["verified"].as_bool().unwrap_or(false);
            let line_txt = format!(
                "- `{}` — {}:{} ({}{})",
                symbol,
                file,
                line,
                kind,
                if verified { ", verified" } else { "" }
            );
            if !push(&line_txt, &mut out) {
                break;
            }
        }
    }
    // Covering tests for selected symbols.
    let target_ids: Vec<String> = selected.iter().map(|s| s.id.clone()).collect();
    let root = Path::new(&map.meta.root);
    let tests = tests_for_targets(map, root, &target_ids, &[]);
    if !tests.tests.is_empty()
        && push(
            "Covering tests (selected by the map; full suite still gates final merge):",
            &mut out,
        )
    {
        for t in tests.tests.iter().take(8) {
            let line_txt = format!(
                "- `{}` — {}:{} (in {})",
                t.name,
                t.file,
                t.line,
                if t.container.is_empty() {
                    ""
                } else {
                    &t.container
                }
            );
            if !push(&line_txt, &mut out) {
                break;
            }
        }
        if let Some(cmd) = &tests.command {
            let _ = push(
                &format!("Filtered test command: `{}`", super::clip_line(cmd, 300)),
                &mut out,
            );
        }
    }
    if out.chars().count() + 40 > budget {
        let cut: String = out.chars().take(budget.saturating_sub(20)).collect();
        return format!("{cut}\n…(context pack truncated)\n");
    }
    out.push('\n');
    out
}
