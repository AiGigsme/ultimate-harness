//! `uh company ...` CLI (M0). Self-contained parser so the add-on does not
//! disturb the existing top-level CLI parser.

use crate::company::agents::hire_agent;
use crate::company::executor::{TickFilter, cancel_run, run_events_tail, tick_once, wake_now};
use crate::company::ids::{new_id, now_ms};
use crate::company::mcp::run_mcp_stdio;
use crate::company::model::{
    Actor, ActorKind, AgentStatus, BudgetPolicy, Comment, Heartbeat, InboxInteraction,
    InboxMessage, InteractionKind, InteractionStatus, NorthStar, Task, TaskStatus, TrustPreset,
    WorkProduct, WpHistoryEvent, WpStatus,
};
use crate::company::service;
use crate::company::store::CompanyStore;
use crate::company::tools::{create_task_as, update_task_as};
use crate::ui;
use crate::util::utc_now_iso;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;

#[derive(Default, Debug)]
struct P {
    pos: Vec<String>,
    flags: Vec<String>,
    vals: HashMap<String, String>,
}

impl P {
    fn flag(&self, name: &str) -> bool {
        self.flags.iter().any(|f| f == name)
    }
    fn val(&self, name: &str) -> Option<&str> {
        self.vals.get(name).map(String::as_str)
    }
}

fn parse(args: &[String], bools: &[&str], values: &[&str]) -> Result<P, String> {
    let mut out = P::default();
    let mut i = 0usize;
    let mut after_dd = false;
    while i < args.len() {
        let a = &args[i];
        if after_dd {
            out.pos.push(a.clone());
            i += 1;
            continue;
        }
        if a == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if let Some((k, v)) = a.split_once('=') {
            if values.contains(&k) {
                out.vals.insert(k.to_string(), v.to_string());
                i += 1;
                continue;
            }
            if bools.contains(&k) {
                return Err(format!("option `{k}` does not take a value"));
            }
            return Err(format!("unknown option `{k}`"));
        }
        if bools.contains(&a.as_str()) {
            out.flags.push(a.clone());
            i += 1;
            continue;
        }
        if values.contains(&a.as_str()) {
            if i + 1 >= args.len() {
                return Err(format!("option `{a}` requires a value"));
            }
            out.vals.insert(a.clone(), args[i + 1].clone());
            i += 2;
            continue;
        }
        if a.starts_with('-') && a.len() > 1 {
            return Err(format!("unknown option `{a}`"));
        }
        out.pos.push(a.clone());
        i += 1;
    }
    Ok(out)
}

fn take_globals(args: &[String]) -> (Option<String>, Option<String>, Vec<String>) {
    let mut home = None;
    let mut company = None;
    let mut rest = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        if a == "--home" && i + 1 < args.len() {
            home = Some(args[i + 1].clone());
            i += 2;
        } else if let Some(v) = a.strip_prefix("--home=") {
            home = Some(v.to_string());
            i += 1;
        } else if a == "--company" && i + 1 < args.len() {
            company = Some(args[i + 1].clone());
            i += 2;
        } else if let Some(v) = a.strip_prefix("--company=") {
            company = Some(v.to_string());
            i += 1;
        } else {
            rest.push(a.clone());
            i += 1;
        }
    }
    (home, company, rest)
}

fn print_json(v: &Value) -> i32 {
    match serde_json::to_string_pretty(v) {
        Ok(s) => {
            println!("{s}");
            0
        }
        Err(e) => {
            ui::err(&e.to_string());
            1
        }
    }
}

fn fail(e: impl std::fmt::Display) -> i32 {
    ui::err(&e.to_string());
    1
}

fn help() -> i32 {
    println!(
        "USAGE: uh company [--home PATH | --company SLUG] <command> [options]\n\
\n\
Standalone Flywheel-style team orchestration for Ultimate Harness (M0 + M1a/M1b loop tools). Company data lives in\n\
~/.ultimate-harness/companies/<slug>/ (or --home). Global: --home PATH, --company SLUG, --json.\n\
\n\
Commands:\n\
  init [name] [--name NAME] [--key KEY]   Create a company state (default slug 'default')\n\
  show | status [--json]                  Company counts, budgets and cost summary\n\
  agent hire <role> --name NAME [--title T] [--charter TEXT|--charter-file F]\n\
             [--harness uh_local|claude_local|codex_local|process|http]\n\
             [--harness-config JSON] [--provider P] [--model M] [--base-url URL]\n\
             [--command CMD] [--args ARGS] [--cwd DIR] [--url URL] [--method POST|PUT]\n\
             [--headers JSON] [--permission-mode MODE] [--code-access] [--sandbox MODE]\n\
             [--max-steps N] [--timeout SECS] [--billing subscription] [--trust standard|low-trust]\n\
             [--interval SECS] [--max-daily-runs N] [--max-daily-cost-cents N]\n\
  agent list|show <id|name>|pause <id|name>|resume <id|name>|retire <id|name> [--json]\n\
  task create <title...> [--description TEXT] [--assignee AGENT] [--parent TASK]\n\
             [--priority N] [--work-product ID] [--stage KEY] [--status STATUS] [--json]\n\
  task list [--status S] [--assignee A] [--json]\n\
  task show <id|identifier> [--json]\n\
  task comment <id|identifier> <body...> [--json]\n\
  task update <id|identifier> [--status S] [--resolution R] [--title T] [--description D] [--json]\n\
  task cancel <id|identifier> --reason R [--json]\n\
  work create <title...> [--type KEY] [--json]\n\
  work list [--open] [--json]\n\
  work show <id> [--json]\n\
  work move <id> --stage STAGE [--note TEXT] [--json]\n\
  doc list [--task TASK] [--json]\n\
  doc get <documentId> [--json]\n\
  inbox list [--all] [--json]\n\
  inbox answer <id> [--text TEXT] [--approve|--deny] [--json]\n\
  skill list | skill show <slug> [--json]\n\
  run wake <agent> [--task TASK] [--reason manual] [--json]\n\
  run tick [--json]\n\
  run loop [--interval SECS] [--max-ticks N] [--json]  Built-in scheduler loop (ticks + sleeps)\n\
  run service install|uninstall|status [--interval SECS] [--print] [--json]\n\
                                              Install/remove OS service (launchd/systemd user)\n\
  run cancel <runId> [--reason R] [--retry] [--json] Cancel a stuck/active run\n\
  run list [--json] | run show <runId> [--json]\n\
  budget show [--json]\n\
  budget set --limit-cents N [--window month|day] [--soft] [--json]\n\
  northstar set --statement TEXT --measures k1,k2 [--body TEXT] | northstar show [--json]\n\
  routine create --name N --instructions I --assign AGENT --every-minutes M|--cron C\n\
  routine list [--json] | routine delete <id> [--json]\n\
  measure list [--json] | measure declare --key K --name N [--unit U] [--better higher|lower]\n\
  goal list [--json] | experiment list [--json]\n\
  mcp --run <runId> [--key KEY]             Stdio MCP server for a run (uses sha256-validated key)\n\
  serve [--port 7790] [--token TOKEN]       Read-only loopback dashboard + /api/company JSON\n\
  help\n\
\n\
The default harness is uh_local: UH's own agent loop and providers (Ollama/hosted), no Claude Code\n\
or Codex CLI needed. External harnesses: claude_local/codex_local spawn the vendor CLI with the\n\
per-run company MCP server and require --harness-config '{{\"allowUnsandboxed\":true}}'; process runs\n\
a command under the UH OS sandbox (config.sandbox/sandboxWritable/allowUnsandboxed) receiving the\n\
prompt on stdin; http POSTs the run to a webhook. Run one scheduler tick with `uh company run tick`;\n\
`run wake` enqueues and runs now; `run loop` runs the scheduler continuously."
    );
    0
}

fn list_json(items: Vec<Value>) -> Value {
    json!({ "items": items })
}

pub fn run_cli(args: &[String]) -> i32 {
    let (home, company, rest) = take_globals(args);
    if rest.is_empty() || rest[0] == "--help" || rest[0] == "-h" || rest[0] == "help" {
        return help();
    }
    let store = CompanyStore::resolve(home.as_deref(), company.as_deref());
    let cmd = rest[0].as_str();
    let sub_args = &rest[1..];
    match cmd {
        "init" => cmd_init(&store, sub_args),
        "show" | "status" => cmd_show(&store, sub_args),
        "agent" => cmd_agent(&store, sub_args),
        "task" => cmd_task(&store, sub_args),
        "work" => cmd_work(&store, sub_args),
        "doc" => cmd_doc(&store, sub_args),
        "inbox" => cmd_inbox(&store, sub_args),
        "skill" => cmd_skill(&store, sub_args),
        "run" => cmd_run(&store, sub_args),
        "budget" => cmd_budget(&store, sub_args),
        "northstar" | "north-star" => cmd_northstar(&store, sub_args),
        "routine" => cmd_routine(&store, sub_args),
        "measure" => cmd_measure(&store, sub_args),
        "goal" => cmd_goal(&store, sub_args),
        "experiment" => cmd_experiment(&store, sub_args),
        "mcp" => cmd_mcp(&store, sub_args),
        "serve" => cmd_serve(&store, sub_args),
        other => fail(format!(
            "unknown company command `{other}` (try `uh company help`)"
        )),
    }
}

fn cmd_init(store: &CompanyStore, args: &[String]) -> i32 {
    let p = match parse(args, &["--json", "--help"], &["--name", "--key"]) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    if p.flag("--help") {
        println!("USAGE: uh company init [name] [--name NAME] [--key KEY] [--json]");
        return 0;
    }
    let name = p
        .val("--name")
        .map(str::to_string)
        .or_else(|| (!p.pos.is_empty()).then(|| p.pos.join(" ")))
        .unwrap_or_else(|| "My company".to_string());
    match store.init(&name, p.val("--key")) {
        Ok(st) => {
            if p.flag("--json") {
                print_json(&json!({
                    "home": store.home.to_string_lossy(),
                    "company": st.company,
                    "default_type": st.work_product_types.first(),
                }))
            } else {
                ui::ok(&format!(
                    "Initialized company `{}` (key {}) at {}",
                    st.company.name,
                    st.company.task_key,
                    store.home.display()
                ));
                println!("Next: uh company agent hire engineer --name Ada");
                0
            }
        }
        Err(e) => fail(e),
    }
}

fn cmd_show(store: &CompanyStore, args: &[String]) -> i32 {
    let p = match parse(args, &["--json", "--help"], &[]) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    if p.flag("--help") {
        println!("USAGE: uh company show [--json]");
        return 0;
    }
    match store.summary() {
        Ok(v) => {
            if p.flag("--json") {
                print_json(&v)
            } else {
                let c = &v["company"];
                let counts = &v["counts"];
                ui::header("Company");
                println!(
                    "{} ({}) · home {}",
                    c["name"].as_str().unwrap_or(""),
                    c["task_key"].as_str().unwrap_or(""),
                    store.home.display()
                );
                println!(
                    "agents {} (active {}) · tasks {} (open {}) · work products {} · documents {} · inbox pending {} · runs {}",
                    counts["agents"],
                    counts["active_agents"],
                    counts["tasks"],
                    counts["open_tasks"],
                    counts["work_products"],
                    counts["documents"],
                    counts["pending_inbox"],
                    counts["runs"]
                );
                println!(
                    "cost billed {:.2} cents over {} event(s)",
                    v["cost"]["billed_cents"].as_f64().unwrap_or(0.0),
                    v["cost"]["events"]
                );
                0
            }
        }
        Err(e) => fail(e),
    }
}

fn cmd_agent(store: &CompanyStore, args: &[String]) -> i32 {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        return help();
    }
    let sub = args[0].as_str();
    let p = match parse(
        &args[1..],
        &["--json", "--help", "--soft", "--code-access"],
        &[
            "--name",
            "--role",
            "--title",
            "--charter",
            "--charter-file",
            "--harness",
            "--harness-config",
            "--provider",
            "--model",
            "--base-url",
            "--command",
            "--args",
            "--cwd",
            "--url",
            "--method",
            "--headers",
            "--permission-mode",
            "--sandbox",
            "--max-steps",
            "--timeout",
            "--billing",
            "--trust",
            "--interval",
            "--max-daily-runs",
            "--max-daily-cost-cents",
        ],
    ) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    match sub {
        "hire" => {
            let role = p
                .pos
                .first()
                .map(String::as_str)
                .or_else(|| p.val("--role"))
                .unwrap_or("general");
            let name = p
                .val("--name")
                .map(str::to_string)
                .or_else(|| p.pos.get(1).cloned())
                .unwrap_or_else(|| role.to_string());
            let charter = if let Some(path) = p.val("--charter-file") {
                match fs::read_to_string(path) {
                    Ok(s) => Some(s),
                    Err(e) => return fail(format!("read charter: {e}")),
                }
            } else {
                p.val("--charter").map(str::to_string)
            };
            let mut cfg = serde_json::Map::new();
            for key in ["provider", "model", "base_url", "billing"] {
                let flag = format!("--{}", key.replace('_', "-"));
                if let Some(v) = p.val(&flag) {
                    cfg.insert(key.to_string(), json!(v));
                }
            }
            if let Some(raw) = p.val("--harness-config") {
                match serde_json::from_str::<Value>(raw) {
                    Ok(Value::Object(obj)) => {
                        for (k, v) in obj {
                            cfg.insert(k, v);
                        }
                    }
                    Ok(_) => return fail("--harness-config must be a JSON object"),
                    Err(e) => return fail(format!("--harness-config must be JSON: {e}")),
                }
            }
            if let Some(v) = p.val("--command") {
                cfg.insert("command".into(), json!(v));
            }
            if let Some(v) = p.val("--args") {
                let arr: Vec<String> = if v.trim_start().starts_with('[') {
                    match serde_json::from_str::<Vec<String>>(v) {
                        Ok(a) => a,
                        Err(e) => {
                            return fail(format!("--args JSON must be an array of strings: {e}"));
                        }
                    }
                } else {
                    v.split_whitespace().map(str::to_string).collect()
                };
                cfg.insert("args".into(), json!(arr));
            }
            if let Some(v) = p.val("--cwd") {
                cfg.insert("cwd".into(), json!(v));
            }
            if let Some(v) = p.val("--url") {
                cfg.insert("url".into(), json!(v));
            }
            if let Some(v) = p.val("--method") {
                cfg.insert("method".into(), json!(v));
            }
            if let Some(v) = p.val("--headers") {
                match serde_json::from_str::<Value>(v) {
                    Ok(Value::Object(obj)) => {
                        cfg.insert("headers".into(), Value::Object(obj));
                    }
                    Ok(_) => return fail("--headers must be a JSON object"),
                    Err(e) => return fail(format!("--headers must be JSON: {e}")),
                }
            }
            if let Some(v) = p.val("--permission-mode") {
                cfg.insert("permissionMode".into(), json!(v));
            }
            if p.flag("--code-access") {
                cfg.insert("codeAccess".into(), json!(true));
            }
            if let Some(v) = p.val("--sandbox") {
                cfg.insert("sandbox".into(), json!(v));
            }
            if let Some(v) = p.val("--max-steps") {
                match v.parse::<u64>() {
                    Ok(n) => {
                        cfg.insert("max_steps".into(), json!(n));
                    }
                    Err(_) => return fail("--max-steps must be a number"),
                }
            }
            if let Some(v) = p.val("--timeout") {
                match v.parse::<u64>() {
                    Ok(n) => {
                        cfg.insert("timeout_secs".into(), json!(n));
                    }
                    Err(_) => return fail("--timeout must be a number"),
                }
            }
            let trust = match p.val("--trust").unwrap_or("standard") {
                "standard" => TrustPreset::Standard,
                "low-trust" | "low_trust_review" | "low-trust-review" => {
                    TrustPreset::LowTrustReview
                }
                other => return fail(format!("unknown trust preset `{other}`")),
            };
            let mut hb = Heartbeat::default();
            if let Some(v) = p.val("--interval") {
                match v.parse::<u64>() {
                    Ok(n) => hb.interval_sec = n,
                    Err(_) => return fail("--interval must be seconds"),
                }
            }
            if let Some(v) = p.val("--max-daily-runs") {
                match v.parse::<u32>() {
                    Ok(n) => hb.max_daily_runs = Some(n),
                    Err(_) => return fail("--max-daily-runs must be a number"),
                }
            }
            if let Some(v) = p.val("--max-daily-cost-cents") {
                match v.parse::<f64>() {
                    Ok(n) => hb.max_daily_cost_cents = Some(n),
                    Err(_) => return fail("--max-daily-cost-cents must be a number"),
                }
            }
            let kind = p.val("--harness").unwrap_or("uh_local");
            let res = store.with_state(|st| {
                hire_agent(
                    st,
                    &name,
                    role,
                    p.val("--title"),
                    charter.as_deref(),
                    kind,
                    Value::Object(cfg),
                    trust,
                    hb,
                )
            });
            match res {
                Ok(a) => {
                    if p.flag("--json") {
                        print_json(&json!(a))
                    } else {
                        ui::ok(&format!(
                            "Hired {} ({}) as {} [{}] · id {}",
                            a.name, a.role, a.title, a.harness.kind, a.id
                        ));
                        0
                    }
                }
                Err(e) => fail(e),
            }
        }
        "list" => match store.load() {
            Ok(st) => {
                if p.flag("--json") {
                    print_json(&list_json(
                        st.agents
                            .iter()
                            .map(|a| serde_json::to_value(a).unwrap_or(Value::Null))
                            .collect(),
                    ))
                } else {
                    if st.agents.is_empty() {
                        println!(
                            "No agents. Hire one with `uh company agent hire engineer --name Ada`."
                        );
                    }
                    for a in &st.agents {
                        println!(
                            "- {} [{}] {} · {} · {}",
                            a.id,
                            a.name,
                            a.title,
                            a.status.as_str(),
                            a.harness.kind
                        );
                    }
                    0
                }
            }
            Err(e) => fail(e),
        },
        "show" => {
            let Some(r) = p.pos.first() else {
                return fail("usage: uh company agent show <id|name>");
            };
            match store.load() {
                Ok(st) => match st.agent(r) {
                    Some(a) => {
                        if p.flag("--json") {
                            print_json(&json!(a))
                        } else {
                            println!(
                                "{} [{}] {}\nrole: {} · status: {} · harness: {}\nclaims: {}\ncharter:\n{}",
                                a.name,
                                a.id,
                                a.title,
                                a.role,
                                a.status.as_str(),
                                a.harness.kind,
                                a.claims.join(", "),
                                a.charter
                            );
                            0
                        }
                    }
                    None => fail(format!("agent not found: {r}")),
                },
                Err(e) => fail(e),
            }
        }
        "pause" | "resume" | "retire" => {
            let Some(r) = p.pos.first() else {
                return fail(format!("usage: uh company agent {sub} <id|name>"));
            };
            let status = match sub {
                "pause" => AgentStatus::Paused,
                "resume" => AgentStatus::Active,
                _ => AgentStatus::Retired,
            };
            match store.with_state(|st| crate::company::agents::set_status(st, r, status)) {
                Ok(a) => {
                    if p.flag("--json") {
                        print_json(&json!(a))
                    } else {
                        ui::ok(&format!("{} is now {}", a.name, a.status.as_str()));
                        0
                    }
                }
                Err(e) => fail(e),
            }
        }
        other => fail(format!("unknown agent subcommand `{other}`")),
    }
}

fn cmd_task(store: &CompanyStore, args: &[String]) -> i32 {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        return help();
    }
    let sub = args[0].as_str();
    let p = match parse(
        &args[1..],
        &["--json", "--help"],
        &[
            "--title",
            "--description",
            "--assignee",
            "--parent",
            "--priority",
            "--status",
            "--resolution",
            "--reason",
            "--body",
            "--work-product",
            "--stage",
        ],
    ) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    match sub {
        "create" => {
            let title = p
                .val("--title")
                .map(str::to_string)
                .or_else(|| (!p.pos.is_empty()).then(|| p.pos.join(" ")))
                .unwrap_or_default();
            if title.trim().is_empty() {
                return fail("usage: uh company task create <title...>");
            }
            let priority = p.val("--priority").map(|v| v.parse::<u8>()).transpose();
            let priority = match priority {
                Ok(v) => v.unwrap_or(0).min(4),
                Err(_) => return fail("--priority must be 0-4"),
            };
            let status = match p.val("--status") {
                Some(s) => match TaskStatus::parse(s) {
                    Ok(v) => v,
                    Err(e) => return fail(e),
                },
                None => TaskStatus::Todo,
            };
            let res = store.with_state(|st| {
                let assignee = match p.val("--assignee") {
                    Some(raw) => {
                        let a = st
                            .agent(raw)
                            .ok_or_else(|| format!("agent not found: {raw}"))?
                            .clone();
                        Some(Actor::agent(&a.id))
                    }
                    None => None,
                };
                let parent = match p.val("--parent") {
                    Some(raw) => {
                        let t = st
                            .task(raw)
                            .ok_or_else(|| format!("parent task not found: {raw}"))?
                            .clone();
                        Some(t.id)
                    }
                    None => None,
                };
                let wp = match p.val("--work-product") {
                    Some(raw) => {
                        let w = st
                            .work_product(raw)
                            .ok_or_else(|| format!("work product not found: {raw}"))?
                            .clone();
                        Some(w.id)
                    }
                    None => None,
                };
                let stage = p.val("--stage").map(str::to_string);
                let (task, wake) = create_task_as(
                    st,
                    Actor::user("operator"),
                    None,
                    &title,
                    p.val("--description").unwrap_or(""),
                    assignee,
                    parent,
                    priority,
                    Vec::new(),
                    wp,
                    stage,
                    Vec::new(),
                )?;
                if let Some(t) = st.task_mut(&task.id) {
                    if status != TaskStatus::Todo {
                        if status == TaskStatus::Cancelled {
                            t.resolution = Some("cancelled by operator".to_string());
                        }
                        t.status = status;
                    }
                }
                Ok((task, wake))
            });
            match res {
                Ok((task, wake)) => {
                    if p.flag("--json") {
                        print_json(&json!({"task": task, "wake": wake}))
                    } else {
                        ui::ok(&format!(
                            "Created {} [{}] {}",
                            task.id,
                            task.identifier,
                            task.status.as_str()
                        ));
                        if let Some(w) = wake {
                            println!("wake: {} ({})", w.status, w.note);
                        }
                        0
                    }
                }
                Err(e) => fail(e),
            }
        }
        "list" => match store.load() {
            Ok(st) => {
                let status_f = p.val("--status");
                let assignee_f = p.val("--assignee");
                let items: Vec<&Task> = st
                    .tasks
                    .iter()
                    .filter(|t| status_f.is_none_or(|s| t.status.as_str() == s))
                    .filter(|t| {
                        assignee_f.is_none_or(|a| {
                            let a = a.strip_prefix("agent:").unwrap_or(a);
                            let Some(assign) = &t.assignee else {
                                return false;
                            };
                            assign.id == a
                                || st.agent(a).is_some_and(|ag| {
                                    assign.kind == ActorKind::Agent && ag.id == assign.id
                                })
                        })
                    })
                    .collect();
                if p.flag("--json") {
                    let vals: Vec<Value> = items
                        .into_iter()
                        .map(|t| serde_json::to_value(t).unwrap_or(Value::Null))
                        .collect();
                    print_json(&list_json(vals))
                } else {
                    if items.is_empty() {
                        println!("No tasks.");
                    }
                    for t in items {
                        let who = t
                            .assignee
                            .as_ref()
                            .map(|a| {
                                if a.kind == ActorKind::Agent {
                                    st.agent(&a.id)
                                        .map(|ag| ag.name.clone())
                                        .unwrap_or_else(|| a.id.clone())
                                } else {
                                    a.id.clone()
                                }
                            })
                            .unwrap_or_else(|| "-".into());
                        println!(
                            "- {} [{}] {} · {}",
                            t.identifier,
                            t.status.as_str(),
                            t.title,
                            who
                        );
                    }
                    0
                }
            }
            Err(e) => fail(e),
        },
        "show" => {
            let Some(raw) = p.pos.first() else {
                return fail("usage: uh company task show <id|identifier>");
            };
            match store.load() {
                Ok(st) => match st.task(raw) {
                    Some(t) => {
                        if p.flag("--json") {
                            let mut v = serde_json::to_value(t).unwrap_or(Value::Null);
                            if let Some(obj) = v.as_object_mut() {
                                let comments: Vec<Value> = st
                                    .comments
                                    .iter()
                                    .filter(|c| c.task_id == t.id)
                                    .map(|c| {
                                        json!({"author": c.author.label(), "body": c.body, "at": c.created_at})
                                    })
                                    .collect();
                                obj.insert("comments".into(), json!(comments));
                            }
                            print_json(&v)
                        } else {
                            println!(
                                "{} [{}] {}\nid: {}\nassignee: {}\n\n{}",
                                t.identifier,
                                t.status.as_str(),
                                t.title,
                                t.id,
                                t.assignee
                                    .as_ref()
                                    .map(|a| a.label())
                                    .unwrap_or_else(|| "(unassigned)".into()),
                                t.description
                            );
                            for c in st.comments.iter().filter(|c| c.task_id == t.id) {
                                println!("\n{} ({}):\n{}", c.author.label(), c.created_at, c.body);
                            }
                            0
                        }
                    }
                    None => fail(format!("task not found: {raw}")),
                },
                Err(e) => fail(e),
            }
        }
        "comment" => {
            if p.pos.len() < 2 {
                return fail("usage: uh company task comment <id|identifier> <body...>");
            }
            let raw = &p.pos[0];
            let body = p
                .val("--body")
                .map(str::to_string)
                .unwrap_or_else(|| p.pos[1..].join(" "));
            let res = store.with_state(|st| {
                let t = st
                    .task(raw)
                    .ok_or_else(|| format!("task not found: {raw}"))?
                    .clone();
                let c = Comment {
                    id: new_id("cmt"),
                    task_id: t.id.clone(),
                    run_id: None,
                    author: Actor::user("operator"),
                    body,
                    created_at: utc_now_iso(),
                    created_ms: now_ms(),
                };
                st.comments.push(c.clone());
                st.activities.push(crate::company::model::Activity {
                    id: new_id("act"),
                    task_id: Some(t.id),
                    run_id: None,
                    actor: Actor::user("operator"),
                    kind: "commented".into(),
                    data: json!({"commentId": c.id}),
                    created_at: utc_now_iso(),
                    created_ms: now_ms(),
                });
                Ok(c)
            });
            match res {
                Ok(c) => {
                    if p.flag("--json") {
                        print_json(&json!(c))
                    } else {
                        ui::ok(&format!("Comment {} added", c.id));
                        0
                    }
                }
                Err(e) => fail(e),
            }
        }
        "update" | "cancel" => {
            let Some(raw) = p.pos.first() else {
                return fail(format!(
                    "usage: uh company task {sub} <id|identifier> [...]"
                ));
            };
            let mut patch = serde_json::Map::new();
            for (flag, key) in [
                ("--title", "title"),
                ("--description", "description"),
                ("--status", "status"),
                ("--resolution", "resolution"),
            ] {
                if let Some(v) = p.val(flag) {
                    patch.insert(key.into(), json!(v));
                }
            }
            if let Some(v) = p.val("--priority") {
                match v.parse::<u8>() {
                    Ok(n) => {
                        patch.insert("priority".into(), json!(n.min(4)));
                    }
                    Err(_) => return fail("--priority must be 0-4"),
                }
            }
            if sub == "cancel" {
                let reason = p.val("--reason").unwrap_or("cancelled by operator");
                patch.insert("status".into(), json!("cancelled"));
                patch.insert("resolution".into(), json!(reason));
            }
            if patch.is_empty() {
                return fail("nothing to update");
            }
            let args_val = Value::Object(patch);
            match store
                .with_state(|st| update_task_as(st, Actor::user("operator"), None, raw, &args_val))
            {
                Ok(t) => {
                    if p.flag("--json") {
                        print_json(&json!(t))
                    } else {
                        ui::ok(&format!("{} is {}", t.identifier, t.status.as_str()));
                        0
                    }
                }
                Err(e) => fail(e),
            }
        }
        other => fail(format!("unknown task subcommand `{other}`")),
    }
}

fn cmd_work(store: &CompanyStore, args: &[String]) -> i32 {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        return help();
    }
    let sub = args[0].as_str();
    let p = match parse(
        &args[1..],
        &["--json", "--help", "--open"],
        &["--type", "--title", "--stage", "--note"],
    ) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    match sub {
        "create" => {
            let title = p
                .val("--title")
                .map(str::to_string)
                .or_else(|| (!p.pos.is_empty()).then(|| p.pos.join(" ")))
                .unwrap_or_default();
            if title.trim().is_empty() {
                return fail("usage: uh company work create <title...> [--type KEY]");
            }
            let res = store.with_state(|st| {
                let t = if let Some(key) = p.val("--type") {
                    st.wp_type(key)
                        .cloned()
                        .ok_or_else(|| format!("work product type not found: {key}"))?
                } else {
                    st.wp_type("deliverable")
                        .or_else(|| st.work_product_types.first())
                        .cloned()
                        .ok_or_else(|| "no work product type declared".to_string())?
                };
                let stage = t
                    .stages
                    .first()
                    .cloned()
                    .ok_or_else(|| format!("type `{}` has no stages", t.key))?;
                let now = utc_now_iso();
                let wp = WorkProduct {
                    id: new_id("wp"),
                    type_id: t.id.clone(),
                    title,
                    fields: json!({}),
                    stage_key: stage.key.clone(),
                    status: WpStatus::Open,
                    history: vec![WpHistoryEvent {
                        at: now.clone(),
                        kind: "created".into(),
                        note: format!("created in stage `{}`", stage.key),
                        actor: Actor::user("operator"),
                        run_id: None,
                    }],
                    created_at: now.clone(),
                    updated_at: now,
                    created_ms: now_ms(),
                    updated_ms: now_ms(),
                };
                st.work_products.push(wp.clone());
                Ok(wp)
            });
            match res {
                Ok(wp) => {
                    if p.flag("--json") {
                        print_json(&json!(wp))
                    } else {
                        ui::ok(&format!(
                            "Created work product {} [{}] {}",
                            wp.id, wp.stage_key, wp.title
                        ));
                        0
                    }
                }
                Err(e) => fail(e),
            }
        }
        "list" => match store.load() {
            Ok(st) => {
                let open = p.flag("--open");
                let items: Vec<&WorkProduct> = st
                    .work_products
                    .iter()
                    .filter(|w| !open || w.status == WpStatus::Open)
                    .collect();
                if p.flag("--json") {
                    let vals: Vec<Value> = items
                        .into_iter()
                        .map(|w| serde_json::to_value(w).unwrap_or(Value::Null))
                        .collect();
                    print_json(&list_json(vals))
                } else {
                    if items.is_empty() {
                        println!("No work products.");
                    }
                    for w in items {
                        println!(
                            "- {} [{}] {} ({})",
                            w.id,
                            w.stage_key,
                            w.title,
                            w.status.as_str()
                        );
                    }
                    0
                }
            }
            Err(e) => fail(e),
        },
        "show" => {
            let Some(raw) = p.pos.first() else {
                return fail("usage: uh company work show <id>");
            };
            match store.load() {
                Ok(st) => match st.work_product(raw) {
                    Some(w) => {
                        if p.flag("--json") {
                            print_json(&serde_json::to_value(w).unwrap_or(Value::Null))
                        } else {
                            println!(
                                "{} [{}] {} ({})\nid: {}\ntype: {}\nfields: {}\nhistory: {} event(s)",
                                w.title,
                                w.stage_key,
                                w.status.as_str(),
                                w.id,
                                w.id,
                                w.type_id,
                                w.fields,
                                w.history.len()
                            );
                            for h in &w.history {
                                println!("  - {} {}: {}", h.at, h.kind, h.note);
                            }
                            0
                        }
                    }
                    None => fail(format!("work product not found: {raw}")),
                },
                Err(e) => fail(e),
            }
        }
        "move" => {
            let Some(raw) = p.pos.first() else {
                return fail("usage: uh company work move <id> --stage STAGE [--note TEXT]");
            };
            let Some(target_raw) = p.val("--stage") else {
                return fail("--stage is required");
            };
            let note = p.val("--note").unwrap_or("");
            let res = store.with_state(|st| {
                let wp = st
                    .work_product(raw)
                    .cloned()
                    .ok_or_else(|| format!("work product not found: {raw}"))?;
                if wp.status != WpStatus::Open {
                    return Err("work product is not open".to_string());
                }
                let wt = st
                    .wp_type(&wp.type_id)
                    .cloned()
                    .ok_or_else(|| "work product type missing".to_string())?;
                let target = wt
                    .stages
                    .iter()
                    .find(|s| s.key == target_raw || s.name.eq_ignore_ascii_case(target_raw))
                    .cloned()
                    .ok_or_else(|| format!("stage not found: {target_raw}"))?;
                let cur_idx = wt
                    .stages
                    .iter()
                    .position(|s| s.key == wp.stage_key)
                    .ok_or_else(|| "current stage missing".to_string())?;
                let tgt_idx = wt
                    .stages
                    .iter()
                    .position(|s| s.key == target.key)
                    .unwrap_or(cur_idx);
                let forward = tgt_idx > cur_idx;
                if forward {
                    let current = &wt.stages[cur_idx];
                    if !current.next.contains(&target.key) {
                        return Err(format!(
                            "No transition from `{}` to `{}`",
                            current.key, target.key
                        ));
                    }
                } else if note.trim().is_empty() {
                    return Err("Give --note with a send-back.".to_string());
                }
                let now = utc_now_iso();
                let w = st.work_product_mut(&wp.id).unwrap();
                let from = w.stage_key.clone();
                w.stage_key = target.key.clone();
                w.updated_at = now.clone();
                w.updated_ms = now_ms();
                w.history.push(WpHistoryEvent {
                    at: now,
                    kind: if forward {
                        "stage_advanced"
                    } else {
                        "sent_back"
                    }
                    .into(),
                    note: if note.is_empty() {
                        format!("{from} -> {}", target.key)
                    } else {
                        format!("{from} -> {}: {note}", target.key)
                    },
                    actor: Actor::user("operator"),
                    run_id: None,
                });
                Ok(w.clone())
            });
            match res {
                Ok(w) => {
                    if p.flag("--json") {
                        print_json(&json!(w))
                    } else {
                        ui::ok(&format!("{} is now in stage {}", w.id, w.stage_key));
                        0
                    }
                }
                Err(e) => fail(e),
            }
        }
        other => fail(format!("unknown work subcommand `{other}`")),
    }
}

fn cmd_doc(store: &CompanyStore, args: &[String]) -> i32 {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        return help();
    }
    let sub = args[0].as_str();
    let p = match parse(&args[1..], &["--json", "--help"], &["--task"]) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    match sub {
        "list" => match store.load() {
            Ok(st) => {
                let task_filter = p.val("--task");
                let items: Vec<Value> = st
                    .documents
                    .iter()
                    .filter(|d| {
                        task_filter.is_none_or(|t| {
                            st.task(t)
                                .is_some_and(|task| d.owner_kind == "task" && d.owner_id == task.id)
                        })
                    })
                    .map(|d| {
                        json!({
                            "id": d.id,
                            "ownerKind": d.owner_kind,
                            "ownerId": d.owner_id,
                            "key": d.key,
                            "title": d.title,
                            "revision": d.revision,
                            "chars": d.body.chars().count(),
                        })
                    })
                    .collect();
                if p.flag("--json") {
                    print_json(&list_json(items))
                } else {
                    if items.is_empty() {
                        println!("No documents.");
                    }
                    for d in items {
                        println!(
                            "- {} [{}] {} ({} chars, rev {})",
                            d["id"].as_str().unwrap_or(""),
                            d["key"].as_str().unwrap_or(""),
                            d["title"].as_str().unwrap_or(""),
                            d["chars"],
                            d["revision"]
                        );
                    }
                    0
                }
            }
            Err(e) => fail(e),
        },
        "get" => {
            let Some(id) = p.pos.first() else {
                return fail("usage: uh company doc get <documentId>");
            };
            match store.load() {
                Ok(st) => match st.document(id) {
                    Some(d) => {
                        if p.flag("--json") {
                            print_json(&serde_json::to_value(d).unwrap_or(Value::Null))
                        } else {
                            println!(
                                "{} ({})\nowner: {}:{} · key {} · revision {}\n\n{}",
                                d.title, d.id, d.owner_kind, d.owner_id, d.key, d.revision, d.body
                            );
                            0
                        }
                    }
                    None => fail(format!("document not found: {id}")),
                },
                Err(e) => fail(e),
            }
        }
        other => fail(format!("unknown doc subcommand `{other}`")),
    }
}

fn cmd_inbox(store: &CompanyStore, args: &[String]) -> i32 {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        return help();
    }
    let sub = args[0].as_str();
    let p = match parse(
        &args[1..],
        &["--json", "--help", "--all", "--approve", "--deny"],
        &["--text"],
    ) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    match sub {
        "list" => match store.load() {
            Ok(st) => {
                let all = p.flag("--all");
                let items: Vec<&InboxInteraction> = st
                    .inbox
                    .iter()
                    .filter(|i| all || i.status == InteractionStatus::Pending)
                    .collect();
                if p.flag("--json") {
                    let vals: Vec<Value> = items
                        .into_iter()
                        .map(|i| serde_json::to_value(i).unwrap_or(Value::Null))
                        .collect();
                    print_json(&list_json(vals))
                } else {
                    if items.is_empty() {
                        println!("Inbox is empty.");
                    }
                    for i in items {
                        println!(
                            "- {} [{}] {} ({}): {}",
                            i.id,
                            i.kind_label(),
                            i.status_custom(),
                            i.agent_id,
                            i.title
                        );
                    }
                    0
                }
            }
            Err(e) => fail(e),
        },
        "answer" => {
            let Some(raw) = p.pos.first() else {
                return fail(
                    "usage: uh company inbox answer <id> [--text TEXT] [--approve|--deny]",
                );
            };
            let approve = p.flag("--approve");
            let deny = p.flag("--deny");
            if approve && deny {
                return fail("use at most one of --approve / --deny");
            }
            let text = p.val("--text").unwrap_or("").to_string();
            let res = store.with_state(|st| {
                let idx = st
                    .inbox
                    .iter()
                    .position(|i| i.id == *raw)
                    .ok_or_else(|| format!("inbox item not found: {raw}"))?;
                if st.inbox[idx].status != InteractionStatus::Pending {
                    return Err("inbox item is not pending".to_string());
                }
                let new_status = if approve {
                    InteractionStatus::Approved
                } else if deny {
                    InteractionStatus::Denied
                } else {
                    InteractionStatus::Answered
                };
                {
                    let answer_text = if text.is_empty() {
                        new_status.as_str().to_string()
                    } else {
                        text.clone()
                    };
                    let now = utc_now_iso();
                    let item = &mut st.inbox[idx];
                    item.messages.push(InboxMessage {
                        id: new_id("msg"),
                        author: Actor::user("operator"),
                        body: answer_text.clone(),
                        created_at: now.clone(),
                        created_ms: now_ms(),
                    });
                    item.status = new_status;
                    item.answer = Some(answer_text);
                    item.answered_ms = Some(now_ms());
                    item.updated_at = now;
                }
                let agent_id = st.inbox[idx].agent_id.clone();
                let task_id = st.inbox[idx].task_id.clone();
                let agent_exists = st.agent(&agent_id).is_some();
                let reason = if approve {
                    "approval_approved"
                } else {
                    "question_answered"
                };
                let mut wake = None;
                if agent_exists {
                    wake = Some(crate::company::wakes::enqueue_wake(
                        st,
                        &agent_id,
                        task_id.as_deref(),
                        reason,
                        Some(&st.inbox[idx].id.clone()),
                    ));
                }
                Ok((st.inbox[idx].clone(), wake))
            });
            match res {
                Ok((item, wake)) => {
                    if p.flag("--json") {
                        print_json(&json!({"item": item, "wake": wake}))
                    } else {
                        ui::ok(&format!("{} is {}", item.id, item.status.as_str()));
                        if let Some(w) = wake {
                            println!("wake: {} ({})", w.status, w.note);
                        }
                        0
                    }
                }
                Err(e) => fail(e),
            }
        }
        other => fail(format!("unknown inbox subcommand `{other}`")),
    }
}

trait InboxLabels {
    fn kind_label(&self) -> &'static str;
    fn status_custom(&self) -> &'static str;
}
impl InboxLabels for InboxInteraction {
    fn kind_label(&self) -> &'static str {
        match self.kind {
            InteractionKind::Question => "question",
            InteractionKind::Approval => "approval",
        }
    }
    fn status_custom(&self) -> &'static str {
        self.status.as_str()
    }
}

fn cmd_skill(store: &CompanyStore, args: &[String]) -> i32 {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        return help();
    }
    let sub = args[0].as_str();
    let p = match parse(&args[1..], &["--json", "--help"], &[]) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    match sub {
        "list" => match store.load() {
            Ok(st) => {
                let items: Vec<Value> = st
                    .skills
                    .iter()
                    .map(|s| json!({"slug": s.slug, "description": s.description, "version": s.version}))
                    .collect();
                if p.flag("--json") {
                    print_json(&list_json(items))
                } else {
                    for s in items {
                        println!(
                            "- {}: {}",
                            s["slug"].as_str().unwrap_or(""),
                            s["description"].as_str().unwrap_or("")
                        );
                    }
                    0
                }
            }
            Err(e) => fail(e),
        },
        "show" => {
            let Some(slug) = p.pos.first() else {
                return fail("usage: uh company skill show <slug>");
            };
            match store.load() {
                Ok(st) => match st.skills.iter().find(|s| s.slug == *slug) {
                    Some(s) => {
                        if p.flag("--json") {
                            print_json(&serde_json::to_value(s).unwrap_or(Value::Null))
                        } else {
                            println!("{}\n\n{}", s.slug, s.body);
                            0
                        }
                    }
                    None => fail(format!("skill not found: {slug}")),
                },
                Err(e) => fail(e),
            }
        }
        other => fail(format!("unknown skill subcommand `{other}`")),
    }
}

fn cmd_run(store: &CompanyStore, args: &[String]) -> i32 {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        return help();
    }
    let sub = args[0].as_str();
    let p = match parse(
        &args[1..],
        &["--json", "--help", "--retry", "--print"],
        &[
            "--task",
            "--reason",
            "--interval",
            "--interval-secs",
            "--max-ticks",
        ],
    ) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    match sub {
        "service" => {
            let action = p.pos.first().map(String::as_str).unwrap_or("status");
            let interval = p
                .val("--interval")
                .or_else(|| p.val("--interval-secs"))
                .unwrap_or("30")
                .parse::<u64>()
                .unwrap_or(30)
                .clamp(1, 86_400);
            let result = match action {
                "install" | "add" | "print" => {
                    service::install(store, interval, p.flag("--print") || action == "print")
                }
                "uninstall" | "remove" | "off" => service::uninstall(store),
                "status" | "show" => service::status(store),
                other => {
                    return fail(format!(
                        "unknown run service action `{other}` (use install|uninstall|status)"
                    ));
                }
            };
            match result {
                Ok(v) => {
                    if p.flag("--json") {
                        print_json(&v)
                    } else if v.get("printed").and_then(|b| b.as_bool()) == Some(true) {
                        println!("{}", v["content"].as_str().unwrap_or(""));
                        0
                    } else if v.get("uninstalled").and_then(|b| b.as_bool()) == Some(true) {
                        ui::ok(&format!(
                            "Removed company service {}",
                            v["label"].as_str().unwrap_or("")
                        ));
                        0
                    } else if v.get("installed").and_then(|b| b.as_bool()) == Some(true)
                        && action != "status"
                        && action != "show"
                    {
                        ui::ok(&format!(
                            "Installed company service {} ({}) · unit {} · log {}",
                            v["label"].as_str().unwrap_or(""),
                            v["platform"].as_str().unwrap_or(""),
                            v["unit_path"].as_str().unwrap_or(""),
                            v["log_path"].as_str().unwrap_or("")
                        ));
                        0
                    } else {
                        println!(
                            "{} [{}] installed={} loaded={} unit={} log={}",
                            v["label"].as_str().unwrap_or(""),
                            v["platform"].as_str().unwrap_or(""),
                            v["installed"].as_bool().unwrap_or(false),
                            v["loaded"].as_bool().unwrap_or(false),
                            v["unit_path"].as_str().unwrap_or(""),
                            v["log_path"].as_str().unwrap_or("")
                        );
                        0
                    }
                }
                Err(e) => fail(e),
            }
        }
        "wake" => {
            let Some(agent) = p.pos.first() else {
                return fail("usage: uh company run wake <agent> [--task TASK] [--reason manual]");
            };
            let reason = p.val("--reason").unwrap_or("manual");
            match wake_now(store, agent, p.val("--task"), reason) {
                Ok((enqueue, report)) => {
                    if p.flag("--json") {
                        let last_run = report.runs.last().cloned();
                        print_json(&json!({
                            "enqueue": enqueue,
                            "report": report,
                            "run": last_run,
                        }))
                    } else {
                        ui::ok(&format!(
                            "wake {} ({})",
                            enqueue["status"].as_str().unwrap_or("?"),
                            enqueue["note"].as_str().unwrap_or("")
                        ));
                        if report.runs.is_empty() {
                            println!(
                                "no run started (processed {} wake(s); refused {})",
                                report.processed_wakes,
                                report.refused.len()
                            );
                            for r in &report.refused {
                                println!("  refused: {}", r);
                            }
                            for d in &report.dropped {
                                println!("  dropped: {}", d);
                            }
                            0
                        } else {
                            for r in &report.runs {
                                println!(
                                    "run {} — {} / {} — cost {:.2}c",
                                    r.id,
                                    r.status.as_str(),
                                    r.outcome.clone().unwrap_or_else(|| "-".into()),
                                    r.cost_cents
                                );
                                if let Some(s) = &r.summary {
                                    println!("  {}", s.lines().next().unwrap_or(""));
                                }
                                if let Some(e) = &r.failure_message {
                                    println!("  error: {e}");
                                }
                            }
                            0
                        }
                    }
                }
                Err(e) => fail(e),
            }
        }
        "tick" => match tick_once(store, None::<TickFilter>) {
            Ok(report) => {
                if p.flag("--json") {
                    print_json(&json!(report))
                } else {
                    ui::ok(&format!(
                        "tick: processed {} wake(s), started {} run(s), refused {}, dropped {}",
                        report.processed_wakes,
                        report.started_runs.len(),
                        report.refused.len(),
                        report.dropped.len()
                    ));
                    for r in &report.runs {
                        println!(
                            "  run {} — {} / {} — {}",
                            r.id,
                            r.status.as_str(),
                            r.outcome.clone().unwrap_or_else(|| "-".into()),
                            r.failure_message
                                .clone()
                                .or_else(|| r.summary.clone().map(|s| s
                                    .lines()
                                    .next()
                                    .unwrap_or("")
                                    .to_string()))
                                .unwrap_or_default()
                        );
                    }
                    0
                }
            }
            Err(e) => fail(e),
        },
        "cancel" => {
            let Some(id) = p.pos.first() else {
                return fail("usage: uh company run cancel <runId> [--reason R] [--retry]");
            };
            let reason = p.val("--reason").unwrap_or("cancelled by operator");
            match cancel_run(store, id, reason, p.flag("--retry")) {
                Ok(run) => {
                    // Programs stop within a second; a model call has to return first.
                    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
                    while store.run_has_live_owner(id) && std::time::Instant::now() < until {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    let stopped = !store.run_has_live_owner(id);
                    if p.flag("--json") {
                        let mut v = json!(run);
                        v["worker_stopped"] = json!(stopped);
                        print_json(&v)
                    } else {
                        if !stopped {
                            println!(
                                "  the worker is still finishing its current model call or web request and will stop after it"
                            );
                        }
                        ui::ok(&format!(
                            "Cancelled run {} (agent {}, task {}){}",
                            run.id,
                            run.agent_id,
                            run.task_id.as_deref().unwrap_or("-"),
                            if p.flag("--retry") {
                                " · retry wake queued"
                            } else {
                                ""
                            }
                        ));
                        0
                    }
                }
                Err(e) => fail(e),
            }
        }
        "loop" | "daemon" | "watch" => {
            let interval = p
                .val("--interval")
                .or_else(|| p.val("--interval-secs"))
                .unwrap_or("30")
                .parse::<u64>()
                .unwrap_or(30)
                .clamp(1, 86_400);
            let max_ticks = match p.val("--max-ticks") {
                Some(raw) => match raw.parse::<u64>() {
                    Ok(n) if n > 0 => Some(n),
                    _ => return fail("--max-ticks must be a positive number"),
                },
                None => None,
            };
            let json_lines = p.flag("--json") && max_ticks.is_none();
            let collect = p.flag("--json") && max_ticks.is_some();
            let mut collected: Vec<Value> = Vec::new();
            let mut ticks: u64 = 0;
            loop {
                match tick_once(store, None::<TickFilter>) {
                    Ok(report) => {
                        ticks += 1;
                        if collect {
                            collected.push(serde_json::to_value(&report).unwrap_or(Value::Null));
                        } else if json_lines {
                            println!(
                                "{}",
                                serde_json::to_string(&report).unwrap_or_else(|_| "{}".into())
                            );
                            let _ = std::io::stdout().flush();
                        } else if !p.flag("--json")
                            && (report.processed_wakes > 0
                                || !report.started_runs.is_empty()
                                || !report.notes.is_empty()
                                || ticks == 1)
                        {
                            ui::ok(&format!(
                                "tick {ticks}: processed {} wake(s), started {} run(s), refused {}, dropped {}",
                                report.processed_wakes,
                                report.started_runs.len(),
                                report.refused.len(),
                                report.dropped.len()
                            ));
                            for note in &report.notes {
                                println!("  note: {note}");
                            }
                            for r in &report.runs {
                                println!(
                                    "  run {} — {} / {}",
                                    r.id,
                                    r.status.as_str(),
                                    r.outcome.clone().unwrap_or_else(|| "-".into())
                                );
                                if let Some(e) = &r.failure_message {
                                    println!("    error: {e}");
                                }
                            }
                        }
                    }
                    Err(e) => {
                        if max_ticks.is_some() {
                            return fail(format!("run loop tick failed: {e}"));
                        }
                        if p.flag("--json") {
                            eprintln!("run loop tick failed: {e}");
                        } else {
                            ui::err(&format!("run loop tick failed: {e}"));
                        }
                    }
                }
                if max_ticks.is_some_and(|m| ticks >= m) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_secs(interval));
            }
            if collect {
                print_json(&json!({"ticks": collected, "count": ticks}));
            }
            0
        }
        "list" => match store.load() {
            Ok(st) => {
                if p.flag("--json") {
                    let vals: Vec<Value> = st
                        .runs
                        .iter()
                        .map(|r| serde_json::to_value(r).unwrap_or(Value::Null))
                        .collect();
                    print_json(&list_json(vals))
                } else {
                    if st.runs.is_empty() {
                        println!("No runs.");
                    }
                    for r in &st.runs {
                        println!(
                            "- {} [{}] agent {} · {} · cost {:.2}c",
                            r.id,
                            r.status.as_str(),
                            r.agent_id,
                            r.outcome.clone().unwrap_or_else(|| "-".into()),
                            r.cost_cents
                        );
                    }
                    0
                }
            }
            Err(e) => fail(e),
        },
        "show" => {
            let Some(id) = p.pos.first() else {
                return fail("usage: uh company run show <runId>");
            };
            match store.load() {
                Ok(st) => match st.runs.iter().find(|r| r.id == *id) {
                    Some(r) => {
                        if p.flag("--json") {
                            print_json(&json!({
                                "run": r,
                                "events": run_events_tail(store, &r.id, 200),
                            }))
                        } else {
                            println!(
                                "{} [{}] outcome={}",
                                r.id,
                                r.status.as_str(),
                                r.outcome.clone().unwrap_or_else(|| "-".into())
                            );
                            if let Some(m) = &r.model {
                                println!(
                                    "model: {m} provider: {}",
                                    r.provider.clone().unwrap_or_default()
                                );
                            }
                            if let Some(s) = &r.summary {
                                println!("\n{s}");
                            }
                            if let Some(e) = &r.failure_message {
                                println!("\nerror: {e}");
                            }
                            println!(
                                "\nusage: in {} out {} cached {} · cost {:.2}c billed {:.2}c ({})",
                                r.usage.input_tokens,
                                r.usage.output_tokens,
                                r.usage.cached_tokens,
                                r.cost_cents,
                                r.billed_cents,
                                r.cost_status.clone().unwrap_or_else(|| "unpriced".into())
                            );
                            0
                        }
                    }
                    None => fail(format!("run not found: {id}")),
                },
                Err(e) => fail(e),
            }
        }
        other => fail(format!("unknown run subcommand `{other}`")),
    }
}

fn cmd_budget(store: &CompanyStore, args: &[String]) -> i32 {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        return help();
    }
    let sub = args[0].as_str();
    let p = match parse(
        &args[1..],
        &["--json", "--help", "--soft"],
        &["--limit-cents", "--window"],
    ) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    match sub {
        "show" => match store.load() {
            Ok(st) => {
                let month_now = utc_now_iso();
                let month_prefix = &month_now[..7.min(month_now.len())];
                let spent_month: f64 = st
                    .cost_events
                    .iter()
                    .filter(|e| e.occurred_at.starts_with(month_prefix))
                    .map(|e| e.billed_cents)
                    .sum();
                let v = json!({"budgets": st.budgets, "spent_month_cents": spent_month});
                if p.flag("--json") {
                    print_json(&v)
                } else {
                    for b in &st.budgets {
                        println!(
                            "- {} budget {:.2} cents ({})",
                            b.window,
                            b.limit_cents,
                            if b.hard_stop { "hard stop" } else { "soft" }
                        );
                    }
                    println!("spent this month: {spent_month:.2} cents");
                    0
                }
            }
            Err(e) => fail(e),
        },
        "set" => {
            let Some(limit_raw) = p.val("--limit-cents") else {
                return fail("--limit-cents is required");
            };
            let limit: f64 = match limit_raw.parse() {
                Ok(v) => v,
                Err(_) => return fail("--limit-cents must be a number"),
            };
            let window = p.val("--window").unwrap_or("month").to_string();
            if !["month", "day"].contains(&window.as_str()) {
                return fail("--window must be month or day");
            }
            let hard_stop = !p.flag("--soft");
            match store.with_state(|st| {
                if let Some(b) = st
                    .budgets
                    .iter_mut()
                    .find(|b| b.scope == "company" && b.window == window)
                {
                    b.limit_cents = limit;
                    b.hard_stop = hard_stop;
                    b.active = true;
                } else {
                    st.budgets.push(BudgetPolicy {
                        id: new_id("bgt"),
                        scope: "company".into(),
                        window: window.clone(),
                        limit_cents: limit,
                        hard_stop,
                        active: true,
                    });
                }
                Ok(st.budgets.clone())
            }) {
                Ok(budgets) => {
                    if p.flag("--json") {
                        print_json(&json!({"budgets": budgets}))
                    } else {
                        ui::ok(&format!(
                            "Company {window} budget set to {limit:.2} cents ({})",
                            if hard_stop { "hard stop" } else { "soft" }
                        ));
                        0
                    }
                }
                Err(e) => fail(e),
            }
        }
        other => fail(format!("unknown budget subcommand `{other}`")),
    }
}

fn cli_binding(agent_id: &str, home: &std::path::Path) -> crate::company::tools::AgentBinding {
    crate::company::tools::AgentBinding {
        home: home.to_path_buf(),
        run_id: "cli".to_string(),
        agent_id: agent_id.to_string(),
        task_id: None,
        claims: crate::company::claims::standard_claims(),
    }
}

fn cmd_northstar(store: &CompanyStore, args: &[String]) -> i32 {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        return help();
    }
    let sub = args[0].as_str();
    let p = match parse(
        &args[1..],
        &["--json", "--help"],
        &["--statement", "--body", "--measures"],
    ) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    match sub {
        "set" => {
            let Some(statement) = p.val("--statement") else {
                return fail("--statement is required");
            };
            let measure_keys: Vec<String> = p
                .val("--measures")
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            if measure_keys.is_empty() {
                return fail("--measures k1,k2 is required");
            }
            let body = p.val("--body").unwrap_or("").to_string();
            let res = store.with_state(|st| {
                for key in &measure_keys {
                    if st.measure(key).is_none() {
                        return Err(format!("measure not declared: {key}"));
                    }
                }
                for ns in &mut st.north_stars {
                    ns.active = false;
                }
                let now = utc_now_iso();
                let ns = NorthStar {
                    id: new_id("ns"),
                    statement: statement.to_string(),
                    body,
                    measure_keys: measure_keys.clone(),
                    active: true,
                    created_at: now.clone(),
                    updated_at: now,
                    created_ms: now_ms(),
                };
                st.north_stars.push(ns.clone());
                Ok(ns)
            });
            match res {
                Ok(ns) => {
                    if p.flag("--json") {
                        print_json(&json!(ns))
                    } else {
                        ui::ok(&format!("North star set: {}", ns.statement));
                        0
                    }
                }
                Err(e) => fail(e),
            }
        }
        "show" => match store.load() {
            Ok(st) => {
                if let Some(ns) = st.active_north_star() {
                    if p.flag("--json") {
                        print_json(&json!({"northStar": ns, "measures": st.measures}))
                    } else {
                        println!(
                            "{}\n{}\nmeasures: {}",
                            ns.statement,
                            ns.body,
                            ns.measure_keys.join(", ")
                        );
                        0
                    }
                } else if p.flag("--json") {
                    print_json(&json!({"northStar": null, "measures": st.measures}))
                } else {
                    println!(
                        "No north star set. Declare measures, then `uh company northstar set ...`."
                    );
                    0
                }
            }
            Err(e) => fail(e),
        },
        other => fail(format!("unknown northstar subcommand `{other}`")),
    }
}

fn cmd_routine(store: &CompanyStore, args: &[String]) -> i32 {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        return help();
    }
    let sub = args[0].as_str();
    let p = match parse(
        &args[1..],
        &["--json", "--help"],
        &[
            "--name",
            "--instructions",
            "--assign",
            "--every-minutes",
            "--interval-seconds",
            "--cron",
            "--timezone",
            "--task-title",
            "--reason",
        ],
    ) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    match sub {
        "list" => match store.load() {
            Ok(st) => {
                if p.flag("--json") {
                    print_json(&json!({"items": st.routines, "runs": st.routine_runs}))
                } else {
                    if st.routines.is_empty() {
                        println!("No routines.");
                    }
                    for r in &st.routines {
                        let trigger = if r.trigger_kind == "cron" {
                            format!("cron {} ({})", r.cron, r.timezone)
                        } else {
                            format!("every {}s", r.interval_seconds)
                        };
                        println!(
                            "- {} [{}] {} · agent {} · {} · enabled={} · nextRunMs={}",
                            r.id,
                            r.name,
                            r.instructions.lines().next().unwrap_or(""),
                            r.agent_id,
                            trigger,
                            r.enabled,
                            r.next_run_ms
                        );
                    }
                    0
                }
            }
            Err(e) => fail(e),
        },
        "create" => {
            let Some(name) = p.val("--name") else {
                return fail("--name is required");
            };
            let instructions = p
                .val("--instructions")
                .map(str::to_string)
                .or_else(|| (!p.pos.is_empty()).then(|| p.pos.join(" ")))
                .unwrap_or_default();
            if instructions.trim().is_empty() {
                return fail("--instructions is required");
            }
            let Some(assign) = p.val("--assign") else {
                return fail("--assign AGENT is required");
            };
            let mut args_val = serde_json::Map::new();
            args_val.insert("name".into(), json!(name));
            args_val.insert("instructions".into(), json!(instructions));
            args_val.insert("assignTo".into(), json!(assign));
            if let Some(v) = p.val("--reason") {
                args_val.insert("reason".into(), json!(v));
            }
            if let Some(v) = p.val("--task-title") {
                args_val.insert("taskTitle".into(), json!(v));
            }
            if let Some(cron) = p.val("--cron") {
                args_val.insert(
                    "schedule".into(),
                    json!({"cron": cron, "timezone": p.val("--timezone").unwrap_or("UTC")}),
                );
            } else if let Some(mins) = p.val("--every-minutes") {
                args_val.insert(
                    "everyMinutes".into(),
                    json!(mins.parse::<u64>().unwrap_or(0)),
                );
            } else if let Some(secs) = p.val("--interval-seconds") {
                args_val.insert(
                    "intervalSeconds".into(),
                    json!(secs.parse::<u64>().unwrap_or(0)),
                );
            } else {
                return fail("give --every-minutes N, --interval-seconds N or --cron \"...\"");
            }
            let res = store.with_state(|st| {
                let binding = cli_binding("cli", &store.home);
                crate::company::tools::dispatch(
                    st,
                    &binding,
                    "create_routine",
                    &Value::Object(args_val),
                )
            });
            match res {
                Ok(v) => {
                    if p.flag("--json") {
                        print_json(&v)
                    } else {
                        ui::ok(&format!(
                            "Created routine {} ({})",
                            v["id"].as_str().unwrap_or(""),
                            v["name"].as_str().unwrap_or("")
                        ));
                        0
                    }
                }
                Err(e) => fail(e),
            }
        }
        "delete" => {
            let Some(rid) = p.pos.first() else {
                return fail("usage: uh company routine delete <routineId>");
            };
            let args_val = json!({"routineId": rid});
            let res = store.with_state(|st| {
                let binding = cli_binding("cli", &store.home);
                crate::company::tools::dispatch(st, &binding, "delete_routine", &args_val)
            });
            match res {
                Ok(v) => {
                    if p.flag("--json") {
                        print_json(&v)
                    } else {
                        ui::ok(&format!("Deleted routine {rid}"));
                        0
                    }
                }
                Err(e) => fail(e),
            }
        }
        other => fail(format!("unknown routine subcommand `{other}`")),
    }
}

fn cmd_measure(store: &CompanyStore, args: &[String]) -> i32 {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        return help();
    }
    let sub = args[0].as_str();
    let p = match parse(
        &args[1..],
        &["--json", "--help"],
        &["--key", "--name", "--unit", "--better", "--description"],
    ) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    match sub {
        "list" => match store.load() {
            Ok(st) => {
                if p.flag("--json") {
                    print_json(&json!({"items": st.measures, "readings": st.readings}))
                } else {
                    if st.measures.is_empty() {
                        println!("No measures declared.");
                    }
                    for m in &st.measures {
                        println!(
                            "- {} ({}) · {} · better {} · {} reading(s)",
                            m.key,
                            m.name,
                            m.unit,
                            m.better,
                            st.readings
                                .iter()
                                .filter(|r| r.measure_key == m.key)
                                .count()
                        );
                    }
                    0
                }
            }
            Err(e) => fail(e),
        },
        "declare" => {
            let Some(key) = p.val("--key") else {
                return fail("--key is required");
            };
            let Some(name) = p.val("--name") else {
                return fail("--name is required");
            };
            let mut args_val = serde_json::Map::new();
            args_val.insert("key".into(), json!(key));
            args_val.insert("name".into(), json!(name));
            if let Some(v) = p.val("--unit") {
                args_val.insert("unit".into(), json!(v));
            }
            if let Some(v) = p.val("--better") {
                args_val.insert("better".into(), json!(v));
            }
            if let Some(v) = p.val("--description") {
                args_val.insert("description".into(), json!(v));
            }
            let res = store.with_state(|st| {
                let binding = cli_binding("cli", &store.home);
                crate::company::tools::dispatch(
                    st,
                    &binding,
                    "declare_measure",
                    &Value::Object(args_val),
                )
            });
            match res {
                Ok(v) => {
                    if p.flag("--json") {
                        print_json(&v)
                    } else {
                        ui::ok(&format!(
                            "Declared measure {} ({})",
                            v["key"].as_str().unwrap_or(""),
                            v["name"].as_str().unwrap_or("")
                        ));
                        0
                    }
                }
                Err(e) => fail(e),
            }
        }
        other => fail(format!("unknown measure subcommand `{other}`")),
    }
}

fn cmd_goal(store: &CompanyStore, args: &[String]) -> i32 {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        return help();
    }
    let sub = args[0].as_str();
    let p = match parse(&args[1..], &["--json", "--help"], &["--status"]) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    match sub {
        "list" => match store.load() {
            Ok(st) => {
                if p.flag("--json") {
                    print_json(&json!({"items": st.goals}))
                } else {
                    if st.goals.is_empty() {
                        println!("No goals.");
                    }
                    for g in &st.goals {
                        println!(
                            "- {} [{}] {} → {} by {} · status {}",
                            g.id,
                            g.measure_key,
                            g.start_value
                                .map(|v| v.to_string())
                                .unwrap_or_else(|| "?".into()),
                            g.target,
                            g.end_on,
                            g.status
                        );
                    }
                    0
                }
            }
            Err(e) => fail(e),
        },
        other => fail(format!("unknown goal subcommand `{other}`")),
    }
}

fn cmd_experiment(store: &CompanyStore, args: &[String]) -> i32 {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        return help();
    }
    let sub = args[0].as_str();
    let p = match parse(&args[1..], &["--json", "--help"], &[]) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    match sub {
        "list" => match store.load() {
            Ok(st) => {
                if p.flag("--json") {
                    print_json(&json!({"items": st.experiments}))
                } else {
                    if st.experiments.is_empty() {
                        println!("No experiments.");
                    }
                    for e in &st.experiments {
                        println!(
                            "- {} [{}] {} · measure {} · values {:?} · reviewOn {}",
                            e.id, e.status, e.question, e.measure_key, e.values, e.review_on
                        );
                    }
                    0
                }
            }
            Err(e) => fail(e),
        },
        other => fail(format!("unknown experiment subcommand `{other}`")),
    }
}

fn cmd_mcp(store: &CompanyStore, args: &[String]) -> i32 {
    let p = match parse(args, &["--help"], &["--run", "--key"]) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh company mcp --run <runId> [--key KEY]\n\nServe the company tools for one run over MCP stdio. The key must match the sha256 stored on the run; env UH_COMPANY_API_KEY or FLYWHEEL_API_KEY also works."
        );
        return 0;
    }
    let Some(run) = p.val("--run") else {
        return fail("--run <runId> is required");
    };
    run_mcp_stdio(store, run, p.val("--key"))
}

fn cmd_serve(store: &CompanyStore, args: &[String]) -> i32 {
    let p = match parse(args, &["--help"], &["--port", "--token"]) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh company serve [--port 7790] [--token TOKEN]\n\nRead-only loopback dashboard + JSON API (`/api/company`). Token comes from --token, env UH_COMPANY_TOKEN, or a generated <home>/dashboard.token (0600)."
        );
        return 0;
    }
    let port: u16 = match p.val("--port").map(|v| v.parse()) {
        Some(Ok(v)) => v,
        Some(Err(_)) => return fail("--port must be a number"),
        None => 7790,
    };
    let token = match p.val("--token").map(str::to_string).or_else(|| {
        std::env::var("UH_COMPANY_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty())
    }) {
        Some(t) => t,
        None => {
            let path = store.home.join("dashboard.token");
            if let Ok(t) = fs::read_to_string(&path) {
                t.trim().to_string()
            } else {
                let t = crate::company::ids::token("uh_ct_");
                if let Err(e) = store.write_private(&path, &format!("{t}\n")) {
                    return fail(e);
                }
                t
            }
        }
    };
    let listener = match TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => l,
        Err(e) => return fail(format!("bind 127.0.0.1:{port}: {e}")),
    };
    ui::ok(&format!(
        "Company dashboard on http://127.0.0.1:{port}/?token={token} (Ctrl-C to stop)"
    ));
    for stream in listener.incoming() {
        let Ok(mut s) = stream else { continue };
        let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(3)));
        let mut buf = [0u8; 8192];
        let n = s.read(&mut buf).unwrap_or(0);
        if n == 0 {
            continue;
        }
        let req = String::from_utf8_lossy(&buf[..n]);
        let first = req.lines().next().unwrap_or("");
        let mut parts = first.split_whitespace();
        let _method = parts.next().unwrap_or("");
        let target = parts.next().unwrap_or("/");
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let supplied = query
            .split('&')
            .filter_map(|kv| kv.split_once('='))
            .find(|(k, _)| *k == "token")
            .map(|(_, v)| v.to_string())
            .or_else(|| {
                req.lines().find_map(|l| {
                    l.split_once(':').and_then(|(k, v)| {
                        (k.trim().eq_ignore_ascii_case("x-uh-company-token"))
                            .then(|| v.trim().to_string())
                    })
                })
            });
        let (status, ctype, body) = if supplied.as_deref() != Some(token.as_str()) {
            (
                "401 Unauthorized",
                "text/plain",
                "token required\n".to_string(),
            )
        } else if path == "/api/company" {
            match store.summary() {
                Ok(mut v) => {
                    if let Ok(st) = store.load() {
                        v["agents"] = st
                            .agents
                            .iter()
                            .map(crate::company::tools::redact_agent_value)
                            .collect();
                        v["tasks"] = serde_json::to_value(&st.tasks).unwrap_or(Value::Null);
                        v["runs"] = serde_json::to_value(&st.runs).unwrap_or(Value::Null);
                        v["inbox"] = serde_json::to_value(&st.inbox).unwrap_or(Value::Null);
                    }
                    (
                        "200 OK",
                        "application/json",
                        serde_json::to_string_pretty(&v).unwrap_or_default(),
                    )
                }
                Err(e) => ("500 Internal Server Error", "text/plain", e),
            }
        } else if path == "/" {
            let body = match store.summary() {
                Ok(v) => format!(
                    "<!doctype html><meta charset=utf-8><title>UH Company</title>\
<body style=\"font-family:system-ui;max-width:900px;margin:2rem auto;padding:0 1rem\">\
<h1>{} <small>({})</small></h1>\
<p>{} agent(s) · {} open task(s) · {} run(s) · {} pending inbox · billed {:.2} cents</p>\
<p><a href=\"/api/company?token={}\">/api/company</a> (JSON, read-only M0)</p>\
<pre>{}</pre></body>",
                    v["company"]["name"].as_str().unwrap_or("Company"),
                    v["company"]["task_key"].as_str().unwrap_or(""),
                    v["counts"]["agents"],
                    v["counts"]["open_tasks"],
                    v["counts"]["runs"],
                    v["counts"]["pending_inbox"],
                    v["cost"]["billed_cents"].as_f64().unwrap_or(0.0),
                    token,
                    serde_json::to_string_pretty(&v).unwrap_or_default()
                ),
                Err(e) => format!("<pre>error: {e}</pre>"),
            };
            ("200 OK", "text/html; charset=utf-8", body)
        } else {
            ("404 Not Found", "text/plain", "not found\n".to_string())
        };
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{body}",
            body.len()
        );
        let _ = s.write_all(resp.as_bytes());
        let _ = s.flush();
    }
    0
}
