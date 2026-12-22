//! Integration test for the DESIGN.md summarizer in `harness::detect`.

use std::fs;
use std::path::Path;

#[test]
fn test_design_md_summary_includes_headings() {
    let dir = "/tmp/test_design";
    fs::create_dir_all(dir).unwrap();
    let md = "# Main Design\n\nIntro text.\n\n## Subheading";
    fs::write(format!("{dir}/DESIGN.md"), md).unwrap();
    let p = harness::detect::scan_project(Path::new(dir)).unwrap();
    let summary = p.design_md_summary();
    assert!(summary.contains("Main Design"), "summary: {summary}");
    assert!(summary.contains("Subheading"), "summary: {summary}");
    fs::remove_dir_all(dir).unwrap();
}
