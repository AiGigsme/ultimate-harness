//! Regression test: run the diesel.parts emulator end-to-end through the real
//! `uh company` scheduler, routines, runs, tools, readings, experiments and goal.

#[path = "../examples/support/diesel_parts_emulator.rs"]
mod emulator;

#[test]
fn diesel_parts_emulator_reaches_profitability() {
    let report = emulator::run_diesel_parts_emulator().expect("emulator run");
    assert!(report.success);
    assert!(
        report.day <= 10,
        "expected profitability by day 10, got day {}",
        report.day
    );
    assert!(
        report.final_net_profit_usd >= report.goal_target_usd,
        "net ${} < target ${}",
        report.final_net_profit_usd,
        report.goal_target_usd
    );
    assert_eq!(report.goal_status, "met");
    assert_eq!(
        report.chosen_headline.as_deref(),
        Some("Diesel Parts In Stock")
    );
    assert!(report.experiments >= 1);
    assert!(report.readings >= 32, "readings {}", report.readings);
    assert!(report.tasks_total >= 20, "tasks {}", report.tasks_total);
    assert_eq!(report.tasks_done, report.tasks_total);
    let _ = std::fs::remove_dir_all(&report.home);
}
