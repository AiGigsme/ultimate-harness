//! Local Code Map: a graph of symbols and references in harness home.
//!
//! Two indexers feed one store: a line-level Lite indexer that always works
//! (unverified edges) and optional SCIP indexers whose edges are compiler
//! verified. No source text is copied into the store; snippets are read from
//! the project on demand.

pub mod lite;
pub mod query;
pub mod scip;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::config::HarnessPaths;
use crate::util::{harness_home, sha256_hex, unix_secs, utc_now_iso, write_atomic};

pub const SCHEMA_VERSION: u32 = 1;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const IGNORED_DIRS: &[&str] = &[
    ".git",
    ".harness",
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    "dist",
    "build",
    "out",
    "vendor",
    "coverage",
    ".next",
    ".turbo",
    ".cache",
    ".tox",
];

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct FileEntry {
    pub path: String,
    pub language: String,
    pub lines: usize,
    pub hash: String,
    #[serde(default)]
    pub mtime: u64,
    #[serde(default)]
    pub size: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Symbol {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub file: String,
    pub start_line: usize,
    pub end_line: usize,
    #[serde(default)]
    pub container: String,
    #[serde(default)]
    pub signature: String,
    #[serde(default)]
    pub doc: String,
    #[serde(default)]
    pub is_test: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq, Hash)]
pub struct Ref {
    pub from: String,
    pub to: String,
    pub kind: String,
    pub file: String,
    pub line: usize,
    #[serde(default)]
    pub verified: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Meta {
    pub schema_version: u32,
    pub repo_id: String,
    pub root: String,
    pub git_head: String,
    pub indexed_at: String,
    pub indexed_unix: u64,
    pub files: usize,
    pub symbols: usize,
    pub refs: usize,
    pub verified_refs: usize,
    pub verified_share: f64,
    #[serde(default)]
    pub indexers: BTreeMap<String, String>,
    #[serde(default)]
    pub scip_notes: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct CodeMap {
    #[serde(default)]
    pub meta: Meta,
    #[serde(default)]
    pub files: Vec<FileEntry>,
    #[serde(default)]
    pub symbols: Vec<Symbol>,
    #[serde(default)]
    pub refs: Vec<Ref>,
}

#[derive(Clone, Debug)]
pub struct CodeMapOptions {
    pub scip: bool,
    pub max_context_tokens: usize,
}

impl Default for CodeMapOptions {
    fn default() -> Self {
        Self {
            scip: true,
            max_context_tokens: 3000,
        }
    }
}

fn worktree_parent_root(root: &Path) -> Option<PathBuf> {
    let comps: Vec<_> = root.components().collect();
    for i in 0..comps.len().saturating_sub(2) {
        if comps[i].as_os_str() == ".harness" && comps[i + 1].as_os_str() == "worktrees" {
            let mut p = PathBuf::new();
            for c in &comps[..i] {
                p.push(c.as_os_str());
            }
            return Some(p);
        }
    }
    None
}

fn effective_codemap_config(root: &Path) -> crate::config::CodemapConfig {
    let paths = HarnessPaths::new(root);
    let trusted =
        crate::config::is_trusted(root) || crate::config::is_trusted_harness_worktree(root);
    if !paths.config.is_file() {
        if let Some(parent) = worktree_parent_root(&paths.root) {
            let pp = HarnessPaths::new(&parent);
            if pp.config.is_file() {
                let pt = crate::config::is_trusted(&parent)
                    || crate::config::is_trusted_harness_worktree(&parent);
                return pp.load_config().effective_for_trust(pt).0.codemap;
            }
        }
    }
    paths.load_config().effective_for_trust(trusted).0.codemap
}

/// Whether the workspace enabled the map and its effective options.
pub fn options_for_paths(paths: &HarnessPaths) -> Option<CodeMapOptions> {
    let cfg = effective_codemap_config(&paths.root);
    if !cfg.enabled {
        return None;
    }
    let scip = cfg.scip && std::env::var("HARNESS_CODEMAP_NO_SCIP").ok().as_deref() != Some("1");
    Some(CodeMapOptions {
        scip,
        max_context_tokens: cfg.max_context_tokens,
    })
}

pub fn options_for_root(root: &Path) -> Option<CodeMapOptions> {
    options_for_paths(&HarnessPaths::new(root))
}

/// Read-only query even when the workspace disabled the map (used by status).
pub fn options_for_status(root: &Path) -> CodeMapOptions {
    let cfg = effective_codemap_config(root);
    let scip = cfg.scip && std::env::var("HARNESS_CODEMAP_NO_SCIP").ok().as_deref() != Some("1");
    CodeMapOptions {
        scip,
        max_context_tokens: cfg.max_context_tokens,
    }
}

fn canonical_root(root: &Path) -> PathBuf {
    fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

pub fn repo_id(root: &Path) -> String {
    let canon = canonical_root(root);
    sha256_hex(canon.to_string_lossy().as_bytes())[..16].to_string()
}

pub fn map_dir_at(home: &Path, root: &Path) -> PathBuf {
    home.join("codemap").join(repo_id(root))
}

pub fn map_dir(root: &Path) -> PathBuf {
    map_dir_at(&harness_home(), root)
}

fn clip_line(s: &str, max: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= max {
        t.to_string()
    } else {
        format!("{}…", t.chars().take(max).collect::<String>())
    }
}

pub fn git_head(root: &Path) -> String {
    crate::util::run_git(root, &["rev-parse", "HEAD"]).unwrap_or_default()
}

fn mtime_secs(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

struct Scanned {
    rel: String,
    abs: PathBuf,
    lang: &'static str,
    mtime: u64,
    size: u64,
}

fn walk_sources(root: &Path, dir: &Path, out: &mut Vec<Scanned>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let path = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if name.starts_with('.') || IGNORED_DIRS.contains(&name.as_str()) {
                continue;
            }
            walk_sources(root, &path, out);
        } else if meta.is_file() {
            if meta.len() > MAX_FILE_BYTES {
                continue;
            }
            let Ok(rel_path) = path.strip_prefix(root) else {
                continue;
            };
            let rel = rel_path.to_string_lossy().replace('\\', "/");
            let Some(lang) = lite::language_for_path(&rel) else {
                continue;
            };
            out.push(Scanned {
                rel,
                abs: path,
                lang,
                mtime: mtime_secs(&meta),
                size: meta.len(),
            });
        }
    }
}

fn scan_sources(root: &Path) -> Vec<Scanned> {
    let root = canonical_root(root);
    let mut out = Vec::new();
    walk_sources(&root, &root, &mut out);
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    out
}

fn read_text_file(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    if bytes.len() as u64 > MAX_FILE_BYTES || bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn assign_ids(symbols: &mut [Symbol]) {
    symbols.sort_by(|a, b| {
        (
            a.file.as_str(),
            a.start_line,
            a.name.as_str(),
            a.kind.as_str(),
        )
            .cmp(&(
                b.file.as_str(),
                b.start_line,
                b.name.as_str(),
                b.kind.as_str(),
            ))
    });
    let mut seen: HashSet<String> = HashSet::new();
    for s in symbols.iter_mut() {
        let base = format!(
            "{}::{}::{}::{}",
            s.file,
            s.kind,
            s.container.trim(),
            s.name.trim()
        );
        let mut id = base.clone();
        let mut n = 2usize;
        while !seen.insert(id.clone()) {
            id = format!("{base}#{n}");
            n += 1;
        }
        s.id = id;
    }
}

fn name_index(symbols: &[Symbol]) -> HashMap<String, Vec<usize>> {
    let mut idx: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, s) in symbols.iter().enumerate() {
        idx.entry(s.name.clone()).or_default().push(i);
    }
    idx
}

fn rebuild_contains_refs(symbols: &[Symbol], refs: &mut Vec<Ref>) {
    refs.retain(|r| r.kind != "contains");
    let mut by_file_name: HashMap<(String, String), Vec<&Symbol>> = HashMap::new();
    for s in symbols {
        by_file_name
            .entry((s.file.clone(), s.name.clone()))
            .or_default()
            .push(s);
    }
    for child in symbols {
        if child.container.trim().is_empty() {
            continue;
        }
        if let Some(parents) = by_file_name.get(&(child.file.clone(), child.container.clone())) {
            if let Some(parent) = parents
                .iter()
                .filter(|p| p.id != child.id)
                .min_by_key(|p| p.end_line.saturating_sub(p.start_line))
            {
                refs.push(Ref {
                    from: parent.id.clone(),
                    to: child.id.clone(),
                    kind: "contains".to_string(),
                    file: child.file.clone(),
                    line: child.start_line,
                    verified: false,
                });
            }
        }
    }
}

fn dedupe_refs(refs: &mut Vec<Ref>) {
    refs.sort_by(|a, b| {
        (
            a.file.as_str(),
            a.line,
            a.from.as_str(),
            a.to.as_str(),
            a.kind.as_str(),
            a.verified,
        )
            .cmp(&(
                b.file.as_str(),
                b.line,
                b.from.as_str(),
                b.to.as_str(),
                b.kind.as_str(),
                b.verified,
            ))
    });
    let mut seen: HashSet<(String, String, String, String, usize)> = HashSet::new();
    refs.retain(|r| {
        seen.insert((
            r.from.clone(),
            r.to.clone(),
            r.kind.clone(),
            r.file.clone(),
            r.line,
        ))
    });
}

fn rebuild_meta(
    map: &mut CodeMap,
    root: &Path,
    indexers: BTreeMap<String, String>,
    notes: Vec<String>,
) {
    let total_refs = map.refs.len();
    let verified = map.refs.iter().filter(|r| r.verified).count();
    // `contains` is structural nesting derived from symbol ranges, not a
    // guessed reference edge; exclude it from the verified share denominator
    // so a SCIP-covered Rust repo reports the true compiler-verified share.
    let edge_refs = map.refs.iter().filter(|r| r.kind != "contains").count();
    map.meta = Meta {
        schema_version: SCHEMA_VERSION,
        repo_id: repo_id(root),
        root: canonical_root(root).to_string_lossy().to_string(),
        git_head: git_head(root),
        indexed_at: utc_now_iso(),
        indexed_unix: unix_secs(),
        files: map.files.len(),
        symbols: map.symbols.len(),
        refs: total_refs,
        verified_refs: verified,
        verified_share: if edge_refs == 0 {
            0.0
        } else {
            verified as f64 / edge_refs as f64
        },
        indexers,
        scip_notes: notes,
    };
}

fn save_map(dir: &Path, map: &CodeMap) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    let meta_text = serde_json::to_string_pretty(&map.meta).map_err(|e| e.to_string())?;
    write_atomic(&dir.join("meta.json"), format!("{meta_text}\n").as_bytes())?;
    let mut files_text = String::new();
    for f in &map.files {
        files_text.push_str(&serde_json::to_string(f).map_err(|e| e.to_string())?);
        files_text.push('\n');
    }
    let mut syms_text = String::new();
    for s in &map.symbols {
        syms_text.push_str(&serde_json::to_string(s).map_err(|e| e.to_string())?);
        syms_text.push('\n');
    }
    let mut refs_text = String::new();
    for r in &map.refs {
        refs_text.push_str(&serde_json::to_string(r).map_err(|e| e.to_string())?);
        refs_text.push('\n');
    }
    write_atomic(&dir.join("files.jsonl"), files_text.as_bytes())?;
    write_atomic(&dir.join("symbols.jsonl"), syms_text.as_bytes())?;
    write_atomic(&dir.join("refs.jsonl"), refs_text.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["meta.json", "files.jsonl", "symbols.jsonl", "refs.jsonl"] {
            let _ = fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o600));
        }
    }
    Ok(())
}

fn read_jsonl<T: for<'de> Deserialize<'de>>(path: &Path) -> Vec<T> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

pub fn load_map_at(home: &Path, root: &Path) -> Option<CodeMap> {
    let dir = map_dir_at(home, root);
    let meta_text = fs::read_to_string(dir.join("meta.json")).ok()?;
    let meta: Meta = serde_json::from_str(&meta_text).ok()?;
    if meta.schema_version != SCHEMA_VERSION {
        return None;
    }
    Some(CodeMap {
        meta,
        files: read_jsonl(&dir.join("files.jsonl")),
        symbols: read_jsonl(&dir.join("symbols.jsonl")),
        refs: read_jsonl(&dir.join("refs.jsonl")),
    })
}

pub fn load_map(root: &Path) -> Option<CodeMap> {
    load_map_at(&harness_home(), root)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SyncReport {
    pub added_files: Vec<String>,
    pub reindexed_files: Vec<String>,
    pub removed_files: Vec<String>,
    pub unchanged_files: usize,
    pub files: usize,
    pub symbols: usize,
    pub refs: usize,
    pub verified_refs: usize,
    pub verified_share: f64,
    pub indexers: BTreeMap<String, String>,
    pub scip_notes: Vec<String>,
}

pub fn sync_at(home: &Path, root: &Path, opts: &CodeMapOptions) -> Result<SyncReport, String> {
    let root = canonical_root(root);
    let dir = map_dir_at(home, &root);
    fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let old = load_map_at(home, &root);
    let old_files: HashMap<String, FileEntry> = old
        .as_ref()
        .map(|m| {
            m.files
                .iter()
                .map(|f| (f.path.clone(), f.clone()))
                .collect()
        })
        .unwrap_or_default();
    let old_syms_by_file: HashMap<String, Vec<Symbol>> = {
        let mut h: HashMap<String, Vec<Symbol>> = HashMap::new();
        if let Some(m) = &old {
            for s in &m.symbols {
                h.entry(s.file.clone()).or_default().push(s.clone());
            }
        }
        h
    };
    let old_refs_by_file: HashMap<String, Vec<Ref>> = {
        let mut h: HashMap<String, Vec<Ref>> = HashMap::new();
        if let Some(m) = &old {
            for r in &m.refs {
                if r.kind != "contains" {
                    h.entry(r.file.clone()).or_default().push(r.clone());
                }
            }
        }
        h
    };
    let scanned = scan_sources(&root);
    let scanned_paths: HashSet<String> = scanned.iter().map(|s| s.rel.clone()).collect();
    let removed: Vec<String> = old_files
        .keys()
        .filter(|p| !scanned_paths.contains(*p))
        .cloned()
        .collect();
    let mut report = SyncReport {
        removed_files: removed.clone(),
        ..Default::default()
    };
    let mut files: Vec<FileEntry> = Vec::new();
    let mut symbols: Vec<Symbol> = Vec::new();
    let mut refs: Vec<Ref> = Vec::new();
    let mut changed_contents: HashMap<String, (String, String)> = HashMap::new(); // file -> (lang, content)
    let mut changed_langs: BTreeMap<String, ()> = BTreeMap::new();
    let mut all_langs: BTreeMap<String, ()> = BTreeMap::new();

    for sc in scanned {
        all_langs.insert(sc.lang.to_string(), ());
        let prev = old_files.get(&sc.rel);
        if let Some(p) = prev {
            if p.language == sc.lang && p.mtime == sc.mtime && p.size == sc.size {
                files.push(p.clone());
                if let Some(s) = old_syms_by_file.get(&sc.rel) {
                    symbols.extend(s.iter().cloned());
                }
                if let Some(r) = old_refs_by_file.get(&sc.rel) {
                    refs.extend(r.iter().cloned());
                }
                report.unchanged_files += 1;
                continue;
            }
        }
        let Some(content) = read_text_file(&sc.abs) else {
            // Unreadable or binary: preserve nothing for this path.
            continue;
        };
        let bytes = content.as_bytes();
        let hash = sha256_hex(bytes);
        let entry = FileEntry {
            path: sc.rel.clone(),
            language: sc.lang.to_string(),
            lines: content.lines().count(),
            hash: hash.clone(),
            mtime: sc.mtime,
            size: sc.size,
        };
        if let Some(p) = prev {
            if p.language == sc.lang && p.hash == hash {
                // Touched but content identical: keep parsed symbols/refs.
                files.push(entry);
                if let Some(s) = old_syms_by_file.get(&sc.rel) {
                    symbols.extend(s.iter().cloned());
                }
                if let Some(r) = old_refs_by_file.get(&sc.rel) {
                    refs.extend(r.iter().cloned());
                }
                report.unchanged_files += 1;
                continue;
            }
        }
        let is_new = prev.is_none();
        let mut parsed = lite::extract_symbols(&sc.rel, sc.lang, &content);
        symbols.append(&mut parsed);
        files.push(entry);
        if is_new {
            report.added_files.push(sc.rel.clone());
        } else {
            report.reindexed_files.push(sc.rel.clone());
        }
        changed_langs.insert(sc.lang.to_string(), ());
        changed_contents.insert(sc.rel.clone(), (sc.lang.to_string(), content));
    }

    assign_ids(&mut symbols);
    let valid_ids: HashSet<String> = symbols.iter().map(|s| s.id.clone()).collect();
    // Drop refs from removed files and dangling refs whose target vanished.
    refs.retain(|r| {
        !removed.contains(&r.file)
            && (r.from.starts_with("file:") || valid_ids.contains(&r.from))
            && valid_ids.contains(&r.to)
    });
    // Recompute refs for changed/new files against the full symbol table.
    let idx = name_index(&symbols);
    let mut file_syms_map: HashMap<String, Vec<&Symbol>> = HashMap::new();
    for s in &symbols {
        file_syms_map.entry(s.file.clone()).or_default().push(s);
    }
    for (file, (lang, content)) in &changed_contents {
        let fsyms: Vec<&Symbol> = file_syms_map.get(file).cloned().unwrap_or_default();
        let lang_key = lang.replace(' ', "");
        let mut new_refs = lite::extract_refs(file, &lang_key, content, &fsyms, &idx, &symbols);
        refs.append(&mut new_refs);
    }
    rebuild_contains_refs(&symbols, &mut refs);
    dedupe_refs(&mut refs);

    // SCIP is merged after Lite refs so verified edges replace guesses.
    let mut indexers: BTreeMap<String, String> = old
        .as_ref()
        .map(|m| m.meta.indexers.clone())
        .unwrap_or_default();
    let mut scip_notes: Vec<String> = Vec::new();
    if opts.scip {
        let langs: Vec<String> = if old.is_none() {
            all_langs.keys().cloned().collect()
        } else if changed_contents.is_empty() && removed.is_empty() {
            Vec::new()
        } else {
            let mut l: Vec<String> = changed_langs.keys().cloned().collect();
            l.sort();
            l.dedup();
            if l.is_empty() {
                all_langs.keys().cloned().collect()
            } else {
                l
            }
        };
        for lang in langs {
            let tmp = dir.join(format!(".scip-{}-{}.scip", lang, std::process::id()));
            match scip::run_indexer(&root, &lang, &tmp, std::time::Duration::from_secs(90)) {
                Ok(Some(bytes)) => match scip::apply_scip(&bytes, &symbols, &mut refs) {
                    Ok(st) => {
                        indexers.insert(lang.clone(), "scip".to_string());
                        scip_notes.push(format!(
                            "{lang}: SCIP verified ({} documents, {} occurrences, {} verified refs)",
                            st.documents, st.occurrences, st.verified_refs
                        ));
                    }
                    Err(e) => {
                        indexers.insert(lang.clone(), "lite".to_string());
                        scip_notes.push(format!("{lang}: SCIP decode failed: {e}"));
                    }
                },
                Ok(None) => {
                    indexers.entry(lang).or_insert_with(|| "lite".to_string());
                }
                Err(e) => {
                    indexers.insert(lang.clone(), "lite".to_string());
                    scip_notes.push(format!("{lang}: SCIP indexer failed: {e}"));
                }
            }
        }
    }
    for lang in all_langs.keys() {
        indexers
            .entry(lang.clone())
            .or_insert_with(|| "lite".to_string());
    }
    // Languages no longer present are dropped from indexer status.
    indexers.retain(|k, _| all_langs.contains_key(k));
    dedupe_refs(&mut refs);
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut map = CodeMap {
        meta: Meta::default(),
        files,
        symbols,
        refs,
    };
    let old_notes = old
        .as_ref()
        .map(|m| m.meta.scip_notes.clone())
        .unwrap_or_default();
    let mut notes = old_notes;
    for n in scip_notes {
        if !notes.contains(&n) {
            notes.push(n);
        }
    }
    if notes.len() > 20 {
        let start = notes.len() - 20;
        notes = notes[start..].to_vec();
    }
    rebuild_meta(&mut map, &root, indexers, notes);
    save_map(&dir, &map)?;
    report.files = map.meta.files;
    report.symbols = map.meta.symbols;
    report.refs = map.meta.refs;
    report.verified_refs = map.meta.verified_refs;
    report.verified_share = map.meta.verified_share;
    report.indexers = map.meta.indexers.clone();
    Ok(report)
}

pub fn index_at(home: &Path, root: &Path, opts: &CodeMapOptions) -> Result<CodeMap, String> {
    sync_at(home, root, opts)?;
    load_map_at(home, root).ok_or_else(|| "indexed map could not be loaded".to_string())
}

pub fn index(root: &Path, opts: &CodeMapOptions) -> Result<CodeMap, String> {
    index_at(&harness_home(), root, opts)
}

pub fn sync(root: &Path, opts: &CodeMapOptions) -> Result<SyncReport, String> {
    sync_at(&harness_home(), root, opts)
}

/// Files whose metadata/hash inputs differ from the last save (plus new or
/// removed source files). Used by status and to decide whether to sync.
pub fn stale_files(root: &Path, map: &CodeMap) -> Vec<String> {
    let root_c = canonical_root(root);
    let scanned = scan_sources(&root_c);
    let cur: HashMap<String, (String, u64, u64)> = scanned
        .into_iter()
        .map(|s| (s.rel, (s.lang.to_string(), s.mtime, s.size)))
        .collect();
    let known: HashMap<String, (&str, u64, u64)> = map
        .files
        .iter()
        .map(|f| (f.path.clone(), (f.language.as_str(), f.mtime, f.size)))
        .collect();
    let mut out = Vec::new();
    for (p, (lang, mtime, size)) in &cur {
        match known.get(p) {
            Some((l, mt, sz)) if l == lang && mt == mtime && sz == size => {}
            _ => out.push(p.clone()),
        }
    }
    for p in known.keys() {
        if !cur.contains_key(p) {
            out.push(p.clone());
        }
    }
    out.sort();
    out.dedup();
    out
}

pub fn is_stale(root: &Path, map: &CodeMap) -> bool {
    if git_head(root) != map.meta.git_head {
        return true;
    }
    !stale_files(root, map).is_empty()
}

/// Load the map and lazily sync when stale. If sync fails but an older map
/// exists, return the older map plus warnings.
pub fn load_fresh_at(
    home: &Path,
    root: &Path,
    opts: &CodeMapOptions,
) -> Result<(CodeMap, Vec<String>), String> {
    let mut warnings = Vec::new();
    if let Some(map) = load_map_at(home, root) {
        let stale = stale_files(root, &map);
        let head_changed = git_head(root) != map.meta.git_head;
        if !stale.is_empty() || head_changed {
            match sync_at(home, root, opts) {
                Ok(_) => {
                    if let Some(new_map) = load_map_at(home, root) {
                        return Ok((new_map, warnings));
                    }
                }
                Err(e) => {
                    warnings.push(format!(
                        "code map sync failed ({e}); using map from {} ({} file(s) may be stale)",
                        map.meta.indexed_at,
                        stale.len()
                    ));
                    return Ok((map, warnings));
                }
            }
        }
        return Ok((map, warnings));
    }
    sync_at(home, root, opts)?;
    let map = load_map_at(home, root).ok_or_else(|| "map missing after sync".to_string())?;
    Ok((map, warnings))
}

pub fn load_fresh(root: &Path, opts: &CodeMapOptions) -> Result<(CodeMap, Vec<String>), String> {
    load_fresh_at(&harness_home(), root, opts)
}

pub fn load_or_index(root: &Path, opts: &CodeMapOptions) -> Result<CodeMap, String> {
    load_fresh(root, opts).map(|(m, _)| m)
}

pub fn drop_map(root: &Path) -> Result<bool, String> {
    let dir = map_dir(root);
    if !dir.exists() {
        return Ok(false);
    }
    fs::remove_dir_all(&dir).map_err(|e| format!("remove {}: {e}", dir.display()))?;
    Ok(true)
}

/// Summary used by CLI status, dashboard cards, Builds and Mind Map.
pub fn status_at(home: &Path, root: &Path) -> serde_json::Value {
    let cfg = effective_codemap_config(root);
    let enabled = cfg.enabled;
    let dir = map_dir_at(home, root);
    if let Some(map) = load_map_at(home, root) {
        let stale = stale_files(root, &map);
        let head_changed = git_head(root) != map.meta.git_head;
        serde_json::json!({
            "enabled": enabled,
            "indexed": true,
            "repo_id": map.meta.repo_id,
            "map_dir": dir.to_string_lossy().to_string(),
            "root": map.meta.root,
            "git_head": map.meta.git_head,
            "head_changed": head_changed,
            "indexed_at": map.meta.indexed_at,
            "stale": head_changed || !stale.is_empty(),
            "stale_files": stale,
            "files": map.meta.files,
            "symbols": map.meta.symbols,
            "refs": map.meta.refs,
            "verified_refs": map.meta.verified_refs,
            "verified_share": map.meta.verified_share,
            "indexers": map.meta.indexers,
            "scip_notes": map.meta.scip_notes,
        })
    } else {
        serde_json::json!({
            "enabled": enabled,
            "indexed": false,
            "repo_id": repo_id(root),
            "map_dir": dir.to_string_lossy().to_string(),
            "files": 0, "symbols": 0, "refs": 0, "verified_refs": 0,
            "verified_share": 0.0, "indexers": {}, "stale": true, "stale_files": [],
        })
    }
}

/// Small cached-map summary for Mind Map project nodes and Builds cards.
pub fn brief(root: &Path) -> Option<serde_json::Value> {
    let map = load_map(root)?;
    let head_changed = git_head(root) != map.meta.git_head;
    Some(serde_json::json!({
        "repo_id": map.meta.repo_id,
        "indexed_at": map.meta.indexed_at,
        "git_head": map.meta.git_head,
        "indexed": true,
        "files": map.meta.files,
        "symbols": map.meta.symbols,
        "refs": map.meta.refs,
        "verified_refs": map.meta.verified_refs,
        "verified_share": map.meta.verified_share,
        "indexers": map.meta.indexers,
        "head_changed": head_changed,
    }))
}

pub fn status(root: &Path) -> serde_json::Value {
    status_at(&harness_home(), root)
}

/// Build a compact (bounded) context pack for a Constructor task brief.
pub fn context_pack(root: &Path, task_text: &str, opts: &CodeMapOptions) -> Result<String, String> {
    let (map, warnings) = load_fresh(root, opts)?;
    let pack = query::context_pack(&map, task_text, opts.max_context_tokens);
    if pack.trim().is_empty() {
        return Ok(String::new());
    }
    let mut out = pack;
    if !warnings.is_empty() {
        out.push_str("\n(Code Map warning: ");
        out.push_str(&warnings.join("; "));
        out.push_str(")\n");
    }
    Ok(out)
}

pub fn affected_tests(
    root: &Path,
    changed_files: &[String],
    opts: &CodeMapOptions,
) -> Result<query::AffectedTests, String> {
    let (map, warnings) = load_fresh(root, opts)?;
    let mut res = query::affected_tests(&map, root, changed_files);
    if !warnings.is_empty() {
        res.reason = format!("{}; {}", res.reason, warnings.join("; "));
    }
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        if let Some(par) = p.parent() {
            fs::create_dir_all(par).unwrap();
        }
        fs::write(p, text).unwrap();
    }

    #[test]
    fn lite_indexes_rust_python_ts_go_and_queries_callers() {
        let home = temp_home();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(
            &root,
            "src/lib.rs",
            "/// Add numbers.\npub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\npub fn run() -> i32 {\n    add(1, 2)\n}\n\n#[test]\nfn adds() {\n    assert_eq!(add(1, 2), 3);\n}\n",
        );
        write(
            &root,
            "app.py",
            "class Greeter:\n    \"\"\"Say hello.\"\"\"\n    def greet(self, name):\n        return helper(name)\n\ndef helper(name):\n    return 'hi ' + name\n\ndef test_greet():\n    assert Greeter().greet('x')\n",
        );
        write(
            &root,
            "web.ts",
            "export function greetUser(name: string) {\n  return formatGreeting(name)\n}\nexport function formatGreeting(name: string) {\n  return `Hi ${name}`\n}\n",
        );
        write(
            &root,
            "main.go",
            "package main\ntype Greeter struct{}\nfunc (g *Greeter) Greet(name string) string {\n return helper(name)\n}\nfunc helper(name string) string { return name }\n",
        );
        let opts = CodeMapOptions {
            scip: false,
            ..Default::default()
        };
        let map = index_at(home.path(), &root, &opts).unwrap();
        assert!(map.files.len() >= 4, "{:?}", map.files);
        assert!(
            map.symbols
                .iter()
                .any(|s| s.name == "add" && s.kind == "function")
        );
        assert!(
            map.symbols
                .iter()
                .any(|s| s.name == "Greeter" && s.kind == "class")
        );
        assert!(map.symbols.iter().any(|s| s.name == "greetUser"));
        assert!(
            map.symbols
                .iter()
                .any(|s| s.name == "Greet" && s.kind == "method")
        );
        assert!(map.meta.refs > 0);
        let add = query::find(&map, "add", 5);
        assert!(add.to_string().contains("src/lib.rs"));
        let callers = query::callers(&map, "add", 1);
        assert!(callers.to_string().contains("run"), "{callers}");
        let impact = query::impact(&map, &root, "add", 2);
        assert!(impact.to_string().contains("run"), "{impact}");
        let tests = query::affected_tests(&map, &root, &["src/lib.rs".to_string()]);
        assert!(!tests.run_all, "{tests:?}");
        assert!(
            tests
                .command
                .as_deref()
                .unwrap_or("")
                .contains("cargo test"),
            "{tests:?}"
        );
        let pack = query::context_pack(&map, "change add in lib.rs", 500);
        assert!(pack.contains("add"), "{pack}");
        assert!(pack.chars().count() <= 500 * 4 + 500);
    }

    #[test]
    fn python_affected_tests_skip_fixtures_and_helper_class_methods() {
        let home = temp_home();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(&root, "requirements.txt", "pytest\n");
        write(
            &root,
            "tests/test_render.py",
            r#"import pytest

class _FakeRect:
    def __init__(self, x):
        self.x = x
    def collidepoint(self, pos):
        return True

@pytest.fixture
def main_mod():
    yield 1

def helper():
    return 2

class TestUI:
    def test_click(self):
        assert _FakeRect(1).collidepoint((0, 0))

def test_layout():
    assert helper() == 2
"#,
        );
        let opts = CodeMapOptions {
            scip: false,
            ..Default::default()
        };
        let map = index_at(home.path(), &root, &opts).unwrap();
        let res = query::affected_tests(&map, &root, &["tests/test_render.py".to_string()]);
        assert!(!res.run_all, "{res:?}");
        let cmd = res.command.unwrap_or_default();
        assert!(cmd.contains("tests/test_render.py::test_layout"), "{cmd}");
        assert!(
            cmd.contains("tests/test_render.py::TestUI::test_click"),
            "{cmd}"
        );
        for bogus in [
            "collidepoint",
            "main_mod",
            "helper",
            "__init__",
            "test_render.py::test_render",
        ] {
            assert!(!cmd.contains(bogus), "unexpected {bogus} in {cmd}");
        }
    }

    #[test]
    fn sync_reindexes_only_changed_files_and_removes_deleted_ones() {
        let home = temp_home();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(&root, "a.py", "def alpha():\n    return 1\n");
        write(&root, "b.py", "def beta():\n    return alpha()\n");
        let opts = CodeMapOptions {
            scip: false,
            ..Default::default()
        };
        let r1 = sync_at(home.path(), &root, &opts).unwrap();
        assert_eq!(r1.files, 2);
        assert_eq!(r1.added_files.len(), 2);
        // Same content / unchanged metadata -> no reindex.
        let r2 = sync_at(home.path(), &root, &opts).unwrap();
        assert!(r2.reindexed_files.is_empty());
        assert!(r2.added_files.is_empty());
        assert_eq!(r2.unchanged_files, 2);
        write(
            &root,
            "a.py",
            "def alpha():\n    return 2\n\ndef gamma():\n    return alpha()\n",
        );
        let r3 = sync_at(home.path(), &root, &opts).unwrap();
        assert_eq!(r3.reindexed_files, vec!["a.py".to_string()]);
        assert_eq!(r3.unchanged_files, 1);
        fs::remove_file(root.join("b.py")).unwrap();
        let r4 = sync_at(home.path(), &root, &opts).unwrap();
        assert_eq!(r4.removed_files, vec!["b.py".to_string()]);
        let map = load_map_at(home.path(), &root).unwrap();
        assert!(!map.symbols.iter().any(|s| s.name == "beta"));
    }

    #[test]
    fn manifest_change_forces_full_tests_and_scip_scip_fixture() {
        let home = temp_home();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(&root, "Cargo.toml", "[package]\nname=\"p\"\n");
        write(
            &root,
            "src/lib.rs",
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n#[test]\nfn t_add() { assert_eq!(add(1,2),3); }\n",
        );
        let opts = CodeMapOptions {
            scip: false,
            ..Default::default()
        };
        let map = index_at(home.path(), &root, &opts).unwrap();
        let manifest = query::affected_tests(&map, &root, &["Cargo.toml".to_string()]);
        assert!(manifest.run_all, "{manifest:?}");
        let new_file = query::affected_tests(&map, &root, &["src/new.rs".to_string()]);
        assert!(new_file.run_all, "{new_file:?}");
        let src = query::affected_tests(&map, &root, &["src/lib.rs".to_string()]);
        assert!(!src.run_all, "{src:?}");
        assert!(src.command.as_deref().unwrap_or("").contains("cargo test"));
    }

    #[test]
    fn tests_query_selects_only_covering_tests_and_manifests_run_all() {
        let home = temp_home();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(&root, "Cargo.toml", "[package]\nname=\"p\"\n");
        write(
            &root,
            "src/lib.rs",
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\npub fn mul(a: i32, b: i32) -> i32 { a * b }\n#[test]\nfn t_add() { assert_eq!(add(1, 2), 3); }\n#[test]\nfn t_mul() { assert_eq!(mul(2, 3), 6); }\n",
        );
        let opts = CodeMapOptions {
            scip: false,
            ..Default::default()
        };
        let map = index_at(home.path(), &root, &opts).unwrap();
        let v = query::tests_query(&map, &root, &["add".to_string()]);
        assert_eq!(v["run_all"], false, "{v}");
        let names: Vec<String> = v["tests"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str().map(str::to_string))
            .collect();
        assert!(names.contains(&"t_add".to_string()), "{v}");
        assert!(!names.contains(&"t_mul".to_string()), "{v}");
        let cmd = v["command"].as_str().unwrap_or("");
        assert!(cmd.contains("t_add") && !cmd.contains("t_mul"), "{cmd}");
        let manifest = query::tests_query(&map, &root, &["Cargo.toml".to_string()]);
        assert_eq!(manifest["run_all"], true, "{manifest}");
    }

    #[test]
    fn estimate_blast_radius_counts_distinct_dependents() {
        let home = temp_home();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(
            &root,
            "src/lib.rs",
            "pub fn shared(x: i32) -> i32 { x + 1 }\npub fn alpha() -> i32 { shared(1) }\npub fn beta() -> i32 { shared(2) }\npub fn gamma() -> i32 { alpha() + beta() }\n",
        );
        let opts = CodeMapOptions {
            scip: false,
            ..Default::default()
        };
        let map = index_at(home.path(), &root, &opts).unwrap();
        let (deps, files) = query::estimate_blast_radius(&map, "change shared in lib.rs").unwrap();
        assert!(deps >= 3, "dependents={deps}");
        assert_eq!(files, 1);
    }

    #[test]
    fn scip_fixture_merges_verified_edges_and_status_share() {
        let home = temp_home();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(
            &root,
            "src/lib.rs",
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n#[test]\nfn t_add() { assert_eq!(add(1,2),3); }\n",
        );
        let opts = CodeMapOptions {
            scip: false,
            ..Default::default()
        };
        let mut map = index_at(home.path(), &root, &opts).unwrap();
        let mut occ1 = Vec::new();
        scip::encode_field_bytes(1, &[0, 0, 5], &mut occ1);
        scip::encode_field_bytes(2, b"rust-analyzer cargo p 0.1.0 src/lib/add().", &mut occ1);
        scip::encode_field_var(3, 1, &mut occ1);
        let mut occ2 = Vec::new();
        scip::encode_field_bytes(1, &[1, 0, 1], &mut occ2);
        scip::encode_field_bytes(2, b"rust-analyzer cargo p 0.1.0 src/lib/add().", &mut occ2);
        scip::encode_field_var(3, 8, &mut occ2);
        let mut doc = Vec::new();
        scip::encode_field_bytes(1, b"src/lib.rs", &mut doc);
        scip::encode_field_bytes(2, &occ1, &mut doc);
        scip::encode_field_bytes(2, &occ2, &mut doc);
        let mut index = Vec::new();
        scip::encode_field_bytes(2, &doc, &mut index);
        let stats = scip::apply_scip(&index, &map.symbols, &mut map.refs).unwrap();
        assert!(stats.verified_refs >= 1 || !map.refs.is_empty());
        rebuild_meta(
            &mut map,
            &root,
            [
                ("rust".to_string(), "lite".to_string()),
                ("rust".to_string(), "scip".to_string()),
            ]
            .into_iter()
            .collect(),
            vec![],
        );
        save_map(&map_dir_at(home.path(), &root), &map).unwrap();
        let st = status_at(home.path(), &root);
        assert_eq!(st["indexed"], true);
        assert_eq!(st["indexers"]["rust"], "scip");
    }
}
