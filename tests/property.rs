//! v0.16 bench-9 property tests for security-critical pure functions
//! (proptest is a dev-dependency only).

use proptest::prelude::*;
use serde_json::{Value, json};
use std::fs;
use std::path::Component;

use harness::bench::risk::{RiskClass, classify};
use harness::config::AttractorConfig;
use harness::mind::pull::score_pull;
use harness::mind::{
    Edge, EdgeKind, EdgeOrigin, EdgeStatus, Mind, Node, NodeKind, NodeStatus, Origin, Source,
    neutralize_for_prompt, untrusted_inline,
};
use harness::scout::think::extract_json_object;
use harness::util::{iso_from_secs, resolve_for_write};

fn config() -> ProptestConfig {
    ProptestConfig {
        cases: 256,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn resolve_for_write_stays_under_root_and_never_through_symlink(
        parts in prop::collection::vec(
            prop::sample::select(vec![
                "a", "b", "..", ".", "/", "\\", "é", "漢", " ", "link", "escape", "file.txt",
            ]),
            1..8
        ),
        absolute in any::<bool>(),
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, root.join("escape")).unwrap();
            std::os::unix::fs::symlink(root.join("link-target"), root.join("link")).unwrap();
        }
        let root_canon = fs::canonicalize(&root).unwrap();
        let joined = parts.concat();
        let input = if absolute {
            format!("/{joined}")
        } else {
            joined.strip_prefix('/').unwrap_or(&joined).to_string()
        };
        if let Ok((path, rel)) = resolve_for_write(&root, &root_canon, &input) {
            prop_assert!(path.starts_with(&root_canon), "input={input:?} path={path:?}");
            let _ = &rel;
            // Every component after the canonical root is normal (no .. / root).
            let suffix = path.strip_prefix(&root_canon).unwrap();
            prop_assert!(suffix.components().all(|c| matches!(c, Component::Normal(_))), "suffix={suffix:?}");
            // No component of the returned path is a symlink (never write through one).
            let mut cur = root_canon.clone();
            for comp in suffix.components() {
                cur.push(comp);
                if let Ok(md) = fs::symlink_metadata(&cur) {
                    prop_assert!(!md.file_type().is_symlink(), "symlink component {}", cur.display());
                }
            }
            // The escape symlink target must never be writable/returned.
            prop_assert!(!path.starts_with(fs::canonicalize(&outside).unwrap()));
        }
    }

    #[test]
    fn prompt_neutralization_removes_brackets_newlines_and_fence_tags(
        text in ".{0,200}",
        max in 0usize..120,
    ) {
        let neutral = neutralize_for_prompt(&text);
        prop_assert!(!neutral.contains('<') && !neutral.contains('>'));
        prop_assert!(!neutral.contains("</candidate-data>"));
        let inline = untrusted_inline(&text, max);
        prop_assert!(!inline.contains('<') && !inline.contains('>'));
        prop_assert!(!inline.contains('\n') && !inline.contains('\r'));
        prop_assert!(!inline.contains("</untrusted>") && !inline.contains("<untrusted>"));
        prop_assert!(inline.chars().count() <= max, "len={} max={max}", inline.chars().count());
    }

    #[test]
    fn extract_json_object_never_panics_and_ok_parses_as_object(
        prefix in "[a-zA-Z0-9 <>\\n:{}]{0,40}",
        body in "[a-zA-Z0-9 \"{}:,._-]{0,80}",
        suffix in "[a-zA-Z0-9 <>\\n:{}]{0,40}",
    ) {
        let text = format!("{prefix}{{{body}}}{suffix}");
        // Also exercise arbitrary raw strings around braces.
        for candidate in [text, format!("{prefix}{body}{suffix}"), format!("{{{{{body}")] {
            if let Ok(s) = extract_json_object(&candidate) {
                let v: Value = serde_json::from_str(s).expect("Ok(s) must parse as JSON");
                prop_assert!(v.is_object(), "Ok(s) must be a JSON object: {s}");
            }
        }
    }

    #[test]
    fn classify_appending_and_segment_never_lowers_class(
        a in "[a-zA-Z0-9 _./|;&<>'\"`$()\\[\\]-]{0,80}",
        b in "[a-zA-Z0-9 _./|;&'\"`$()\\[\\]-]{0,80}",
    ) {
        let base: RiskClass = classify(&a);
        let appended = format!("{a} && {b}");
        prop_assert!(classify(&appended) >= base, "a={a:?} b={b:?} base={base:?} got={:?}", classify(&appended));
        let chained = format!("{a} ; {b}");
        prop_assert!(classify(&chained) >= base, "a={a:?} b={b:?}");
    }

    #[test]
    fn score_pull_is_nonnegative_finite_and_adding_confirmed_address_never_lowers_demand(
        demand in 0.0f64..100.0,
        conf in 0.0f64..1.0,
    ) {
        // Fixed title: score_pull is independent of title text, and random
        // strings could accidentally match credential-looking markers.
        let title = "candidate title";
        let tmp = tempfile::tempdir().unwrap();
        let mut m = Mind::load_at(tmp.path()).unwrap();
        let now = harness::mind::parse_iso_secs("2026-12-20T00:00:00Z").unwrap() as u128 * 1000;
        let ts = iso_from_secs((now / 1000) as u64);
        let node = |id: &str, kind: NodeKind, title: &str, demand: f64| Node {
            id: id.to_string(),
            kind,
            key: Some(format!("k:{id}")),
            title: title.to_string(),
            body: String::new(),
            tags: vec![],
            source: Source { origin: Origin::Scout, reference: None },
            status: NodeStatus::Active,
            demand,
            pull: 0.0,
            license: None,
            url: None,
            occurrences: 1,
            sessions: vec![],
            created: ts.clone(),
            updated: ts.clone(),
            last_reinforced: ts.clone(),
            meta: serde_json::Map::new(),
        };
        m.upsert_node(node("g0", NodeKind::Gap, "need pdf", demand.max(0.0))).unwrap();
        m.upsert_node(node("g1", NodeKind::Gap, title, 0.0)).unwrap();
        let mut cand = node("c1", NodeKind::Candidate, title, 0.0);
        cand.meta.insert("build_eligible".into(), json!(true));
        cand.meta.insert("stars".into(), json!(100));
        cand.meta.insert("last_activity".into(), json!("2026-11-01T00:00:00Z"));
        m.upsert_node(cand).unwrap();
        let edge = |id: &str, from: &str, to: &str, conf: f64| Edge {
            id: id.into(),
            from: from.into(),
            to: to.into(),
            kind: EdgeKind::Addresses,
            confidence: conf,
            origin: EdgeOrigin::Observed,
            status: EdgeStatus::Confirmed,
            created: String::new(),
            last_reinforced: String::new(),
            meta: Default::default(),
        };
        m.upsert_edge(edge("e0", "c1", "g0", 0.5)).unwrap();
        let before = score_pull(&m, "c1", &AttractorConfig::default(), now).unwrap();
        prop_assert!(before.total.is_finite() && before.total >= 0.0, "{before:?}");
        prop_assert!(before.demand.is_finite() && before.demand >= 0.0);
        m.upsert_edge(edge("e1", "c1", "g1", conf)).unwrap();
        let after = score_pull(&m, "c1", &AttractorConfig::default(), now).unwrap();
        prop_assert!(after.total.is_finite() && after.total >= 0.0, "{after:?}");
        prop_assert!(after.demand + 1e-12 >= before.demand, "before={before:?} after={after:?}");
    }
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn read_only_plus_write_combinations_always_fail_upward(
        ri in 0usize..14,
        wi in 0usize..20,
    ) {
        const READONLY: &[&str] = &[
            "ls", "ls -la", "cat file.txt", "echo hi", "pwd", "wc -l file",
            "head -n 5 file", "tail -n 5 file", "grep foo file", "rg foo .",
            "find . -name file", "git status", "git log --oneline -5",
            "jq . data.json",
        ];
        const WRITE: &[&str] = &[
            "touch x", "rm -f x", "cp a b", "mv a b", "mkdir x", "ln -s a b",
            "sed -i s/a/b/ f", "chmod +x x", "echo hi > out", "tee out",
            "cargo install foo", "curl https://example.com", "wget https://example.com",
            "git commit -m x", "git checkout x", "git -C /etc status",
            "rg --pre=sh pattern .", "find . -fprint /tmp/out",
            "git diff --output=/tmp/out", "tail -f log",
        ];
        let r = READONLY[ri];
        let w = WRITE[wi];
        prop_assert_eq!(classify(r), RiskClass::ReadOnly, "r={}", r);
        for sep in [" & ", "&", " ; ", "\n", " | ", " && ", " || "] {
            let cmd = format!("{r}{sep}{w}");
            prop_assert!(
                classify(&cmd) >= RiskClass::Writes,
                "cmd={:?} => {:?}",
                cmd,
                classify(&cmd)
            );
        }
        for cmd in [
            format!("{r} <({w})"),
            format!("X=1 {r}"),
            format!("( {r} ; {w} )"),
            format!("{{ {r}; {w}; }}"),
        ] {
            prop_assert!(
                classify(&cmd) >= RiskClass::Writes,
                "cmd={:?} => {:?}",
                cmd,
                classify(&cmd)
            );
        }
    }
}
