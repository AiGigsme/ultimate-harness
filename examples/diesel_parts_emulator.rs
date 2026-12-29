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
                "\nEmulator report: success={} day={} net=${:.2} cumulative=${:.2} streak={} target=${:.2} goal={} headline={} tasks={}/{} readings={} experiments={} outage_days={} review_changes={} skills_written={} stockout_days={} stockout_lost={:.0} restock_orders={} refunds=${:.2} support_tickets={} ad_spend=${:.2} ad_budget=${:.0} supplier={} repriced={} inventory={} director_events={} home={}",
                report.success,
                report.day,
                report.final_net_profit_usd,
                report.cumulative_net_profit_usd,
                report.profitable_streak,
                report.goal_target_usd,
                report.goal_status,
                report.chosen_headline.as_deref().unwrap_or("none"),
                report.tasks_done,
                report.tasks_total,
                report.readings,
                report.experiments,
                report.checkout_outage_days,
                report.review_changes_requested,
                report.skills_written,
                report.stockout_days,
                report.stockout_lost_orders,
                report.restock_orders,
                report.refunds_usd_total,
                report.support_tickets_total,
                report.ad_spend_total_usd,
                report.final_ad_budget_usd,
                report.final_supplier,
                report.repriced,
                report.final_inventory_units,
                report.director_events,
                report.home.display()
            );
        }
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    }
}
