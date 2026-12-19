//! Persistent user-level Mind graph: typed nodes and edges stored as
//! append-only JSONL op logs under `~/.ultimate-harness/mind/`.
//!
//! v0.13 provides the store, gap capture, capability sync, tools, context
//! injection, and CLI/dashboard surfaces. Candidate/Sheet kinds and the
//! Proposed/Probation/Adopted/Retired statuses are scaffolded for v0.14–16.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::util::{
    harness_home, looks_like_secret, sha256_hex, truncate_chars, unix_millis, utc_now_iso,
    write_atomic,
};

pub const SCHEMA_VERSION: u32 = 1;

/// Mind event name constants. Values used in v0.13 are marked; the rest are
/// reserved for v0.14–16.
pub mod events {
    pub const MIND_GAP: &str = "mind_gap";
    pub const MIND_INJECT: &str = "mind_inject";
    pub const MIND_QUERY: &str = "mind_query";
    pub const MIND_ERROR: &str = "mind_error";
    // Reserved (v0.14–16): defined only.
    pub const SCOUT_RUN: &str = "scout_run";
    pub const CANDIDATE_ADDED: &str = "candidate_added";
    pub const SHEET_ADDED: &str = "sheet_added";
    pub const EDGE_PROPOSED: &str = "edge_proposed";
    pub const PULL_SCORED: &str = "pull_scored";
    pub const PROMOTION_PROPOSED: &str = "promotion_proposed";
    pub const PROBATION_STARTED: &str = "probation_started";
    pub const ADOPTED: &str = "adopted";
    pub const RETIRED: &str = "retired";
}
pub const TITLE_LIMIT: usize = 200;
pub const BODY_LIMIT: usize = 4000;
pub const MAX_SESSIONS: usize = 50;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Capability,
    Gap,
    Candidate,
    Sheet,
    Project,
    Skill,
    Fact,
}

impl NodeKind {
    pub fn label(self) -> &'static str {
        match self {
            NodeKind::Capability => "capability",
            NodeKind::Gap => "gap",
            NodeKind::Candidate => "candidate",
            NodeKind::Sheet => "sheet",
            NodeKind::Project => "project",
            NodeKind::Skill => "skill",
            NodeKind::Fact => "fact",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "capability" => Some(NodeKind::Capability),
            "gap" => Some(NodeKind::Gap),
            "candidate" => Some(NodeKind::Candidate),
            "sheet" => Some(NodeKind::Sheet),
            "project" => Some(NodeKind::Project),
            "skill" => Some(NodeKind::Skill),
            "fact" => Some(NodeKind::Fact),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    #[default]
    Active,
    Proposed,
    Probation,
    Adopted,
    Retired,
    Archived,
}

impl NodeStatus {
    pub fn label(self) -> &'static str {
        match self {
            NodeStatus::Active => "active",
            NodeStatus::Proposed => "proposed",
            NodeStatus::Probation => "probation",
            NodeStatus::Adopted => "adopted",
            NodeStatus::Retired => "retired",
            NodeStatus::Archived => "archived",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "active" => Some(NodeStatus::Active),
            "proposed" => Some(NodeStatus::Proposed),
            "probation" => Some(NodeStatus::Probation),
            "adopted" => Some(NodeStatus::Adopted),
            "retired" => Some(NodeStatus::Retired),
            "archived" => Some(NodeStatus::Archived),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    #[default]
    Session,
    User,
    Agent,
    Sync,
    MindMap,
    Learn,
    Memory,
    Scout,
}

impl Origin {
    pub fn label(self) -> &'static str {
        match self {
            Origin::Session => "session",
            Origin::User => "user",
            Origin::Agent => "agent",
            Origin::Sync => "sync",
            Origin::MindMap => "mind_map",
            Origin::Learn => "learn",
            Origin::Memory => "memory",
            Origin::Scout => "scout",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Source {
    #[serde(default)]
    pub origin: Origin,
    #[serde(default)]
    pub reference: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Node {
    pub id: String,
    pub kind: NodeKind,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub source: Source,
    #[serde(default)]
    pub status: NodeStatus,
    #[serde(default)]
    pub demand: f64,
    #[serde(default)]
    pub pull: f64,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub occurrences: u64,
    #[serde(default)]
    pub sessions: Vec<String>,
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    pub updated: String,
    #[serde(default)]
    pub last_reinforced: String,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    #[default]
    BelongsTo,
    Addresses,
    SimilarTo,
    Requires,
    UsedIn,
    FailedIn,
    Supersedes,
}

impl EdgeKind {
    pub fn label(self) -> &'static str {
        match self {
            EdgeKind::BelongsTo => "belongs_to",
            EdgeKind::Addresses => "addresses",
            EdgeKind::SimilarTo => "similar_to",
            EdgeKind::Requires => "requires",
            EdgeKind::UsedIn => "used_in",
            EdgeKind::FailedIn => "failed_in",
            EdgeKind::Supersedes => "supersedes",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "belongs_to" | "belongs-to" | "belongsto" => Some(EdgeKind::BelongsTo),
            "addresses" | "address" => Some(EdgeKind::Addresses),
            "similar_to" | "similar-to" | "similarto" => Some(EdgeKind::SimilarTo),
            "requires" | "require" => Some(EdgeKind::Requires),
            "used_in" | "used-in" | "usedin" => Some(EdgeKind::UsedIn),
            "failed_in" | "failed-in" | "failedin" => Some(EdgeKind::FailedIn),
            "supersedes" => Some(EdgeKind::Supersedes),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum EdgeOrigin {
    #[default]
    Observed,
    User,
    Proposed,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum EdgeStatus {
    #[default]
    Confirmed,
    Candidate,
    Decayed,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Edge {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub from: String,
    #[serde(default)]
    pub to: String,
    #[serde(default)]
    pub kind: EdgeKind,
    #[serde(default)]
    pub confidence: f64,
    #[serde(default)]
    pub origin: EdgeOrigin,
    #[serde(default)]
    pub status: EdgeStatus,
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    pub last_reinforced: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Meta {
    #[serde(default = "default_schema_version")]
    schema_version: u32,
    #[serde(default)]
    created: String,
    #[serde(default)]
    last_capability_sync: String,
}

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GapInfo {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub key: Option<String>,
    pub demand: f64,
    pub effective_demand: f64,
    pub occurrences: u64,
    pub sessions: usize,
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MindStats {
    pub nodes: usize,
    pub edges: usize,
    #[serde(default)]
    pub by_kind: BTreeMap<String, usize>,
    #[serde(default)]
    pub by_status: BTreeMap<String, usize>,
    #[serde(default)]
    pub edges_by_kind: BTreeMap<String, usize>,
    pub skipped_lines: usize,
    #[serde(default)]
    pub top_gaps: Vec<GapInfo>,
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub last_capability_sync: String,
}

/// Replay op log helper.
#[derive(Deserialize)]
struct OpLine<T> {
    op: String,
    node: Option<T>,
    edge: Option<T>,
    id: Option<String>,
}

pub struct Mind {
    dir: PathBuf,
    nodes: BTreeMap<String, Node>,
    edges: BTreeMap<String, Edge>,
    skipped_nodes: usize,
    skipped_edges: usize,
    meta: Meta,
}

fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn set_file_private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
}

fn write_private_file(path: &Path, text: &[u8]) -> Result<(), String> {
    write_atomic(path, text)?;
    set_file_private(path);
    Ok(())
}

impl Mind {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn load() -> Result<Mind, String> {
        Mind::load_at(&harness_home().join("mind"))
    }

    pub fn load_at(dir: &Path) -> Result<Mind, String> {
        let mut nodes = BTreeMap::new();
        let mut edges = BTreeMap::new();
        let mut skipped_nodes = 0usize;
        let mut skipped_edges = 0usize;
        if let Ok(text) = fs::read_to_string(dir.join("nodes.jsonl")) {
            for line in text.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<OpLine<Node>>(line) {
                    Ok(op) => match op.op.as_str() {
                        "upsert" => match op.node {
                            Some(n) if !n.id.trim().is_empty() => {
                                nodes.insert(n.id.clone(), n);
                            }
                            _ => skipped_nodes += 1,
                        },
                        "delete" => {
                            if let Some(id) = op.id {
                                nodes.remove(&id);
                            } else {
                                skipped_nodes += 1;
                            }
                        }
                        _ => skipped_nodes += 1,
                    },
                    Err(_) => skipped_nodes += 1,
                }
            }
        }
        if let Ok(text) = fs::read_to_string(dir.join("edges.jsonl")) {
            for line in text.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<OpLine<Edge>>(line) {
                    Ok(op) => match op.op.as_str() {
                        "upsert" => match op.edge {
                            Some(e) if !e.id.trim().is_empty() => {
                                edges.insert(e.id.clone(), e);
                            }
                            _ => skipped_edges += 1,
                        },
                        "delete" => {
                            if let Some(id) = op.id {
                                edges.remove(&id);
                            } else {
                                skipped_edges += 1;
                            }
                        }
                        _ => skipped_edges += 1,
                    },
                    Err(_) => skipped_edges += 1,
                }
            }
        }
        let meta = fs::read_to_string(dir.join("meta.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Meta>(&t).ok())
            .unwrap_or_else(|| Meta {
                schema_version: SCHEMA_VERSION,
                created: String::new(),
                last_capability_sync: String::new(),
            });
        Ok(Mind {
            dir: dir.to_path_buf(),
            nodes,
            edges,
            skipped_nodes,
            skipped_edges,
            meta,
        })
    }

    fn ensure_meta(&mut self) -> Result<(), String> {
        ensure_private_dir(&self.dir)?;
        if !self.dir.join("meta.json").is_file() {
            if self.meta.created.is_empty() {
                self.meta.created = utc_now_iso();
            }
            let text = serde_json::to_string_pretty(&self.meta).map_err(|e| e.to_string())?;
            write_private_file(&self.dir.join("meta.json"), format!("{text}\n").as_bytes())?;
        }
        Ok(())
    }

    fn append_node_op(&self, op: &Value) -> Result<(), String> {
        ensure_private_dir(&self.dir)?;
        let line = serde_json::to_string(op).map_err(|e| e.to_string())?;
        let mut buf = Vec::with_capacity(line.len() + 1);
        buf.extend_from_slice(line.as_bytes());
        buf.push(b'\n');
        let path = self.dir.join("nodes.jsonl");
        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts
            .open(&path)
            .map_err(|e| format!("open {}: {e}", path.display()))?;
        f.write_all(&buf)
            .map_err(|e| format!("write {}: {e}", path.display()))?;
        set_file_private(&path);
        Ok(())
    }

    fn append_edge_op(&self, op: &Value) -> Result<(), String> {
        ensure_private_dir(&self.dir)?;
        let line = serde_json::to_string(op).map_err(|e| e.to_string())?;
        let mut buf = Vec::with_capacity(line.len() + 1);
        buf.extend_from_slice(line.as_bytes());
        buf.push(b'\n');
        let path = self.dir.join("edges.jsonl");
        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts
            .open(&path)
            .map_err(|e| format!("open {}: {e}", path.display()))?;
        f.write_all(&buf)
            .map_err(|e| format!("write {}: {e}", path.display()))?;
        set_file_private(&path);
        Ok(())
    }

    pub fn upsert_node(&mut self, node: Node) -> Result<Node, String> {
        let mut n = node;
        if looks_like_secret(&n.title) || looks_like_secret(&n.body) {
            return Err(
                "refusing to store what looks like a secret or credential in mind".to_string(),
            );
        }
        n.title = sanitize_text(&n.title, TITLE_LIMIT);
        n.body = sanitize_text(&n.body, BODY_LIMIT);
        n.updated = if n.updated.trim().is_empty() {
            utc_now_iso()
        } else {
            n.updated.clone()
        };
        if n.created.trim().is_empty() {
            n.created = n.updated.clone();
        }
        if n.last_reinforced.trim().is_empty() {
            n.last_reinforced = n.updated.clone();
        }
        if n.id.trim().is_empty() {
            n.id = node_id(n.kind, n.key.as_deref(), &n.title, &n.created);
        }
        if n.sessions.len() > MAX_SESSIONS {
            let drop = n.sessions.len() - MAX_SESSIONS;
            n.sessions.drain(0..drop);
        }
        let saved = n.clone();
        let mut self_meta = self.meta.clone();
        if self_meta.created.is_empty() {
            self_meta.created = utc_now_iso();
        }
        self.meta = self_meta;
        self.ensure_meta()?;
        let op = json!({"op": "upsert", "node": saved});
        self.append_node_op(&op)?;
        self.nodes.insert(saved.id.clone(), saved.clone());
        Ok(saved)
    }

    pub fn upsert_edge(&mut self, edge: Edge) -> Result<Edge, String> {
        let mut e = edge;
        if !self.nodes.contains_key(&e.from) {
            return Err(format!("edge from node does not exist: {}", e.from));
        }
        if !self.nodes.contains_key(&e.to) {
            return Err(format!("edge to node does not exist: {}", e.to));
        }
        e.confidence = if e.confidence.is_finite() {
            e.confidence.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if e.id.trim().is_empty() {
            e.id = edge_id(&e.from, e.kind, &e.to);
        }
        let now = utc_now_iso();
        if e.created.trim().is_empty() {
            e.created = now.clone();
        }
        if e.last_reinforced.trim().is_empty() {
            e.last_reinforced = now;
        }
        self.ensure_meta()?;
        let op = json!({"op": "upsert", "edge": e});
        self.append_edge_op(&op)?;
        self.edges.insert(e.id.clone(), e.clone());
        Ok(e)
    }

    pub fn get(&self, id: &str) -> Option<&Node> {
        self.nodes.get(id)
    }

    pub fn find_by_key(&self, kind: NodeKind, key: &str) -> Option<&Node> {
        self.nodes
            .values()
            .find(|n| n.kind == kind && n.key.as_deref() == Some(key))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn bump(
        &mut self,
        kind: NodeKind,
        key: &str,
        title: &str,
        body: &str,
        demand_delta: f64,
        source: Source,
        session: Option<&str>,
    ) -> Result<Node, String> {
        let key = key.trim();
        if key.is_empty() {
            return Err("mind node key must not be empty".to_string());
        }
        let now = utc_now_iso();
        let id = node_id(kind, Some(key), title, &now);
        let mut node = if let Some(existing) = self.nodes.get(&id).cloned() {
            let mut n = existing;
            n.demand += demand_delta;
            n.occurrences = n.occurrences.saturating_add(1);
            if let Some(s) = session {
                record_session(&mut n.sessions, s);
            }
            if n.title.trim().is_empty() && !title.trim().is_empty() {
                n.title = title.to_string();
            }
            if n.body.trim().is_empty() && !body.trim().is_empty() {
                n.body = body.to_string();
            }
            n.updated = now.clone();
            n.last_reinforced = now;
            n
        } else {
            let mut n = Node {
                id: id.clone(),
                kind,
                key: Some(key.to_string()),
                title: title.to_string(),
                body: body.to_string(),
                tags: Vec::new(),
                source,
                status: NodeStatus::Active,
                demand: demand_delta,
                pull: 0.0,
                license: None,
                url: None,
                occurrences: 1,
                sessions: Vec::new(),
                created: now.clone(),
                updated: now.clone(),
                last_reinforced: now,
            };
            if let Some(s) = session {
                record_session(&mut n.sessions, s);
            }
            n
        };
        node.id = id;
        self.upsert_node(node)
    }

    pub fn search(&self, query: &str, kind: Option<NodeKind>, limit: usize) -> Vec<&Node> {
        let now = unix_millis();
        let q_lower = query.trim().to_ascii_lowercase();
        let q_tokens: HashSet<String> = tokenize(&q_lower).into_iter().collect();
        let mut scored: Vec<(f64, f64, String, &Node)> = Vec::new();
        for n in self.nodes.values() {
            if n.status == NodeStatus::Archived {
                continue;
            }
            if let Some(k) = kind {
                if n.kind != k {
                    continue;
                }
            }
            let eff = effective_demand(n, now);
            if q_lower.is_empty() {
                scored.push((0.0, eff, n.updated.clone(), n));
                continue;
            }
            let hay = format!("{} {} {}", n.title, n.tags.join(" "), n.body).to_ascii_lowercase();
            let f_tokens: HashSet<String> = tokenize(&hay).into_iter().collect();
            let overlap = q_tokens.iter().filter(|t| f_tokens.contains(*t)).count() as f64;
            let mut score = overlap;
            if hay.contains(&q_lower) {
                score += 2.0;
            }
            for tag in &n.tags {
                if q_lower == *tag || q_lower.split_whitespace().any(|w| w == tag) {
                    score += 1.5;
                }
            }
            if score > 0.0 || q_lower.is_empty() {
                scored.push((score, eff, n.updated.clone(), n));
            }
        }
        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
                .then_with(|| b.2.cmp(&a.2))
        });
        scored
            .into_iter()
            .take(limit.max(1))
            .map(|(_, _, _, n)| n)
            .collect()
    }

    pub fn neighbors(&self, id: &str) -> Vec<(&Edge, &Node)> {
        let mut out = Vec::new();
        for e in self.edges.values() {
            let other_id = if e.from == id {
                Some(&e.to)
            } else if e.to == id {
                Some(&e.from)
            } else {
                None
            };
            if let Some(oid) = other_id {
                if let Some(node) = self.nodes.get(oid) {
                    out.push((e, node));
                }
            }
        }
        out
    }

    pub fn archive(&mut self, id: &str) -> Result<(), String> {
        let mut node = self
            .nodes
            .get(id)
            .cloned()
            .ok_or_else(|| format!("mind node not found: {id}"))?;
        node.status = NodeStatus::Archived;
        node.updated = utc_now_iso();
        self.upsert_node(node)?;
        Ok(())
    }

    pub fn compact(&mut self) -> Result<(usize, usize), String> {
        ensure_private_dir(&self.dir)?;
        let lock_path = self.dir.join(".lock");
        let lock = acquire_lock(&lock_path)?;
        let mut nodes_text = String::new();
        for n in self.nodes.values() {
            let op = json!({"op": "upsert", "node": n});
            nodes_text.push_str(&serde_json::to_string(&op).map_err(|e| e.to_string())?);
            nodes_text.push('\n');
        }
        let mut edges_text = String::new();
        for e in self.edges.values() {
            let op = json!({"op": "upsert", "edge": e});
            edges_text.push_str(&serde_json::to_string(&op).map_err(|e| e.to_string())?);
            edges_text.push('\n');
        }
        if self.meta.created.is_empty() {
            self.meta.created = utc_now_iso();
        }
        self.meta.schema_version = SCHEMA_VERSION;
        let meta_text = serde_json::to_string_pretty(&self.meta).map_err(|e| e.to_string())?;
        write_private_file(
            &self.dir.join("meta.json"),
            format!("{meta_text}\n").as_bytes(),
        )?;
        write_private_file(&self.dir.join("nodes.jsonl"), nodes_text.as_bytes())?;
        write_private_file(&self.dir.join("edges.jsonl"), edges_text.as_bytes())?;
        self.skipped_nodes = 0;
        self.skipped_edges = 0;
        let counts = (self.nodes.len(), self.edges.len());
        drop(lock);
        Ok(counts)
    }

    pub fn stats(&self) -> MindStats {
        let now = unix_millis();
        let mut by_kind = BTreeMap::new();
        let mut by_status = BTreeMap::new();
        for n in self.nodes.values() {
            *by_kind.entry(n.kind.label().to_string()).or_insert(0) += 1;
            *by_status.entry(n.status.label().to_string()).or_insert(0) += 1;
        }
        let mut edges_by_kind = BTreeMap::new();
        for e in self.edges.values() {
            *edges_by_kind.entry(e.kind.label().to_string()).or_insert(0) += 1;
        }
        let top_gaps = self.top_gaps(None, 5, now);
        MindStats {
            nodes: self.nodes.len(),
            edges: self.edges.len(),
            by_kind,
            by_status,
            edges_by_kind,
            skipped_lines: self.skipped_nodes + self.skipped_edges,
            top_gaps,
            schema_version: self.meta.schema_version,
            last_capability_sync: self.meta.last_capability_sync.clone(),
        }
    }

    pub fn top_gaps(
        &self,
        project_root: Option<&Path>,
        limit: usize,
        now_ms: u128,
    ) -> Vec<GapInfo> {
        let project_key = project_root.map(|p| {
            let canon = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            format!("project:{}", canon.to_string_lossy())
        });
        let mut gaps: Vec<GapInfo> = self
            .nodes
            .values()
            .filter(|n| n.kind == NodeKind::Gap && n.status != NodeStatus::Archived)
            .filter_map(|n| {
                let project = self.neighbors(&n.id).into_iter().find_map(|(e, other)| {
                    if e.kind == EdgeKind::BelongsTo && other.kind == NodeKind::Project {
                        Some(other.clone())
                    } else {
                        None
                    }
                });
                if let Some(pk) = &project_key {
                    let ok = project
                        .as_ref()
                        .map(|p| p.key.as_deref() == Some(pk.as_str()))
                        .unwrap_or(false);
                    if !ok {
                        return None;
                    }
                }
                Some(GapInfo {
                    id: n.id.clone(),
                    title: n.title.clone(),
                    key: n.key.clone(),
                    demand: n.demand,
                    effective_demand: effective_demand(n, now_ms),
                    occurrences: n.occurrences,
                    sessions: n.sessions.len(),
                    project: project.map(|p| p.title),
                })
            })
            .collect();
        gaps.sort_by(|a, b| {
            b.effective_demand
                .partial_cmp(&a.effective_demand)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(
                    b.demand
                        .partial_cmp(&a.demand)
                        .unwrap_or(std::cmp::Ordering::Equal),
                )
                .then_with(|| a.title.cmp(&b.title))
        });
        gaps.truncate(limit.max(1));
        gaps
    }

    pub fn all_nodes(&self) -> Vec<&Node> {
        self.nodes.values().collect()
    }

    pub fn all_edges(&self) -> Vec<&Edge> {
        self.edges.values().collect()
    }
}

fn sanitize_text(s: &str, max: usize) -> String {
    let cleaned: String = s
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect();
    truncate_chars(cleaned.trim(), max)
}

fn record_session(sessions: &mut Vec<String>, session: &str) {
    if let Some(pos) = sessions.iter().position(|s| s == session) {
        sessions.remove(pos);
    }
    sessions.push(session.to_string());
    if sessions.len() > MAX_SESSIONS {
        let drop = sessions.len() - MAX_SESSIONS;
        sessions.drain(0..drop);
    }
}

fn tokenize(s: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "that", "this", "from", "into", "are", "was", "were", "have",
        "has", "had", "not", "but", "you", "your", "our", "its", "can", "will", "should", "how",
        "what", "when", "where", "who", "why", "does", "did", "use", "using", "about", "then",
        "than", "them", "they", "there", "here", "all", "any", "some", "one", "two", "also",
        "just",
    ];
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in s.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '-' {
            cur.push(ch.to_ascii_lowercase());
        } else if !cur.is_empty() {
            if cur.len() >= 2 && !STOP.contains(&cur.as_str()) {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if !cur.is_empty() && cur.len() >= 2 && !STOP.contains(&cur.as_str()) {
        out.push(cur);
    }
    out
}

pub fn node_id(kind: NodeKind, key: Option<&str>, title: &str, created: &str) -> String {
    let seed = match key {
        Some(k) if !k.is_empty() => format!("{}:{}", kind.label(), k),
        _ => format!("{}:{}:{}", kind.label(), title, created),
    };
    format!("n_{}", &sha256_hex(seed.as_bytes())[..16])
}

pub fn edge_id(from: &str, kind: EdgeKind, to: &str) -> String {
    let seed = format!("{from}:{}:{to}", kind.label());
    format!("e_{}", &sha256_hex(seed.as_bytes())[..16])
}

/// Raw accumulated demand decayed with a 14-day half-life, computed at read
/// time and never stored.
pub fn effective_demand(node: &Node, now_ms: u128) -> f64 {
    let last_secs = parse_iso_secs(&node.last_reinforced)
        .unwrap_or_else(|| parse_iso_secs(&node.updated).unwrap_or((now_ms / 1000) as u64))
        as u128;
    let last_ms = last_secs.saturating_mul(1000);
    let days = now_ms.saturating_sub(last_ms) as f64 / 86_400_000.0;
    node.demand * 0.5_f64.powf(days / 14.0)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = m as i64 + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn parse_iso_secs(s: &str) -> Option<u64> {
    let t = s.trim();
    if t.len() < 19 {
        return None;
    }
    let date = &t[..10];
    let time = &t[11..19];
    let mut dp = date.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let m: u32 = dp.next()?.parse().ok()?;
    let d: u32 = dp.next()?.parse().ok()?;
    let mut tp = time.split(':');
    let hh: u64 = tp.next()?.parse().ok()?;
    let mm: u64 = tp.next()?.parse().ok()?;
    let ss: u64 = tp.next()?.parse().ok()?;
    let days = days_from_civil(y, m, d);
    if days < 0 {
        return None;
    }
    Some(days as u64 * 86_400 + hh * 3600 + mm * 60 + ss)
}

struct LockGuard {
    path: PathBuf,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn acquire_lock(path: &Path) -> Result<LockGuard, String> {
    let mut last_err = String::new();
    for _ in 0..2 {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(path) {
            Ok(mut f) => {
                let _ = writeln!(f, "{}", std::process::id());
                set_file_private(path);
                return Ok(LockGuard {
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
                last_err = e.to_string();
            }
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(format!(
        "mind is locked by another process ({}): {last_err}",
        path.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_mind() -> (tempfile::TempDir, Mind) {
        let tmp = tempfile::tempdir().unwrap();
        let mind = Mind::load_at(tmp.path()).unwrap();
        (tmp, mind)
    }

    fn sample_node(kind: NodeKind, key: Option<&str>, title: &str) -> Node {
        let now = utc_now_iso();
        Node {
            id: String::new(),
            kind,
            key: key.map(|s| s.to_string()),
            title: title.to_string(),
            body: "body".to_string(),
            tags: vec!["tag".into()],
            source: Source {
                origin: Origin::User,
                reference: None,
            },
            status: NodeStatus::Active,
            demand: 0.0,
            pull: 0.0,
            license: None,
            url: None,
            occurrences: 0,
            sessions: vec![],
            created: now.clone(),
            updated: now.clone(),
            last_reinforced: now,
        }
    }

    fn sample_edge(from: &str, to: &str, kind: EdgeKind) -> Edge {
        Edge {
            id: String::new(),
            from: from.into(),
            to: to.into(),
            kind,
            confidence: 0.7,
            origin: EdgeOrigin::Observed,
            status: EdgeStatus::Confirmed,
            created: String::new(),
            last_reinforced: String::new(),
        }
    }

    #[test]
    fn enums_round_trip_through_json() {
        let kinds = [
            NodeKind::Capability,
            NodeKind::Gap,
            NodeKind::Candidate,
            NodeKind::Sheet,
            NodeKind::Project,
            NodeKind::Skill,
            NodeKind::Fact,
        ];
        for k in kinds {
            let s = serde_json::to_string(&k).unwrap();
            let back: NodeKind = serde_json::from_str(&s).unwrap();
            assert_eq!(back, k);
        }
        for st in [
            NodeStatus::Active,
            NodeStatus::Proposed,
            NodeStatus::Probation,
            NodeStatus::Adopted,
            NodeStatus::Retired,
            NodeStatus::Archived,
        ] {
            let s = serde_json::to_string(&st).unwrap();
            let back: NodeStatus = serde_json::from_str(&s).unwrap();
            assert_eq!(back, st);
        }
        for o in [
            Origin::Session,
            Origin::User,
            Origin::Agent,
            Origin::Sync,
            Origin::MindMap,
            Origin::Learn,
            Origin::Memory,
            Origin::Scout,
        ] {
            let s = serde_json::to_string(&o).unwrap();
            let back: Origin = serde_json::from_str(&s).unwrap();
            assert_eq!(back, o);
        }
        for k in [
            EdgeKind::BelongsTo,
            EdgeKind::Addresses,
            EdgeKind::SimilarTo,
            EdgeKind::Requires,
            EdgeKind::UsedIn,
            EdgeKind::FailedIn,
            EdgeKind::Supersedes,
        ] {
            let s = serde_json::to_string(&k).unwrap();
            let back: EdgeKind = serde_json::from_str(&s).unwrap();
            assert_eq!(back, k);
        }
        for o in [EdgeOrigin::Observed, EdgeOrigin::User, EdgeOrigin::Proposed] {
            let s = serde_json::to_string(&o).unwrap();
            let back: EdgeOrigin = serde_json::from_str(&s).unwrap();
            assert_eq!(back, o);
        }
        for st in [
            EdgeStatus::Confirmed,
            EdgeStatus::Candidate,
            EdgeStatus::Decayed,
        ] {
            let s = serde_json::to_string(&st).unwrap();
            let back: EdgeStatus = serde_json::from_str(&s).unwrap();
            assert_eq!(back, st);
        }
        let node = sample_node(NodeKind::Candidate, Some("k"), "title");
        let json = serde_json::to_string(&node).unwrap();
        let back: Node = serde_json::from_str(&json).unwrap();
        assert_eq!(back, node);
        let edge = sample_edge("a", "b", EdgeKind::Addresses);
        let json = serde_json::to_string(&edge).unwrap();
        let back: Edge = serde_json::from_str(&json).unwrap();
        assert_eq!(back, edge);
    }

    #[test]
    fn replay_last_write_wins_and_delete_op() {
        let (tmp, mut mind) = tmp_mind();
        let mut n = sample_node(NodeKind::Fact, Some("fact:one"), "first");
        n.body = "one".into();
        let saved = mind.upsert_node(n.clone()).unwrap();
        let mut n2 = saved.clone();
        n2.title = "second".into();
        mind.upsert_node(n2).unwrap();
        let reloaded = Mind::load_at(tmp.path()).unwrap();
        assert_eq!(reloaded.get(&saved.id).unwrap().title, "second");
        // Append a delete op manually.
        let del = format!("{}\n", json!({"op":"delete","id":saved.id}));
        let mut f = OpenOptions::new()
            .append(true)
            .open(tmp.path().join("nodes.jsonl"))
            .unwrap();
        f.write_all(del.as_bytes()).unwrap();
        let reloaded = Mind::load_at(tmp.path()).unwrap();
        assert!(reloaded.get(&saved.id).is_none());
    }

    #[test]
    fn garbage_lines_skipped_and_counted() {
        let (tmp, mut mind) = tmp_mind();
        let n = sample_node(NodeKind::Fact, Some("fact:garbage"), "valid");
        let saved = mind.upsert_node(n).unwrap();
        let mut f = OpenOptions::new()
            .append(true)
            .open(tmp.path().join("nodes.jsonl"))
            .unwrap();
        f.write_all(b"{not json}\n{\"op\":\"weird\"}\n").unwrap();
        let reloaded = Mind::load_at(tmp.path()).unwrap();
        assert!(reloaded.get(&saved.id).is_some());
        assert_eq!(reloaded.skipped_nodes, 2);
        assert_eq!(reloaded.stats().skipped_lines, 2);
    }

    #[test]
    fn bump_dedupes_key_and_accumulates_demand_occurrences_sessions() {
        let (_tmp, mut mind) = tmp_mind();
        let src = Source {
            origin: Origin::Session,
            reference: None,
        };
        let a = mind
            .bump(
                NodeKind::Gap,
                "missing_tool:fetch_pdf",
                "Missing tool: fetch_pdf",
                "body",
                1.0,
                src.clone(),
                Some("s1"),
            )
            .unwrap();
        let b = mind
            .bump(
                NodeKind::Gap,
                "missing_tool:fetch_pdf",
                "Missing tool: fetch_pdf",
                "body",
                1.0,
                src,
                Some("s2"),
            )
            .unwrap();
        assert_eq!(a.id, b.id);
        assert_eq!(b.demand, 2.0);
        assert_eq!(b.occurrences, 2);
        assert_eq!(b.sessions, vec!["s1".to_string(), "s2".to_string()]);
        assert_eq!(
            mind.find_by_key(NodeKind::Gap, "missing_tool:fetch_pdf")
                .unwrap()
                .id,
            a.id
        );
        let c = mind
            .bump(
                NodeKind::Gap,
                "missing_tool:fetch_pdf",
                "Missing tool: fetch_pdf",
                "body",
                1.0,
                Source::default(),
                Some("s2"),
            )
            .unwrap();
        assert_eq!(c.occurrences, 3);
        assert_eq!(c.sessions.len(), 2);
    }

    #[test]
    fn effective_demand_halves_at_14_days() {
        let mut n = sample_node(NodeKind::Gap, Some("k"), "t");
        n.demand = 8.0;
        n.last_reinforced = "2026-01-01T00:00:00Z".into();
        let start = parse_iso_secs(&n.last_reinforced).unwrap() as u128 * 1000;
        assert!((effective_demand(&n, start) - 8.0).abs() < 1e-9);
        let in_14 = start + 14 * 86_400_000;
        assert!((effective_demand(&n, in_14) - 4.0).abs() < 1e-9);
        let in_28 = start + 28 * 86_400_000;
        assert!((effective_demand(&n, in_28) - 2.0).abs() < 1e-9);
    }

    #[test]
    fn secret_nodes_and_missing_edge_nodes_rejected() {
        let (_tmp, mut mind) = tmp_mind();
        let mut n = sample_node(NodeKind::Fact, Some("secret"), "ok");
        n.body = "token sk-abcdefghijklmnopqrstuvwxyz123456".into();
        assert!(mind.upsert_node(n).unwrap_err().contains("secret"));
        let n = sample_node(NodeKind::Fact, Some("fact:ok"), "ok");
        let saved = mind.upsert_node(n).unwrap();
        let bad = sample_edge(&saved.id, "n_missing", EdgeKind::BelongsTo);
        assert!(mind.upsert_edge(bad).is_err());
        assert!(mind.neighbors(&saved.id).is_empty());
    }

    #[test]
    fn compact_preserves_state_and_search_filters_archived() {
        let (tmp, mut mind) = tmp_mind();
        let a = mind
            .upsert_node(sample_node(NodeKind::Fact, Some("fact:a"), "alpha note"))
            .unwrap();
        let mut b = mind
            .upsert_node(sample_node(NodeKind::Gap, Some("gap:b"), "beta alpha gap"))
            .unwrap();
        b.demand = 3.0;
        let b = mind.upsert_node(b).unwrap();
        let edge = sample_edge(&b.id, &a.id, EdgeKind::BelongsTo);
        mind.upsert_edge(edge).unwrap();
        let before = Mind::load_at(tmp.path()).unwrap();
        let count = before.stats().nodes;
        let (nc, ec) = mind.compact().unwrap();
        assert_eq!(nc, 2);
        assert_eq!(ec, 1);
        let after = Mind::load_at(tmp.path()).unwrap();
        assert_eq!(after.stats().nodes, count);
        assert_eq!(after.neighbors(&b.id).len(), 1);
        assert!(after.search("alpha", None, 5).iter().any(|n| n.id == a.id));
        mind.archive(&a.id).unwrap();
        let after_archive = Mind::load_at(tmp.path()).unwrap();
        assert!(
            after_archive
                .search("alpha", None, 5)
                .iter()
                .all(|n| n.id != a.id)
        );
        assert_eq!(
            after_archive.get(&a.id).unwrap().status,
            NodeStatus::Archived
        );
    }

    #[test]
    fn two_minds_appending_same_dir_see_both_writes() {
        let (tmp, mut mind1) = tmp_mind();
        let mut mind2 = Mind::load_at(tmp.path()).unwrap();
        let a = mind1
            .upsert_node(sample_node(NodeKind::Fact, Some("fact:a"), "from one"))
            .unwrap();
        let b = mind2
            .upsert_node(sample_node(NodeKind::Fact, Some("fact:b"), "from two"))
            .unwrap();
        let reloaded = Mind::load_at(tmp.path()).unwrap();
        assert!(reloaded.get(&a.id).is_some());
        assert!(reloaded.get(&b.id).is_some());
    }
}
