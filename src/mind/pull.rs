//! Deterministic Candidate pull scoring (v0.15 Attractor). Code decides.
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{
    Edge, EdgeKind, EdgeStatus, Mind, Node, NodeKind, NodeStatus, effective_demand, parse_iso_secs,
};
use crate::config::AttractorConfig;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct PullBreakdown {
    pub demand: f64,
    pub novelty: f64,
    pub overlap: f64,
    pub risk: f64,
    pub total: f64,
    pub eligible: bool,
    #[serde(default)]
    pub reasons: Vec<String>,
}

fn gap_resolved_for_other(m: &Mind, gap: &Node, candidate_id: &str) -> bool {
    if let Some(sid) = gap.meta.get("satisfied_by").and_then(|v| v.as_str()) {
        if sid != candidate_id {
            if let Some(n) = m.get(sid) {
                return matches!(n.status, NodeStatus::Probation | NodeStatus::Adopted);
            }
        }
    }
    false
}

fn edge_weight(e: &Edge, cfg: &AttractorConfig) -> f64 {
    match e.status {
        EdgeStatus::Confirmed => 1.0,
        EdgeStatus::Candidate => cfg.proposed_edge_weight,
        EdgeStatus::Decayed => 0.0,
    }
}

fn tokenize_lower(text: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "that", "this", "from", "into", "tool", "tools", "a", "an",
        "to", "of", "in", "on", "is", "it", "by", "or",
    ];
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in text.split(|c: char| !c.is_ascii_alphanumeric()) {
        let w = raw.to_ascii_lowercase();
        if w.len() < 2 || STOP.contains(&w.as_str()) {
            continue;
        }
        if seen.insert(w.clone()) {
            out.push(w);
        }
    }
    out
}

pub fn token_jaccard(a: &str, b: &str) -> f64 {
    let ta: std::collections::HashSet<String> = tokenize_lower(a).into_iter().collect();
    let tb: std::collections::HashSet<String> = tokenize_lower(b).into_iter().collect();
    if ta.is_empty() && tb.is_empty() {
        return 0.0;
    }
    let inter = ta.intersection(&tb).count() as f64;
    let union = ta.union(&tb).count() as f64;
    if union == 0.0 {
        0.0
    } else {
        (inter / union).clamp(0.0, 1.0)
    }
}

fn sheet_what(body: &str) -> String {
    if let Some(rest) = body.split_once("## What") {
        let rest = rest.1.trim_start_matches('\n');
        return rest
            .split("\n## ")
            .next()
            .unwrap_or(rest)
            .trim()
            .to_string();
    }
    body.trim().to_string()
}

fn candidate_sheet<'a>(m: &'a Mind, candidate_id: &str) -> Option<&'a Node> {
    for (e, other) in m.neighbors(candidate_id) {
        if e.kind == EdgeKind::BelongsTo
            && other.kind == NodeKind::Sheet
            && e.from == other.id
            && e.to == candidate_id
        {
            return m.get(&other.id);
        }
    }
    // Also accept Sheet -> Candidate belongs_to in either endpoint order.
    for n in m.all_nodes() {
        if n.kind == NodeKind::Sheet {
            if let Some(e) = m.all_edges().iter().find(|e| {
                e.kind == EdgeKind::BelongsTo
                    && ((e.from == n.id && e.to == candidate_id)
                        || (e.to == n.id && e.from == candidate_id))
            }) {
                let _ = e;
                return Some(n);
            }
        }
    }
    None
}

pub fn score_pull(
    m: &Mind,
    candidate_id: &str,
    cfg: &AttractorConfig,
    now_ms: u128,
) -> Option<PullBreakdown> {
    let cand = m.get(candidate_id)?;
    if cand.kind != NodeKind::Candidate {
        return None;
    }
    let half_life = cfg.half_life_days;
    let mut gap_contrib: std::collections::BTreeMap<String, f64> =
        std::collections::BTreeMap::new();
    let mut addressed: Vec<(String, f64)> = Vec::new();
    for e in m.all_edges() {
        if e.kind != EdgeKind::Addresses || e.from != candidate_id {
            continue;
        }
        let Some(gap) = m.get(&e.to) else { continue };
        if gap.kind != NodeKind::Gap
            || gap.status == NodeStatus::Archived
            || gap_resolved_for_other(m, gap, candidate_id)
        {
            continue;
        }
        let w = edge_weight(e, cfg);
        if w <= 0.0 {
            continue;
        }
        let conf = e.confidence.clamp(0.0, 1.0);
        let eff = effective_demand(gap, now_ms, half_life);
        let contrib = eff * conf * w;
        gap_contrib
            .entry(gap.id.clone())
            .and_modify(|v| {
                if contrib > *v {
                    *v = contrib
                }
            })
            .or_insert(contrib);
        addressed.push((gap.id.clone(), conf * w));
    }
    // Similar gaps pool at half weight via Confirmed SimilarTo edges.
    for (gid, gw) in &addressed {
        for e in m.all_edges() {
            if e.kind != EdgeKind::SimilarTo || e.status != EdgeStatus::Confirmed {
                continue;
            }
            let other_id = if e.from == *gid {
                Some(e.to.as_str())
            } else if e.to == *gid {
                Some(e.from.as_str())
            } else {
                None
            };
            let Some(other_id) = other_id else { continue };
            let Some(other) = m.get(other_id) else {
                continue;
            };
            if other.kind != NodeKind::Gap
                || other.status == NodeStatus::Archived
                || other.id == *gid
                || gap_resolved_for_other(m, other, candidate_id)
            {
                continue;
            }
            let eff = effective_demand(other, now_ms, half_life);
            let contrib = eff * *gw * 0.5;
            gap_contrib
                .entry(other.id.clone())
                .and_modify(|v| {
                    if contrib > *v {
                        *v = contrib
                    }
                })
                .or_insert(contrib);
        }
    }
    let demand: f64 = gap_contrib.values().sum();
    let top_gap = gap_contrib
        .iter()
        .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(id, _)| id.clone());
    // novelty: other Active/Proposed Candidates with Confirmed Addresses to top gap.
    let mut competitors: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Some(top) = &top_gap {
        for (e, other) in m.neighbors(top) {
            if e.kind != EdgeKind::Addresses || e.status != EdgeStatus::Confirmed {
                continue;
            }
            if other.id == candidate_id || other.kind != NodeKind::Candidate {
                continue;
            }
            if matches!(other.status, NodeStatus::Active | NodeStatus::Proposed) {
                competitors.insert(other.id.clone());
            }
        }
        // Also handle edges Candidate -> Gap direction (from == other id, to == top).
        for e in m.all_edges() {
            if e.kind == EdgeKind::Addresses
                && e.to == *top
                && e.status == EdgeStatus::Confirmed
                && e.from != candidate_id
            {
                if let Some(other) = m.get(&e.from) {
                    if other.kind == NodeKind::Candidate
                        && matches!(other.status, NodeStatus::Active | NodeStatus::Proposed)
                    {
                        competitors.insert(other.id.clone());
                    }
                }
            }
        }
    }
    let novelty = 1.0 / (1.0 + competitors.len() as f64);

    let sheet = candidate_sheet(m, candidate_id);
    let sheet_what = sheet.map(|s| sheet_what(&s.body)).unwrap_or_default();
    let cand_text = format!("{} {} {}", cand.title, cand.tags.join(" "), sheet_what);
    let mut overlap = 0.0f64;
    let mut overlap_reason: Option<String> = None;
    for n in m.all_nodes() {
        if n.status != NodeStatus::Active
            || !matches!(n.kind, NodeKind::Capability | NodeKind::Skill)
        {
            continue;
        }
        let sim = token_jaccard(&cand_text, &format!("{} {}", n.title, n.body));
        if sim > overlap {
            overlap = sim;
            let label = if n.kind == NodeKind::Capability {
                "tool"
            } else {
                "skill"
            };
            overlap_reason = Some(format!(
                "overlaps {label} `{}` ({:.2})",
                n.title.trim(),
                sim
            ));
        }
    }

    let mut risk = 0.0f64;
    let mut reasons: Vec<String> = Vec::new();
    let mut add_risk = |v: f64, why: &str, reasons: &mut Vec<String>| {
        risk += v;
        reasons.push(why.to_string());
    };
    let meta = &cand.meta;
    let build_eligible = meta.get("build_eligible").and_then(|v| v.as_bool()) == Some(true);
    let archived = meta.get("archived").and_then(|v| v.as_bool()) == Some(true);
    if !build_eligible {
        reasons.push("not build_eligible".to_string());
    }
    if archived {
        reasons.push("archived".to_string());
    }
    if !matches!(cand.status, NodeStatus::Active | NodeStatus::Proposed) {
        reasons.push(format!("status is {}", cand.status.label()));
    }
    if let Some(act) = meta.get("last_activity").and_then(|v| v.as_str()) {
        if let Some(secs) = parse_iso_secs(act) {
            let now_secs = (now_ms / 1000) as u64;
            if now_secs.saturating_sub(secs) > 12 * 30 * 86_400 {
                add_risk(0.3, "last activity older than 12 months", &mut reasons);
            }
        }
    }
    let stars = meta.get("stars").and_then(|v| v.as_u64()).unwrap_or(0);
    if stars < 50 {
        add_risk(0.2, "stars < 50", &mut reasons);
    }
    let sheet_meta = sheet.map(|s| &s.meta);
    let flag = |k: &str| -> bool {
        sheet_meta.and_then(|m| m.get(k)).and_then(|v| v.as_bool()) == Some(true)
            || meta.get(k).and_then(|v| v.as_bool()) == Some(true)
    };
    if flag("needs_exec") {
        add_risk(0.3, "needs_exec", &mut reasons);
    }
    if flag("needs_network") {
        add_risk(0.3, "needs_network", &mut reasons);
    }
    if flag("needs_write") {
        add_risk(0.1, "needs_write", &mut reasons);
    }
    let total = (demand + 0.5 * novelty - overlap - risk).max(0.0);
    let eligible = build_eligible
        && !archived
        && matches!(cand.status, NodeStatus::Active | NodeStatus::Proposed)
        && total >= 0.0;
    if let Some(r) = overlap_reason {
        reasons.insert(0, r);
    }
    reasons.push(format!(
        "demand {:.2}, novelty {:.2}, overlap {:.2}, risk {:.2}",
        demand, novelty, overlap, risk
    ));
    Some(PullBreakdown {
        demand,
        novelty,
        overlap,
        risk,
        total,
        eligible,
        reasons,
    })
}

pub fn apply_pull(
    m: &mut Mind,
    candidate_id: &str,
    b: &PullBreakdown,
    now_ms: u128,
) -> Result<(), String> {
    let mut node = m
        .get(candidate_id)
        .cloned()
        .ok_or_else(|| format!("candidate not found: {candidate_id}"))?;
    node.pull = b.total;
    node.meta.insert(
        "pull_breakdown".into(),
        json!({
            "demand": b.demand, "novelty": b.novelty, "overlap": b.overlap, "risk": b.risk,
            "total": b.total, "eligible": b.eligible, "reasons": b.reasons,
            "at": crate::util::iso_from_secs((now_ms / 1000) as u64),
        }),
    );
    m.upsert_node(node)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mind::{EdgeOrigin, Mind, Node, NodeKind, NodeStatus, Origin, Source};
    use crate::util::iso_from_secs;

    fn now_ms() -> u128 {
        parse_iso_secs("2026-12-20T00:00:00Z").unwrap() as u128 * 1000
    }
    fn node(id: &str, kind: NodeKind, title: &str, demand: f64) -> Node {
        let ts = iso_from_secs((now_ms() / 1000) as u64);
        Node {
            id: id.to_string(),
            kind,
            key: Some(format!("k:{id}")),
            title: title.into(),
            body: String::new(),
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
            meta: serde_json::Map::new(),
        }
    }
    fn edge(id: &str, from: &str, to: &str, kind: EdgeKind, conf: f64, status: EdgeStatus) -> Edge {
        Edge {
            id: id.into(),
            from: from.into(),
            to: to.into(),
            kind,
            confidence: conf,
            origin: EdgeOrigin::Proposed,
            status,
            created: String::new(),
            last_reinforced: String::new(),
            meta: Default::default(),
        }
    }
    fn candidate(id: &str, eligible: bool) -> Node {
        let mut n = node(id, NodeKind::Candidate, "pdf-reader", 0.0);
        n.meta.insert("build_eligible".into(), json!(eligible));
        n.meta.insert("stars".into(), json!(100));
        n.meta
            .insert("last_activity".into(), json!("2026-11-01T00:00:00Z"));
        n
    }
    fn mind() -> (tempfile::TempDir, Mind) {
        let tmp = tempfile::tempdir().unwrap();
        let m = Mind::load_at(tmp.path()).unwrap();
        (tmp, m)
    }
    fn cfg() -> AttractorConfig {
        AttractorConfig::default()
    }

    #[test]
    fn pull_confirmed_weight_candidate_weight_decayed_ignored_and_floor() {
        let (_t, mut m) = mind();
        let now = now_ms();
        m.upsert_node(node("g1", NodeKind::Gap, "pdf", 8.0))
            .unwrap();
        m.upsert_node(candidate("c1", true)).unwrap();
        m.upsert_edge(edge(
            "e1",
            "c1",
            "g1",
            EdgeKind::Addresses,
            0.8,
            EdgeStatus::Confirmed,
        ))
        .unwrap();
        let b = score_pull(&m, "c1", &cfg(), now).unwrap();
        assert!((b.demand - 6.4).abs() < 1e-6, "{b:?}");
        assert!(b.eligible);
        let mut m2 = m.clone();
        m2.upsert_edge(edge(
            "e1",
            "c1",
            "g1",
            EdgeKind::Addresses,
            0.8,
            EdgeStatus::Candidate,
        ))
        .unwrap();
        let b2 = score_pull(&m2, "c1", &cfg(), now).unwrap();
        assert!((b2.demand - 3.2).abs() < 1e-6, "{b2:?}");
        let mut m3 = m.clone();
        m3.upsert_edge(edge(
            "e1",
            "c1",
            "g1",
            EdgeKind::Addresses,
            0.8,
            EdgeStatus::Decayed,
        ))
        .unwrap();
        let b3 = score_pull(&m3, "c1", &cfg(), now).unwrap();
        assert!(b3.demand.abs() < 1e-9, "{b3:?}");
        // total floored at 0 with high overlap/risk
        let mut m4 = m.clone();
        m4.upsert_node(node("cap1", NodeKind::Capability, "pdf-reader", 0.0))
            .unwrap();
        let mut cap = node("cap1", NodeKind::Capability, "pdf-reader", 0.0);
        cap.body = "pdf reader".into();
        m4.upsert_node(cap).unwrap();
        let b4 = score_pull(&m4, "c1", &cfg(), now).unwrap();
        assert!(b4.total >= 0.0 && b4.total < b.demand, "{b4:?}");
    }

    #[test]
    fn pull_similar_gap_pooling_half_weight_once_and_half_life() {
        let (_t, mut m) = mind();
        let now = now_ms();
        m.upsert_node(node("g1", NodeKind::Gap, "pdf", 4.0))
            .unwrap();
        m.upsert_node(node("g2", NodeKind::Gap, "docs", 8.0))
            .unwrap();
        m.upsert_node(candidate("c1", true)).unwrap();
        m.upsert_edge(edge(
            "e1",
            "c1",
            "g1",
            EdgeKind::Addresses,
            0.8,
            EdgeStatus::Confirmed,
        ))
        .unwrap();
        let mut sim = edge(
            "s1",
            "g1",
            "g2",
            EdgeKind::SimilarTo,
            1.0,
            EdgeStatus::Confirmed,
        );
        sim.origin = EdgeOrigin::Observed;
        m.upsert_edge(sim).unwrap();
        let b = score_pull(&m, "c1", &cfg(), now).unwrap();
        // g1: 4*0.8=3.2; g2: 8*0.8*0.5=3.2 -> 6.4
        assert!((b.demand - 6.4).abs() < 1e-6, "{b:?}");
        // second similar edge to same gap must not double count
        let mut sim2 = edge(
            "s2",
            "c1",
            "g2",
            EdgeKind::SimilarTo,
            1.0,
            EdgeStatus::Confirmed,
        );
        sim2.origin = EdgeOrigin::Observed;
        m.upsert_edge(sim2).unwrap();
        let b2 = score_pull(&m, "c1", &cfg(), now).unwrap();
        assert!((b2.demand - b.demand).abs() < 1e-6, "{b2:?}");
        // half-life parameter respected
        let mut c7 = cfg();
        c7.half_life_days = 7.0;
        let later = now + 14 * 86_400_000u128;
        let b14 = score_pull(&m, "c1", &cfg(), later).unwrap();
        let b7 = score_pull(&m, "c1", &c7, later).unwrap();
        assert!(
            b7.demand < b14.demand,
            "7d half life should decay more: b7={b7:?} b14={b14:?}"
        );
    }

    #[test]
    fn pull_novelty_competitors_overlap_risk_and_eligibility() {
        let (_t, mut m) = mind();
        let now = now_ms();
        m.upsert_node(node("g1", NodeKind::Gap, "pdf", 8.0))
            .unwrap();
        m.upsert_node(candidate("c1", true)).unwrap();
        m.upsert_edge(edge(
            "e1",
            "c1",
            "g1",
            EdgeKind::Addresses,
            0.8,
            EdgeStatus::Confirmed,
        ))
        .unwrap();
        assert!((score_pull(&m, "c1", &cfg(), now).unwrap().novelty - 1.0).abs() < 1e-9);
        for (i, id) in ["c2", "c3"].iter().enumerate() {
            m.upsert_node(candidate(id, true)).unwrap();
            m.upsert_edge(edge(
                &format!("e{}", i + 2),
                id,
                "g1",
                EdgeKind::Addresses,
                0.8,
                EdgeStatus::Confirmed,
            ))
            .unwrap();
        }
        let b = score_pull(&m, "c1", &cfg(), now).unwrap();
        assert!((b.novelty - 1.0 / 3.0).abs() < 1e-6, "{b:?}");
        // non-eligible
        m.upsert_node(candidate("gpl", false)).unwrap();
        m.upsert_edge(edge(
            "e9",
            "gpl",
            "g1",
            EdgeKind::Addresses,
            0.8,
            EdgeStatus::Confirmed,
        ))
        .unwrap();
        let bg = score_pull(&m, "gpl", &cfg(), now).unwrap();
        assert!(
            !bg.eligible && bg.reasons.iter().any(|r| r.contains("not build_eligible")),
            "{bg:?}"
        );
        // overlap with capability
        let mut cap = node("cap", NodeKind::Capability, "pdf-reader", 0.0);
        cap.body = "pdf reader".into();
        m.upsert_node(cap).unwrap();
        let bo = score_pull(&m, "c1", &cfg(), now).unwrap();
        assert!(bo.overlap > 0.0, "{bo:?}");
        assert!(
            bo.reasons.iter().any(|r| r.contains("overlaps tool")),
            "{bo:?}"
        );
        // each risk term: old activity, low stars, needs flags
        let mut bad = candidate("risk", true);
        bad.meta
            .insert("last_activity".into(), json!("2024-01-01T00:00:00Z"));
        bad.meta.insert("stars".into(), json!(3));
        bad.meta.insert("needs_exec".into(), json!(true));
        bad.meta.insert("needs_network".into(), json!(true));
        bad.meta.insert("needs_write".into(), json!(true));
        m.upsert_node(bad).unwrap();
        let br = score_pull(&m, "risk", &cfg(), now).unwrap();
        assert!(br.risk >= 1.2 - 1e-9, "{br:?}");
    }
}
