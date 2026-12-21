//! v0.14 Scout: HTTPS-GET-only research of Mind Gaps into Candidates + Sheets.

pub mod license;
pub mod net;
pub mod sources;
pub mod think;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::config::{Config, HarnessPaths};
use crate::memory;
use crate::mind::{
    self, Edge, EdgeKind, EdgeOrigin, EdgeStatus, Node, NodeKind, NodeStatus, Origin, Source,
};
use crate::scout::license::LicenseGate;
use crate::scout::net::{ScoutNet, scout_get};
use crate::scout::sources::RawHit;
use crate::scout::think::SheetDraft;
use crate::util::{harness_home, truncate_chars, unix_millis, utc_now_iso};

pub const EXPLORE_SEEDS: &[&str] = &[
    "mcp server",
    "llm agent framework",
    "agent memory",
    "local llm tooling",
    "rust llm",
    "code agent harness",
];

#[derive(Clone, Debug, Default)]
pub struct ScoutOptions {
    /// Workspace root (for trust/config, stack summary, and the run log).
    pub root: PathBuf,
    pub dry_run: bool,
    pub gap: Option<String>,
    pub explore_only: bool,
    pub no_explore: bool,
    pub targets: Option<usize>,
}

impl ScoutOptions {
    pub fn for_workspace(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ScoutCandidateSummary {
    pub name: String,
    pub url: String,
    pub source: String,
    pub license_source: String,
    pub license_verified: bool,
    pub build_eligible: bool,
    pub relevance: f64,
    #[serde(default)]
    pub gap_id: Option<String>,
    pub explore: bool,
    pub has_sheet: bool,
    #[serde(default)]
    pub candidate_id: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ScoutReport {
    pub run_id: String,
    pub dry_run: bool,
    pub targets_researched: usize,
    pub targets_skipped_cooldown: usize,
    pub explore_researched: usize,
    pub candidates_added: usize,
    pub candidates_updated: usize,
    pub sheets_written: usize,
    pub license_verified: usize,
    pub build_eligible: usize,
    pub sources_exhausted: Vec<String>,
    pub budget_ended: Option<String>,
    pub duration_ms: u128,
    pub fallback_mode: bool,
    pub model_route: Option<String>,
    pub queries_generated: usize,
    pub hits_seen: usize,
    pub filtered_low_relevance: usize,
    pub filtered_quality_floor: usize,
    pub filtered_duplicate: usize,
    pub parse_errors: usize,
    pub model_errors: usize,
    pub fetches_used: usize,
    pub model_calls_used: usize,
    pub candidates: Vec<ScoutCandidateSummary>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct ScoutLastEntry {
    #[serde(default)]
    pub(crate) at: String,
    #[serde(default)]
    pub(crate) demand_at: f64,
}

fn compact_utc_stamp() -> String {
    let iso = utc_now_iso();
    let digits: String = iso.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    let millis = unix_millis() % 1000;
    format!("{digits}-{millis:03}")
}

fn now_epoch_secs() -> u64 {
    crate::mind::parse_iso_secs(&utc_now_iso()).unwrap_or(0)
}

pub(crate) fn load_scout_last(mind_dir: &std::path::Path) -> BTreeMap<String, ScoutLastEntry> {
    let Some(m) = mind::Mind::load_at(mind_dir).ok() else {
        return BTreeMap::new();
    };
    let Some(v) = m.counter_json("scout:last") else {
        return BTreeMap::new();
    };
    serde_json::from_value::<BTreeMap<String, ScoutLastEntry>>(v).unwrap_or_default()
}

pub(crate) fn cooldown_blocks(
    entry: &ScoutLastEntry,
    current_effective_demand: f64,
    cooldown_days: u64,
    now_secs: u64,
) -> bool {
    if cooldown_days == 0 {
        return false;
    }
    let Some(at) = crate::mind::parse_iso_secs(&entry.at) else {
        return false;
    };
    let age = now_secs.saturating_sub(at);
    if age >= cooldown_days.saturating_mul(86_400) {
        return false;
    }
    // Bypass cooldown when effective demand rose >= 1.0 since the last scout.
    let rise = current_effective_demand - entry.demand_at;
    rise < 0.99
}

fn update_scout_last(
    mind_dir: &std::path::Path,
    gap_id: &str,
    demand_at: f64,
) -> Result<(), String> {
    mind::with_mind_lock(mind_dir, |m| {
        let mut map = m
            .counter_json("scout:last")
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        map.insert(
            gap_id.to_string(),
            json!({"at": utc_now_iso(), "demand_at": demand_at}),
        );
        m.set_counter_json("scout:last", Value::Object(map))
    })
}

fn date_days_ago(days: u64) -> String {
    let now = now_epoch_secs();
    let z = (now / 86_400) as i64 - days as i64;
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}")
}

fn insert_meta(map: &mut Map<String, Value>, key: &str, value: Value) {
    map.insert(key.to_string(), value);
}

#[allow(clippy::too_many_arguments)]
fn candidate_node(
    existing: Option<&Node>,
    hit: &RawHit,
    key: &str,
    gate: &LicenseGate,
    meta: Map<String, Value>,
    tags: Vec<String>,
    run_id: &str,
    now: &str,
) -> Node {
    let title = if hit.name.trim().is_empty() {
        mind::canonical_candidate_url(&hit.url)
    } else {
        hit.name.trim().to_string()
    };
    let title = truncate_chars(&title, mind::TITLE_LIMIT);
    let body = truncate_chars(hit.description.trim(), mind::BODY_LIMIT);
    let source = Source {
        origin: Origin::Scout,
        reference: Some(run_id.to_string()),
    };
    if let Some(e) = existing {
        let mut n = e.clone();
        n.kind = NodeKind::Candidate;
        n.key = Some(key.to_string());
        n.title = title;
        n.body = body;
        n.tags = tags;
        n.source = source;
        n.status = NodeStatus::Active;
        n.pull = 0.0;
        n.license = gate.spdx.clone();
        n.url = Some(mind::canonical_candidate_url(&hit.url));
        n.updated = now.to_string();
        n.last_reinforced = now.to_string();
        n.meta = meta;
        n
    } else {
        Node {
            id: String::new(),
            kind: NodeKind::Candidate,
            key: Some(key.to_string()),
            title,
            body,
            tags,
            source,
            status: NodeStatus::Active,
            demand: 0.0,
            pull: 0.0,
            license: gate.spdx.clone(),
            url: Some(mind::canonical_candidate_url(&hit.url)),
            occurrences: 1,
            sessions: Vec::new(),
            created: now.to_string(),
            updated: now.to_string(),
            last_reinforced: now.to_string(),
            meta,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn sheet_node(
    existing: Option<&Node>,
    key: &str,
    hit: &RawHit,
    body: String,
    sheet: &SheetDraft,
    candidate_id: &str,
    model: &str,
    run_id: &str,
    now: &str,
) -> Node {
    let mut meta = Map::new();
    insert_meta(&mut meta, "candidate_id", json!(candidate_id));
    insert_meta(&mut meta, "needs_exec", json!(sheet.needs_exec));
    insert_meta(&mut meta, "needs_network", json!(sheet.needs_network));
    insert_meta(&mut meta, "needs_write", json!(sheet.needs_write));
    insert_meta(&mut meta, "confidence", json!(sheet.confidence));
    insert_meta(&mut meta, "model", json!(model));
    let source = Source {
        origin: Origin::Scout,
        reference: Some(run_id.to_string()),
    };
    let title = truncate_chars(&format!("Sheet: {}", hit.name.trim()), mind::TITLE_LIMIT);
    if let Some(e) = existing {
        let mut n = e.clone();
        n.kind = NodeKind::Sheet;
        n.key = Some(key.to_string());
        n.title = title;
        n.body = body;
        n.tags.clear();
        n.source = source;
        n.status = NodeStatus::Active;
        n.pull = 0.0;
        n.license = None;
        n.url = None;
        n.updated = now.to_string();
        n.last_reinforced = now.to_string();
        n.meta = meta;
        n
    } else {
        Node {
            id: String::new(),
            kind: NodeKind::Sheet,
            key: Some(key.to_string()),
            title,
            body,
            tags: Vec::new(),
            source,
            status: NodeStatus::Active,
            demand: 0.0,
            pull: 0.0,
            license: None,
            url: None,
            occurrences: 1,
            sessions: Vec::new(),
            created: now.to_string(),
            updated: now.to_string(),
            last_reinforced: now.to_string(),
            meta,
        }
    }
}

fn add_edge(
    mind: &mut mind::Mind,
    from: &str,
    to: &str,
    kind: EdgeKind,
    confidence: f64,
) -> Result<(), String> {
    let edge = Edge {
        id: String::new(),
        from: from.to_string(),
        to: to.to_string(),
        kind,
        confidence,
        origin: EdgeOrigin::Observed,
        status: EdgeStatus::Confirmed,
        created: String::new(),
        last_reinforced: String::new(),
        meta: serde_json::Map::new(),
    };
    mind.upsert_edge(edge)?;
    Ok(())
}

fn capability_names(mind: &mind::Mind) -> HashSet<String> {
    let norm = |s: &str| {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .flat_map(|c| c.to_lowercase())
            .collect::<String>()
    };
    let mut out = HashSet::new();
    for n in mind.all_nodes() {
        if n.kind != NodeKind::Capability {
            continue;
        }
        out.insert(norm(&n.title));
        if let Some(k) = &n.key {
            if let Some(name) = k.rsplit(':').next() {
                out.insert(norm(name));
            }
        }
    }
    out
}

fn hit_matches_capability(hit: &RawHit, caps: &HashSet<String>) -> bool {
    let norm = |s: &str| {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .flat_map(|c| c.to_lowercase())
            .collect::<String>()
    };
    let name = hit.name.rsplit('/').next().unwrap_or(&hit.name);
    caps.contains(&norm(name)) && !norm(name).is_empty()
}

fn apply_repo_enrichment(hit: &mut RawHit, v: &Value) -> String {
    let mut branch = "HEAD".to_string();
    if let Some(s) = v.get("description").and_then(|x| x.as_str()) {
        let s = s.trim();
        if !s.is_empty() {
            hit.description = truncate_chars(s, 1000);
        }
    }
    if let Some(n) = v.get("stargazers_count").and_then(|x| x.as_u64()) {
        hit.stars = n;
    }
    if let Some(s) = v.get("pushed_at").and_then(|x| x.as_str()) {
        if !s.trim().is_empty() {
            hit.last_activity = s.trim().to_string();
        }
    }
    if let Some(b) = v.get("archived").and_then(|x| x.as_bool()) {
        hit.archived = b;
    }
    if let Some(s) = v.get("language").and_then(|x| x.as_str()) {
        hit.language = s.trim().to_string();
    }
    if let Some(spdx) = v
        .get("license")
        .and_then(|l| l.get("spdx_id"))
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("noassertion"))
    {
        hit.declared_license = Some(spdx.to_string());
    }
    if let Some(b) = v.get("default_branch").and_then(|x| x.as_str()) {
        if !b.trim().is_empty() {
            branch = b.trim().to_string();
        }
    }
    branch
}

enum CandidateMode {
    Targeted {
        gap_id: String,
        gap_title: String,
        relevance: f64,
    },
    Explore {
        relevance: f64,
        best_gap: Option<(String, String, f64)>,
    },
}

struct Runner {
    paths: HarnessPaths,
    mind_dir: PathBuf,
    cfg: Config,
    net: ScoutNet,
    route: Option<crate::orchestrator::Route>,
    model_usable: bool,
    fallback_mode: bool,
    think_flag_supported: bool,
    run_id: String,
    dry_run: bool,
    report: ScoutReport,
    model_calls: usize,
    budget_ended: Option<String>,
    logged_exhausted: HashSet<String>,
    start: Instant,
    no_explore: bool,
    explore_only: bool,
}

impl Runner {
    fn log(&self, event: Value) {
        let _ = memory::log_event(&self.paths, &self.run_id, event);
    }

    fn log_think_flag_if_disabled(&mut self, was_supported: bool) {
        if was_supported && !self.think_flag_supported {
            self.log(json!({"type": "scout_think_flag_unsupported"}));
        }
    }

    fn log_parse_error(&mut self, phase: &str, e: &think::ScoutCallError) {
        self.report.parse_errors += 1;
        let raw = e.reply.as_deref().unwrap_or("");
        let head = truncate_chars(&mind::neutralize_for_prompt(raw), 200);
        self.log(json!({
            "type": "scout_parse_error",
            "phase": phase,
            "error": truncate_chars(&e.message, 300),
            "reply_head": head,
            "reply_len": raw.chars().count(),
        }));
    }

    fn drain_exhausted(&mut self) {
        for s in self.net.exhausted_sources() {
            if self.logged_exhausted.insert(s.clone()) {
                self.log(json!({"type": "scout_source_exhausted", "source": s}));
                self.report.sources_exhausted.push(s);
            }
        }
    }

    fn stop_budget(&mut self, budget: &str) {
        if self.budget_ended.is_none() {
            self.budget_ended = Some(budget.to_string());
            self.log(json!({"type": "scout_skip", "reason": "budget", "budget": budget}));
        }
    }

    fn check_time(&mut self) -> bool {
        if self.start.elapsed().as_secs() >= self.cfg.mind.scout.max_minutes.saturating_mul(60) {
            self.stop_budget("max_minutes");
            true
        } else {
            false
        }
    }

    fn can_fetch(&mut self) -> bool {
        if self.check_time() {
            return false;
        }
        if self.net.request_times().len() >= self.cfg.mind.scout.max_fetches {
            self.stop_budget("max_fetches");
            return false;
        }
        true
    }

    fn model_call_allowed(&mut self) -> bool {
        if self.model_calls >= self.cfg.mind.scout.max_model_calls {
            self.stop_budget("max_model_calls");
            return false;
        }
        self.model_calls += 1;
        true
    }

    fn budget_hit(&self) -> bool {
        self.budget_ended.is_some()
    }

    fn queries_for(&mut self, gap_title: &str, gap_body: &str, stack: &str) -> Vec<String> {
        if self.model_usable {
            if !self.model_call_allowed() {
                return think::fallback_queries(gap_title);
            }
            let was_supported = self.think_flag_supported;
            let res = match self.route.as_ref() {
                Some(route) => think::generate_queries(
                    route,
                    gap_title,
                    gap_body,
                    stack,
                    self.cfg.mind.scout.max_tokens,
                    &mut self.think_flag_supported,
                ),
                None => Err(think::ScoutCallError::model("no model route")),
            };
            self.log_think_flag_if_disabled(was_supported);
            match res {
                Ok(q) => q,
                Err(e) if e.parse => {
                    self.log_parse_error("queries", &e);
                    think::fallback_queries(gap_title)
                }
                Err(e) => {
                    self.report.model_errors += 1;
                    self.log(json!({
                        "type": "scout_skip",
                        "reason": "model_error",
                        "phase": "queries",
                        "error": truncate_chars(&e.message, 300),
                    }));
                    self.model_usable = false;
                    self.fallback_mode = true;
                    think::fallback_queries(gap_title)
                }
            }
        } else {
            think::fallback_queries(gap_title)
        }
    }

    fn score_hits(
        &mut self,
        gap_title: &str,
        gap_body: &str,
        hits: &[RawHit],
    ) -> HashMap<String, f64> {
        if hits.is_empty() {
            return HashMap::new();
        }
        if self.model_usable {
            if self.model_call_allowed() {
                let was_supported = self.think_flag_supported;
                let res = match self.route.as_ref() {
                    Some(route) => think::generate_relevance(
                        route,
                        gap_title,
                        gap_body,
                        hits,
                        self.cfg.mind.scout.max_tokens,
                        &mut self.think_flag_supported,
                    ),
                    None => Err(think::ScoutCallError::model("no model route")),
                };
                self.log_think_flag_if_disabled(was_supported);
                match res {
                    Ok(scores) => {
                        let mut map: HashMap<String, f64> = HashMap::new();
                        for (u, s) in scores {
                            let entry = map.entry(u).or_insert(0.0);
                            if s > *entry {
                                *entry = s;
                            }
                        }
                        return map;
                    }
                    Err(e) if e.parse => {
                        self.log_parse_error("relevance", &e);
                        return think::fallback_scores(gap_title, gap_body, hits);
                    }
                    Err(e) => {
                        self.report.model_errors += 1;
                        self.log(json!({
                            "type": "scout_skip",
                            "reason": "model_error",
                            "phase": "relevance",
                            "error": truncate_chars(&e.message, 300),
                        }));
                        self.model_usable = false;
                        self.fallback_mode = true;
                        return think::fallback_scores(gap_title, gap_body, hits);
                    }
                }
            }
            return think::fallback_scores(gap_title, gap_body, hits);
        }
        think::fallback_scores(gap_title, gap_body, hits)
    }

    fn search_queries(
        &mut self,
        queries: &[String],
        source_names: &[String],
        limit: usize,
    ) -> Vec<RawHit> {
        let existing_mind = mind::Mind::load_at(&self.mind_dir).ok();
        let caps = existing_mind
            .as_ref()
            .map(capability_names)
            .unwrap_or_default();
        let mut seen_keys: HashSet<String> = HashSet::new();
        let mut hits: Vec<RawHit> = Vec::new();
        self.report.queries_generated += queries.len();
        for q in queries {
            if self.check_time() || self.budget_hit() {
                break;
            }
            for source in source_names {
                let source = source.trim().to_ascii_lowercase();
                if !sources::ALL_SOURCES.contains(&source.as_str()) {
                    continue;
                }
                if self.check_time() {
                    break;
                }
                if self.net.request_times().len() >= self.cfg.mind.scout.max_fetches {
                    self.stop_budget("max_fetches");
                    break;
                }
                if self.net.is_exhausted(&source) {
                    continue;
                }
                match sources::search_source(&source, q, limit, &self.net) {
                    Ok(found) => {
                        self.report.hits_seen += found.len();
                        for h in found {
                            if hit_matches_capability(&h, &caps) {
                                continue;
                            }
                            let key = mind::candidate_key(&h.url);
                            if seen_keys.insert(key) {
                                hits.push(h);
                            } else {
                                self.report.filtered_duplicate += 1;
                            }
                            if hits.len() >= 12 {
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        self.log(json!({
                            "type": "scout_skip",
                            "reason": "source_error",
                            "source": source,
                            "error": truncate_chars(&e, 300),
                        }));
                    }
                }
                self.drain_exhausted();
                if hits.len() >= 12 || self.budget_hit() {
                    break;
                }
            }
            if hits.len() >= 12 || self.budget_hit() {
                break;
            }
        }
        hits.truncate(8);
        hits
    }

    fn enrich_hit(&mut self, hit: &mut RawHit) -> (LicenseGate, String) {
        let mut gate = license::declared_or_none(hit.declared_license.as_deref());
        let mut readme = String::new();
        let owner_repo =
            license::github_owner_repo(&hit.url).or_else(|| license::github_owner_repo(&hit.name));
        let Some((owner, repo)) = owner_repo else {
            return (gate, readme);
        };
        let mut branch = "HEAD".to_string();
        // Structured repo API enrichment (best-effort).
        if self.can_fetch() {
            let url = self.net.source_url(
                "github",
                &format!(
                    "repos/{}/{}",
                    sources::percent_encode(&owner),
                    sources::percent_encode(&repo)
                ),
            );
            match scout_get(&url, &self.net) {
                Ok(res) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&res.body) {
                        branch = apply_repo_enrichment(hit, &v);
                    }
                }
                Err(e) => {
                    self.log(json!({
                        "type": "scout_skip",
                        "reason": "repo_enrich_error",
                        "error": truncate_chars(&e, 240),
                    }));
                }
            }
            self.drain_exhausted();
        }
        // License gate: structured license API + actual LICENSE text check.
        if self.can_fetch() {
            match license::check_github_candidate(
                &owner,
                &repo,
                hit.declared_license.as_deref(),
                hit.archived,
                &hit.last_activity,
                &self.cfg.mind.scout.license_allow,
                &self.net,
            ) {
                Ok(g) => gate = g,
                Err(e) => {
                    self.log(json!({
                        "type": "scout_skip",
                        "reason": "license_fetch_error",
                        "error": truncate_chars(&e, 240),
                    }));
                    gate = license::declared_or_none(hit.declared_license.as_deref());
                }
            }
            self.drain_exhausted();
        }
        // README excerpt (bounded, raw.githubusercontent.com or loopback fixture).
        if self.model_usable && self.can_fetch() {
            let raw_url = self.net.source_url(
                "raw",
                &format!(
                    "{}/{}/{}/README.md",
                    sources::percent_encode(&owner),
                    sources::percent_encode(&repo),
                    sources::percent_encode(&branch)
                ),
            );
            match scout_get(&raw_url, &self.net) {
                Ok(res) => {
                    readme = res.body.chars().take(think::README_MAX_CHARS).collect();
                }
                Err(e) => {
                    self.log(json!({
                        "type": "scout_skip",
                        "reason": "readme_fetch_error",
                        "error": truncate_chars(&e, 240),
                    }));
                }
            }
            self.drain_exhausted();
        }
        (gate, readme)
    }

    fn sheet_for(&mut self, gap_title: &str, hit: &RawHit, readme: &str) -> Option<SheetDraft> {
        if !self.model_usable {
            return None;
        }
        if !self.model_call_allowed() {
            return None;
        }
        let was_supported = self.think_flag_supported;
        let res = match self.route.as_ref() {
            Some(route) => think::generate_sheet(
                route,
                gap_title,
                &hit.name,
                &hit.description,
                readme,
                self.cfg.mind.scout.max_tokens,
                &mut self.think_flag_supported,
            ),
            None => Err(think::ScoutCallError::model("no model route")),
        };
        self.log_think_flag_if_disabled(was_supported);
        match res {
            Ok(sheet) => Some(sheet),
            Err(e) if e.parse => {
                self.log_parse_error("sheet", &e);
                None
            }
            Err(e) => {
                self.report.model_errors += 1;
                self.log(json!({
                    "type": "scout_skip",
                    "reason": "model_error",
                    "phase": "sheet",
                    "error": truncate_chars(&e.message, 300),
                }));
                self.model_usable = false;
                self.fallback_mode = true;
                None
            }
        }
    }

    fn process_candidate(&mut self, mut hit: RawHit, mode: CandidateMode) -> Result<(), String> {
        let (gate, readme) = self.enrich_hit(&mut hit);
        let (gap_id, gap_title, relevance, explore, _best_gap) = match &mode {
            CandidateMode::Targeted {
                gap_id,
                gap_title,
                relevance,
            } => (
                Some(gap_id.clone()),
                gap_title.clone(),
                *relevance,
                false,
                None,
            ),
            CandidateMode::Explore {
                relevance,
                best_gap,
            } => (
                best_gap.as_ref().map(|b| b.0.clone()),
                best_gap
                    .as_ref()
                    .map(|b| b.1.clone())
                    .unwrap_or_else(|| "Exploration".to_string()),
                *relevance,
                true,
                best_gap.clone(),
            ),
        };
        let sheet = self.sheet_for(&gap_title, &hit, &readme);
        let key = mind::candidate_key(&hit.url);
        let mut tags: Vec<String> = Vec::new();
        if !gate.license_verified {
            tags.push("license-blocked".to_string());
        }
        if sheet.is_none() {
            tags.push("no-sheet".to_string());
        }
        if explore {
            tags.push("explore".to_string());
        }
        let now = utc_now_iso();
        let integration = sheet
            .as_ref()
            .map(|s| s.integration.clone())
            .unwrap_or_else(|| "unknown".to_string());
        let mut meta = Map::new();
        insert_meta(&mut meta, "source", json!(hit.source));
        insert_meta(&mut meta, "stars", json!(hit.stars));
        insert_meta(&mut meta, "last_activity", json!(hit.last_activity));
        insert_meta(&mut meta, "archived", json!(hit.archived));
        insert_meta(&mut meta, "language", json!(hit.language));
        insert_meta(&mut meta, "license_source", json!(gate.license_source));
        insert_meta(&mut meta, "license_verified", json!(gate.license_verified));
        insert_meta(&mut meta, "build_eligible", json!(gate.build_eligible));
        insert_meta(&mut meta, "integration", json!(integration));
        insert_meta(&mut meta, "scouted_at", json!(now));
        insert_meta(&mut meta, "scout_run", json!(self.run_id));
        insert_meta(&mut meta, "explore", json!(explore));
        let model_name = self
            .route
            .as_ref()
            .map(|r| r.info.model.clone())
            .unwrap_or_else(|| "fallback".to_string());
        let run_id = self.run_id.clone();
        let dry_run = self.dry_run;
        let mind_dir = self.mind_dir.clone();
        let sheet_ref = sheet.clone();
        let hit_for_write = hit.clone();
        let mode_for_write = match &mode {
            CandidateMode::Targeted {
                gap_id, relevance, ..
            } => CandidateWriteMode::Targeted {
                gap_id: gap_id.clone(),
                relevance: *relevance,
            },
            CandidateMode::Explore {
                relevance,
                best_gap,
            } => CandidateWriteMode::Explore {
                relevance: *relevance,
                best_gap: best_gap.clone(),
            },
        };

        let outcome = if dry_run {
            let existing = mind::Mind::load_at(&mind_dir)
                .ok()
                .and_then(|m| m.find_by_key(NodeKind::Candidate, &key).cloned());
            CandidateWriteOutcome {
                added: existing.is_none(),
                sheet_written: sheet_ref.is_some(),
                saved_id: existing.map(|n| n.id),
            }
        } else {
            mind::with_mind_lock(&mind_dir, |m| {
                let existing = m.find_by_key(NodeKind::Candidate, &key).cloned();
                let added = existing.is_none();
                let candidate = candidate_node(
                    existing.as_ref(),
                    &hit_for_write,
                    &key,
                    &gate,
                    meta,
                    tags,
                    &run_id,
                    &now,
                );
                let saved_candidate = m.upsert_node(candidate)?;
                let mut sheet_written = false;
                if let Some(sh) = &sheet_ref {
                    let skey = mind::sheet_key(&saved_candidate.id);
                    let existing_sheet = m.find_by_key(NodeKind::Sheet, &skey).cloned();
                    let body = think::render_sheet_body(sh);
                    let sn = sheet_node(
                        existing_sheet.as_ref(),
                        &skey,
                        &hit_for_write,
                        body,
                        sh,
                        &saved_candidate.id,
                        &model_name,
                        &run_id,
                        &now,
                    );
                    let saved_sheet = m.upsert_node(sn)?;
                    add_edge(
                        m,
                        &saved_sheet.id,
                        &saved_candidate.id,
                        EdgeKind::BelongsTo,
                        1.0,
                    )?;
                    sheet_written = true;
                }
                match &mode_for_write {
                    CandidateWriteMode::Targeted { gap_id, relevance } => {
                        add_edge(
                            m,
                            &saved_candidate.id,
                            gap_id,
                            EdgeKind::Addresses,
                            relevance.clamp(0.0, 0.8),
                        )?;
                    }
                    CandidateWriteMode::Explore {
                        relevance,
                        best_gap,
                    } => {
                        if let Some((bg_id, _, _)) = best_gap {
                            if *relevance >= 0.6 {
                                add_edge(
                                    m,
                                    &saved_candidate.id,
                                    bg_id,
                                    EdgeKind::Addresses,
                                    relevance.clamp(0.0, 0.8),
                                )?;
                            } else if *relevance >= 0.4 {
                                add_edge(
                                    m,
                                    &saved_candidate.id,
                                    bg_id,
                                    EdgeKind::SimilarTo,
                                    relevance.clamp(0.0, 0.6),
                                )?;
                            }
                        }
                    }
                }
                Ok(CandidateWriteOutcome {
                    added,
                    sheet_written,
                    saved_id: Some(saved_candidate.id),
                })
            })?
        };
        if outcome.added {
            self.report.candidates_added += 1;
        } else {
            self.report.candidates_updated += 1;
        }
        if outcome.sheet_written {
            self.report.sheets_written += 1;
        }
        if gate.license_verified {
            self.report.license_verified += 1;
        }
        if gate.build_eligible {
            self.report.build_eligible += 1;
        }
        let summary = ScoutCandidateSummary {
            name: hit.name.clone(),
            url: hit.url.clone(),
            source: hit.source.clone(),
            license_source: gate.license_source.clone(),
            license_verified: gate.license_verified,
            build_eligible: gate.build_eligible,
            relevance,
            gap_id: gap_id.clone(),
            explore,
            has_sheet: outcome.sheet_written,
            candidate_id: outcome.saved_id.clone(),
            dry_run,
        };
        self.report.candidates.push(summary);
        self.log(json!({
            "type": mind::events::CANDIDATE_ADDED,
            "name": hit.name,
            "url": hit.url,
            "key": key,
            "added": outcome.added,
            "dry_run": dry_run,
            "license_source": gate.license_source,
            "license_verified": gate.license_verified,
            "build_eligible": gate.build_eligible,
            "explore": explore,
            "gap_id": gap_id,
        }));
        if outcome.sheet_written {
            self.log(json!({
                "type": mind::events::SHEET_ADDED,
                "candidate_id": outcome.saved_id,
                "name": hit.name,
                "dry_run": dry_run,
            }));
        }
        Ok(())
    }

    fn research_gap(
        &mut self,
        gap_node: &Node,
        gap_eff: f64,
        stack_summary: &str,
    ) -> Result<(), String> {
        let queries = self.queries_for(&gap_node.title, &gap_node.body, stack_summary);
        let mut target_sources: Vec<String> = self
            .cfg
            .mind
            .scout
            .sources
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| s != "hn" && !s.is_empty())
            .collect();
        target_sources.dedup();
        let limit = (self.cfg.mind.scout.per_target_candidates * 2).clamp(3, 10);
        let hits = self.search_queries(&queries, &target_sources, limit);
        let scores = self.score_hits(&gap_node.title, &gap_node.body, &hits);
        let mut scored: Vec<(RawHit, f64)> = Vec::new();
        for h in hits {
            let rel = *scores.get(h.url.trim()).unwrap_or(&0.0);
            if rel >= 0.35 {
                scored.push((h, rel));
            } else {
                self.report.filtered_low_relevance += 1;
            }
        }
        scored.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.0.stars.cmp(&a.0.stars))
                .then_with(|| a.0.url.cmp(&b.0.url))
        });
        scored.truncate(self.cfg.mind.scout.per_target_candidates);
        for (hit, rel) in scored {
            self.process_candidate(
                hit,
                CandidateMode::Targeted {
                    gap_id: gap_node.id.clone(),
                    gap_title: gap_node.title.clone(),
                    relevance: rel.clamp(0.0, 1.0),
                },
            )?;
            if self.budget_hit() {
                break;
            }
        }
        if !self.dry_run && !self.budget_hit() {
            update_scout_last(&self.mind_dir, &gap_node.id, gap_eff)?;
        }
        Ok(())
    }

    fn run_exploration(
        &mut self,
        top_gaps: &[mind::GapInfo],
        stack_summary: &str,
    ) -> Result<(), String> {
        let max_targets = self.cfg.mind.scout.max_targets.max(1);
        let ratio = self.cfg.mind.scout.explore_ratio;
        let slots = self.explore_slots(max_targets, ratio);
        if slots == 0 {
            return Ok(());
        }
        let gap_title_list: Vec<String> =
            top_gaps.iter().take(10).map(|g| g.title.clone()).collect();
        let combined_titles = gap_title_list.join("; ");
        let mut gap_nodes: Vec<(String, String, String)> = Vec::new();
        if let Ok(m) = mind::Mind::load_at(&self.mind_dir) {
            for g in top_gaps.iter().take(10) {
                if let Some(n) = m.get(&g.id) {
                    gap_nodes.push((n.id.clone(), n.title.clone(), n.body.clone()));
                }
            }
        }
        let sources_list: Vec<String> = self
            .cfg
            .mind
            .scout
            .sources
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        let limit = (self.cfg.mind.scout.per_target_candidates * 2).clamp(3, 10);
        let today_offset = (now_epoch_secs() / 86_400) as usize;
        for slot in 0..slots {
            if self.check_time() || self.budget_hit() {
                break;
            }
            let seed = EXPLORE_SEEDS[(today_offset + slot) % EXPLORE_SEEDS.len()];
            let mut queries = vec![seed.to_string()];
            if slot == 0 && sources_list.iter().any(|s| s == "github") {
                queries.push(format!("created:>={} topic:mcp", date_days_ago(30)));
            }
            let mut hits = self.search_queries(&queries, &sources_list, limit);
            if slot == 0
                && sources_list.iter().any(|s| s == "hn")
                && self.can_fetch()
                && !self.net.is_exhausted("hn")
            {
                if let Ok(hn_hits) = sources::search_source("hn", "mcp", limit, &self.net) {
                    self.report.hits_seen += hn_hits.len();
                    let mut seen: HashSet<String> =
                        hits.iter().map(|h| mind::candidate_key(&h.url)).collect();
                    for h in hn_hits {
                        if seen.insert(mind::candidate_key(&h.url)) {
                            hits.push(h);
                        } else {
                            self.report.filtered_duplicate += 1;
                        }
                    }
                }
                self.drain_exhausted();
            }
            let now_secs = now_epoch_secs();
            let min_stars = self.cfg.mind.scout.explore_min_stars;
            // Exploration storage uses a quality floor, not relevance. A fresh
            // mind has no gap to score against, so relevance must not drop hits.
            let mut dropped_quality = 0usize;
            hits.retain(|h| {
                let floor = if h.source.eq_ignore_ascii_case("hn") {
                    10
                } else {
                    min_stars
                };
                let keep = !h.archived
                    && license::within_18_months(&h.last_activity, now_secs)
                    && h.stars >= floor;
                if !keep {
                    dropped_quality += 1;
                }
                keep
            });
            self.report.filtered_quality_floor += dropped_quality;
            hits.sort_by(|a, b| b.stars.cmp(&a.stars).then_with(|| a.url.cmp(&b.url)));
            hits.truncate(self.cfg.mind.scout.per_target_candidates.max(1));
            let scores = if gap_nodes.is_empty() {
                HashMap::new()
            } else {
                self.score_hits(&combined_titles, "", &hits)
            };
            let scored: Vec<(RawHit, f64)> = hits
                .into_iter()
                .map(|h| {
                    let rel = *scores.get(h.url.trim()).unwrap_or(&0.0);
                    (h, rel.clamp(0.0, 1.0))
                })
                .collect();
            let mut any = false;
            for (hit, rel) in scored {
                any = true;
                let mut best_gap: Option<(String, String, f64)> = None;
                for (gid, gtitle, gbody) in &gap_nodes {
                    let s = think::fallback_relevance(gtitle, gbody, &hit);
                    if best_gap.as_ref().map(|b| s > b.2).unwrap_or(true) {
                        best_gap = Some((gid.clone(), gtitle.clone(), s));
                    }
                }
                self.process_candidate(
                    hit,
                    CandidateMode::Explore {
                        relevance: rel,
                        best_gap,
                    },
                )?;
                if self.budget_hit() {
                    break;
                }
            }
            if any {
                self.report.explore_researched += 1;
            }
            let _ = stack_summary;
            if self.budget_hit() {
                break;
            }
        }
        Ok(())
    }

    fn explore_slots(&self, max_targets: usize, ratio: f64) -> usize {
        if self.no_explore && !self.explore_only {
            return 0;
        }
        if ratio <= 0.0 {
            if self.explore_only { 1 } else { 0 }
        } else {
            ((max_targets as f64) * ratio).ceil().max(1.0) as usize
        }
    }
}

struct CandidateWriteOutcome {
    added: bool,
    sheet_written: bool,
    saved_id: Option<String>,
}

enum CandidateWriteMode {
    Targeted {
        gap_id: String,
        relevance: f64,
    },
    Explore {
        relevance: f64,
        best_gap: Option<(String, String, f64)>,
    },
}

/// Run one scout research pass. `dry_run` does everything (network/model calls,
/// run log) except mind writes and `scout:last` cooldown updates.
pub fn run(opts: ScoutOptions) -> Result<ScoutReport, String> {
    let start = Instant::now();
    let root = if opts.root.as_os_str().is_empty() {
        std::env::current_dir().map_err(|e| format!("current directory: {e}"))?
    } else {
        opts.root.clone()
    };
    let paths = HarnessPaths::new(&root);
    let trusted = crate::config::is_trusted(&paths.root);
    let (cfg, _warnings) = paths.load_config().effective_for_trust(trusted);
    if !opts.dry_run && !cfg.mind.scout.enabled {
        return Err(
            "scout is disabled: set mind.scout.enabled=true in trusted workspace config, or pass --dry-run"
                .to_string(),
        );
    }
    let mind_dir = harness_home().join("mind");
    if !opts.dry_run && mind_dir.join("nodes.jsonl").is_file() {
        let _ = crate::mind::with_mind_lock(&mind_dir, |m| m.prune_everyday_gaps());
    }
    let run_id = format!("scout-{}", compact_utc_stamp());
    let stack_summary = crate::detect::load_project_state(&paths)
        .or_else(|| crate::detect::scan_project(&paths.root).ok())
        .map(|info| {
            let stacks: Vec<String> = info
                .stacks
                .iter()
                .map(|s| format!("{} ({})", s.kind, s.name))
                .collect();
            let langs: Vec<String> = info
                .languages
                .iter()
                .map(|l| format!("{} ({} files)", l.language, l.files))
                .collect();
            format!(
                "project={}; stacks={}; languages={}",
                info.name,
                if stacks.is_empty() {
                    "(unknown)".into()
                } else {
                    stacks.join(", ")
                },
                if langs.is_empty() {
                    "(unknown)".into()
                } else {
                    langs.join(", ")
                },
            )
        })
        .unwrap_or_else(|| {
            format!(
                "project={}",
                paths
                    .root
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "workspace".into())
            )
        });
    let net = ScoutNet::from_config(&cfg);
    let route = think::route_for_scout(&paths.root).ok();
    let fallback_mode = route.is_none();
    let model_usable = route.is_some();
    let model_route = route.as_ref().map(|r| r.info.label.clone());
    let model_label = route
        .as_ref()
        .map(|r| r.info.model.clone())
        .unwrap_or_else(|| "scout-fallback".to_string());
    let report = ScoutReport {
        run_id: run_id.clone(),
        dry_run: opts.dry_run,
        fallback_mode,
        model_route: model_route.clone(),
        ..Default::default()
    };
    let mut runner = Runner {
        paths: paths.clone(),
        mind_dir: mind_dir.clone(),
        cfg: cfg.clone(),
        net,
        route,
        model_usable,
        fallback_mode,
        think_flag_supported: true,
        run_id: run_id.clone(),
        dry_run: opts.dry_run,
        report,
        model_calls: 0,
        budget_ended: None,
        logged_exhausted: HashSet::new(),
        start,
        no_explore: opts.no_explore,
        explore_only: opts.explore_only,
    };
    let _ = memory::log_session_start(&runner.paths, &run_id, &model_label, false);
    runner.log(json!({
        "type": mind::events::SCOUT_RUN,
        "phase": "start",
        "run_id": run_id,
        "dry_run": opts.dry_run,
        "workspace": paths.root,
        "model_route": model_route,
        "model": model_label,
        "sources": cfg.mind.scout.sources,
        "explore_ratio": cfg.mind.scout.explore_ratio,
        "max_targets": cfg.mind.scout.max_targets,
        "max_fetches": cfg.mind.scout.max_fetches,
        "max_model_calls": cfg.mind.scout.max_model_calls,
        "max_minutes": cfg.mind.scout.max_minutes,
        "max_tokens": cfg.mind.scout.max_tokens,
    }));

    let snapshot = mind::Mind::load_at(&mind_dir).map_err(|e| format!("mind: {e}"))?;
    let now_ms = unix_millis();
    let mut gap_infos = snapshot.top_gaps(None, 1000, now_ms);
    if let Some(sel) = opts.gap.as_deref() {
        gap_infos.retain(|g| g.id == sel || g.key.as_deref() == Some(sel));
        if gap_infos.is_empty() {
            memory::log_session_end(&runner.paths, &run_id, "gap-not-found");
            return Err(format!("gap not found: {sel}"));
        }
    }
    let last_map = load_scout_last(&mind_dir);
    let now_secs = now_epoch_secs();
    let max_targets = opts.targets.unwrap_or(cfg.mind.scout.max_targets);
    let mut researched = 0usize;
    if !opts.explore_only {
        for info in &gap_infos {
            if runner.check_time() || runner.budget_hit() {
                break;
            }
            if researched >= max_targets {
                runner.stop_budget("max_targets");
                break;
            }
            let Some(gap_node) = snapshot.get(&info.id).cloned() else {
                continue;
            };
            if let Some(prev) = last_map.get(&info.id) {
                if cooldown_blocks(
                    prev,
                    info.effective_demand,
                    cfg.mind.scout.cooldown_days,
                    now_secs,
                ) {
                    runner.report.targets_skipped_cooldown += 1;
                    runner.log(json!({
                        "type": "scout_skip",
                        "reason": "cooldown",
                        "gap_id": info.id,
                        "title": info.title,
                    }));
                    continue;
                }
            }
            researched += 1;
            runner.report.targets_researched += 1;
            if let Err(e) = runner.research_gap(&gap_node, info.effective_demand, &stack_summary) {
                runner.log(json!({
                    "type": "scout_skip",
                    "reason": "target_error",
                    "gap_id": info.id,
                    "error": truncate_chars(&e, 300),
                }));
            }
            if runner.budget_hit() {
                break;
            }
        }
    }
    if !opts.no_explore || opts.explore_only {
        if let Err(e) = runner.run_exploration(&gap_infos, &stack_summary) {
            runner.log(json!({
                "type": "scout_skip",
                "reason": "explore_error",
                "error": truncate_chars(&e, 300),
            }));
        }
    }
    runner.drain_exhausted();
    runner.report.duration_ms = start.elapsed().as_millis();
    runner.report.budget_ended = runner.budget_ended.clone();
    runner.report.fallback_mode = runner.fallback_mode;
    runner.report.fetches_used = runner.net.request_times().len();
    runner.report.model_calls_used = runner.model_calls;
    if !opts.dry_run && cfg.mind.attractor.enabled {
        let mut aopts = crate::mind::attract::AttractOptions::for_workspace(&root, false);
        aopts.now_ms = Some(crate::util::effective_now_ms());
        if let Err(e) = crate::mind::attract::run_pass(aopts) {
            runner.log(json!({
                "type": "scout_skip",
                "reason": "attractor_error",
                "error": truncate_chars(&e, 300),
            }));
        }
    }
    let summary_value = serde_json::to_value(&runner.report).unwrap_or_else(|_| json!({}));
    runner.log(json!({
        "type": mind::events::SCOUT_RUN,
        "phase": "end",
        "run_id": run_id,
        "dry_run": opts.dry_run,
        "report": summary_value,
    }));
    memory::log_session_end(
        &runner.paths,
        &run_id,
        if opts.dry_run { "dry-run" } else { "complete" },
    );
    Ok(runner.report)
}

/// One-line explanation for a run that produced zero candidates (human output).
pub fn zero_candidate_reason(report: &ScoutReport) -> Option<String> {
    if !report.candidates.is_empty() {
        return None;
    }
    let trace = format!("(see `uh trace {}`)", report.run_id);
    if report.parse_errors > 0 {
        return Some(format!(
            "0 candidates: {} model replies failed to parse {trace}",
            report.parse_errors
        ));
    }
    if report.model_errors > 0 {
        return Some(format!(
            "0 candidates: {} model call(s) failed {trace}",
            report.model_errors
        ));
    }
    if let Some(budget) = &report.budget_ended {
        return Some(format!("0 candidates: budget ended ({budget}) {trace}"));
    }
    if !report.sources_exhausted.is_empty() {
        return Some(format!(
            "0 candidates: sources exhausted ({}) {trace}",
            report.sources_exhausted.join(", ")
        ));
    }
    if report.filtered_quality_floor > 0 {
        return Some(format!(
            "0 candidates: {} hits below quality floor {trace}",
            report.filtered_quality_floor
        ));
    }
    if report.filtered_low_relevance > 0 {
        return Some(format!(
            "0 candidates: {} hits below relevance threshold {trace}",
            report.filtered_low_relevance
        ));
    }
    if report.hits_seen == 0 {
        return Some(format!(
            "0 candidates: no search hits from enabled sources {trace}"
        ));
    }
    Some(format!("0 candidates: no candidates matched {trace}"))
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ScoutRunLog {
    pub run_id: String,
    pub dry_run: bool,
    pub started_at: String,
    pub ended_at: String,
    pub targets_researched: usize,
    pub candidates_added: usize,
    pub candidates_updated: usize,
    pub sheets_written: usize,
    pub license_verified: usize,
    pub build_eligible: usize,
    pub sources_exhausted: Vec<String>,
    pub budget_ended: Option<String>,
    pub duration_ms: u128,
    pub fallback_mode: bool,
    pub model_route: Option<String>,
}

/// Recent scout runs from workspace session traces (`scout-*` session logs),
/// newest first, capped to `limit`.
pub fn recent_runs(paths: &HarnessPaths, limit: usize) -> Vec<ScoutRunLog> {
    let mut out = Vec::new();
    for sess in memory::list_sessions(paths) {
        if !sess.id.starts_with("scout-") {
            continue;
        }
        let events = memory::read_session_events(paths, &sess.id);
        let mut start_ts = String::new();
        let mut end_ts = String::new();
        let mut end_event: Option<Value> = None;
        for ev in &events {
            if ev.get("type").and_then(|t| t.as_str()) == Some(mind::events::SCOUT_RUN) {
                match ev.get("phase").and_then(|p| p.as_str()).unwrap_or("") {
                    "start" => {
                        start_ts = ev
                            .get("ts")
                            .and_then(|t| t.as_str())
                            .unwrap_or("")
                            .to_string();
                    }
                    "end" => {
                        end_ts = ev
                            .get("ts")
                            .and_then(|t| t.as_str())
                            .unwrap_or("")
                            .to_string();
                        end_event = Some(ev.clone());
                    }
                    _ => {}
                }
            }
        }
        let Some(end) = end_event else {
            continue;
        };
        let report = end
            .get("report")
            .cloned()
            .and_then(|v| serde_json::from_value::<ScoutReport>(v).ok())
            .unwrap_or_default();
        out.push(ScoutRunLog {
            run_id: report.run_id.clone(),
            dry_run: end
                .get("dry_run")
                .and_then(|v| v.as_bool())
                .unwrap_or(report.dry_run),
            started_at: start_ts,
            ended_at: end_ts,
            targets_researched: report.targets_researched,
            candidates_added: report.candidates_added,
            candidates_updated: report.candidates_updated,
            sheets_written: report.sheets_written,
            license_verified: report.license_verified,
            build_eligible: report.build_eligible,
            sources_exhausted: report.sources_exhausted,
            budget_ended: report.budget_ended,
            duration_ms: report.duration_ms,
            fallback_mode: report.fallback_mode,
            model_route: report.model_route,
        });
    }
    out.sort_by(|a, b| {
        b.ended_at
            .cmp(&a.ended_at)
            .then_with(|| b.run_id.cmp(&a.run_id))
    });
    out.truncate(limit.max(1));
    out
}

pub fn last_run(paths: &HarnessPaths) -> Option<ScoutRunLog> {
    recent_runs(paths, 1).into_iter().next()
}

/// Candidate JSON rows for CLI/status/dashboard, sorted by relevance-to-gap
/// descending then stars descending then name. `gap_filter` accepts a Gap id
/// or key. `eligible_only` keeps `meta.build_eligible == true`.
pub fn candidate_rows(
    m: &mind::Mind,
    eligible_only: bool,
    gap_filter: Option<&str>,
    limit: usize,
) -> Vec<Value> {
    let gap_node_id: Option<String> = gap_filter.map(|g| {
        let g = g.trim();
        if let Some(n) = m.get(g) {
            n.id.clone()
        } else {
            m.all_nodes()
                .into_iter()
                .find(|n| n.kind == NodeKind::Gap && n.key.as_deref() == Some(g))
                .map(|n| n.id.clone())
                .unwrap_or_else(|| g.to_string())
        }
    });
    let mut rows: Vec<(f64, u64, String, Value)> = Vec::new();
    for c in m.all_nodes() {
        if c.kind != NodeKind::Candidate || c.status == NodeStatus::Archived {
            continue;
        }
        if eligible_only && c.meta.get("build_eligible").and_then(|v| v.as_bool()) != Some(true) {
            continue;
        }
        let mut relevance = 0.0f64;
        let mut linked_gaps: Vec<Value> = Vec::new();
        let mut matched_filter = gap_node_id.is_none();
        for (edge, other) in m.neighbors(&c.id) {
            if other.kind != NodeKind::Gap {
                continue;
            }
            linked_gaps.push(json!({"id": other.id, "title": other.title, "key": other.key}));
            if matches!(edge.kind, EdgeKind::Addresses | EdgeKind::SimilarTo) {
                relevance = relevance.max(edge.confidence);
            }
            if let Some(gid) = &gap_node_id {
                if other.id == *gid
                    && matches!(edge.kind, EdgeKind::Addresses | EdgeKind::SimilarTo)
                {
                    matched_filter = true;
                    relevance = edge.confidence;
                }
            }
        }
        if !matched_filter {
            continue;
        }
        let stars = c.meta.get("stars").and_then(|v| v.as_u64()).unwrap_or(0);
        let mut value = serde_json::to_value(c).unwrap_or_else(|_| json!({}));
        if let Some(obj) = value.as_object_mut() {
            obj.insert("relevance".into(), json!(relevance));
            obj.insert("linked_gaps".into(), json!(linked_gaps));
            obj.insert("stars".into(), json!(stars));
            obj.insert(
                "license_verified".into(),
                json!(
                    c.meta
                        .get("license_verified")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                ),
            );
            obj.insert(
                "build_eligible".into(),
                json!(
                    c.meta
                        .get("build_eligible")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                ),
            );
        }
        rows.push((relevance, stars, c.title.clone(), value));
    }
    rows.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    rows.truncate(limit.max(1));
    rows.into_iter().map(|r| r.3).collect()
}

/// Status snapshot for `uh scout status --json` (read-only).
pub fn status_snapshot(paths: &HarnessPaths) -> Value {
    let trusted = crate::config::is_trusted(&paths.root);
    let (cfg, _) = paths.load_config().effective_for_trust(trusted);
    let runs = recent_runs(paths, 10);
    let mind_dir = harness_home().join("mind");
    let mind_snap = mind::Mind::load_at(&mind_dir).ok();
    let now_ms = unix_millis();
    let now_secs = now_epoch_secs();
    let last_map = load_scout_last(&mind_dir);
    let mut next_gaps: Vec<Value> = Vec::new();
    let mut cooldowns = serde_json::Map::new();
    if let Some(m) = &mind_snap {
        for (gid, entry) in &last_map {
            cooldowns.insert(
                gid.clone(),
                json!({"at": entry.at, "demand_at": entry.demand_at}),
            );
        }
        for info in m.top_gaps(None, 10, now_ms) {
            let entry = last_map.get(&info.id);
            let blocked = entry
                .map(|e| {
                    cooldown_blocks(
                        e,
                        info.effective_demand,
                        cfg.mind.scout.cooldown_days,
                        now_secs,
                    )
                })
                .unwrap_or(false);
            next_gaps.push(json!({
                "id": info.id,
                "title": info.title,
                "key": info.key,
                "effective_demand": info.effective_demand,
                "eligible": !blocked,
                "cooldown": blocked,
                "last_scouted_at": entry.map(|e| e.at.clone()),
            }));
        }
    }
    let exhausted_recent: Vec<String> = runs
        .iter()
        .flat_map(|r| r.sources_exhausted.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let route =
        crate::orchestrator::preview_route(&paths.root, Some("scout"), &["worker", "director"])
            .ok()
            .map(|r| {
                json!({
                    "label": r.label,
                    "provider": r.provider,
                    "model": r.model,
                    "local": r.local,
                    "role": r.role,
                })
            })
            .unwrap_or(Value::Null);
    let token_present = crate::credentials::env_or_stored("GITHUB_TOKEN")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    json!({
        "enabled": cfg.mind.scout.enabled,
        "model_route": route,
        "sources": {
            "enabled": cfg.mind.scout.sources,
            "github_token_present": token_present,
            "searxng_configured": !cfg.mind.scout.searxng_url.trim().is_empty(),
            "exhausted_recent": exhausted_recent,
        },
        "cooldowns": cooldowns,
        "next_gaps": next_gaps,
        "runs": runs,
    })
}

/// Text to print for `uh scout schedule --print` (never installs anything).
pub fn schedule_text(exe: &std::path::Path, hour: u32, log: &std::path::Path) -> String {
    if cfg!(target_os = "macos") {
        let label = "com.aigigsme.ultimate-harness.scout";
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
    <string>scout</string>
    <string>--json</string>
  </array>
  <key>StartCalendarInterval</key>
  <dict>
    <key>Hour</key><integer>{hour}</integer>
    <key>Minute</key><integer>0</integer>
  </dict>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
  <key>RunAtLoad</key><false/>
</dict>
</plist>
# Install (copy/paste; this command never installs anything):
#   mkdir -p ~/Library/LaunchAgents
#   pbpaste > ~/Library/LaunchAgents/{label}.plist   # after copying the plist above
#   launchctl load ~/Library/LaunchAgents/{label}.plist
"#,
            exe = exe.display(),
            log = log.display()
        );
        plist
    } else {
        let line = format!(
            "0 {hour} * * * \"{}\" scout --json >> \"{}\" 2>&1",
            exe.display(),
            log.display()
        );
        format!(
            "{line}\n# Install (copy/paste; this command never installs anything):\n#   (crontab -l 2>/dev/null; echo '{line}') | crontab -\n"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cooldown_blocks_only_within_window_without_demand_rise() {
        let entry = ScoutLastEntry {
            at: "2026-12-19T00:00:00Z".into(),
            demand_at: 2.0,
        };
        let now = crate::mind::parse_iso_secs("2026-12-20T00:00:00Z").unwrap();
        assert!(cooldown_blocks(&entry, 2.0, 3, now));
        // Demand rose >= 1.0 bypasses cooldown.
        assert!(!cooldown_blocks(&entry, 3.0, 3, now));
        // Cooldown expired.
        let later = crate::mind::parse_iso_secs("2026-12-23T00:00:00Z").unwrap();
        assert!(!cooldown_blocks(&entry, 2.0, 3, later));
        // Explicit zero cooldown disables blocking.
        assert!(!cooldown_blocks(&entry, 2.0, 0, now));
    }

    #[test]
    fn date_days_ago_formats_utc_date() {
        let today = date_days_ago(0);
        assert_eq!(today.len(), 10, "{today}");
        let earlier = date_days_ago(30);
        assert!(earlier < today, "{earlier} < {today}");
        assert_eq!(&today[4..5], "-");
        assert_eq!(&today[7..8], "-");
    }
}
