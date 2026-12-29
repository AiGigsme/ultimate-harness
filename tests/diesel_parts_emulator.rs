//! Regression test: run the diesel.parts emulator end-to-end through the real
//! `uh company` scheduler, routines, runs, tools, readings, experiments and goal.

#[path = "../examples/support/diesel_parts_emulator.rs"]
mod emulator;

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

fn read_http_body(stream: &mut TcpStream) -> String {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end;
    loop {
        match stream.read(&mut buf) {
            Ok(0) => return String::new(),
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = pos;
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return String::new(),
        }
    }
    let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
    let cl = head
        .lines()
        .find_map(|l| {
            l.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
        })
        .unwrap_or(0);
    while raw.len() < header_end + 4 + cl {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&raw[header_end + 4..]).to_string()
}

fn director_server(inject_day: u32, inject_event: Value) -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    thread::spawn(move || {
        let start = Instant::now();
        while !stop_thread.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(30) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).ok();
                    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                    let body = read_http_body(&mut stream);
                    let day = serde_json::from_str::<Value>(&body)
                        .ok()
                        .and_then(|v| v.get("day").and_then(|d| d.as_u64()))
                        .unwrap_or(0) as u32;
                    let events = if day == inject_day {
                        json!([inject_event.clone()])
                    } else {
                        json!([])
                    };
                    let resp = json!({"events": events}).to_string();
                    let out = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp.len(),
                        resp
                    );
                    let _ = stream.write_all(out.as_bytes());
                    let _ = stream.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    (format!("http://127.0.0.1:{port}/director"), stop)
}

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
    assert!(
        report.stockout_days >= 1,
        "stockout days {}",
        report.stockout_days
    );
    assert!(
        report.stockout_lost_orders >= 1.0,
        "lost orders {}",
        report.stockout_lost_orders
    );
    assert!(
        report.restock_orders >= 1,
        "restock orders {}",
        report.restock_orders
    );
    assert!(
        report.refunds_usd_total > 0.0,
        "refunds ${}",
        report.refunds_usd_total
    );
    assert!(
        report.support_tickets_total >= 1,
        "support tickets {}",
        report.support_tickets_total
    );
    assert!(
        report.ad_spend_total_usd > 0.0,
        "ad spend ${}",
        report.ad_spend_total_usd
    );
    assert!(
        report.final_ad_budget_usd > 0.0 && report.final_ad_budget_usd <= 100.0,
        "final ad budget ${}",
        report.final_ad_budget_usd
    );
    assert_eq!(report.final_supplier, "northstar-parts");
    assert!(report.repriced, "catalog was not repriced");
    assert!(
        report.final_inventory_units > 0,
        "inventory {}",
        report.final_inventory_units
    );
    assert!(report.readings >= 90, "readings {}", report.readings);
    assert!(report.tasks_total >= 45, "tasks {}", report.tasks_total);
    assert_eq!(report.tasks_done, report.tasks_total);
    let _ = std::fs::remove_dir_all(&report.home);
}

#[test]
fn diesel_parts_emulator_accepts_external_director_shock() {
    let (url, stop) = director_server(
        10,
        json!({
            "kind": "demand_shock",
            "pct": -25,
            "days": 2,
            "note": "competitor price war"
        }),
    );
    let report = emulator::run_diesel_parts_emulator_with_options(emulator::EmulatorOptions {
        director_url: Some(url),
        ..Default::default()
    })
    .expect("emulator with director API");
    stop.store(true, Ordering::SeqCst);
    assert!(report.success);
    assert_eq!(report.director_events, 1);
    assert!(
        report.day <= 25,
        "expected success by day 25 with director shock, got {}",
        report.day
    );
    assert_eq!(report.goal_status, "met");
    assert_eq!(report.final_supplier, "northstar-parts");
    assert!(report.ad_spend_total_usd > 0.0);
    assert!(report.stockout_days >= 1);
    let _ = std::fs::remove_dir_all(&report.home);
}
