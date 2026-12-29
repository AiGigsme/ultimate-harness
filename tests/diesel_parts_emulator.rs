//! Regression test: run the diesel.parts emulator end-to-end through the real
//! `uh company` scheduler, routines, runs, tools, readings, experiments and goal.

#[path = "../examples/support/diesel_parts_emulator.rs"]
mod emulator;

#[test]
fn diesel_parts_emulator_reaches_sustainable_profitability() {
    let report = emulator::run_diesel_parts_emulator().expect("emulator run");
    assert!(report.success);
    assert!(
        report.day <= 20,
        "expected sustainable profitability by day 20, got day {}",
        report.day
    );
    assert!(
        report.final_net_profit_usd >= report.goal_target_usd,
        "net ${} < target ${}",
        report.final_net_profit_usd,
        report.goal_target_usd
    );
    assert!(
        report.cumulative_net_profit_usd >= 0.0,
        "cumulative ${} did not recover startup losses",
        report.cumulative_net_profit_usd
    );
    assert!(
        report.profitable_streak >= 3,
        "streak {} < 3",
        report.profitable_streak
    );
    assert_eq!(report.goal_status, "met");
    assert_eq!(
        report.chosen_headline.as_deref(),
        Some("Diesel Parts In Stock")
    );
    assert!(report.experiments >= 1);
    assert!(
        report.checkout_outage_days >= 2,
        "outage days {}",
        report.checkout_outage_days
    );
    assert!(
        report.review_changes_requested >= 1,
        "review changes {}",
        report.review_changes_requested
    );
    assert!(
        report.skills_written >= 1,
        "skills {}",
        report.skills_written
    );
    assert!(report.readings >= 75, "readings {}", report.readings);
    assert!(report.tasks_total >= 30, "tasks {}", report.tasks_total);
    assert_eq!(report.tasks_done, report.tasks_total);
    let _ = std::fs::remove_dir_all(&report.home);
}
