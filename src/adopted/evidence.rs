//! Adopted tool evidence collection (v0.17 life-5): computed from session logs,
//! the Mind, and Workbench runs; stored incrementally in registry + candidate
//! meta. Code counts facts; the pure decision function judges them.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

use super::{RegistryEntry, load_registry_at, with_registry_lock};
use crate::config::HarnessPaths;
use crate::mind::{Edge, EdgeKind, EdgeOrigin, EdgeStatus, Mind, NodeKind, NodeStatus};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct LastBench {
    #[serde(default)]
    pub run_id: String,
    #[serde(default)]
    pub passed: bool,
    #[serde(default)]
    pub at: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Evidence {
    #[serde(default)]
    pub calls: u64,
    #[serde(default)]
    pub ok: u64,
    #[serde(default)]
    pub errors: u64,
    #[serde(default)]
    pub denied: u64,
    #[serde(default)]
    pub sessions_available: u64,
    #[serde(default)]
    pub sessions_called: u64,
    #[serde(default)]
    pub recurrences: u64,
    #[serde(default)]
    pub last_bench: LastBench,
    #[serde(default)]
    pub bench_failed_streak: u64,
    #[serde(default)]
    pub adopted_tamper: bool,
    #[serde(default)]
    pub updated_at: String,
}

impl Evidence {
    pub fn success_rate(&self) -> f64 {
        if self.calls == 0 {
            0.0
        } else {
            self.ok as f64 / self.calls as f64
        }
    }
}

pub fn adopted_call_event(tool: &str, outcome: &str) -> serde_json::Value {
    serde_json::json!({"type": "adopted_call", "tool": tool, "outcome": outcome})
}

fn event_ts(e: &serde_json::Value) -> &str {
    e.get("ts").and_then(|t| t.as_str()).unwrap_or("")
}

fn addr_gap_ids(m: &Mind, candidate_id: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for e in m.all_edges() {
        if e.kind == EdgeKind::Addresses
            && e.from == candidate_id
            && e.status != EdgeStatus::Decayed
        {
            if let Some(g) = m.get(&e.to) {
                if g.kind == NodeKind::Gap && !ids.contains(&g.id) {
                    ids.push(g.id.clone());
                }
            }
        }
    }
    ids
}

/// Synthetic lifecycle/bench/scout/attractor/orchestrator logs are not user
/// work sessions and must not inflate sessions_available/called evidence.
fn is_synthetic_session_stem(sid: &str) -> bool {
    sid == "adopted"
        || sid.starts_with("bench-")
        || sid.starts_with("scout-")
        || sid.starts_with("attract-")
        || sid.starts_with("orchestrator-")
}

fn tamper_for_slug(paths: &HarnessPaths, slug: &str) -> bool {
    if let Ok(rd) = fs::read_dir(&paths.sessions) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&p) {
                for line in text.lines() {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                        if v.get("type").and_then(|t| t.as_str()) == Some("adopted_tamper")
                            && v.get("slug").and_then(|s| s.as_str()) == Some(slug)
                        {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

fn project_node(m: &Mind, workspace: &Path) -> Option<String> {
    let canon = fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let key = format!("project:{}", canon.to_string_lossy());
    m.find_by_key(NodeKind::Project, &key).map(|n| n.id.clone())
}

fn reinforce_edge(
    m: &mut Mind,
    from: &str,
    to: &str,
    kind: EdgeKind,
    now: &str,
) -> Result<(), String> {
    if let Some(existing) = m
        .all_edges()
        .into_iter()
        .find(|e| e.from == from && e.to == to && e.kind == kind)
        .cloned()
    {
        let mut e = existing;
        e.last_reinforced = now.to_string();
        e.confidence = (e.confidence + 0.1).min(1.0);
        m.upsert_edge(e)?;
        return Ok(());
    }
    let mut e = Edge {
        id: String::new(),
        from: from.to_string(),
        to: to.to_string(),
        kind,
        confidence: 0.7,
        origin: EdgeOrigin::Observed,
        status: EdgeStatus::Confirmed,
        created: now.to_string(),
        last_reinforced: now.to_string(),
        meta: serde_json::Map::new(),
    };
    e.id = String::new();
    m.upsert_edge(e)?;
    Ok(())
}

/// Collect evidence for one registry entry from workspace session logs, the
/// Mind and Workbench runs, reinforce UsedIn/FailedIn edges, and persist the
/// summary in registry and candidate meta.
pub fn collect_evidence_at(
    home: &Path,
    workspace_root: &Path,
    slug: &str,
) -> Result<Evidence, String> {
    let entries = load_registry_at(home)?;
    let entry = entries
        .into_iter()
        .find(|e| e.slug == slug)
        .ok_or_else(|| format!("adopted tool not found: {slug}"))?;
    collect_for_entry(home, workspace_root, &entry)
}

pub fn collect_for_entry(
    home: &Path,
    workspace_root: &Path,
    entry: &RegistryEntry,
) -> Result<Evidence, String> {
    let slug = entry.slug.as_str();
    let prefix = format!("adopted_{slug}_");
    let paths = HarnessPaths::new(workspace_root);
    let mind_dir = home.join("mind");
    let mind_opt = Mind::load_at(&mind_dir).ok();
    let gap_ids = mind_opt
        .as_ref()
        .map(|m| addr_gap_ids(m, &entry.candidate_id))
        .unwrap_or_default();
    let gap_keys: HashSet<String> = gap_ids
        .iter()
        .filter_map(|id| {
            mind_opt
                .as_ref()
                .and_then(|m| m.get(id))
                .and_then(|g| g.key.clone())
        })
        .collect();
    let mut ev = Evidence::default();
    let mut available_sessions: HashSet<String> = HashSet::new();
    let mut called_sessions: HashSet<String> = HashSet::new();
    let mut session_stats: std::collections::BTreeMap<String, (u64, u64, bool)> =
        std::collections::BTreeMap::new();
    if let Ok(rd) = fs::read_dir(&paths.sessions) {
        for entry_file in rd.flatten() {
            let p = entry_file.path();
            if p.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(sid) = p.file_stem().and_then(|s| s.to_str()).map(str::to_string) else {
                continue;
            };
            if is_synthetic_session_stem(&sid) {
                continue;
            }
            let Ok(text) = fs::read_to_string(&p) else {
                continue;
            };
            let mut any_event = false;
            for line in text.lines() {
                let Ok(evv) = serde_json::from_str::<serde_json::Value>(line) else {
                    continue;
                };
                any_event = true;
                let typ = evv.get("type").and_then(|t| t.as_str()).unwrap_or("");
                if typ == "session_start" {
                    any_event = true;
                }
                if typ == "adopted_call" {
                    let tool = evv.get("tool").and_then(|t| t.as_str()).unwrap_or("");
                    if !tool.starts_with(&prefix) {
                        continue;
                    }
                    let outcome = evv.get("outcome").and_then(|o| o.as_str()).unwrap_or("");
                    ev.calls += 1;
                    called_sessions.insert(sid.clone());
                    let st = session_stats.entry(sid.clone()).or_insert((0, 0, false));
                    st.0 += 1;
                    match outcome {
                        "ok" => ev.ok += 1,
                        "denied" => {
                            ev.denied += 1;
                            st.1 += 1;
                        }
                        "timeout" | "tool_error" => {
                            ev.errors += 1;
                            st.1 += 1;
                        }
                        _ => {}
                    }
                }
                if typ == "mind_gap" {
                    let key = evv.get("key").and_then(|k| k.as_str()).unwrap_or("");
                    if gap_keys.contains(key) && event_ts(&evv) >= entry.started_at.as_str() {
                        ev.recurrences += 1;
                        if session_stats.contains_key(&sid) {
                            if let Some(st) = session_stats.get_mut(&sid) {
                                st.2 = true;
                            }
                        } else {
                            let st = session_stats.entry(sid.clone()).or_insert((0, 0, false));
                            st.2 = true;
                        }
                    }
                }
            }
            if any_event {
                available_sessions.insert(sid);
            }
        }
    }
    ev.sessions_available = available_sessions.len() as u64;
    ev.sessions_called = called_sessions.len() as u64;
    ev.adopted_tamper = tamper_for_slug(&paths, slug);
    // Workbench probation runs after started_at.
    let runs = crate::bench::run::list_runs_at(home, 200);
    let mut probation_runs: Vec<_> = runs
        .into_iter()
        .filter(|r| {
            r.pack_id.starts_with("probation-")
                && (r.pack_id.ends_with(&format!("-{slug}")) || r.pack_id.contains(slug))
                && r.started_at >= entry.started_at
        })
        .collect();
    probation_runs.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    if let Some(latest) = probation_runs.first() {
        ev.last_bench = LastBench {
            run_id: latest.id.clone(),
            passed: latest.status == "passed",
            at: latest.started_at.clone(),
        };
    }
    let mut streak = 0u64;
    for r in &probation_runs {
        if r.status == "passed" {
            break;
        }
        streak += 1;
    }
    ev.bench_failed_streak = streak;
    ev.updated_at = crate::util::utc_now_iso();
    // Reinforce UsedIn / FailedIn edges per called session.
    let now = ev.updated_at.clone();
    if let Ok(mut m) = Mind::load_at(&mind_dir) {
        if let Some(proj) = project_node(&m, workspace_root) {
            let mut touched = false;
            for (sid, (calls, failed, recurred)) in &session_stats {
                if !called_sessions.contains(sid) {
                    continue;
                }
                reinforce_edge(&mut m, &entry.candidate_id, &proj, EdgeKind::UsedIn, &now)?;
                let failed_half = *calls > 0 && *failed * 2 >= *calls;
                if failed_half || *recurred {
                    reinforce_edge(&mut m, &entry.candidate_id, &proj, EdgeKind::FailedIn, &now)?;
                }
                touched = true;
            }
            if touched {
                m.upsert_node(m.get(&entry.candidate_id).cloned().unwrap_or_else(|| {
                    crate::mind::Node {
                        id: entry.candidate_id.clone(),
                        kind: NodeKind::Candidate,
                        key: None,
                        title: entry.slug.clone(),
                        body: String::new(),
                        tags: vec![],
                        source: Default::default(),
                        status: NodeStatus::Probation,
                        demand: 0.0,
                        pull: 0.0,
                        license: None,
                        url: None,
                        occurrences: 1,
                        sessions: vec![],
                        created: now.clone(),
                        updated: now.clone(),
                        last_reinforced: now.clone(),
                        meta: serde_json::Map::new(),
                    }
                }))
                .ok();
            }
        }
    }
    // Persist summary in registry + candidate meta.
    let ev_clone = ev.clone();
    with_registry_lock(home, |reg| {
        if let Some(e) = reg.iter_mut().find(|e| e.slug == slug) {
            e.evidence = Some(ev_clone.clone());
        }
        Ok(())
    })?;
    crate::mind::with_mind_lock(&mind_dir, |mm| {
        if let Some(mut cand) = mm.get(&entry.candidate_id).cloned() {
            if let Ok(v) = serde_json::to_value(&ev_clone) {
                cand.meta.insert("evidence".to_string(), v);
                mm.upsert_node(cand)?;
            }
        }
        Ok(())
    })?;
    Ok(ev)
}

/// Refresh all active adopted entries for a workspace (called on session end).
pub fn refresh_all_at(home: &Path, workspace_root: &Path) {
    let Ok(entries) = load_registry_at(home) else {
        return;
    };
    // Keep meta cap safe: evidence JSON is small, prune if a candidate rejects.
    for e in entries
        .into_iter()
        .filter(|e| matches!(e.status.as_str(), "probation" | "adopted"))
    {
        let _ = collect_for_entry(home, workspace_root, &e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adopted::{ManifestNeeds, ToolManifest};
    use crate::mind::{Mind, Node, NodeKind, NodeStatus, Origin, Source};

    fn node(id: &str, kind: NodeKind, key: Option<&str>, status: NodeStatus) -> Node {
        let now = crate::util::utc_now_iso();
        Node {
            id: id.into(),
            kind,
            key: key.map(|s| s.to_string()),
            title: id.into(),
            body: String::new(),
            tags: vec![],
            source: Source {
                origin: Origin::Session,
                reference: None,
            },
            status,
            demand: 0.0,
            pull: 0.0,
            license: None,
            url: None,
            occurrences: 1,
            sessions: vec![],
            created: now.clone(),
            updated: now.clone(),
            last_reinforced: now,
            meta: serde_json::Map::new(),
        }
    }

    #[test]
    fn collects_mixed_outcomes_recurrence_after_start_and_reinforces_edges() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(ws.join(".harness/sessions")).unwrap();
        let ws_canon = fs::canonicalize(&ws).unwrap();
        let sess = ws.join(".harness/sessions");
        let tool = "adopted_pdf-text_echo";
        let mk = |evs: Vec<serde_json::Value>| {
            evs.into_iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join("\n")
                + "\n"
        };
        fs::write(
            sess.join("s1.jsonl"),
            mk(vec![
                serde_json::json!({"type":"session_start","ts":"2026-01-02T00:00:00Z"}),
                json_call(tool, "ok", "2026-01-02T00:00:01Z"),
                json_call(tool, "ok", "2026-01-02T00:00:02Z"),
            ]),
        )
        .unwrap();
        fs::write(
            sess.join("s2.jsonl"),
            mk(vec![
                serde_json::json!({"type":"session_start","ts":"2026-01-03T00:00:00Z"}),
                json_call(tool, "ok", "2026-01-03T00:00:01Z"),
                json_call(tool, "tool_error", "2026-01-03T00:00:02Z"),
            ]),
        )
        .unwrap();
        fs::write(
            sess.join("s3.jsonl"),
            mk(vec![
                serde_json::json!({"type":"session_start","ts":"2026-01-04T00:00:00Z"}),
                serde_json::json!({"type":"mind_gap","key":"user:pdf","ts":"2025-12-01T00:00:00Z"}),
                json_call(tool, "timeout", "2026-01-04T00:00:01Z"),
                serde_json::json!({"type":"mind_gap","key":"user:pdf","ts":"2026-01-04T00:00:02Z"}),
            ]),
        )
        .unwrap();
        fs::write(
            sess.join("s4.jsonl"),
            mk(vec![
                serde_json::json!({"type":"session_start","ts":"2026-01-05T00:00:00Z"}),
            ]),
        )
        .unwrap();
        let mind_dir = home.join("mind");
        let mut m = Mind::load_at(&mind_dir).unwrap();
        m.upsert_node(node(
            "n_proj",
            NodeKind::Project,
            Some(&format!("project:{}", ws_canon.to_string_lossy())),
            NodeStatus::Active,
        ))
        .unwrap();
        m.upsert_node(node(
            "n_cand",
            NodeKind::Candidate,
            Some("candidate:x"),
            NodeStatus::Probation,
        ))
        .unwrap();
        m.upsert_node(node(
            "n_gap",
            NodeKind::Gap,
            Some("user:pdf"),
            NodeStatus::Active,
        ))
        .unwrap();
        let mut addr = Edge {
            id: "e_addr".into(),
            from: "n_cand".into(),
            to: "n_gap".into(),
            kind: EdgeKind::Addresses,
            confidence: 0.8,
            origin: EdgeOrigin::Observed,
            status: EdgeStatus::Confirmed,
            created: String::new(),
            last_reinforced: String::new(),
            meta: Default::default(),
        };
        addr.id = "e_addr".into();
        m.upsert_edge(addr).unwrap();
        let manifest = ToolManifest {
            manifest_version: 1,
            name: "pdf-text".into(),
            kind: "mcp_stdio".into(),
            command: "python3".into(),
            args: vec![],
            needs: ManifestNeeds::default(),
            test_command: "true".into(),
            description: "fixture".into(),
        };
        let entry = RegistryEntry {
            slug: "pdf-text".into(),
            candidate_id: "n_cand".into(),
            gap_ids: vec!["n_gap".into()],
            status: "probation".into(),
            tree_sha: "sha".into(),
            install_dir: "/tmp/x".into(),
            manifest,
            network_approved: false,
            started_at: "2026-01-01T00:00:00Z".into(),
            decided_at: String::new(),
            decision_reason: String::new(),
            extended: false,
            evidence: None,
            runtime_prefix: None,
        };
        crate::adopted::save_registry_at(&home, std::slice::from_ref(&entry)).unwrap();
        // Latest probation bench passed.
        let run = crate::bench::run::BenchRun {
            id: "r1".into(),
            pack_id: "probation-weekly-pdf-text".into(),
            pack_title: "weekly".into(),
            source: "uh".into(),
            status: "passed".into(),
            started_at: "2026-01-06T00:00:00Z".into(),
            finished_at: Some("2026-01-06T00:00:01Z".into()),
            duration_ms: 1000,
            sandbox_backend: "none".into(),
            sandbox_requested: "none".into(),
            uh_version: crate::VERSION.into(),
            os: "test".into(),
            items: vec![],
            approvals: Default::default(),
            error: None,
        };
        let rdir = crate::bench::run::run_dir_at(&home, "r1").unwrap();
        fs::create_dir_all(&rdir).unwrap();
        crate::bench::run::write_run(&rdir, &run).unwrap();
        let ev = collect_evidence_at(&home, &ws, "pdf-text").unwrap();
        assert_eq!(ev.calls, 5, "{ev:?}");
        assert_eq!(ev.ok, 3);
        assert_eq!(ev.errors, 2);
        assert_eq!(ev.denied, 0);
        assert_eq!(ev.sessions_available, 4);
        assert_eq!(ev.sessions_called, 3);
        assert_eq!(ev.recurrences, 1, "only the post-start mind_gap counts");
        assert_eq!(ev.last_bench.run_id, "r1");
        assert!(ev.last_bench.passed);
        assert!(!ev.adopted_tamper);
        let m = Mind::load_at(&mind_dir).unwrap();
        let has = |kind: EdgeKind| {
            m.all_edges()
                .into_iter()
                .any(|e| e.from == "n_cand" && e.to == "n_proj" && e.kind == kind)
        };
        assert!(has(EdgeKind::UsedIn), "UsedIn reinforced");
        assert!(
            has(EdgeKind::FailedIn),
            "FailedIn reinforced for 50% error + recurrence"
        );
        let cand = m.get("n_cand").unwrap();
        assert_eq!(cand.meta["evidence"]["calls"], 5);
        let reg = crate::adopted::load_registry_at(&home).unwrap();
        assert_eq!(reg[0].evidence.as_ref().unwrap().ok, 3);
    }

    fn json_call(tool: &str, outcome: &str, ts: &str) -> serde_json::Value {
        let mut v = adopted_call_event(tool, outcome);
        v["ts"] = serde_json::json!(ts);
        v
    }
}
