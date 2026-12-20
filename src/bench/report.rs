//! Workbench run reports (v0.16): compact paste-into-review-chat markdown,
//! last-30-line failure output, secret-line redaction, and an 8 KB cap.

use std::fs;
use std::path::{Path, PathBuf};

use super::run::{BenchRun, load_run_at, run_dir_at};
use crate::util::{format_duration_ms, looks_like_secret};

pub const REPORT_CAP_BYTES: usize = 8 * 1024;
const REDACTED: &str = "[redacted]";

fn table_cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ").replace('\r', "")
}

fn last_output_lines(run_dir: &Path, item_id: &str, n: usize) -> String {
    let path = run_dir.join(format!("{item_id}.log"));
    let text = fs::read_to_string(&path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let skip = lines.len().saturating_sub(n);
    let out = lines[skip..].join("\n");
    if out.trim().is_empty() {
        "(no output)".to_string()
    } else {
        out
    }
}

/// Redact lines matching `looks_like_secret` and cap to 8 KB.
pub fn redact_and_cap(markdown: &str) -> String {
    let mut out = String::new();
    for line in markdown.lines() {
        if looks_like_secret(line) {
            out.push_str(REDACTED);
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    if out.len() <= REPORT_CAP_BYTES {
        return out;
    }
    let marker = "\n…[truncated at 8 KB]\n";
    let limit = REPORT_CAP_BYTES.saturating_sub(marker.len());
    let mut end = limit;
    while end > 0 && !out.is_char_boundary(end) {
        end -= 1;
    }
    let mut capped = out[..end].to_string();
    capped.push_str(marker);
    capped
}

/// Build the compact markdown report for a run.
pub fn report_markdown(run: &BenchRun, run_dir: &Path) -> String {
    let mut s = String::new();
    s.push_str(&format!("# Bench run `{}`\n\n", run.id));
    s.push_str(&format!(
        "- **Pack:** `{}` — {} (source: {})\n",
        table_cell(&run.pack_id),
        table_cell(&run.pack_title),
        table_cell(&run.source)
    ));
    s.push_str(&format!("- **UH version:** {}\n", run.uh_version));
    s.push_str(&format!("- **OS:** {}\n", run.os));
    s.push_str(&format!(
        "- **Sandbox:** {} (requested {})\n",
        run.sandbox_backend, run.sandbox_requested
    ));
    if run.sandbox_backend == "none" {
        s.push_str("- **⚠ Ran without a sandbox; classifications were the only guard.**\n");
    }
    s.push_str(&format!(
        "- **Status:** {} · {} item(s) · {}\n",
        run.status,
        run.items.len(),
        format_duration_ms(run.duration_ms as u128)
    ));
    s.push_str(&format!(
        "- **Started:** {} · **Finished:** {}\n\n",
        run.started_at,
        run.finished_at.as_deref().unwrap_or("(running)")
    ));
    s.push_str("## Summary\n\n| Item | Class | Result | Duration |\n|---|---|---|---|\n");
    for item in &run.items {
        s.push_str(&format!(
            "| {} ({}) | {} | {} | {} |\n",
            table_cell(&item.id),
            table_cell(&item.title),
            item.class
                .map(|c| c.label().to_string())
                .unwrap_or_else(|| "refused".to_string()),
            item.status,
            format_duration_ms(item.duration_ms as u128)
        ));
    }
    let non_passed: Vec<_> = run
        .items
        .iter()
        .filter(|i| {
            matches!(
                i.status.as_str(),
                "failed" | "timed_out" | "refused" | "stopped"
            )
        })
        .collect();
    if !non_passed.is_empty() {
        s.push_str("\n## Failures\n\n");
        for item in non_passed {
            s.push_str(&format!(
                "### `{}` — {} ({} · {})\n",
                item.id,
                item.title,
                item.class
                    .map(|c| c.label().to_string())
                    .unwrap_or_else(|| "refused".to_string()),
                item.status
            ));
            if !item.reasons.is_empty() {
                s.push_str("Reasons:\n");
                for r in &item.reasons {
                    s.push_str(&format!("- {r}\n"));
                }
            }
            let failed_expectations: Vec<_> =
                item.expectations.iter().filter(|e| !e.passed).collect();
            if !failed_expectations.is_empty() {
                s.push_str("Expectation failures:\n");
                for e in failed_expectations {
                    s.push_str(&format!("- {}: {}\n", e.name, e.detail));
                }
            }
            s.push_str("Last 30 lines of output:\n```\n");
            s.push_str(&last_output_lines(run_dir, &item.id, 30));
            if !last_output_lines(run_dir, &item.id, 30).ends_with('\n') {
                s.push('\n');
            }
            s.push_str("```\n");
        }
    }
    let repairs: Vec<(&str, &serde_json::Value)> = run
        .items
        .iter()
        .flat_map(|it| it.repairs.iter().map(move |r| (it.id.as_str(), r)))
        .collect();
    if !repairs.is_empty() {
        s.push_str("\n## Repairs\n\n");
        for (item_id, r) in repairs {
            let applied = r["applied"].as_bool().unwrap_or(false);
            let status = r["status"].as_str().unwrap_or("unknown");
            let reason = r["proposed_reason"].as_str().unwrap_or("");
            let old_cwd = r["old_cwd"].as_str().unwrap_or("");
            let new_cwd = r["proposed_cwd"].as_str().unwrap_or(old_cwd);
            let old_cmd = r["old_command"].as_str().unwrap_or("");
            let new_cmd = r["proposed_command"].as_str().unwrap_or("");
            s.push_str(&format!(
                "- `{item_id}` attempt {}: **{status}** ({}) — {}\n  - cwd: `{}` → `{}`\n  - command: `{}` → `{}`\n  - gate: {}\n",
                r["attempt"].as_u64().unwrap_or(0),
                if applied { "applied" } else { "not applied" },
                table_cell(reason),
                table_cell(old_cwd),
                table_cell(new_cwd),
                table_cell(old_cmd),
                table_cell(new_cmd),
                table_cell(r["gate_detail"].as_str().unwrap_or("")),
            ));
        }
    }
    redact_and_cap(&s)
}

/// Load a run by id from `<home>/bench/runs/<id>` and render its report.
pub fn report_at(home: &Path, run_id: &str) -> Result<(String, String), String> {
    let run = load_run_at(home, run_id)?;
    let dir: PathBuf = run_dir_at(home, run_id)?;
    let md = report_markdown(&run, &dir);
    Ok((run.id.clone(), md))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::risk::RiskClass;
    use crate::bench::run::{ExpectationResult, RunItem};

    fn item(id: &str, status: &str) -> RunItem {
        RunItem {
            id: id.into(),
            title: id.into(),
            why: String::new(),
            cwd: "/ws".into(),
            command: "cmd".into(),
            declared_risk: None,
            class: Some(RiskClass::Build),
            approved: true,
            status: status.into(),
            duration_ms: 120,
            exit_code: Some(1),
            timed_out: false,
            reasons: vec!["exit 1 (expected 0)".into()],
            expectations: vec![ExpectationResult {
                name: "stdout_contains `ok`".into(),
                passed: false,
                detail: "stdout does not contain `ok`".into(),
            }],
            repairs: vec![],
            started_at: None,
            finished_at: None,
        }
    }

    fn sample_run() -> BenchRun {
        BenchRun {
            id: "bench-report".into(),
            pack_id: "pack-1".into(),
            pack_title: "Pack title".into(),
            source: "user".into(),
            status: "failed".into(),
            started_at: "2026-12-20T00:00:00Z".into(),
            finished_at: Some("2026-12-20T00:00:01Z".into()),
            duration_ms: 1000,
            sandbox_backend: "none".into(),
            sandbox_requested: "none".into(),
            uh_version: crate::VERSION.into(),
            os: "macos aarch64".into(),
            items: vec![item("ok", "passed"), item("bad", "failed")],
            approvals: Default::default(),
            error: None,
        }
    }

    #[test]
    fn report_contains_table_failures_last_30_lines_repairs_and_redacts_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let mut lines: Vec<String> = (1..=40).map(|i| format!("out line {i}")).collect();
        lines.insert(20, "token ghp_abcdefghijklmnopqrstuvwxyz0123456789".into());
        fs::write(dir.join("bad.log"), lines.join("\n")).unwrap();
        let mut run = sample_run();
        run.items[1].repairs.push(serde_json::json!({
            "attempt":1,"status":"applied_auto","applied":true,"proposed_reason":"wrong folder",
            "old_cwd":"/old","proposed_cwd":"/ws","old_command":"cargo fmt --check",
            "proposed_command":"cargo test","gate_detail":"passed"
        }));
        let md = report_markdown(&run, &dir);
        assert!(md.contains("# Bench run `bench-report`"));
        assert!(md.contains("Pack:** `pack-1`") && md.contains("Pack title"));
        assert!(md.contains("UH version:**"));
        assert!(md.contains("OS:** macos aarch64"));
        assert!(md.contains("Sandbox:** none"));
        assert!(md.contains("⚠ Ran without a sandbox; classifications were the only guard."));
        assert!(md.contains("| bad (bad) | build | failed |"));
        assert!(md.contains("### `bad`"));
        assert!(md.contains("stdout_contains `ok`: stdout does not contain `ok`"));
        // last 30 lines only (41 lines incl. inserted secret -> starts at line 12)
        assert!(md.contains("out line 12"), "{md}");
        assert!(md.contains("out line 40"));
        assert!(!md.contains("\nout line 11\n"));
        assert!(!md.contains("\nout line 1\n"));
        // secret redacted
        assert!(!md.contains("ghp_"), "{md}");
        assert!(md.contains("[redacted]"));
        // repairs applied
        assert!(md.contains("## Repairs"));
        assert!(md.contains("attempt 1: **applied_auto** (applied)"));
        assert!(md.contains("`/old` → `/ws`"));
        // no failures section for all-pass run
        let mut clean = sample_run();
        clean.items = vec![item("ok", "passed")];
        clean.status = "passed".into();
        let md2 = report_markdown(&clean, &dir);
        assert!(!md2.contains("## Failures"));
        assert!(!md2.contains("## Repairs"));
    }

    #[test]
    fn report_cap_is_8kb_and_redaction_keeps_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let big = (1..=30)
            .map(|i| format!("line {i} {}", "x".repeat(400)))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(dir.join("bad.log"), big).unwrap();
        let run = sample_run();
        let md = report_markdown(&run, &dir);
        assert!(md.len() <= REPORT_CAP_BYTES, "len={}", md.len());
        assert!(md.contains("[truncated at 8 KB]"));
        let red = redact_and_cap("ok\nghp_abcdefghijklmnopqrstuvwxyz0123456789\nend\n");
        assert!(red.contains("ok\n[redacted]\nend\n"), "{red}");
        assert!(!red.contains("ghp_"));
    }
}
