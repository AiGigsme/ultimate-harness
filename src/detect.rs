//! Deterministic project understanding: language/stack detection, entrypoints,
//! structure, key-file symbol outlines, git state, and verification commands.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;

use crate::VERSION;
use crate::config::HarnessPaths;
use crate::util::{
    canonical_dir, is_ignored_dir, is_source_ext, language_for_ext, run_git, source_language,
    truncate_chars, utc_now_iso, write_atomic,
};

pub const SNAPSHOT_START: &str = "<!-- uh:snapshot:start -->";
pub const SNAPSHOT_END: &str = "<!-- uh:snapshot:end -->";
pub const MAX_FILES_SCAN: usize = 30_000;
pub const MAX_WALK_DEPTH: usize = 14;

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct GitInfo {
    pub branch: String,
    pub head: String,
    pub dirty_files: usize,
    pub last_commit: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct LanguageStat {
    pub language: String,
    pub files: usize,
    pub bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct StackInfo {
    pub kind: String,
    pub name: String,
    pub manifest: String,
    pub build: Option<String>,
    pub test: Option<String>,
    pub lint: Option<String>,
    pub format: Option<String>,
    pub run: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct DirSummary {
    pub path: String,
    pub files: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Symbol {
    pub kind: String,
    pub name: String,
    pub line: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct KeyFile {
    pub path: String,
    pub lines: usize,
    pub language: String,
    pub symbols: Vec<Symbol>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct ProjectInfo {
    pub name: String,
    pub root: String,
    pub harness_version: String,
    pub generated_at: String,
    pub languages: Vec<LanguageStat>,
    pub stacks: Vec<StackInfo>,
    pub primary_stack: Option<String>,
    pub manifests: Vec<String>,
    pub entrypoints: Vec<String>,
    pub structure: Vec<DirSummary>,
    pub key_files: Vec<KeyFile>,
    pub readme_title: Option<String>,
    pub readme_summary: Option<String>,
    pub git: Option<GitInfo>,
    pub instructions: Vec<String>,
    pub tests_detected: bool,
    pub test_files: usize,
    pub file_count: usize,
    pub source_files: usize,
    pub total_bytes: u64,
    pub notes: Vec<String>,
}

impl ProjectInfo {
    pub fn primary(&self) -> Option<&StackInfo> {
        let kind = self.primary_stack.as_deref()?;
        self.stacks.iter().find(|s| s.kind == kind)
    }

    /// Summary of the project's `DESIGN.md`, if present at the project root.
    ///
    /// Reads `DESIGN.md` via `std::fs`, extracts the first 5 paragraphs or
    /// `#` heading lines (in document order), and joins them with `\n`.
    /// Returns an empty string when the file is absent or unreadable.
    pub fn design_md_summary(&self) -> String {
        let path = Path::new(&self.root).join("DESIGN.md");
        let content = match fs::read_to_string(&path) {
            Ok(c) => c,
            Err(_) => return String::new(),
        };
        let mut items: Vec<String> = Vec::new();
        let mut current: Vec<String> = Vec::new();
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                if !current.is_empty() {
                    items.push(current.join("\n"));
                    current.clear();
                }
                continue;
            }
            if trimmed.starts_with('#') {
                if !current.is_empty() {
                    items.push(current.join("\n"));
                    current.clear();
                }
                items.push(trimmed.to_string());
                continue;
            }
            current.push(trimmed.to_string());
        }
        if !current.is_empty() {
            items.push(current.join("\n"));
        }
        items.truncate(5);
        items.join("\n")
    }
}

#[derive(Clone, Debug)]
struct FileEntry {
    rel: String,
    size: u64,
}

fn walk_dir(root: &Path, dir: &Path, depth: usize, out: &mut Vec<FileEntry>) {
    if depth > MAX_WALK_DEPTH || out.len() >= MAX_FILES_SCAN {
        return;
    }
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return,
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if out.len() >= MAX_FILES_SCAN {
            break;
        }
        let ft = match entry.file_type() {
            Ok(t) => t,
            Err(_) => continue,
        };
        let name = entry.file_name().to_string_lossy().to_string();
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            if is_ignored_dir(&name) {
                continue;
            }
            walk_dir(root, &entry.path(), depth + 1, out);
        } else if ft.is_file() {
            if name == ".DS_Store" {
                continue;
            }
            let path = entry.path();
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push(FileEntry { rel, size });
        }
    }
}

fn walk_files(root: &Path) -> Vec<FileEntry> {
    let mut out = Vec::new();
    walk_dir(root, root, 0, &mut out);
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    out
}

fn read_text(path: &Path) -> String {
    fs::read(path)
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_default()
}

fn toml_section_value(text: &str, section: &str, key: &str) -> Option<String> {
    let mut current = String::new();
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            current = t.trim_matches(['[', ']']).trim().to_string();
            continue;
        }
        if current != section {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            if k.trim() == key {
                let v = v.trim().trim_matches('"').trim_matches('\'');
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

fn toml_has_section(text: &str, section: &str) -> bool {
    text.lines().any(|l| l.trim() == format!("[{section}]"))
}

fn parse_make_targets(text: &str) -> HashSet<String> {
    let mut targets = HashSet::new();
    for line in text.lines() {
        if line.starts_with('\t') {
            continue;
        }
        if let Some(i) = line.find(':') {
            if line[i..].starts_with(":=") {
                continue;
            }
            let target = line[..i].trim();
            if !target.is_empty()
                && !target.contains(' ')
                && !target.contains('$')
                && !target.starts_with('.')
            {
                targets.insert(target.to_string());
            }
        }
    }
    targets
}

fn node_script(pm: &str, script: &str) -> String {
    match pm {
        "yarn" => format!("yarn {script}"),
        "pnpm" => format!("pnpm run {script}"),
        "bun" => format!("bun run {script}"),
        _ => format!("npm run {script}"),
    }
}

fn detect_stacks(root: &Path, set: &HashSet<String>, test_signal: bool) -> Vec<StackInfo> {
    let mut stacks: Vec<StackInfo> = Vec::new();

    // Rust / Cargo
    if set.contains("Cargo.toml") {
        let text = read_text(&root.join("Cargo.toml"));
        let pkg = toml_section_value(&text, "package", "name");
        let is_ws = toml_has_section(&text, "workspace") && !toml_has_section(&text, "package");
        let suffix = if is_ws { " --workspace" } else { "" };
        let has_bin = set.contains("src/main.rs") || text.lines().any(|l| l.trim() == "[[bin]]");
        stacks.push(StackInfo {
            kind: "rust".into(),
            name: pkg.unwrap_or_else(|| {
                if is_ws {
                    "Rust workspace".into()
                } else {
                    "Rust crate".into()
                }
            }),
            manifest: "Cargo.toml".into(),
            build: Some(format!("cargo build{suffix}")),
            test: Some(format!("cargo test{suffix}")),
            lint: Some(format!("cargo clippy --all-targets{suffix} -- -D warnings")),
            format: Some("cargo fmt --check".into()),
            run: if has_bin && !is_ws {
                Some("cargo run".into())
            } else {
                None
            },
        });
    }

    // Node / package.json
    if set.contains("package.json") {
        if let Ok(v) =
            serde_json::from_str::<serde_json::Value>(&read_text(&root.join("package.json")))
        {
            let pm = if set.contains("pnpm-lock.yaml") {
                "pnpm"
            } else if set.contains("yarn.lock") {
                "yarn"
            } else if set.contains("bun.lock") || set.contains("bun.lockb") {
                "bun"
            } else {
                "npm"
            };
            let scripts = v.get("scripts").and_then(|s| s.as_object());
            let script = |name: &str| -> Option<String> {
                scripts
                    .and_then(|m| m.get(name))
                    .and_then(|s| s.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(|_| node_script(pm, name))
            };
            let test = script("test").filter(|_| {
                let raw = scripts
                    .and_then(|m| m.get("test"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("");
                !raw.to_ascii_lowercase().contains("no test specified")
            });
            let name = v
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or("node package")
                .to_string();
            stacks.push(StackInfo {
                kind: "node".into(),
                name,
                manifest: "package.json".into(),
                build: script("build"),
                test,
                lint: script("lint"),
                format: script("format"),
                run: script("dev").or_else(|| script("start")),
            });
        }
    }

    // Python
    let py_manifest = [
        "pyproject.toml",
        "requirements.txt",
        "setup.py",
        "setup.cfg",
        "requirements-dev.txt",
        "dev-requirements.txt",
        "requirements-test.txt",
        "test-requirements.txt",
    ]
    .iter()
    .find(|m| set.contains(**m))
    .map(|s| s.to_string());
    let has_py = set.iter().any(|f| f.ends_with(".py"));
    if let Some(manifest) = py_manifest.or_else(|| has_py.then(|| "*.py".to_string())) {
        let mut py_blob = String::new();
        for m in [
            "pyproject.toml",
            "requirements.txt",
            "setup.py",
            "setup.cfg",
            "pytest.ini",
            "tox.ini",
            "requirements-dev.txt",
            "dev-requirements.txt",
            "requirements-test.txt",
            "test-requirements.txt",
        ] {
            if set.contains(m) {
                py_blob.push_str(&read_text(&root.join(m)));
                py_blob.push('\n');
            }
        }
        let lower = py_blob.to_ascii_lowercase();
        let use_pytest = set.contains("pytest.ini")
            || set.contains("conftest.py")
            || lower.contains("pytest")
            || (test_signal && set.contains("tests"));
        let test_cmd = if test_signal {
            if use_pytest {
                Some("python3 -m pytest -q".to_string())
            } else {
                // Plain `discover` from the root misses a tests/ folder that has
                // no __init__.py (exit 5, "NO TESTS RAN").
                if set.contains("tests") || set.iter().any(|f| f.starts_with("tests/")) {
                    Some("python3 -m unittest discover -s tests -v".to_string())
                } else {
                    Some("python3 -m unittest discover -v".to_string())
                }
            }
        } else {
            None
        };
        let use_ruff = set.contains("ruff.toml")
            || set.contains(".ruff.toml")
            || lower.contains("[tool.ruff]")
            || lower.contains("\nruff");
        let use_black = lower.contains("[tool.black]") || lower.contains("\nblack");
        let name = toml_section_value(&py_blob, "project", "name")
            .or_else(|| toml_section_value(&py_blob, "tool.poetry", "name"))
            .unwrap_or_else(|| "python project".into());
        let run = if set.contains("main.py") {
            Some("python3 main.py".into())
        } else if set.contains("app.py") {
            Some("python3 app.py".into())
        } else {
            None
        };
        stacks.push(StackInfo {
            kind: "python".into(),
            name,
            manifest,
            build: Some("python3 -m compileall -q .".into()),
            test: test_cmd,
            lint: if use_ruff {
                Some("ruff check .".into())
            } else {
                None
            },
            format: if use_ruff {
                Some("ruff format --check .".into())
            } else if use_black {
                Some("black --check .".into())
            } else {
                None
            },
            run,
        });
    }

    // Go
    if set.contains("go.mod") {
        let text = read_text(&root.join("go.mod"));
        let module = text
            .lines()
            .find_map(|l| {
                l.trim()
                    .strip_prefix("module ")
                    .map(|s| s.trim().to_string())
            })
            .unwrap_or_else(|| "go module".into());
        stacks.push(StackInfo {
            kind: "go".into(),
            name: module,
            manifest: "go.mod".into(),
            build: Some("go build ./...".into()),
            test: Some("go test ./...".into()),
            lint: Some("go vet ./...".into()),
            format: Some("gofmt -l .".into()),
            run: Some("go run .".into()),
        });
    }

    // CMake
    if set.contains("CMakeLists.txt") {
        let text = read_text(&root.join("CMakeLists.txt"));
        let has_tests = text.contains("enable_testing") || text.contains("add_test") || test_signal;
        stacks.push(StackInfo {
            kind: "cmake".into(),
            name: root
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("cmake project")
                .into(),
            manifest: "CMakeLists.txt".into(),
            build: Some("cmake -S . -B build && cmake --build build".into()),
            test: has_tests.then(|| "ctest --test-dir build --output-on-failure".into()),
            lint: None,
            format: None,
            run: None,
        });
    }

    // Maven / Gradle
    if set.contains("pom.xml") {
        stacks.push(StackInfo {
            kind: "maven".into(),
            name: root
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("maven project")
                .into(),
            manifest: "pom.xml".into(),
            build: Some("mvn -q -DskipTests package".into()),
            test: Some("mvn test".into()),
            lint: None,
            format: None,
            run: None,
        });
    }
    if set.contains("build.gradle") || set.contains("build.gradle.kts") {
        let g = if set.contains("gradlew") {
            "./gradlew"
        } else {
            "gradle"
        };
        stacks.push(StackInfo {
            kind: "gradle".into(),
            name: root
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("gradle project")
                .into(),
            manifest: if set.contains("build.gradle.kts") {
                "build.gradle.kts".into()
            } else {
                "build.gradle".into()
            },
            build: Some(format!("{g} build")),
            test: Some(format!("{g} test")),
            lint: None,
            format: None,
            run: None,
        });
    }

    // .NET
    let dotnet_manifest = set
        .iter()
        .find(|f| f.ends_with(".sln") || f.ends_with(".csproj"))
        .cloned();
    if let Some(manifest) = dotnet_manifest {
        stacks.push(StackInfo {
            kind: "dotnet".into(),
            name: root
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("dotnet project")
                .into(),
            manifest,
            build: Some("dotnet build".into()),
            test: Some("dotnet test".into()),
            lint: None,
            format: None,
            run: None,
        });
    }

    // Zig
    if set.contains("build.zig") {
        stacks.push(StackInfo {
            kind: "zig".into(),
            name: root
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("zig project")
                .into(),
            manifest: "build.zig".into(),
            build: Some("zig build".into()),
            test: Some("zig build test".into()),
            lint: None,
            format: Some("zig fmt --check .".into()),
            run: None,
        });
    }

    // Makefile fallback for projects without a richer manifest.
    if stacks.is_empty() && set.contains("Makefile") {
        let text = read_text(&root.join("Makefile"));
        let targets = parse_make_targets(&text);
        let opt = |name: &str, cmd: String| targets.contains(name).then_some(cmd);
        stacks.push(StackInfo {
            kind: "make".into(),
            name: root
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("make project")
                .into(),
            manifest: "Makefile".into(),
            build: Some(if targets.contains("build") {
                "make build".into()
            } else {
                "make".into()
            }),
            test: opt("test", "make test".into()),
            lint: opt("lint", "make lint".into()).or_else(|| opt("check", "make check".into())),
            format: opt("fmt", "make fmt".into()).or_else(|| opt("format", "make format".into())),
            run: opt("run", "make run".into()),
        });
    }

    stacks
}

fn extract_symbols(text: &str, ext: &str, limit: usize) -> Vec<Symbol> {
    let mut out: Vec<Symbol> = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        if out.len() >= limit {
            break;
        }
        let line = raw.trim();
        if line.is_empty()
            || line.starts_with("//")
            || line.starts_with('#')
            || line.starts_with('*')
            || line.starts_with("/*")
        {
            continue;
        }
        let mut found: Option<(&str, String)> = None;
        match ext {
            "rs" => {
                let mut rest = line;
                loop {
                    let before = rest;
                    for p in [
                        "pub(crate) ",
                        "pub(super) ",
                        "pub ",
                        "default ",
                        "async ",
                        "unsafe ",
                        "const ",
                        "extern \"C\" ",
                        "extern ",
                    ] {
                        if let Some(r) = rest.strip_prefix(p) {
                            rest = r;
                        }
                    }
                    if rest == before {
                        break;
                    }
                }
                for (kw, kind) in [
                    ("fn ", "fn"),
                    ("struct ", "struct"),
                    ("enum ", "enum"),
                    ("trait ", "trait"),
                    ("impl ", "impl"),
                    ("mod ", "mod"),
                ] {
                    if let Some(after) = rest.strip_prefix(kw) {
                        let after = if kind == "impl" && after.starts_with('<') {
                            match after.find('>') {
                                Some(i) => after[i + 1..].trim_start(),
                                None => after,
                            }
                        } else {
                            after
                        };
                        let name = if kind == "impl" {
                            let head = after.split(['{', '<']).next().unwrap_or("");
                            head.split(" where ").next().unwrap_or("").trim()
                        } else {
                            after
                                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                                .next()
                                .unwrap_or("")
                        };
                        if !name.is_empty() && name.len() <= 60 {
                            found = Some((kind, name.trim().to_string()));
                        }
                        break;
                    }
                }
            }
            "py" | "pyi" => {
                let rest = line.strip_prefix("async ").unwrap_or(line);
                if let Some(after) = rest.strip_prefix("def ") {
                    if let Some(name) = after.split('(').next() {
                        if !name.is_empty() {
                            found = Some(("def", name.trim().to_string()));
                        }
                    }
                } else if let Some(after) = rest.strip_prefix("class ") {
                    if let Some(name) = after.split(['(', ':']).next() {
                        if !name.is_empty() {
                            found = Some(("class", name.trim().to_string()));
                        }
                    }
                }
            }
            "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "mts" | "cts" => {
                let mut rest = line;
                loop {
                    let before = rest;
                    for p in [
                        "export default ",
                        "export ",
                        "default ",
                        "declare ",
                        "abstract ",
                        "async ",
                    ] {
                        if let Some(r) = rest.strip_prefix(p) {
                            rest = r;
                        }
                    }
                    if rest == before {
                        break;
                    }
                }
                if let Some(after) = rest.strip_prefix("function ") {
                    let name = after
                        .trim_start_matches('*')
                        .split('(')
                        .next()
                        .unwrap_or("");
                    if !name.is_empty() {
                        found = Some(("function", name.trim().to_string()));
                    }
                } else if let Some(after) = rest.strip_prefix("class ") {
                    let name = after.split([' ', '{', '<']).next().unwrap_or("");
                    if !name.is_empty() {
                        found = Some(("class", name.trim().to_string()));
                    }
                } else if let Some(after) = rest.strip_prefix("interface ") {
                    let name = after.split([' ', '{', '<']).next().unwrap_or("");
                    if !name.is_empty() {
                        found = Some(("interface", name.trim().to_string()));
                    }
                } else if let Some(after) = rest.strip_prefix("type ") {
                    let name = after.split([' ', '=', '<']).next().unwrap_or("");
                    if !name.is_empty() {
                        found = Some(("type", name.trim().to_string()));
                    }
                } else if let Some(after) = rest.strip_prefix("enum ") {
                    let name = after.split([' ', '{']).next().unwrap_or("");
                    if !name.is_empty() {
                        found = Some(("enum", name.trim().to_string()));
                    }
                }
            }
            "go" => {
                if let Some(after) = line.strip_prefix("func ") {
                    let after = if after.starts_with('(') {
                        match after.find(')') {
                            Some(i) => after[i + 1..].trim_start(),
                            None => after,
                        }
                    } else {
                        after
                    };
                    let name = after.split('(').next().unwrap_or("");
                    if !name.is_empty() {
                        found = Some(("func", name.trim().to_string()));
                    }
                } else if let Some(after) = line.strip_prefix("type ") {
                    let name = after.split([' ', '[']).next().unwrap_or("");
                    if !name.is_empty() {
                        found = Some(("type", name.trim().to_string()));
                    }
                }
            }
            _ => {}
        }
        if let Some((kind, name)) = found {
            if name
                .chars()
                .next()
                .map(|c| c.is_ascii_alphabetic() || c == '_')
                .unwrap_or(false)
            {
                out.push(Symbol {
                    kind: kind.to_string(),
                    name,
                    line: idx + 1,
                });
            }
        }
    }
    out
}

fn read_readme(root: &Path, set: &HashSet<String>) -> (Option<String>, Option<String>) {
    let file = ["README.md", "README.MD", "README", "readme.md"]
        .iter()
        .find(|f| set.contains(**f))
        .map(|f| root.join(f));
    let Some(path) = file else {
        return (None, None);
    };
    let text = read_text(&path);
    let mut title = None;
    let mut summary = None;
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("```") {
            continue;
        }
        if title.is_none() && t.starts_with('#') {
            title = Some(t.trim_start_matches('#').trim().to_string());
            continue;
        }
        if t.starts_with('#')
            || t.starts_with('[')
            || t.starts_with('<')
            || t.starts_with('!')
            || t.starts_with('|')
            || t.starts_with('-')
        {
            continue;
        }
        summary = Some(truncate_chars(t, 220).replace('\n', " "));
        break;
    }
    (title, summary)
}

fn git_info(root: &Path) -> Option<GitInfo> {
    let inside = run_git(root, &["rev-parse", "--is-inside-work-tree"])?;
    if inside.trim() != "true" {
        return None;
    }
    let mut branch = run_git(root, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    if branch == "HEAD" || branch.is_empty() {
        branch = run_git(root, &["symbolic-ref", "--short", "HEAD"])
            .unwrap_or_else(|| "detached".into());
    }
    let head = run_git(root, &["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "none".into());
    let last_commit = run_git(root, &["log", "-1", "--format=%s"]).unwrap_or_default();
    let status = run_git(root, &["status", "--porcelain=v1", "--branch"]).unwrap_or_default();
    let dirty_files = status
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with("##"))
        .count();
    Some(GitInfo {
        branch,
        head,
        dirty_files,
        last_commit,
    })
}

pub fn scan_project(root: &Path) -> Result<ProjectInfo, String> {
    let root = canonical_dir(root)?;
    let files = walk_files(&root);
    let set: HashSet<String> = files.iter().map(|f| f.rel.clone()).collect();

    let mut lang_map: BTreeMap<String, (usize, u64)> = BTreeMap::new();
    let mut source_files = 0usize;
    let mut total_bytes = 0u64;
    let mut top_dirs: HashMap<String, usize> = HashMap::new();
    let mut root_files = 0usize;
    let mut test_files = 0usize;

    for f in &files {
        total_bytes += f.size;
        if let Some((top, _)) = f.rel.split_once('/') {
            *top_dirs.entry(top.to_string()).or_insert(0) += 1;
        } else {
            root_files += 1;
        }
        let ext = Path::new(&f.rel)
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if let Some(lang) = language_for_ext(&ext) {
            let e = lang_map.entry(lang.to_string()).or_insert((0, 0));
            e.0 += 1;
            e.1 += f.size;
        }
        if is_source_ext(&ext) {
            source_files += 1;
        }
        let lower = f.rel.to_ascii_lowercase();
        let base = lower.rsplit('/').next().unwrap_or(&lower);
        let in_test_dir = lower.starts_with("tests/")
            || lower.contains("/tests/")
            || lower.starts_with("test/")
            || lower.contains("/test/")
            || lower.starts_with("spec/")
            || lower.ends_with("_test.go")
            || lower.ends_with("_test.py")
            || lower.ends_with("_test.rs")
            || (base.starts_with("test_") && base.ends_with(".py"))
            || base.contains(".test.")
            || base.contains(".spec.");
        if in_test_dir && (is_source_ext(&ext) || lower.ends_with(".py")) {
            test_files += 1;
        }
    }
    let tests_detected = test_files > 0;

    let mut languages: Vec<LanguageStat> = lang_map
        .into_iter()
        .map(|(language, (files, bytes))| LanguageStat {
            language,
            files,
            bytes,
        })
        .collect();
    languages.sort_by(|a, b| b.files.cmp(&a.files).then(a.language.cmp(&b.language)));

    let stacks = detect_stacks(&root, &set, tests_detected);
    let primary_stack = stacks.first().map(|s| s.kind.clone());
    let manifests = stacks.iter().map(|s| s.manifest.clone()).collect();

    let mut entrypoints = Vec::new();
    let candidates = [
        "src/main.rs",
        "src/lib.rs",
        "main.rs",
        "lib.rs",
        "main.py",
        "app.py",
        "__main__.py",
        "src/main.py",
        "src/__main__.py",
        "index.js",
        "index.ts",
        "src/index.js",
        "src/index.ts",
        "src/main.ts",
        "server.js",
        "server.ts",
        "app.js",
        "main.go",
        "cmd/main.go",
    ];
    for c in candidates {
        if set.contains(c) && !entrypoints.contains(&c.to_string()) {
            entrypoints.push(c.to_string());
        }
    }
    for f in &files {
        if f.rel.ends_with("/main.go") && !entrypoints.contains(&f.rel) {
            entrypoints.push(f.rel.clone());
        }
    }
    entrypoints.truncate(10);

    let mut structure: Vec<DirSummary> = top_dirs
        .into_iter()
        .map(|(path, files)| DirSummary {
            path: format!("{path}/"),
            files,
        })
        .collect();
    structure.sort_by(|a, b| b.files.cmp(&a.files).then(a.path.cmp(&b.path)));
    structure.truncate(12);
    if root_files > 0 {
        structure.push(DirSummary {
            path: ".".into(),
            files: root_files,
        });
    }

    // Key files: entrypoints first, then the shallowest source files with symbols.
    let entry_set: HashSet<String> = entrypoints.iter().cloned().collect();
    let mut candidates: Vec<&FileEntry> = files
        .iter()
        .filter(|f| {
            f.size <= 250_000
                && source_language(&f.rel).is_some()
                && !f.rel.starts_with("tests/")
                && !f.rel.contains("/tests/")
                && !f.rel.contains("node_modules/")
        })
        .collect();
    candidates.sort_by(|a, b| {
        let ea = entry_set.contains(&a.rel);
        let eb = entry_set.contains(&b.rel);
        eb.cmp(&ea)
            .then(a.rel.matches('/').count().cmp(&b.rel.matches('/').count()))
            .then(a.rel.cmp(&b.rel))
    });
    let mut key_files = Vec::new();
    for f in candidates.into_iter().take(30) {
        if key_files.len() >= 10 {
            break;
        }
        let ext = Path::new(&f.rel)
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        let text = read_text(&root.join(&f.rel));
        let lines = text.lines().count();
        let symbols = extract_symbols(&text, &ext, 10);
        // Prefer files that have symbols; always keep entrypoints.
        if symbols.is_empty() && !entry_set.contains(&f.rel) {
            continue;
        }
        key_files.push(KeyFile {
            path: f.rel.clone(),
            lines,
            language: source_language(&f.rel).unwrap_or("Source").to_string(),
            symbols,
        });
    }

    let (readme_title, readme_summary) = read_readme(&root, &set);
    let git = git_info(&root);

    let instructions = [
        "HARNESS.md",
        "AGENTS.md",
        "CLAUDE.md",
        ".cursorrules",
        ".github/copilot-instructions.md",
        "CONTRIBUTING.md",
    ]
    .iter()
    .filter(|f| set.contains(**f))
    .map(|s| s.to_string())
    .collect();

    let primary_name = stacks
        .iter()
        .find(|s| !s.name.is_empty() && s.kind != "make" && s.kind != "cmake")
        .map(|s| s.name.clone());
    let name = primary_name.unwrap_or_else(|| {
        root.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("project")
            .to_string()
    });

    let mut notes: Vec<String> = Vec::new();
    if stacks.is_empty() {
        notes.push("No recognized build manifest; `uh build` has nothing to run. Add a custom play in .harness/plays.json.".into());
    }
    if !tests_detected {
        notes.push("No test files detected by path (inline unit tests may still exist).".into());
    }
    if stacks.len() > 1 {
        let names: Vec<&str> = stacks.iter().map(|s| s.kind.as_str()).collect();
        notes.push(format!(
            "Multiple ecosystems detected ({}); primary is {}. Other stacks: configure a custom play.",
            names.join(", "),
            stacks[0].kind
        ));
    }
    let sensitive_names = [
        ".env",
        ".env.local",
        "id_rsa",
        "id_ed25519",
        "credentials.json",
        ".npmrc",
        ".pypirc",
    ];
    let mut sensitive: Vec<String> = Vec::new();
    for name in sensitive_names {
        if set.contains(name) || files.iter().any(|f| f.rel.ends_with(&format!("/{name}"))) {
            sensitive.push(name.to_string());
        }
    }
    for f in &files {
        let base = f.rel.rsplit('/').next().unwrap_or(&f.rel);
        if ["pem", "p12", "key"].contains(
            &Path::new(base)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or(""),
        ) && !sensitive.iter().any(|s| base.ends_with(s))
            && sensitive.len() < 6
        {
            sensitive.push(base.to_string());
        }
    }
    if !sensitive.is_empty() {
        notes.push(format!(
            "Sensitive filenames present ({}) — the scan never reads their contents.",
            sensitive.join(", ")
        ));
    }
    let large = files.iter().filter(|f| f.size > 1024 * 1024).count();
    if large > 0 {
        notes.push(format!(
            "{large} file(s) larger than 1 MiB are excluded from context and edits."
        ));
    }
    if files.len() >= MAX_FILES_SCAN {
        notes.push(format!(
            "File walk hit the {MAX_FILES_SCAN}-file cap; stats cover the first entries only."
        ));
    }

    Ok(ProjectInfo {
        name,
        root: root.to_string_lossy().to_string(),
        harness_version: VERSION.to_string(),
        generated_at: utc_now_iso(),
        languages,
        stacks,
        primary_stack,
        manifests,
        entrypoints,
        structure,
        key_files,
        readme_title,
        readme_summary,
        git,
        instructions,
        tests_detected,
        test_files,
        file_count: files.len(),
        source_files,
        total_bytes,
        notes,
    })
}

fn fmt_kb(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn stack_lines(s: &StackInfo) -> Vec<String> {
    let mut out = vec![format!("- {} — `{}` ({})", s.kind, s.name, s.manifest)];
    let mut add = |label: &str, value: &Option<String>| {
        if let Some(v) = value {
            out.push(format!("  - {label}: `{v}`"));
        }
    };
    add("build", &s.build);
    add("test", &s.test);
    add("lint", &s.lint);
    add("format", &s.format);
    add("run", &s.run);
    out
}

/// Human-readable Markdown/terminal report. Also written to .harness/UNDERSTANDING.md.
pub fn render_report(info: &ProjectInfo) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {} — Project Understanding\n\n", info.name));
    out.push_str(&format!("- Root: `{}`\n", info.root));
    out.push_str(&format!(
        "- Generated: {} by Ultimate Harness v{}\n",
        info.generated_at, info.harness_version
    ));
    if let Some(g) = &info.git {
        out.push_str(&format!(
            "- Git: `{}` @ `{}` — {} dirty file(s){}",
            g.branch,
            g.head,
            g.dirty_files,
            if g.last_commit.is_empty() {
                String::new()
            } else {
                format!(" — last: {}", g.last_commit)
            }
        ));
        out.push('\n');
    }
    if let Some(t) = &info.readme_title {
        out.push_str(&format!("- README: {}", t));
        if let Some(s) = &info.readme_summary {
            out.push_str(&format!(" — {}", s));
        }
        out.push('\n');
    }
    out.push_str(&format!(
        "- Files: {} total, {} source, {} — {}\n",
        info.file_count,
        info.source_files,
        fmt_kb(info.total_bytes),
        if info.tests_detected {
            format!("test signal: {} test file(s)", info.test_files)
        } else {
            "no test files detected".to_string()
        }
    ));
    out.push_str("\n## Languages\n\n");
    if info.languages.is_empty() {
        out.push_str("- (none recognized)\n");
    } else {
        for l in &info.languages {
            out.push_str(&format!(
                "- {} — {} file(s), {}\n",
                l.language,
                l.files,
                fmt_kb(l.bytes)
            ));
        }
    }
    out.push_str("\n## Build & Verification\n\n");
    if info.stacks.is_empty() {
        out.push_str("- No recognized build manifest.\n");
    } else {
        for s in &info.stacks {
            out.push_str(&stack_lines(s).join("\n"));
            out.push('\n');
        }
    }
    if let Some(p) = &info.primary_stack {
        out.push_str(&format!("\nPrimary stack: `{p}`\n"));
    }
    out.push_str("\n## Entry Points\n\n");
    if info.entrypoints.is_empty() {
        out.push_str("- (none identified)\n");
    } else {
        for e in &info.entrypoints {
            out.push_str(&format!("- `{e}`\n"));
        }
    }
    out.push_str("\n## Structure\n\n");
    for d in &info.structure {
        out.push_str(&format!("- `{}` — {} file(s)\n", d.path, d.files));
    }
    out.push_str("\n## Key Files & Symbols\n\n");
    if info.key_files.is_empty() {
        out.push_str("- (no source files parsed)\n");
    } else {
        for k in &info.key_files {
            out.push_str(&format!(
                "- `{}` — {} lines ({})",
                k.path, k.lines, k.language
            ));
            if !k.symbols.is_empty() {
                let names: Vec<String> = k
                    .symbols
                    .iter()
                    .map(|s| format!("{} {}", s.kind, s.name))
                    .collect();
                out.push_str(&format!(": {}", names.join(", ")));
            }
            out.push('\n');
        }
    }
    out.push_str("\n## Instructions Found\n\n");
    if info.instructions.is_empty() {
        out.push_str("- (none)\n");
    } else {
        out.push_str(&format!("- {}\n", info.instructions.join(", ")));
    }
    if !info.notes.is_empty() {
        out.push_str("\n## Notes\n\n");
        for n in &info.notes {
            out.push_str(&format!("- {n}\n"));
        }
    }
    let design_summary = info.design_md_summary();
    if !design_summary.is_empty() {
        out.push_str("\n## Design System\n\n");
        out.push_str(&design_summary);
        out.push('\n');
    }
    out
}

/// Compact context block for prompts.
pub fn render_context(info: &ProjectInfo) -> String {
    let mut out = String::new();
    out.push_str(&format!("Project: {} ({})\n", info.name, info.root));
    if let Some(g) = &info.git {
        out.push_str(&format!(
            "Git: {} @ {}, {} dirty file(s)\n",
            g.branch, g.head, g.dirty_files
        ));
    }
    if !info.languages.is_empty() {
        let langs: Vec<String> = info
            .languages
            .iter()
            .take(5)
            .map(|l| format!("{} ({} files)", l.language, l.files))
            .collect();
        out.push_str(&format!("Languages: {}\n", langs.join(", ")));
    }
    if info.stacks.is_empty() {
        out.push_str("Build system: unrecognized (no manifest found)\n");
    } else {
        for s in &info.stacks {
            out.push_str(&format!(
                "Stack: {} ({}), manifest {}\n",
                s.kind, s.name, s.manifest
            ));
            if let Some(c) = &s.build {
                out.push_str(&format!("  build: {c}\n"));
            }
            if let Some(c) = &s.test {
                out.push_str(&format!("  test: {c}\n"));
            }
            if let Some(c) = &s.lint {
                out.push_str(&format!("  lint: {c}\n"));
            }
            if let Some(c) = &s.run {
                out.push_str(&format!("  run: {c}\n"));
            }
        }
    }
    if !info.entrypoints.is_empty() {
        out.push_str(&format!("Entry points: {}\n", info.entrypoints.join(", ")));
    }
    if !info.structure.is_empty() {
        let dirs: Vec<String> = info
            .structure
            .iter()
            .take(8)
            .map(|d| format!("{} ({} files)", d.path, d.files))
            .collect();
        out.push_str(&format!("Structure: {}\n", dirs.join(", ")));
    }
    if !info.key_files.is_empty() {
        out.push_str("Key files:\n");
        for k in info.key_files.iter().take(8) {
            let syms: Vec<String> = k
                .symbols
                .iter()
                .take(6)
                .map(|s| format!("{} {}", s.kind, s.name))
                .collect();
            if syms.is_empty() {
                out.push_str(&format!("  - {} ({} lines)\n", k.path, k.lines));
            } else {
                out.push_str(&format!(
                    "  - {} ({} lines): {}\n",
                    k.path,
                    k.lines,
                    syms.join(", ")
                ));
            }
        }
    }
    out.push_str(&format!(
        "Tests: {}\n",
        if info.tests_detected {
            format!("detected ({} test files)", info.test_files)
        } else {
            "no test files detected by path".to_string()
        }
    ));
    if let Some(t) = &info.readme_title {
        out.push_str(&format!("README: {t}"));
        if let Some(s) = &info.readme_summary {
            out.push_str(&format!(" — {s}"));
        }
        out.push('\n');
    }
    if !info.notes.is_empty() {
        out.push_str("Notes:\n");
        for n in &info.notes {
            out.push_str(&format!("- {n}\n"));
        }
    }
    let design_summary = info.design_md_summary();
    if !design_summary.is_empty() {
        out.push_str("\n## Design System\n\n");
        out.push_str(&design_summary);
        out.push('\n');
    }
    out.trim_end().to_string()
}

pub fn rules_snapshot(info: &ProjectInfo) -> String {
    let ctx = render_context(info);
    let mut out = String::new();
    out.push_str(&format!(
        "> Auto-managed snapshot — refreshed {} by `uh understand`. Keep your own rules outside this block.\n\n",
        info.generated_at
    ));
    out.push_str(&ctx);
    out.push('\n');
    out
}

pub fn update_rules_snapshot(paths: &HarnessPaths, info: &ProjectInfo) -> Result<bool, String> {
    let text = match fs::read_to_string(&paths.rules) {
        Ok(t) => t,
        Err(_) => return Ok(false),
    };
    let Some(start) = text.find(SNAPSHOT_START) else {
        return Ok(false);
    };
    let Some(rel_end) = text[start..].find(SNAPSHOT_END) else {
        return Ok(false);
    };
    let end = start + rel_end + SNAPSHOT_END.len();
    let mut updated = String::new();
    updated.push_str(&text[..start]);
    updated.push_str(SNAPSHOT_START);
    updated.push('\n');
    updated.push_str(&rules_snapshot(info));
    updated.push_str(SNAPSHOT_END);
    updated.push_str(&text[end..]);
    // Preserve exact bytes if nothing changed (avoid dirtying files on repeated runs).
    if updated != text {
        write_atomic(&paths.rules, updated.as_bytes())?;
    }
    Ok(true)
}

/// Write the understanding JSON + Markdown report and refresh the managed
/// snapshot block in HARNESS.md if present.
pub fn write_understanding(paths: &HarnessPaths, info: &ProjectInfo) -> Result<(), String> {
    fs::create_dir_all(&paths.state)
        .map_err(|e| format!("create {}: {e}", paths.state.display()))?;
    let json = serde_json::to_string_pretty(info).map_err(|e| e.to_string())?;
    write_atomic(&paths.understanding_json, format!("{json}\n").as_bytes())?;
    write_atomic(&paths.understanding_md, render_report(info).as_bytes())?;
    let _ = update_rules_snapshot(paths, info);
    Ok(())
}

pub fn load_project_state(paths: &HarnessPaths) -> Option<ProjectInfo> {
    let text = fs::read_to_string(&paths.understanding_json).ok()?;
    serde_json::from_str::<ProjectInfo>(&text).ok()
}

pub fn refresh_and_save(paths: &HarnessPaths) -> Result<ProjectInfo, String> {
    let info = scan_project(&paths.root)?;
    write_understanding(paths, &info)?;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    #[test]
    fn detects_rust_project_and_symbols() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(
            &root,
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        );
        write(
            &root,
            "src/main.rs",
            "pub struct App { x: i32 }\npub async fn main() {\n    println!(\"hi\");\n}\n",
        );
        write(
            &root,
            "src/lib.rs",
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
        );
        write(&root, "tests/it.rs", "#[test]\nfn works() {}\n");
        write(&root, "README.md", "# Demo App\n\nA tiny demo.\n");
        let info = scan_project(&root).unwrap();
        assert_eq!(info.name, "demo");
        assert_eq!(info.primary_stack.as_deref(), Some("rust"));
        let rust = info.primary().unwrap();
        assert_eq!(rust.build.as_deref(), Some("cargo build"));
        assert_eq!(rust.test.as_deref(), Some("cargo test"));
        assert!(info.entrypoints.iter().any(|e| e == "src/main.rs"));
        assert!(info.tests_detected);
        assert_eq!(info.test_files, 1);
        assert_eq!(info.readme_title.as_deref(), Some("Demo App"));
        let main = info
            .key_files
            .iter()
            .find(|k| k.path == "src/main.rs")
            .unwrap();
        assert!(
            main.symbols
                .iter()
                .any(|s| s.kind == "fn" && s.name == "main")
        );
        assert!(
            main.symbols
                .iter()
                .any(|s| s.kind == "struct" && s.name == "App")
        );
        let report = render_report(&info);
        assert!(report.contains("cargo build"));
        assert!(report.contains("src/main.rs"));
    }

    #[test]
    fn detects_node_scripts_and_package_manager() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(
            &root,
            "package.json",
            r#"{"name":"web","scripts":{"build":"vite build","test":"vitest run","lint":"eslint .","dev":"vite"}}"#,
        );
        write(&root, "pnpm-lock.yaml", "lockfileVersion: 9\n");
        write(
            &root,
            "src/index.ts",
            "export function start(): void {}\nclass App {}\n",
        );
        let info = scan_project(&root).unwrap();
        let node = info.primary().unwrap();
        assert_eq!(node.build.as_deref(), Some("pnpm run build"));
        assert_eq!(node.test.as_deref(), Some("pnpm run test"));
        assert_eq!(node.lint.as_deref(), Some("pnpm run lint"));
        assert_eq!(node.run.as_deref(), Some("pnpm run dev"));
        let key = info
            .key_files
            .iter()
            .find(|k| k.path == "src/index.ts")
            .unwrap();
        assert!(key.symbols.iter().any(|s| s.name == "start"));
        assert!(
            key.symbols
                .iter()
                .any(|s| s.kind == "class" && s.name == "App")
        );
    }

    #[test]
    fn detects_python_and_make_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(
            &root,
            "pyproject.toml",
            "[project]\nname = \"pydemo\"\n[tool.pytest.ini_options]\n[tool.ruff]\n",
        );
        write(&root, "main.py", "def hello():\n    return 1\n");
        write(
            &root,
            "tests/test_main.py",
            "def test_hello():\n    assert True\n",
        );
        let info = scan_project(&root).unwrap();
        let py = info.primary().unwrap();
        assert_eq!(py.kind, "python");
        assert_eq!(py.test.as_deref(), Some("python3 -m pytest -q"));
        assert_eq!(py.lint.as_deref(), Some("ruff check ."));
        let _ = std::fs::remove_dir_all(root.join("tests"));
        let _ = std::fs::remove_file(root.join("pyproject.toml"));
        let _ = std::fs::remove_file(root.join("main.py"));
        write(&root, "Makefile", "build:\n\techo hi\ntest:\n\techo test\n");
        let info = scan_project(&root).unwrap();
        let make = info.primary().unwrap();
        assert_eq!(make.kind, "make");
        assert_eq!(make.build.as_deref(), Some("make build"));
        assert_eq!(make.test.as_deref(), Some("make test"));
    }

    #[test]
    fn handles_empty_project_gracefully() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let info = scan_project(&root).unwrap();
        assert_eq!(info.file_count, 0);
        assert!(info.stacks.is_empty());
        assert!(!info.tests_detected);
        assert!(
            info.notes
                .iter()
                .any(|n| n.contains("No recognized build manifest"))
        );
    }

    #[test]
    fn snapshot_updates_only_between_markers() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let paths = HarnessPaths::new(&root);
        fs::create_dir_all(&paths.dir).unwrap();
        let custom_before = "# My rules\nKeep this.\n";
        let custom_after = "\n## Custom\nNever delete me.\n";
        fs::write(
            &paths.rules,
            format!("{custom_before}{SNAPSHOT_START}\nold\n{SNAPSHOT_END}{custom_after}"),
        )
        .unwrap();
        let info = scan_project(&root).unwrap();
        assert!(update_rules_snapshot(&paths, &info).unwrap());
        let text = fs::read_to_string(&paths.rules).unwrap();
        assert!(text.starts_with(custom_before));
        assert!(text.contains("Keep this."));
        assert!(text.contains("Never delete me."));
        assert!(!text.contains("\nold\n"));
        assert!(text.contains(SNAPSHOT_START));
    }

    #[test]
    fn design_md_summary_extracts_headings_and_paragraphs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        // Absent DESIGN.md -> empty summary.
        let info = scan_project(&root).unwrap();
        assert_eq!(info.design_md_summary(), "");
        write(
            &root,
            "DESIGN.md",
            "# Brand Colors\n\nPrimary palette is deep teal.\n\n## Typography\n\nHeadings use a serif face.\n\nBody copy uses a sans face.\n\nExtra paragraph six.\n\nExtra paragraph seven.\n",
        );
        let info = scan_project(&root).unwrap();
        let summary = info.design_md_summary();
        assert!(summary.contains("# Brand Colors"), "summary: {summary}");
        assert!(summary.contains("Primary palette is deep teal."));
        assert!(summary.contains("## Typography"));
        assert!(summary.contains("Headings use a serif face."));
        assert!(summary.contains("Body copy uses a sans face."));
        // Only the first 5 paragraphs/headings are included.
        assert!(!summary.contains("Extra paragraph six."));
        assert!(!summary.contains("Extra paragraph seven."));
        // The understand report and the HARNESS.md snapshot surface the
        // summary under a "Design System" heading.
        let report = render_report(&info);
        assert!(report.contains("## Design System"), "report: {report}");
        assert!(report.contains("# Brand Colors"));
        let snapshot = rules_snapshot(&info);
        assert!(
            snapshot.contains("## Design System"),
            "snapshot: {snapshot}"
        );
        assert!(snapshot.contains("Primary palette is deep teal."));
    }

    #[test]
    fn sensitive_filenames_noted_without_reading() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(&root, ".env", "sk-should-never-appear-in-report");
        let info = scan_project(&root).unwrap();
        let report = render_report(&info);
        assert!(report.contains("Sensitive filenames present"));
        assert!(!report.contains("sk-should-never-appear-in-report"));
    }
}
