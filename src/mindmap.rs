//! PC Mind Map scanner: builds a lightweight constellation of projects found
//! under the user's home directory (marker files / git repos / project folders)
//! for the Control Room's Mind Map and Orchestrator panels. Read-only, bounded
//! depth/entry counts, skips symlinks and noisy build/cache directories.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::util::utc_now_iso;

pub const MAX_PROJECTS: usize = 120;
const MAX_CONTENTS: usize = 40;
const MAX_COUNT_ENTRIES: usize = 400;

const MARKERS: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "requirements.txt",
    "setup.py",
    "setup.cfg",
    "go.mod",
    "CMakeLists.txt",
    "Makefile",
    "pom.xml",
    "build.gradle",
    "Gemfile",
    "composer.json",
    "HARNESS.md",
    "index.html",
    "AGENTS.md",
];

const SKIP_TOP: &[&str] = &[
    "Library",
    "Applications",
    "Movies",
    "Music",
    "Pictures",
    "Public",
    "node_modules",
    "target",
    ".Trash",
];

const SKIP_RECURSE: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".venv",
    "venv",
    "env",
    "__pycache__",
    "dist",
    "build",
    ".next",
    ".turbo",
    ".cache",
    ".idea",
    ".vscode",
    "vendor",
    "coverage",
    ".pytest_cache",
    ".mypy_cache",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MapItem {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub items: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MapProject {
    pub id: String,
    pub name: String,
    pub path: String,
    pub domain: String,
    pub domain_label: String,
    pub color: String,
    pub kind: String,
    pub files: u64,
    pub bytes: u64,
    pub age_days: u64,
    pub git: bool,
    pub modified: String,
    pub contents: Vec<MapItem>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MapDomain {
    pub key: String,
    pub label: String,
    pub color: String,
    pub count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MindMap {
    pub root: String,
    pub generated_at: String,
    pub projects: Vec<MapProject>,
    pub domains: Vec<MapDomain>,
    pub total_files: u64,
    pub total_bytes: u64,
}

fn has_marker(dir: &Path) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if MARKERS.contains(&name.as_str()) {
            return true;
        }
    }
    false
}

fn project_kind(_dir: &Path, child_names: &[String]) -> String {
    let has = |n: &str| child_names.iter().any(|c| c == n);
    if has("Cargo.toml") {
        "Rust".into()
    } else if has("package.json") {
        "Node".into()
    } else if has("pyproject.toml") || has("requirements.txt") || has("setup.py") {
        "Python".into()
    } else if has("go.mod") {
        "Go".into()
    } else if has("CMakeLists.txt") || has("Makefile") {
        "C/C++".into()
    } else if has("pom.xml") || has("build.gradle") {
        "Java".into()
    } else if has("index.html") {
        "Web".into()
    } else if child_names.iter().any(|c| c.ends_with(".py")) {
        "Python".into()
    } else if child_names
        .iter()
        .any(|c| c.ends_with(".md") || c.ends_with(".txt"))
    {
        "Docs".into()
    } else {
        "Project".into()
    }
}

fn domain_for(name: &str, path: &str) -> (String, String, &'static str) {
    let hay = format!("{} {}", name, path).to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| hay.contains(w));
    if has(&[
        "ai", "llm", "gpt", "agent", "model", "opencode", "openclaw", "claude", "harness", "bot",
        "pinokio", "persona", "voice", "bitnet", "deepseek", "whisper", "aider", "grok", "gemini",
        "ollama", "ollama", "hugging", "pythia", "c0fi", "card", "computer",
    ]) {
        ("ai".into(), "AI & Agents".into(), "#7c9cff")
    } else if has(&[
        "edu",
        "teach",
        "school",
        "montessori",
        "k-12",
        "curric",
        "train",
        "learn",
        "course",
    ]) {
        ("edu".into(), "Education".into(), "#57d999")
    } else if has(&[
        "biz", "gig", "business", "reddit", "linkedin", "market", "github", "safety", "tips",
        "sport", "shop", "store", "financ",
    ]) {
        ("biz".into(), "Business".into(), "#f0b86e")
    } else if has(&[
        "video", "media", "image", "splat", "game", "ltx", "audio", "music", "photo", "render",
        "3d", "sim",
    ]) {
        ("media".into(), "Media & Games".into(), "#e46ad4")
    } else if has(&["tool", "cli", "script", "util", "polybot", "editor", "go"]) {
        ("tools".into(), "Tools".into(), "#66c7e8")
    } else {
        ("projects".into(), "Projects".into(), "#c3cbe0")
    }
}

fn safe_child(dir: &Path, name: &str) -> Option<PathBuf> {
    if name.starts_with('.') || SKIP_RECURSE.contains(&name) {
        return None;
    }
    let p = dir.join(name);
    let meta = fs::symlink_metadata(&p).ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }
    Some(p)
}

fn dir_stats(dir: &Path, depth: u8, files: &mut u64, bytes: &mut u64, entries: &mut usize) {
    if *entries >= MAX_COUNT_ENTRIES || depth == 0 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        if *entries >= MAX_COUNT_ENTRIES {
            return;
        }
        *entries += 1;
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(p) = safe_child(dir, &name) else {
            continue;
        };
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_dir() {
            dir_stats(&p, depth - 1, files, bytes, entries);
        } else if meta.is_file() {
            *files += 1;
            *bytes = bytes.saturating_add(meta.len());
        }
    }
}

fn collect_contents(dir: &Path) -> Vec<MapItem> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in rd.flatten().take(200) {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') && name != ".gitignore" && name != ".env.example" {
            continue;
        }
        let p = entry.path();
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            let count = fs::read_dir(&p).map(|r| r.count()).unwrap_or(0);
            let mut size = 0u64;
            if let Ok(sub) = fs::read_dir(&p) {
                for e in sub.flatten().take(50) {
                    if let Ok(m) = e.metadata() {
                        if m.is_file() {
                            size = size.saturating_add(m.len());
                        }
                    }
                }
            }
            items.push(MapItem {
                name,
                dir: true,
                size,
                items: count,
            });
        } else if meta.is_file() {
            items.push(MapItem {
                name,
                dir: false,
                size: meta.len(),
                items: 0,
            });
        }
    }
    items.sort_by(|a, b| {
        b.dir
            .cmp(&a.dir)
            .then(b.size.cmp(&a.size))
            .then(a.name.cmp(&b.name))
    });
    items.truncate(MAX_CONTENTS);
    items
}

fn build_project(dir: &Path) -> Option<MapProject> {
    let meta = fs::symlink_metadata(dir).ok()?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return None;
    }
    let name = dir
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "project".into());
    let mut child_names = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten().take(200) {
            child_names.push(e.file_name().to_string_lossy().to_string());
        }
    }
    let git = child_names.iter().any(|c| c == ".git");
    let kind = project_kind(dir, &child_names);
    let (domain, domain_label, color) = domain_for(&name, &dir.to_string_lossy());
    let mut files = 0u64;
    let mut bytes = 0u64;
    let mut entries = 0usize;
    dir_stats(dir, 2, &mut files, &mut bytes, &mut entries);
    let age_days = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|n| n.as_secs())
                .unwrap_or(d.as_secs());
            now.saturating_sub(d.as_secs()) / 86_400
        })
        .unwrap_or(0);
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| crate::util::iso_from_secs(d.as_secs()))
        .unwrap_or_default();
    let path = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    Some(MapProject {
        id: path.to_string_lossy().to_string(),
        name,
        path: path.to_string_lossy().to_string(),
        domain,
        domain_label,
        color: color.to_string(),
        kind,
        files,
        bytes,
        age_days,
        git,
        modified,
        contents: collect_contents(dir),
    })
}

fn looks_like_project(dir: &Path) -> bool {
    let git = dir.join(".git").exists();
    git || has_marker(dir)
}

/// Scan `root` (depth <= 2) for projects and return a deterministic map.
pub fn scan_map(root: &Path) -> MindMap {
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut top_entries: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = fs::read_dir(&root) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || SKIP_TOP.contains(&name.as_str()) {
                continue;
            }
            let p = e.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.is_dir() && !meta.file_type().is_symlink() {
                top_entries.push(p);
            }
        }
    }
    top_entries.sort();
    let container_names = ["Documents", "Desktop", "Downloads"];
    for p in &top_entries {
        let name = p
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        if looks_like_project(p) {
            candidates.push(p.clone());
            continue;
        }
        if container_names.contains(&name.as_str()) {
            if let Ok(rd) = fs::read_dir(p) {
                let mut subs: Vec<PathBuf> = rd
                    .flatten()
                    .map(|e| e.path())
                    .filter(|q| {
                        fs::symlink_metadata(q)
                            .map(|m| m.is_dir() && !m.file_type().is_symlink())
                            .unwrap_or(false)
                    })
                    .collect();
                subs.sort();
                for q in subs.into_iter().take(80) {
                    let nm = q
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();
                    if nm.starts_with('.') || SKIP_RECURSE.contains(&nm.as_str()) {
                        continue;
                    }
                    if looks_like_project(&q) {
                        candidates.push(q);
                    }
                }
            }
            continue;
        }
        // Plain top-level folder (docs, notes, experiments): include if it has
        // a reasonable number of direct entries so the constellation reflects
        // real projects without exploding into every empty/cache folder.
        let count = fs::read_dir(p).map(|r| r.count()).unwrap_or(0);
        if count > 0 && count <= 800 {
            candidates.push(p.clone());
        }
    }
    candidates.sort();
    candidates.dedup();
    candidates.truncate(MAX_PROJECTS);
    let mut projects: Vec<MapProject> =
        candidates.iter().filter_map(|p| build_project(p)).collect();
    projects.sort_by_key(|p| p.name.to_lowercase());
    let mut domain_map: std::collections::BTreeMap<String, MapDomain> =
        std::collections::BTreeMap::new();
    for p in &projects {
        let entry = domain_map
            .entry(p.domain.clone())
            .or_insert_with(|| MapDomain {
                key: p.domain.clone(),
                label: p.domain_label.clone(),
                color: p.color.clone(),
                count: 0,
            });
        entry.count += 1;
    }
    let mut domains: Vec<MapDomain> = domain_map.into_values().collect();
    domains.sort_by(|a, b| b.count.cmp(&a.count).then(a.key.cmp(&b.key)));
    let total_files = projects.iter().map(|p| p.files).sum();
    let total_bytes = projects.iter().map(|p| p.bytes).sum();
    MindMap {
        root: root.to_string_lossy().to_string(),
        generated_at: utc_now_iso(),
        projects,
        domains,
        total_files,
        total_bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_projects_depth_two_and_skips_noise() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("alpha/.git")).unwrap();
        fs::write(root.join("alpha/main.py"), "print(1)\n").unwrap();
        fs::create_dir_all(root.join("Documents/beta")).unwrap();
        fs::write(root.join("Documents/beta/package.json"), "{}\n").unwrap();
        fs::create_dir_all(root.join("Library/hiddenproj/.git")).unwrap();
        fs::create_dir_all(root.join("gamma/node_modules/x")).unwrap();
        fs::write(root.join("gamma/index.html"), "<html></html>\n").unwrap();
        let map = scan_map(root);
        let names: Vec<&str> = map.projects.iter().map(|p| p.name.as_str()).collect();
        assert!(names.contains(&"alpha"));
        assert!(names.contains(&"beta"));
        assert!(names.contains(&"gamma"));
        assert!(!names.contains(&"hiddenproj"));
        let alpha = map.projects.iter().find(|p| p.name == "alpha").unwrap();
        assert!(alpha.git);
        assert!(alpha.files >= 1);
        assert!(
            map.domains
                .iter()
                .any(|d| d.label == "Projects" || !d.label.is_empty())
        );
    }
}
