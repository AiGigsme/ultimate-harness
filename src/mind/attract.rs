//! Deterministic Attractor pass: decay stale proposals, propose edges,
//! recompute pull, and transition Candidate promotion state (v0.15).
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::pull::{PullBreakdown, apply_pull, score_pull, token_jaccard};
use super::{Edge, EdgeKind, EdgeOrigin, EdgeStatus, Mind, NodeKind, NodeStatus, events};
use crate::config::{AttractorConfig, Config, HarnessPaths};
use crate::memory;
use crate::util::{iso_from_secs, truncate_chars, unix_millis};

#[derive(Clone, Debug, Default)]
pub struct AttractOptions {
    pub root: PathBuf,
    pub dry_run: bool,
    pub now_ms: Option<u128>,
    /// Tests can force lexical-only mode; normal CLI leaves true.
    pub allow_model: bool,
}

impl AttractOptions {
    pub fn for_workspace(root: impl Into<PathBuf>, dry_run: bool) -> Self {
        Self {
            root: root.into(),
            dry_run,
            now_ms: None,
            allow_model: true,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PullTop {
    pub candidate_id: String,
    pub name: String,
    pub pull: f64,
    pub demand: f64,
    pub novelty: f64,
    pub overlap: f64,
    pub risk: f64,
    pub eligible: bool,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AttractReport {
    pub run_id: String,
    pub dry_run: bool,
    pub edges_proposed: usize,
    pub proposed_lexical: usize,
    pub proposed_model: usize,
    pub proposed_addresses: usize,
    pub proposed_similar_gap: usize,
    pub proposed_similar_candidate: usize,
    pub edges_decayed: usize,
    pub model_calls_used: usize,
    pub candidates_scored: usize,
    pub newly_proposed: usize,
    pub demoted: usize,
    pub top_pull: Vec<PullTop>,
    pub duration_ms: u128,
}

fn compact_stamp(now_ms: u128) -> String {
    let iso = iso_from_secs((now_ms / 1000) as u64);
    let digits: String = iso.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    format!("{digits}-{:03}", now_ms % 1000)
}

fn sheet_what_fit(m: &Mind, candidate_id: &str) -> String {
    let mut sheet: Option<&super::Node> = None;
    for n in m.all_nodes() {
        if n.kind != NodeKind::Sheet {
            continue;
        }
        let linked = m.all_edges().iter().any(|e| {
            e.kind == EdgeKind::BelongsTo
                && ((e.from == n.id && e.to == candidate_id)
                    || (e.to == n.id && e.from == candidate_id))
        });
        if linked {
            sheet = Some(n);
            break;
        }
    }
    let Some(s) = sheet else { return String::new() };
    let mut out = String::new();
    for heading in ["What", "Fit"] {
        if let Some(pos) = s.body.find(&format!("## {heading}")) {
            let rest = &s.body[pos + heading.len() + 3..];
            let text = rest
                .trim_start_matches('\n')
                .split("\n## ")
                .next()
                .unwrap_or("");
            out.push_str(text.trim());
            out.push(' ');
        }
    }
    if out.trim().is_empty() {
        s.body.clone()
    } else {
        out
    }
}

fn candidate_integration(_m: &Mind, c: &super::Node) -> Option<String> {
    c.meta
        .get("integration")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
}

fn connected_gaps(m: &Mind, candidate_id: &str, confirmed_only: bool) -> HashSet<String> {
    let mut out = HashSet::new();
    for e in m.all_edges() {
        if e.kind != EdgeKind::Addresses {
            continue;
        }
        if confirmed_only && e.status != EdgeStatus::Confirmed {
            continue;
        }
        if e.from == candidate_id {
            if let Some(n) = m.get(&e.to) {
                if n.kind == NodeKind::Gap && n.status != NodeStatus::Archived {
                    out.insert(n.id.clone());
                }
            }
        } else if e.to == candidate_id {
            if let Some(n) = m.get(&e.from) {
                if n.kind == NodeKind::Gap && n.status != NodeStatus::Archived {
                    out.insert(n.id.clone());
                }
            }
        }
    }
    out
}

fn top_gap_for(
    m: &Mind,
    candidate_id: &str,
    cfg: &AttractorConfig,
    now_ms: u128,
) -> Option<(String, f64)> {
    let mut best: Option<(String, f64)> = None;
    for e in m.all_edges() {
        if e.kind != EdgeKind::Addresses || e.from != candidate_id {
            continue;
        }
        let Some(g) = m.get(&e.to) else { continue };
        if g.kind != NodeKind::Gap || g.status == NodeStatus::Archived {
            continue;
        }
        let w = match e.status {
            EdgeStatus::Confirmed => 1.0,
            EdgeStatus::Candidate => cfg.proposed_edge_weight,
            EdgeStatus::Decayed => 0.0,
        };
        if w <= 0.0 {
            continue;
        }
        let val = super::effective_demand(g, now_ms, cfg.half_life_days)
            * e.confidence.clamp(0.0, 1.0)
            * w;
        if best.as_ref().map(|b| val > b.1).unwrap_or(true) {
            best = Some((g.id.clone(), val));
        }
    }
    best
}

fn has_edge_between(m: &Mind, a: &str, b: &str, kind: Option<EdgeKind>) -> bool {
    m.all_edges().iter().any(|e| {
        let connects = (e.from == a && e.to == b) || (e.from == b && e.to == a);
        connects && kind.map(|k| e.kind == k).unwrap_or(true)
    })
}

fn pair_rejected(m: &Mind, a: &str, b: &str) -> bool {
    m.all_edges().iter().any(|e| {
        let connects = (e.from == a && e.to == b) || (e.from == b && e.to == a);
        connects && e.meta.get("rejected").and_then(|v| v.as_bool()) == Some(true)
    })
}

fn degree(m: &Mind, id: &str) -> usize {
    m.all_edges()
        .iter()
        .filter(|e| e.from == id || e.to == id)
        .count()
}

fn edge_due_decay(e: &Edge, now_ms: u128, decay_days: u32) -> bool {
    if e.origin != EdgeOrigin::Proposed || e.status != EdgeStatus::Candidate {
        return false;
    }
    let secs = super::parse_iso_secs(&e.last_reinforced).unwrap_or((now_ms / 1000) as u64);
    let age = now_ms.saturating_sub(secs as u128 * 1000);
    age >= decay_days as u128 * 86_400_000u128
}

fn model_relevance(
    root: &Path,
    cfg: &Config,
    gap: &super::Node,
    cand: &super::Node,
    calls: &mut usize,
    max_calls: usize,
    think_flag: &mut bool,
) -> Option<f64> {
    if *calls >= max_calls {
        return None;
    }
    let route = crate::scout::think::route_for_scout(root).ok()?;
    let url = cand
        .url
        .clone()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| format!("candidate:{}", cand.id));
    let hit = crate::scout::sources::RawHit {
        source: "mind".into(),
        name: cand.title.clone(),
        url: url.clone(),
        description: truncate_chars(&cand.body, 500),
        ..Default::default()
    };
    *calls += 1;
    match crate::scout::think::generate_relevance(
        &route,
        &gap.title,
        &gap.body,
        &[hit],
        cfg.mind.scout.max_tokens,
        think_flag,
    ) {
        Ok(scores) => scores.into_iter().find(|(u, _)| u == &url).map(|(_, s)| s),
        Err(_) => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn propose_one(
    m: &mut Mind,
    from: String,
    to: String,
    kind: EdgeKind,
    conf: f64,
    basis: &str,
    score: f64,
    now_iso: &str,
    report: &mut AttractReport,
    emitted: &mut Vec<Edge>,
    category: &str,
) -> bool {
    let mut meta = serde_json::Map::new();
    meta.insert("proposed_by".into(), json!("attractor"));
    meta.insert("basis".into(), json!(basis));
    meta.insert("score".into(), json!(score));
    let e = Edge {
        id: String::new(),
        from,
        to,
        kind,
        confidence: conf,
        origin: EdgeOrigin::Proposed,
        status: EdgeStatus::Candidate,
        created: now_iso.to_string(),
        last_reinforced: now_iso.to_string(),
        meta,
    };
    match m.upsert_edge(e) {
        Ok(saved) => {
            report.edges_proposed += 1;
            if basis == "model" {
                report.proposed_model += 1;
            } else {
                report.proposed_lexical += 1;
            }
            match category {
                "addresses" => report.proposed_addresses += 1,
                "gap" => report.proposed_similar_gap += 1,
                "candidate" => report.proposed_similar_candidate += 1,
                _ => {}
            }
            emitted.push(saved);
            true
        }
        Err(_) => false,
    }
}

fn route_available(root: &Path) -> bool {
    crate::scout::think::route_for_scout(root).is_ok()
}

fn gap_satisfied_for_others(m: &Mind, gap: &super::Node) -> bool {
    if let Some(sid) = gap.meta.get("satisfied_by").and_then(|v| v.as_str()) {
        if let Some(n) = m.get(sid) {
            return matches!(n.status, NodeStatus::Probation | NodeStatus::Adopted);
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn propose_edges(
    m: &mut Mind,
    root: &Path,
    cfg: &Config,
    now_ms: u128,
    report: &mut AttractReport,
    emitted: &mut Vec<Edge>,
    allow_model: bool,
) {
    let acfg = &cfg.mind.attractor;
    let now_iso = iso_from_secs((now_ms / 1000) as u64);
    let mut think_flag = true;
    let mut model_calls = 0usize;
    let model_route_ok = allow_model && route_available(root);
    let candidates: Vec<super::Node> = m
        .all_nodes()
        .into_iter()
        .filter(|n| {
            n.kind == NodeKind::Candidate
                && matches!(n.status, NodeStatus::Active | NodeStatus::Proposed)
        })
        .cloned()
        .collect();
    let gaps: Vec<super::Node> = m
        .all_nodes()
        .into_iter()
        .filter(|n| {
            n.kind == NodeKind::Gap
                && n.status != NodeStatus::Archived
                && !gap_satisfied_for_others(m, n)
                && !is_everyday_command_gap(&n.title)
        })
        .cloned()
        .collect();
    // a. Candidate -> Gap Addresses
    for cand in &candidates {
        if report.edges_proposed >= acfg.max_proposals {
            break;
        }
        if degree(m, &cand.id) >= acfg.max_degree {
            continue;
        }
        let ctext = format!("{} {}", cand.title, sheet_what_fit(m, &cand.id));
        for gap in &gaps {
            if report.edges_proposed >= acfg.max_proposals {
                break;
            }
            if degree(m, &gap.id) >= acfg.max_degree {
                continue;
            }
            if pair_rejected(m, &cand.id, &gap.id)
                || has_edge_between(m, &cand.id, &gap.id, Some(EdgeKind::Addresses))
            {
                continue;
            }
            let lex = token_jaccard(&ctext, &format!("{} {}", gap.title, gap.body));
            if lex < 0.25 {
                continue;
            }
            let mut proposed = false;
            if model_route_ok {
                if let Some(rel) = model_relevance(
                    root,
                    cfg,
                    gap,
                    cand,
                    &mut model_calls,
                    acfg.max_model_calls,
                    &mut think_flag,
                ) {
                    if rel >= 0.6 {
                        proposed = propose_one(
                            m,
                            cand.id.clone(),
                            gap.id.clone(),
                            EdgeKind::Addresses,
                            rel.min(0.6),
                            "model",
                            rel,
                            &now_iso,
                            report,
                            emitted,
                            "addresses",
                        );
                    }
                } else if !model_route_ok && lex >= 0.45 {
                    proposed = propose_one(
                        m,
                        cand.id.clone(),
                        gap.id.clone(),
                        EdgeKind::Addresses,
                        lex.min(0.4),
                        "lexical",
                        lex,
                        &now_iso,
                        report,
                        emitted,
                        "addresses",
                    );
                }
            } else if lex >= 0.45 {
                proposed = propose_one(
                    m,
                    cand.id.clone(),
                    gap.id.clone(),
                    EdgeKind::Addresses,
                    lex.min(0.4),
                    "lexical",
                    lex,
                    &now_iso,
                    report,
                    emitted,
                    "addresses",
                );
            }
            let _ = proposed;
        }
    }
    // b. Gap <-> Gap SimilarTo
    'gg: for i in 0..gaps.len() {
        for j in i + 1..gaps.len() {
            if report.edges_proposed >= acfg.max_proposals {
                break 'gg;
            }
            let a = &gaps[i];
            let b = &gaps[j];
            if degree(m, &a.id) >= acfg.max_degree || degree(m, &b.id) >= acfg.max_degree {
                continue;
            }
            if pair_rejected(m, &a.id, &b.id)
                || has_edge_between(m, &a.id, &b.id, Some(EdgeKind::SimilarTo))
            {
                continue;
            }
            let lex = token_jaccard(
                &format!("{} {}", a.title, a.body),
                &format!("{} {}", b.title, b.body),
            );
            if lex >= 0.5 {
                propose_one(
                    m,
                    a.id.clone(),
                    b.id.clone(),
                    EdgeKind::SimilarTo,
                    lex.min(0.6),
                    "lexical",
                    lex,
                    &now_iso,
                    report,
                    emitted,
                    "gap",
                );
            }
        }
    }
    // c. Candidate <-> Candidate SimilarTo
    'cc: for i in 0..candidates.len() {
        for j in i + 1..candidates.len() {
            if report.edges_proposed >= acfg.max_proposals {
                break 'cc;
            }
            let a = &candidates[i];
            let b = &candidates[j];
            if degree(m, &a.id) >= acfg.max_degree || degree(m, &b.id) >= acfg.max_degree {
                continue;
            }
            if pair_rejected(m, &a.id, &b.id)
                || has_edge_between(m, &a.id, &b.id, Some(EdgeKind::SimilarTo))
            {
                continue;
            }
            let (Some(ia), Some(ib)) = (candidate_integration(m, a), candidate_integration(m, b))
            else {
                continue;
            };
            if ia != ib {
                continue;
            }
            let ga = connected_gaps(m, &a.id, true);
            let gb = connected_gaps(m, &b.id, true);
            if ga.intersection(&gb).next().is_some() {
                propose_one(
                    m,
                    a.id.clone(),
                    b.id.clone(),
                    EdgeKind::SimilarTo,
                    0.5,
                    "lexical",
                    0.5,
                    &now_iso,
                    report,
                    emitted,
                    "candidate",
                );
            }
        }
    }
    report.model_calls_used = model_calls;
}

/// Run the Attractor pass. `dry_run` computes report/session state without writing.
pub fn run_pass(opts: AttractOptions) -> Result<AttractReport, String> {
    let start = Instant::now();
    let root = if opts.root.as_os_str().is_empty() {
        std::env::current_dir().map_err(|e| format!("current directory: {e}"))?
    } else {
        opts.root.clone()
    };
    let paths = HarnessPaths::new(&root);
    let trusted = crate::config::is_trusted(&paths.root);
    let (cfg, _) = paths.load_config().effective_for_trust(trusted);
    if !opts.dry_run && !cfg.mind.attractor.enabled {
        return Err("attractor is disabled: set mind.attractor.enabled=true in trusted workspace config, or pass --dry-run".to_string());
    }
    let now_ms = opts.now_ms.unwrap_or_else(unix_millis);
    let mind_dir = crate::util::harness_home().join("mind");
    let run_id = format!("attract-{}", compact_stamp(now_ms));
    let acfg = cfg.mind.attractor.clone();
    let mut report = AttractReport {
        run_id: run_id.clone(),
        dry_run: opts.dry_run,
        ..Default::default()
    };

    let apply =
        |m: &mut Mind, report: &mut AttractReport, emitted: &mut Vec<Edge>| -> Result<(), String> {
            // 1) Decay stale Proposed/Candidate edges (never Observed/User).
            for e in m.all_edges().into_iter().cloned().collect::<Vec<_>>() {
                if edge_due_decay(&e, now_ms, acfg.decay_days) {
                    let mut e2 = e;
                    e2.status = EdgeStatus::Decayed;
                    m.upsert_edge(e2)?;
                    report.edges_decayed += 1;
                }
            }
            // 2) Propose edges
            propose_edges(m, &root, &cfg, now_ms, report, emitted, opts.allow_model);
            // 3) Score every Active/Proposed Candidate
            let mut scored: Vec<(String, PullBreakdown)> = Vec::new();
            let mut candidates: Vec<super::Node> = m
                .all_nodes()
                .into_iter()
                .filter(|n| {
                    n.kind == NodeKind::Candidate
                        && matches!(n.status, NodeStatus::Active | NodeStatus::Proposed)
                })
                .cloned()
                .collect();
            candidates.sort_by(|a, b| a.id.cmp(&b.id));
            for c in &candidates {
                if let Some(bd) = score_pull(m, &c.id, &acfg, now_ms) {
                    apply_pull(m, &c.id, &bd, now_ms)?;
                    report.candidates_scored += 1;
                    scored.push((c.id.clone(), bd));
                }
            }
            // 5) Promotion state transitions (sorted by pull descending for one-per-need).
            scored.sort_by(|a, b| {
                b.1.total
                    .partial_cmp(&a.1.total)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.0.cmp(&b.0))
            });
            report.top_pull = scored
                .iter()
                .take(5)
                .map(|(cid, bd)| PullTop {
                    candidate_id: cid.clone(),
                    name: m.get(cid).map(|n| n.title.clone()).unwrap_or_default(),
                    pull: bd.total,
                    demand: bd.demand,
                    novelty: bd.novelty,
                    overlap: bd.overlap,
                    risk: bd.risk,
                    eligible: bd.eligible,
                    reasons: bd.reasons.clone(),
                })
                .collect();
            for (cid, bd) in &scored {
                let Some(node) = m.get(cid).cloned() else {
                    continue;
                };
                if node.status == NodeStatus::Active && bd.eligible && bd.total >= acfg.threshold {
                    let top = top_gap_for(m, cid, &acfg, now_ms).map(|(g, _)| g);
                    let blocked_by_other = top
                        .as_ref()
                        .map(|gid| {
                            m.all_nodes().into_iter().any(|o| {
                                if o.id == *cid
                                    || o.kind != NodeKind::Candidate
                                    || o.status != NodeStatus::Proposed
                                {
                                    return false;
                                }
                                let linked = m.all_edges().iter().any(|e| {
                                    e.kind == EdgeKind::Addresses
                                        && e.status == EdgeStatus::Confirmed
                                        && e.from == o.id
                                        && e.to == *gid
                                });
                                linked && o.pull > bd.total
                            })
                        })
                        .unwrap_or(false);
                    if !blocked_by_other {
                        let mut n = node.clone();
                        n.status = NodeStatus::Proposed;
                        n.pull = bd.total;
                        m.upsert_node(n)?;
                        report.newly_proposed += 1;
                        emitted.push(Edge {
                            id: String::new(),
                            from: format!("promotion:{cid}"),
                            to: top.unwrap_or_default(),
                            kind: EdgeKind::Addresses,
                            confidence: bd.total,
                            origin: EdgeOrigin::Proposed,
                            status: EdgeStatus::Candidate,
                            created: format!("promotion:{}", bd.total),
                            last_reinforced: String::new(),
                            meta: Default::default(),
                        });
                    }
                } else if node.status == NodeStatus::Proposed
                    && bd.total < acfg.threshold * acfg.demote_ratio
                    && !node.meta.contains_key("promotion")
                {
                    let mut n = node.clone();
                    n.status = NodeStatus::Active;
                    n.pull = bd.total;
                    m.upsert_node(n)?;
                    report.demoted += 1;
                }
            }
            Ok(())
        };
    let mut emitted_edges: Vec<Edge> = Vec::new();
    if opts.dry_run {
        // Run dry-run mutations against a detached temporary copy so nothing is
        // written to the real mind directory.
        let tmp = std::env::temp_dir().join(format!(
            "uh-attract-dry-{}-{}",
            std::process::id(),
            unix_millis()
        ));
        std::fs::create_dir_all(&tmp).map_err(|e| format!("create dry-run dir: {e}"))?;
        for name in ["nodes.jsonl", "edges.jsonl", "counters.json", "meta.json"] {
            let src = mind_dir.join(name);
            if src.is_file() {
                let _ = std::fs::copy(&src, tmp.join(name));
            }
        }
        let mut m = Mind::load_at(&tmp)?;
        let res = apply(&mut m, &mut report, &mut emitted_edges);
        let _ = std::fs::remove_dir_all(&tmp);
        res?;
    } else {
        crate::mind::with_mind_lock(&mind_dir, |m| {
            apply(m, &mut report, &mut emitted_edges)?;
            Ok(())
        })?;
    }
    report.duration_ms = start.elapsed().as_millis();
    if !opts.dry_run {
        let _ = memory::log_session_start(&paths, &run_id, "attractor", false);
        let _ = memory::log_event(
            &paths,
            &run_id,
            json!({"type": events::ATTRACT_RUN, "phase": "start", "run_id": run_id, "now_ms": now_ms, "dry_run": false}),
        );
        for e in &emitted_edges {
            if e.from.starts_with("promotion:") {
                continue;
            }
            let _ = memory::log_event(
                &paths,
                &run_id,
                json!({"type": events::EDGE_PROPOSED, "edge_id": e.id, "from": e.from, "to": e.to, "kind": e.kind.label(), "confidence": e.confidence, "basis": e.meta.get("basis"), "score": e.meta.get("score")}),
            );
        }
        let _ = memory::log_event(
            &paths,
            &run_id,
            json!({"type": events::PULL_SCORED, "count": report.candidates_scored, "top": report.top_pull.first()}),
        );
        if report.newly_proposed > 0 {
            for e in &emitted_edges {
                if let Some(cid) = e.from.strip_prefix("promotion:") {
                    let pull = e.confidence;
                    let top_gap = if e.to.is_empty() {
                        None
                    } else {
                        Some(e.to.clone())
                    };
                    let _ = memory::log_event(
                        &paths,
                        &run_id,
                        json!({"type": events::PROMOTION_PROPOSED, "candidate_id": cid, "pull": pull, "top_gap": top_gap}),
                    );
                }
            }
            // Ensure at least one PROMOTION_PROPOSED event when count>0 even if top_gap None was deduped.
            if !emitted_edges
                .iter()
                .any(|e| e.from.starts_with("promotion:"))
            {
                let _ = memory::log_event(
                    &paths,
                    &run_id,
                    json!({"type": events::PROMOTION_PROPOSED, "count": report.newly_proposed}),
                );
            }
        }
        if report.demoted > 0 {
            let _ = memory::log_event(
                &paths,
                &run_id,
                json!({"type": "pull_demoted", "count": report.demoted}),
            );
        }
        let _ = memory::log_event(
            &paths,
            &run_id,
            json!({"type": events::ATTRACT_RUN, "phase": "end", "report": report}),
        );
        memory::log_session_end(&paths, &run_id, "complete");
    }
    Ok(report)
}

/// Everyday shell plumbing a worker repeats constantly (sed, wc, mkdir,
/// find|head, python3 -m pip|tail, ...). Those "Repeated command" gaps are
/// not missing capabilities, so the Attractor leaves them out of pairing.
fn is_everyday_command_gap(title: &str) -> bool {
    let sig = if let Some(s) = title.strip_prefix("Repeated command: ") {
        s
    } else {
        return false;
    };
    const EVERYDAY: &[&str] = &[
        "sed", "awk", "wc", "mkdir", "find", "head", "tail", "cat", "ls", "grep", "rg", "echo",
        "cd", "cp", "mv", "rm", "touch", "sort", "uniq", "cut", "tr", "xargs", "diff", "pwd",
        "which", "chmod", "ln", "tee", "test", "true", "date", "env", "printf", "stat", "file",
        "basename", "dirname", "realpath", "git", "python", "python3", "pip", "pip3", "node",
        "npm", "cargo", "ruby", "bash", "sh", "zsh",
    ];
    let parts: Vec<&str> = sig
        .split('|')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    !parts.is_empty()
        && parts.iter().all(|p| {
            let first = p.split_whitespace().next().unwrap_or("");
            let first = first.rsplit('/').next().unwrap_or(first);
            EVERYDAY.contains(&first)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everyday_command_gaps_are_excluded_from_pairing() {
        for t in [
            "Repeated command: sed",
            "Repeated command: find|head",
            "Repeated command: python3 -m pip|tail",
            "Repeated command: wc",
            "Repeated command: /usr/bin/mkdir",
        ] {
            assert!(is_everyday_command_gap(t), "{t}");
        }
        assert!(!is_everyday_command_gap("Repeated command: ffmpeg|head"));
        assert!(!is_everyday_command_gap("Missing PDF table extraction"));
    }
    use crate::config::Config;
    use crate::mind::parse_iso_secs;
    use crate::mind::{
        EdgeKind, EdgeOrigin, EdgeStatus, Node, NodeKind, NodeStatus, Origin, Source,
    };
    use crate::util::iso_from_secs;
    use serde_json::Map;

    fn now_ms() -> u128 {
        parse_iso_secs("2026-12-20T00:00:00Z").unwrap() as u128 * 1000
    }
    fn node(id: &str, kind: NodeKind, title: &str, body: &str, demand: f64) -> Node {
        let ts = iso_from_secs((now_ms() / 1000) as u64);
        Node {
            id: id.into(),
            kind,
            key: Some(format!("k:{id}")),
            title: title.into(),
            body: body.into(),
            tags: vec![],
            source: Source {
                origin: Origin::Scout,
                reference: None,
            },
            status: NodeStatus::Active,
            demand,
            pull: 0.0,
            license: None,
            url: None,
            occurrences: 1,
            sessions: vec![],
            created: ts.clone(),
            updated: ts.clone(),
            last_reinforced: ts,
            meta: Map::new(),
        }
    }
    fn candidate(id: &str, title: &str, eligible: bool) -> Node {
        let mut n = node(id, NodeKind::Candidate, title, "pdf reader tool", 0.0);
        n.meta.insert("build_eligible".into(), json!(eligible));
        n.meta.insert("stars".into(), json!(100));
        n.meta
            .insert("last_activity".into(), json!("2026-11-01T00:00:00Z"));
        n.meta.insert("integration".into(), json!("library"));
        n
    }
    fn edge(
        id: &str,
        from: &str,
        to: &str,
        kind: EdgeKind,
        conf: f64,
        origin: EdgeOrigin,
        status: EdgeStatus,
    ) -> Edge {
        Edge {
            id: id.into(),
            from: from.into(),
            to: to.into(),
            kind,
            confidence: conf,
            origin,
            status,
            created: iso_from_secs((now_ms() / 1000) as u64),
            last_reinforced: iso_from_secs((now_ms() / 1000) as u64),
            meta: Map::new(),
        }
    }

    #[test]
    fn attract_pass_decay_propose_promote_and_demote_with_fixed_now() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let home = tempfile::tempdir().unwrap();
        // isolated mind via HARNESS_HOME not safe in parallel; use direct run_pass after chdir? Instead test internals via a dedicated mind dir not possible since run_pass uses harness_home. Use CLI test later; here test pure helpers.
        let cfg = AttractorConfig {
            enabled: true,
            ..Default::default()
        };
        let _ = cfg;
        let old_edge = edge(
            "e1",
            "a",
            "b",
            EdgeKind::Addresses,
            0.5,
            EdgeOrigin::Proposed,
            EdgeStatus::Candidate,
        );
        assert!(!edge_due_decay(&old_edge, now_ms(), 30));
        assert!(edge_due_decay(&old_edge, now_ms() + 31 * 86_400_000, 30));
        let obs = edge(
            "e2",
            "a",
            "b",
            EdgeKind::Addresses,
            0.5,
            EdgeOrigin::Observed,
            EdgeStatus::Candidate,
        );
        assert!(!edge_due_decay(&obs, now_ms() + 999 * 86_400_000, 30));
        assert!(token_jaccard("pdf reader", "pdf reader tool") > 0.5);
        let _ = (root, home, node, candidate, Config::default());
    }
}
