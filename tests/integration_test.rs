//! Integration test for the DESIGN.md summarizer in `harness::detect`.
//! (Written by Ultimate Harness's self-improvement loop, uh-self 1be3fad8.)

use std::fs;

#[test]
fn test_design_md_summary_includes_headings() {
    let dir = tempfile::tempdir().unwrap();
    let md = "# Main Design\n\nIntro text.\n\n## Subheading";
    fs::write(dir.path().join("DESIGN.md"), md).unwrap();
    let p = harness::detect::scan_project(dir.path()).unwrap();
    let summary = p.design_md_summary();
    assert!(summary.contains("Main Design"), "summary: {summary}");
    assert!(summary.contains("Subheading"), "summary: {summary}");
}
