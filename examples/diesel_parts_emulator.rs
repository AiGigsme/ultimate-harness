//! Diesel.parts emulator/test app for the `uh company` loop.
//!
//! Run: `cargo run --release --example diesel_parts_emulator`
//! Logic lives in `examples/support/diesel_parts_emulator.rs` so integration
//! tests can run the same simulation via `cargo test`.

#[path = "support/diesel_parts_emulator.rs"]
mod emulator;

fn main() {
    match emulator::run_diesel_parts_emulator() {
        Ok(report) => {
            println!(
                "\nEmulator report: success={} day={} net=${:.2} target=${:.2} goal={} headline={} tasks={}/{} readings={} experiments={} home={}",
                report.success,
                report.day,
                report.final_net_profit_usd,
                report.goal_target_usd,
                report.goal_status,
                report.chosen_headline.as_deref().unwrap_or("none"),
                report.tasks_done,
                report.tasks_total,
                report.readings,
                report.experiments,
                report.home.display()
            );
        }
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    }
}
