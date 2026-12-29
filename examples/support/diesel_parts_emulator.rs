//! Diesel.parts emulator/test app for the `uh company` loop.
//!
//! Run: `cargo run --release --example diesel_parts_emulator`
//!
//! The example runs a real `uh company` instance (real wakes, routines, runs,
//! tool calls, readings, experiments, goals and review tasks) against a
//! simulated outside world for `diesel.parts`:
//!
//! - The site starts as a redirect to another site (no engagement, no orders).
//! - A scripted local model plays three agents (Maya/CEO, Devon/engineer,
//!   Ada/analyst). They record daily metrics, diagnose the redirect, publish a
//!   storefront, launch and decide a headline experiment, and close the goal
//!   when daily net profit reaches the target.
//! - The emulator computes daily traffic/orders/profit from the site spec the
//!   agents write to a company document, writes an `external-feedback` doc,
//!   and feeds readings through the normal company tools.
//!
//! No network or real LLM is required: the scripted model server speaks the
//! OpenAI-compatible HTTP protocol on 127.0.0.1 and is consumed by the real
//! `uh_local` harness inside the company executor.

use harness::company::agents::hire_agent;
use harness::company::claims::standard_claims;
use harness::company::executor::tick_once;
use harness::company::model::{CompanyState, Heartbeat, NorthStar, TaskStatus, TrustPreset};
use harness::company::store::CompanyStore;
use harness::company::tools::{AgentBinding, dispatch};
use harness::util::{today_utc, utc_now_iso};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const GOAL_TARGET_NET_PROFIT: f64 = 150.0;
const HEADLINE_A: &str = "Shop Diesel Parts";
const HEADLINE_B: &str = "Diesel Parts In Stock";

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct Product {
    sku: String,
    name: String,
    price_cents: u64,
    cost_cents: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct SiteSpec {
    redirect_enabled: bool,
    redirect_target: String,
    storefront_enabled: bool,
    products: Vec<Product>,
    checkout_enabled: bool,
    trust_signals: bool,
    contact_enabled: bool,
    headline: String,
    seo_pages: u32,
    free_shipping_over_cents: Option<u64>,
}

impl SiteSpec {
    fn initial_redirect() -> Self {
        Self {
            redirect_enabled: true,
            redirect_target: "https://other-diesel-reseller.example".to_string(),
            storefront_enabled: false,
            products: Vec::new(),
            checkout_enabled: false,
            trust_signals: false,
            contact_enabled: false,
            headline: String::new(),
            seo_pages: 0,
            free_shipping_over_cents: None,
        }
    }

    fn basic_storefront() -> Self {
        Self {
            redirect_enabled: false,
            redirect_target: String::new(),
            storefront_enabled: true,
            products: product_catalog(),
            checkout_enabled: false,
            trust_signals: false,
            contact_enabled: true,
            headline: HEADLINE_A.to_string(),
            seo_pages: 0,
            free_shipping_over_cents: None,
        }
    }

    fn full_storefront() -> Self {
        Self {
            redirect_enabled: false,
            redirect_target: String::new(),
            storefront_enabled: true,
            products: product_catalog(),
            checkout_enabled: true,
            trust_signals: true,
            contact_enabled: true,
            headline: HEADLINE_A.to_string(),
            seo_pages: 6,
            free_shipping_over_cents: Some(15_000),
        }
    }
}

fn product_catalog() -> Vec<Product> {
    vec![
        Product {
            sku: "F250-INJ-01".into(),
            name: "F-250 Fuel Injector Set".into(),
            price_cents: 18_900,
            cost_cents: 11_200,
        },
        Product {
            sku: "CUM-FLT-67".into(),
            name: "6.7L Cummins Fuel Filter Kit".into(),
            price_cents: 7_900,
            cost_cents: 4_200,
        },
        Product {
            sku: "DMAX-GLP-03".into(),
            name: "Duramax Glow Plug Set".into(),
            price_cents: 11_900,
            cost_cents: 6_800,
        },
        Product {
            sku: "TURBO-SOL-04".into(),
            name: "Turbo Boost Solenoid".into(),
            price_cents: 14_900,
            cost_cents: 8_800,
        },
        Product {
            sku: "DEF-FLT-05".into(),
            name: "Diesel Exhaust Fluid Filter".into(),
            price_cents: 5_900,
            cost_cents: 3_000,
        },
    ]
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct DailyMetrics {
    day: u32,
    visitors: f64,
    engaged_sessions: f64,
    orders: f64,
    revenue_usd: f64,
    cogs_usd: f64,
    shipping_usd: f64,
    net_profit_usd: f64,
    redirect_enabled: bool,
    storefront_enabled: bool,
    products: usize,
    checkout_enabled: bool,
    trust_signals: bool,
    seo_pages: u32,
    choice: Option<String>,
    winning_headline: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct HistoryRow {
    day: u32,
    engaged_sessions: f64,
    orders: f64,
    revenue_usd: f64,
    net_profit_usd: f64,
    redirect: bool,
    products: usize,
    checkout: bool,
    trust: bool,
    seo_pages: u32,
    experiment: String,
    goal: String,
}

#[derive(Clone, Debug)]
pub struct EmulatorReport {
    pub success: bool,
    pub day: u32,
    pub final_net_profit_usd: f64,
    pub goal_target_usd: f64,
    pub goal_status: String,
    pub chosen_headline: Option<String>,
    pub tasks_total: usize,
    pub tasks_done: usize,
    pub readings: usize,
    pub experiments: usize,
    pub home: PathBuf,
}

#[derive(Clone, Debug, Default)]
struct World {
    day: u32,
    site: SiteSpec,
    today: DailyMetrics,
    history: Vec<HistoryRow>,
    experiment_created_day: HashMap<String, u32>,
    current_choice: Option<String>,
    winning_headline: Option<String>,
}

impl World {
    fn new() -> Self {
        Self {
            day: 1,
            site: SiteSpec::initial_redirect(),
            ..Default::default()
        }
    }
}

#[derive(Clone)]
struct ServerCtx {
    home: PathBuf,
    world: Arc<Mutex<World>>,
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn compute_metrics(day: u32, world: &World) -> DailyMetrics {
    let spec = &world.site;
    let overhead = 200.0;
    let visitors = 420.0 + f64::from(spec.seo_pages.min(8)) * 30.0;
    let mut engaged_sessions = 0.0;
    let mut orders = 0.0;
    let mut revenue = 0.0;
    let mut cogs = 0.0;
    let mut shipping = 0.0;
    if !spec.redirect_enabled && spec.storefront_enabled {
        engaged_sessions = visitors;
        let n = spec.products.len() as f64;
        let catalog_factor = if n == 0.0 {
            0.0
        } else {
            (0.4 + 0.15 * n).min(1.0)
        };
        let checkout_factor = if spec.checkout_enabled { 1.0 } else { 0.0 };
        let trust_factor = if spec.trust_signals { 1.15 } else { 1.0 };
        let contact_factor = if spec.contact_enabled { 1.03 } else { 1.0 };
        let seo_factor = 1.0 + f64::from(spec.seo_pages.min(8)) * 0.03;
        let shipping_factor = match spec.free_shipping_over_cents {
            Some(t) if t <= 20_000 => 1.06,
            Some(_) => 1.0,
            None => 0.94,
        };
        let headline_factor = match &world.current_choice {
            Some(v) if v == HEADLINE_B => 1.25,
            Some(_) => 1.0,
            None => {
                if world.winning_headline.as_deref() == Some(HEADLINE_B) {
                    1.25
                } else {
                    1.0
                }
            }
        };
        let conversion = 0.008
            * catalog_factor
            * checkout_factor
            * trust_factor
            * contact_factor
            * seo_factor
            * shipping_factor
            * headline_factor;
        orders = (visitors * conversion).round().max(0.0);
        if !spec.products.is_empty() {
            let avg_price = spec
                .products
                .iter()
                .map(|p| p.price_cents as f64 / 100.0)
                .sum::<f64>()
                / n;
            let avg_cost = spec
                .products
                .iter()
                .map(|p| p.cost_cents as f64 / 100.0)
                .sum::<f64>()
                / n;
            revenue = orders * avg_price;
            cogs = orders * avg_cost;
            shipping = orders * 6.0;
        }
    }
    let net = revenue - cogs - shipping - overhead;
    DailyMetrics {
        day,
        visitors,
        engaged_sessions,
        orders,
        revenue_usd: round2(revenue),
        cogs_usd: round2(cogs),
        shipping_usd: round2(shipping),
        net_profit_usd: round2(net),
        redirect_enabled: spec.redirect_enabled,
        storefront_enabled: spec.storefront_enabled,
        products: spec.products.len(),
        checkout_enabled: spec.checkout_enabled,
        trust_signals: spec.trust_signals,
        seo_pages: spec.seo_pages,
        choice: world.current_choice.clone(),
        winning_headline: world.winning_headline.clone(),
    }
}

fn feedback_body(m: &DailyMetrics) -> String {
    let signal = if m.redirect_enabled {
        "Visitors report landing on diesel.parts and being forwarded to another site before they can shop.".to_string()
    } else if !m.checkout_enabled {
        format!(
            "{} visitors reached the catalog, but there is no checkout — browsers leave without ordering.",
            m.engaged_sessions
        )
    } else if m.orders == 0.0 {
        "Traffic reached the storefront but no orders were completed today.".to_string()
    } else if m.net_profit_usd < GOAL_TARGET_NET_PROFIT {
        format!(
            "{} orders arrived; customers like the catalog but the site still misses the profit goal. Headline test: {:?}.",
            m.orders, m.choice
        )
    } else {
        format!(
            "{} orders closed today and daily net profit is ${:.2}. Customers say the store finally feels trustworthy.",
            m.orders, m.net_profit_usd
        )
    };
    format!(
        "Simulated outside-world feedback — day {}\n\nSite: diesel.parts (redirect={}, storefront={}, products={}, checkout={}, trust={}, seo_pages={}, headline={})\nVisitors: {:.0}\nEngaged sessions: {:.0}\nOrders: {:.0}\nRevenue: ${:.2}\nCOGS: ${:.2}\nShipping: ${:.2}\nNet profit: ${:.2}\nChoice observed: {:?}\n\nSignal:\n- {}",
        m.day,
        m.redirect_enabled,
        m.storefront_enabled,
        m.products,
        m.checkout_enabled,
        m.trust_signals,
        m.seo_pages,
        m.winning_headline.as_deref().unwrap_or(HEADLINE_A),
        m.visitors,
        m.engaged_sessions,
        m.orders,
        m.revenue_usd,
        m.cogs_usd,
        m.shipping_usd,
        m.net_profit_usd,
        m.choice,
        signal
    )
}

fn begin_day(
    store: &CompanyStore,
    world: &Arc<Mutex<World>>,
    day: u32,
) -> Result<DailyMetrics, String> {
    let today = today_utc();
    let state = store.load()?;
    let spec_from_doc = state
        .documents
        .iter()
        .rev()
        .find(|d| d.owner_kind == "company" && d.key == "diesel-site-spec")
        .and_then(|d| serde_json::from_str::<SiteSpec>(&d.body).ok());
    let mut desired_review: Vec<(String, String)> = Vec::new();
    let (metrics, feedback) = {
        let mut w = world
            .lock()
            .map_err(|_| "world lock poisoned".to_string())?;
        w.day = day;
        if let Some(spec) = spec_from_doc {
            w.site = spec;
        }
        let running: Vec<_> = state
            .experiments
            .iter()
            .filter(|e| e.status == "running")
            .cloned()
            .collect();
        for exp in &state.experiments {
            if exp.status == "kept" {
                if let Some(value) = &exp.chosen_value {
                    w.winning_headline = Some(value.clone());
                }
            }
        }
        if let Some(exp) = running.first() {
            let created = *w
                .experiment_created_day
                .entry(exp.id.clone())
                .or_insert_with(|| day.saturating_sub(1));
            if day > created && day <= created + 4 {
                let variant = if (day - created) % 2 == 1 {
                    HEADLINE_A
                } else {
                    HEADLINE_B
                };
                w.current_choice = Some(variant.to_string());
            } else {
                w.current_choice = None;
            }
            let due = day >= created + 4;
            desired_review.push((
                exp.id.clone(),
                if due {
                    today.clone()
                } else {
                    "2099-01-01".to_string()
                },
            ));
        } else {
            w.current_choice = None;
        }
        let m = compute_metrics(day, &w);
        w.today = m.clone();
        let fb = feedback_body(&m);
        (m, fb)
    };
    let world_binding = AgentBinding {
        home: store.home.clone(),
        run_id: "outside-world".into(),
        agent_id: "outside-world".into(),
        task_id: None,
        claims: standard_claims(),
    };
    store.with_state(|st| {
        for (eid, on) in &desired_review {
            if let Some(e) = st.experiments.iter_mut().find(|e| e.id == *eid) {
                e.review_on = on.clone();
                e.updated_at = utc_now_iso();
            }
        }
        dispatch(
            st,
            &world_binding,
            "upsert_document",
            &json!({
                "ownerKind": "company",
                "ownerId": "company",
                "key": "external-feedback",
                "title": format!("Outside world feedback — day {day}"),
                "body": feedback,
                "summary": format!("day {day} world feedback"),
            }),
        )?;
        for r in &mut st.routines {
            if r.enabled {
                r.next_run_ms = 0;
            }
        }
        Ok(())
    })?;
    Ok(metrics)
}

fn setup_company(store: &CompanyStore, base_url: &str) -> Result<(), String> {
    store.init("Diesel Parts Co", Some("DIESEL"))?;
    let cfg = json!({
        "provider": "ollama",
        "model": "emulator-brain",
        "base_url": base_url,
        "max_steps": 20,
        "timeout_secs": 30
    });
    let charter_maya = "You are the founder/CEO. Read the north star and progress, set a measurable goal, remove blockers by creating clear tasks for Devon, start a measured headline experiment, and close the goal when daily net profit reaches the target.";
    let charter_dev = "You are the engineer who owns diesel.parts. When a task asks you to fix the redirect or complete the storefront, write the updated site specification document and mark the task done.";
    let charter_ada = "You are the analyst. Each day record the outside-world metrics as readings on the declared measures, including the choice value when an experiment is running, then mark the task done.";
    let operator = AgentBinding {
        home: store.home.clone(),
        run_id: "setup".into(),
        agent_id: "founder".into(),
        task_id: None,
        claims: standard_claims(),
    };
    store.with_state(|st| {
        let maya = hire_agent(
            st,
            "Maya",
            "ceo",
            Some("Founder / CEO"),
            Some(charter_maya),
            "uh_local",
            cfg.clone(),
            TrustPreset::Standard,
            Heartbeat::default(),
        )?;
        let devon = hire_agent(
            st,
            "Devon",
            "engineer",
            Some("Site Engineer"),
            Some(charter_dev),
            "uh_local",
            cfg.clone(),
            TrustPreset::Standard,
            Heartbeat::default(),
        )?;
        let ada = hire_agent(
            st,
            "Ada",
            "researcher",
            Some("Growth Analyst"),
            Some(charter_ada),
            "uh_local",
            cfg.clone(),
            TrustPreset::Standard,
            Heartbeat::default(),
        )?;
        for (key, name, unit, desc) in [
            ("engaged-sessions", "Engaged sessions", "sessions", "Visitors who see diesel.parts instead of a redirect"),
            ("orders", "Orders", "count", "Completed diesel parts orders"),
            ("revenue-usd", "Revenue", "usd", "Gross order revenue in USD"),
            ("net-profit-usd", "Daily net profit", "usd", "Revenue less parts cost, shipping and daily overhead"),
        ] {
            dispatch(
                st,
                &operator,
                "declare_measure",
                &json!({"key": key, "name": name, "unit": unit, "better": "higher", "description": desc}),
            )?;
        }
        let now = utc_now_iso();
        st.north_stars.push(NorthStar {
            id: harness::company::ids::new_id("ns"),
            statement: "Make diesel.parts a profitable direct store for diesel parts".into(),
            body: "Replace the redirect with a real storefront, build trust, test the headline, and grow daily net profit.".into(),
            measure_keys: vec!["net-profit-usd".into(), "orders".into()],
            active: true,
            created_at: now.clone(),
            updated_at: now,
            created_ms: harness::company::ids::now_ms(),
        });
        let maya_binding = AgentBinding {
            home: store.home.clone(),
            run_id: "setup".into(),
            agent_id: maya.id.clone(),
            task_id: None,
            claims: standard_claims(),
        };
        dispatch(
            st,
            &maya_binding,
            "create_routine",
            &json!({
                "name": "Daily pulse",
                "instructions": "Record today's outside-world metrics with flywheel_record_reading for engaged_sessions, orders, revenue_usd and net_profit_usd, then mark this task done.",
                "assignTo": ada.id,
                "intervalSeconds": 86400,
                "reason": "Daily feedback from the outside world"
            }),
        )?;
        dispatch(
            st,
            &maya_binding,
            "create_routine",
            &json!({
                "name": "Daily growth standup",
                "instructions": "Review the north star and progress; fix blockers with tasks, set the profit goal, start the headline experiment, and decide the goal when profitable.",
                "assignTo": maya.id,
                "intervalSeconds": 86400,
                "reason": "Daily operating loop"
            }),
        )?;
        let _ = devon;
        Ok(())
    })
}

// ---------------------------- scripted model server ----------------------------

fn read_http_body(stream: &mut TcpStream) -> Option<String> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end;
    loop {
        match stream.read(&mut buf) {
            Ok(0) => return None,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = pos;
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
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
    Some(String::from_utf8_lossy(&raw[header_end + 4..]).to_string())
}

fn write_http_json(stream: &mut TcpStream, body: &str) {
    let out = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(out.as_bytes());
    let _ = stream.flush();
}

fn serve_scripted(listener: TcpListener, ctx: ServerCtx) {
    for stream in listener.incoming().flatten() {
        let mut stream = stream;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let Some(body) = read_http_body(&mut stream) else {
            continue;
        };
        let resp = handle_model_request(&body, &ctx);
        write_http_json(&mut stream, &resp.to_string());
    }
}

fn handle_model_request(body: &str, ctx: &ServerCtx) -> Value {
    let Ok(req) = serde_json::from_str::<Value>(body) else {
        return final_response("bad request");
    };
    let messages = req
        .get("messages")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let store = CompanyStore::new(ctx.home.clone());
    let Ok(state) = store.load() else {
        return final_response("no company state yet");
    };
    let Ok(world) = ctx.world.lock() else {
        return final_response("world lock poisoned");
    };
    decide_brain(&messages, &state, &world)
}

fn called_names(messages: &[Value]) -> Vec<String> {
    let mut names = Vec::new();
    for m in messages {
        if m.get("role").and_then(|v| v.as_str()) == Some("assistant") {
            if let Some(calls) = m.get("tool_calls").and_then(|v| v.as_array()) {
                for c in calls {
                    if let Some(n) = c
                        .get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(|n| n.as_str())
                    {
                        names.push(n.to_string());
                    }
                }
            }
        }
    }
    names
}

fn called(called: &[String], name: &str) -> bool {
    called.iter().any(|n| n == name)
}

fn count_called(called: &[String], name: &str) -> usize {
    called.iter().filter(|n| *n == name).count()
}

fn tool_response(messages: &[Value], name: &str, args: Value) -> Value {
    let idx = messages.len();
    json!({
        "id": "emulator",
        "object": "chat.completion",
        "created": 0,
        "model": "emulator-brain",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": format!("call_{idx}"),
                    "type": "function",
                    "function": {"name": name, "arguments": args.to_string()}
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 120, "completion_tokens": 24, "total_tokens": 144}
    })
}

fn final_response(text: &str) -> Value {
    json!({
        "id": "emulator",
        "object": "chat.completion",
        "created": 0,
        "model": "emulator-brain",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": text},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 120, "completion_tokens": 12, "total_tokens": 132}
    })
}

fn last_tool_json(messages: &[Value]) -> Option<Value> {
    for m in messages.iter().rev() {
        if m.get("role").and_then(|v| v.as_str()) == Some("tool") {
            if let Some(content) = m.get("content").and_then(|v| v.as_str()) {
                if let Ok(v) = serde_json::from_str::<Value>(content) {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn find_run_id(prompt: &str) -> Option<String> {
    for line in prompt.lines() {
        if let Some(pos) = line.find(" — run ") {
            return Some(line[pos + " — run ".len()..].trim().to_string());
        }
    }
    None
}

fn decide_brain(messages: &[Value], state: &CompanyState, world: &World) -> Value {
    let called_tools = called_names(messages);
    let prompt = messages
        .iter()
        .find(|m| m.get("role").and_then(|v| v.as_str()) == Some("user"))
        .and_then(|m| m.get("content").and_then(|v| v.as_str()))
        .unwrap_or("");
    let Some(run_id) = find_run_id(prompt) else {
        return final_response("No run id in prompt.");
    };
    let Some(run) = state.runs.iter().find(|r| r.id == run_id) else {
        return final_response("Run not found.");
    };
    let Some(task) = run.task_id.as_deref().and_then(|id| state.task(id)) else {
        return final_response("No task bound.");
    };
    let title = task.title.as_str();

    if title.starts_with("Daily pulse") {
        let values: [(&str, f64); 4] = [
            ("engaged-sessions", world.today.engaged_sessions),
            ("orders", world.today.orders),
            ("revenue-usd", world.today.revenue_usd),
            ("net-profit-usd", world.today.net_profit_usd),
        ];
        let done = count_called(&called_tools, "flywheel_record_reading");
        if done < values.len() {
            let (key, value) = values[done];
            let mut args = json!({
                "measureKey": key,
                "value": value,
            });
            if key == "orders" {
                if let Some(choice) = &world.today.choice {
                    args["choiceValue"] = json!(choice);
                }
            }
            return tool_response(messages, "flywheel_record_reading", args);
        }
        if !called(&called_tools, "flywheel_update_task") {
            return tool_response(
                messages,
                "flywheel_update_task",
                json!({"status": "done", "resolution": "Recorded daily outside-world metrics"}),
            );
        }
        return final_response("Daily metrics recorded.");
    }

    if title.starts_with("Daily growth standup") {
        if !called(&called_tools, "flywheel_read_north_star") {
            return tool_response(messages, "flywheel_read_north_star", json!({}));
        }
        if !called(&called_tools, "flywheel_read_progress") {
            return tool_response(messages, "flywheel_read_progress", json!({}));
        }
        let active_goal = state.goals.iter().find(|g| g.status == "active").cloned();
        if state.goals.is_empty() && !called(&called_tools, "flywheel_set_goal") {
            let today = today_utc();
            return tool_response(
                messages,
                "flywheel_set_goal",
                json!({
                    "measureKey": "net-profit-usd",
                    "target": GOAL_TARGET_NET_PROFIT,
                    "startOn": today,
                    "endOn": "2099-12-31",
                    "approach": "Remove the redirect, launch the storefront, run a headline test, and track daily net profit.",
                    "reason": "Make diesel.parts profitable."
                }),
            );
        }
        let running_experiment = state.experiments.iter().any(|e| e.status == "running");
        if let Some(goal) = &active_goal {
            if !running_experiment
                && world.today.net_profit_usd >= goal.target
                && !called(&called_tools, "flywheel_decide_goal")
            {
                return tool_response(
                    messages,
                    "flywheel_decide_goal",
                    json!({
                        "goalId": goal.id,
                        "status": "met",
                        "reason": format!(
                            "Daily net profit reached ${:.2} (target ${:.2}) with the winning headline.",
                            world.today.net_profit_usd, goal.target
                        )
                    }),
                );
            }
        }
        let dev_id = state
            .agents
            .iter()
            .find(|a| a.name == "Devon")
            .map(|a| a.id.clone());
        let has_task = |title: &str| state.tasks.iter().any(|t| t.title == title);
        if world.site.redirect_enabled
            && !has_task("Fix diesel.parts redirect")
            && !called(&called_tools, "flywheel_create_task")
        {
            if let Some(dev) = &dev_id {
                return tool_response(
                    messages,
                    "flywheel_create_task",
                    json!({
                        "title": "Fix diesel.parts redirect",
                        "description": "Replace the redirect on diesel.parts with a basic catalog storefront and publish the site spec document.",
                        "assigneeAgentId": dev,
                        "parentTaskId": null
                    }),
                );
            }
        }
        if !world.site.redirect_enabled
            && (!world.site.checkout_enabled || world.site.products.len() < 4)
            && !has_task("Complete diesel.parts storefront")
            && !called(&called_tools, "flywheel_create_task")
        {
            if let Some(dev) = &dev_id {
                return tool_response(
                    messages,
                    "flywheel_create_task",
                    json!({
                        "title": "Complete diesel.parts storefront",
                        "description": "Add checkout, five products, trust signals, SEO pages and free shipping threshold to the diesel.parts site spec.",
                        "assigneeAgentId": dev,
                        "parentTaskId": null
                    }),
                );
            }
        }
        let site_complete = !world.site.redirect_enabled
            && world.site.storefront_enabled
            && world.site.checkout_enabled
            && world.site.trust_signals
            && world.site.products.len() >= 4
            && world.site.seo_pages >= 4;
        if site_complete
            && state.experiments.is_empty()
            && !called(&called_tools, "flywheel_start_experiment")
        {
            return tool_response(
                messages,
                "flywheel_start_experiment",
                json!({
                    "question": "Which homepage headline sells more diesel parts?",
                    "choiceField": "headline",
                    "values": [HEADLINE_A, HEADLINE_B],
                    "measureKey": "orders",
                    "expected": "Diesel Parts In Stock converts better",
                    "reviewOn": "2099-01-01"
                }),
            );
        }
        if !called(&called_tools, "flywheel_update_task") {
            return tool_response(
                messages,
                "flywheel_update_task",
                json!({"status": "done", "resolution": "Growth standup complete"}),
            );
        }
        return final_response("Standup complete.");
    }

    if title.starts_with("Fix diesel.parts redirect") {
        if !called(&called_tools, "flywheel_upsert_document") {
            let body = serde_json::to_string(&SiteSpec::basic_storefront())
                .unwrap_or_else(|_| "{}".into());
            return tool_response(
                messages,
                "flywheel_upsert_document",
                json!({
                    "ownerKind": "company",
                    "ownerId": "company",
                    "key": "diesel-site-spec",
                    "title": "diesel.parts site spec",
                    "body": body,
                    "summary": "replace redirect with basic catalog storefront"
                }),
            );
        }
        if !called(&called_tools, "flywheel_update_task") {
            return tool_response(
                messages,
                "flywheel_update_task",
                json!({"status": "done", "resolution": "Removed redirect and published basic diesel.parts catalog"}),
            );
        }
        return final_response("Redirect removed; basic storefront published.");
    }

    if title.starts_with("Complete diesel.parts storefront") {
        if !called(&called_tools, "flywheel_upsert_document") {
            let body =
                serde_json::to_string(&SiteSpec::full_storefront()).unwrap_or_else(|_| "{}".into());
            return tool_response(
                messages,
                "flywheel_upsert_document",
                json!({
                    "ownerKind": "company",
                    "ownerId": "company",
                    "key": "diesel-site-spec",
                    "title": "diesel.parts site spec",
                    "body": body,
                    "summary": "complete storefront with checkout, trust, SEO and free shipping"
                }),
            );
        }
        if !called(&called_tools, "flywheel_update_task") {
            return tool_response(
                messages,
                "flywheel_update_task",
                json!({"status": "done", "resolution": "Completed diesel.parts storefront"}),
            );
        }
        return final_response("Storefront completed.");
    }

    if title.starts_with("Decide the test:") {
        if !called(&called_tools, "flywheel_list_experiments") {
            return tool_response(messages, "flywheel_list_experiments", json!({}));
        }
        if !called(&called_tools, "flywheel_decide_experiment") {
            if let Some(data) = last_tool_json(messages) {
                if let Some(exp) = data
                    .get("items")
                    .and_then(|v| v.as_array())
                    .and_then(|items| {
                        items
                            .iter()
                            .find(|e| e.get("status").and_then(|s| s.as_str()) == Some("running"))
                    })
                {
                    let exp_id = exp.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let medians: Vec<(String, f64, u64)> = exp
                        .get("medians")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|m| {
                                    Some((
                                        m.get("value")?.as_str()?.to_string(),
                                        m.get("median")?.as_f64()?,
                                        m.get("sampleSize")?.as_u64()?,
                                    ))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    if medians.len() == 2 && medians.iter().all(|(_, _, n)| *n >= 2) {
                        let mut sorted = medians.clone();
                        sorted.sort_by(|a, b| b.1.total_cmp(&a.1));
                        let best = &sorted[0];
                        let other = &sorted[1];
                        return tool_response(
                            messages,
                            "flywheel_decide_experiment",
                            json!({
                                "experimentId": exp_id,
                                "decision": "kept",
                                "value": best.0,
                                "result": format!(
                                    "{} median {:.1} (n={}) vs {} median {:.1} (n={})",
                                    best.0, best.1, best.2, other.0, other.1, other.2
                                )
                            }),
                        );
                    }
                    return tool_response(
                        messages,
                        "flywheel_decide_experiment",
                        json!({
                            "experimentId": exp_id,
                            "decision": "extended",
                            "result": "Need at least two readings per value",
                            "reviewOn": "2099-01-01"
                        }),
                    );
                }
            }
        }
        return final_response("Decided the test.");
    }

    if !called(&called_tools, "flywheel_update_task") {
        return tool_response(
            messages,
            "flywheel_update_task",
            json!({"status": "done", "resolution": "No action needed"}),
        );
    }
    final_response("Done.")
}

// ---------------------------------- main ----------------------------------

pub fn run_diesel_parts_emulator() -> Result<EmulatorReport, String> {
    let listener =
        TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind scripted model server: {e}"))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("scripted model address: {e}"))?;
    let base_url = format!("http://{addr}/v1");
    let unique = format!(
        "uh-diesel-emulator-{}-{}",
        std::process::id(),
        harness::util::unix_millis()
    );
    let home = std::env::var("DIESEL_EMULATOR_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join(unique));
    if home.exists() {
        std::fs::remove_dir_all(&home).map_err(|e| format!("reset {}: {e}", home.display()))?;
    }
    std::fs::create_dir_all(&home).map_err(|e| format!("create {}: {e}", home.display()))?;
    let store = CompanyStore::new(home.clone());
    let world = Arc::new(Mutex::new(World::new()));
    let ctx = ServerCtx {
        home: home.clone(),
        world: world.clone(),
    };
    thread::spawn(move || serve_scripted(listener, ctx));
    setup_company(&store, &base_url)?;
    println!("diesel.parts emulator — home {}", home.display());
    println!(
        "day | redir | prod | chk | trust | seo | choice | engaged | orders | revenue | net | runs | experiment | goal"
    );
    let max_days = 30u32;
    let mut succeeded = false;
    for day in 1..=max_days {
        let m = begin_day(&store, &world, day)?;
        let report = tick_once(&store, None)?;
        let state = store.load()?;
        let experiment_status = state
            .experiments
            .iter()
            .map(|e| {
                if e.status == "running" {
                    format!("running(review {})", e.review_on)
                } else {
                    format!(
                        "{}{}",
                        e.status,
                        e.chosen_value
                            .as_deref()
                            .map(|v| format!(":{v}"))
                            .unwrap_or_default()
                    )
                }
            })
            .collect::<Vec<_>>()
            .join(",");
        let goal_status = state
            .goals
            .iter()
            .map(|g| format!("{} ({})", g.status, g.target))
            .collect::<Vec<_>>()
            .join(",");
        println!(
            "{:>3} | {:<5} | {:>4} | {:<3} | {:<5} | {:>3} | {:<6} | {:>7.0} | {:>6.0} | ${:>7.2} | ${:>7.2} | {:>4} | {} | {}",
            day,
            m.redirect_enabled.to_string(),
            m.products,
            m.checkout_enabled.to_string(),
            m.trust_signals.to_string(),
            m.seo_pages,
            m.choice.as_deref().unwrap_or("-"),
            m.engaged_sessions,
            m.orders,
            m.revenue_usd,
            m.net_profit_usd,
            report.runs.len(),
            if experiment_status.is_empty() {
                "-".to_string()
            } else {
                experiment_status.clone()
            },
            if goal_status.is_empty() {
                "-".to_string()
            } else {
                goal_status.clone()
            },
        );
        for r in &report.runs {
            let agent = state
                .agent(&r.agent_id)
                .map(|a| a.name.clone())
                .unwrap_or_else(|| r.agent_id.clone());
            let summary = r
                .summary
                .as_deref()
                .and_then(|s| s.lines().next())
                .unwrap_or("(no summary)");
            println!(
                "      run {} [{}/{}] {}: {}",
                r.id,
                r.status.as_str(),
                r.outcome.clone().unwrap_or_else(|| "-".into()),
                agent,
                summary
            );
        }
        for note in &report.notes {
            println!("      note: {note}");
        }
        let running = state.experiments.iter().any(|e| e.status == "running");
        let goal_met = state.goals.iter().any(|g| g.status == "met");
        let row = HistoryRow {
            day,
            engaged_sessions: m.engaged_sessions,
            orders: m.orders,
            revenue_usd: m.revenue_usd,
            net_profit_usd: m.net_profit_usd,
            redirect: m.redirect_enabled,
            products: m.products,
            checkout: m.checkout_enabled,
            trust: m.trust_signals,
            seo_pages: m.seo_pages,
            experiment: experiment_status,
            goal: goal_status,
        };
        world
            .lock()
            .map_err(|_| "world lock poisoned".to_string())?
            .history
            .push(row);
        if goal_met && !running && m.net_profit_usd >= GOAL_TARGET_NET_PROFIT {
            println!(
                "\nSUCCESS on simulated day {day}: diesel.parts is profitable — daily net profit ${:.2} ≥ target ${:.2}, goal met.",
                m.net_profit_usd, GOAL_TARGET_NET_PROFIT
            );
            succeeded = true;
            break;
        }
    }
    if !succeeded {
        return Err(format!(
            "diesel.parts did not reach profitability within {max_days} simulated days (state: {})",
            store.home.display()
        ));
    }
    let state = store.load()?;
    println!("\nFinal company summary:");
    println!("  agents: {}", state.agents.len());
    println!("  tasks: {}", state.tasks.len());
    println!(
        "  tasks done: {}",
        state
            .tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Done)
            .count()
    );
    println!("  documents: {}", state.documents.len());
    println!("  readings: {}", state.readings.len());
    println!("  experiments: {}", state.experiments.len());
    println!("  goals: {}", state.goals.len());
    println!(
        "  final goal: {}",
        state
            .goals
            .iter()
            .map(|g| format!(
                "{} ({}) — {}",
                g.title,
                g.status,
                g.decision_reason.clone().unwrap_or_default()
            ))
            .collect::<Vec<_>>()
            .join("; ")
    );
    let feedback = state
        .documents
        .iter()
        .find(|d| d.owner_kind == "company" && d.key == "external-feedback");
    if let Some(doc) = feedback {
        println!(
            "  external feedback: {} ({} chars, revision {})",
            doc.title,
            doc.body.chars().count(),
            doc.revision
        );
    }
    println!("  state directory: {}", home.display());
    let final_net = world
        .lock()
        .map_err(|_| "world lock poisoned".to_string())?
        .today
        .net_profit_usd;
    let goal_status = state
        .goals
        .first()
        .map(|g| g.status.clone())
        .unwrap_or_else(|| "none".to_string());
    let chosen_headline = state
        .experiments
        .iter()
        .find(|e| e.chosen_value.is_some())
        .and_then(|e| e.chosen_value.clone());
    let tasks_total = state.tasks.len();
    let tasks_done = state
        .tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Done)
        .count();
    Ok(EmulatorReport {
        success: true,
        day: world
            .lock()
            .map_err(|_| "world lock poisoned".to_string())?
            .day,
        final_net_profit_usd: final_net,
        goal_target_usd: GOAL_TARGET_NET_PROFIT,
        goal_status,
        chosen_headline,
        tasks_total,
        tasks_done,
        readings: state.readings.len(),
        experiments: state.experiments.len(),
        home,
    })
}
