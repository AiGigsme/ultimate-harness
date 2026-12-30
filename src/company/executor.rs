//! Scheduler tick + `uh_local` run executor for `uh company` (M0).
//!
//! Wakes are admitted by the pure `admission::decide_admission`, claimed under
//! the company state lock, and run through UH's own `AgentSession` loop with
//! only the claim-filtered `flywheel_*` company tools enabled. This is the
//! standalone path: it needs no Claude Code or Codex CLI.

use crate::agent::{AgentOptions, AgentSession};
use crate::company::admission::{
    AdmissionAgent, AdmissionDecision, AdmissionSnapshot, AdmissionTask, AdmissionWake,
    BudgetRefusal, PERSON_WAKES, decide_admission,
};
use crate::company::harness::{AdapterInput, run_adapter};
use crate::company::model::{
    Agent, AgentStatus, CompanyState, CostEvent, Run, RunStatus, RunUsage, TaskStatus, Wake,
    WakeStatus,
};
use crate::company::prompt::{build_run_prompt, system_prompt};
use crate::company::store::CompanyStore;
use crate::company::tools::AgentBinding;
use crate::config::{Config, ModelPrice};
use crate::tools::ApprovalMode;
use crate::util::{FileLock, sha256_hex, today_utc, utc_now_iso};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, Default)]
pub struct TickFilter {
    pub agent_id: Option<String>,
    pub task_id: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct TickReport {
    pub processed_wakes: usize,
    pub started_runs: Vec<String>,
    pub refused: Vec<Value>,
    pub dropped: Vec<Value>,
    pub runs: Vec<Run>,
    pub notes: Vec<String>,
}

pub fn company_harness_configured(agent: &Agent) -> bool {
    crate::company::harness::is_configured(agent)
}

/// Consecutive failed runs retried automatically before a routine task is abandoned.
const MAX_RUN_RETRIES: usize = 3;
/// Conservative fallback price used only for budget accounting when a model has
/// no user price table entry: $1/M input tokens, $4/M output tokens.
const UNPRICED_INPUT_CENTS_PER_MILLION: f64 = 100.0;
const UNPRICED_OUTPUT_CENTS_PER_MILLION: f64 = 400.0;

fn merge_price_config(prices: &mut HashMap<String, ModelPrice>, path: &std::path::Path) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(cfg) = serde_json::from_str::<Config>(&text) else {
        return;
    };
    for (model, price) in cfg.prices {
        prices.insert(model, price);
    }
}

/// User-level prices from `<harness_home>/config.json`, plus trusted project
/// `.harness/config.json` prices from the launch directory (project overrides).
pub fn company_price_table() -> HashMap<String, ModelPrice> {
    let mut prices = HashMap::new();
    merge_price_config(
        &mut prices,
        &crate::util::harness_home().join("config.json"),
    );
    if let Ok(cwd) = std::env::current_dir() {
        let root = crate::util::canonical_dir(&cwd).unwrap_or(cwd);
        if crate::config::is_trusted(&root) {
            merge_price_config(&mut prices, &root.join(".harness").join("config.json"));
        }
    }
    prices
}

fn priced_cost_cents(
    prices: &HashMap<String, ModelPrice>,
    model: Option<&str>,
    usage: &RunUsage,
) -> Option<f64> {
    let price = prices.get(model?)?;
    let dollars = usage.input_tokens as f64 * price.input_per_million / 1_000_000.0
        + usage.output_tokens as f64 * price.output_per_million / 1_000_000.0;
    let cents = dollars * 100.0;
    (cents.is_finite() && cents >= 0.0).then_some(cents)
}

fn estimated_unpriced_cost_cents(usage: &RunUsage) -> Option<f64> {
    if usage.input_tokens == 0 && usage.output_tokens == 0 {
        return None;
    }
    let cents = (usage.input_tokens as f64 * UNPRICED_INPUT_CENTS_PER_MILLION
        + usage.output_tokens as f64 * UNPRICED_OUTPUT_CENTS_PER_MILLION)
        / 1_000_000.0;
    (cents.is_finite() && cents > 0.0).then_some(cents)
}

/// Billed cents for budget accounting, including legacy unpriced events that
/// still carry token usage.
fn event_billed_cents(e: &CostEvent) -> f64 {
    if e.billed_cents > 0.0 {
        return e.billed_cents;
    }
    if e.status == "unpriced" || e.status == "estimated" {
        let usage = RunUsage {
            input_tokens: e.input_tokens,
            output_tokens: e.output_tokens,
            ..Default::default()
        };
        return estimated_unpriced_cost_cents(&usage).unwrap_or(0.0);
    }
    e.billed_cents
}

fn budget_refusal(state: &CompanyState, now_iso: &str) -> Option<BudgetRefusal> {
    let today = &now_iso[..10.min(now_iso.len())];
    let month = &now_iso[..7.min(now_iso.len())];
    for b in state.budgets.iter().filter(|b| b.active) {
        if b.scope != "company" {
            continue;
        }
        let spent: f64 = state
            .cost_events
            .iter()
            .filter(|e| match b.window.as_str() {
                "day" => e.occurred_at.starts_with(today),
                _ => e.occurred_at.starts_with(month),
            })
            .map(event_billed_cents)
            .sum();
        if spent >= b.limit_cents {
            let code = if b.hard_stop {
                "budget_hard_stop"
            } else {
                "budget_would_exceed"
            };
            return Some(BudgetRefusal {
                code: code.to_string(),
                message: format!(
                    "company {} budget reached ({:.2}/{:.2} cents)",
                    b.window, spent, b.limit_cents
                ),
            });
        }
    }
    None
}

fn build_snapshot(
    store: &CompanyStore,
    state: &CompanyState,
    wake: &Wake,
    now_ms: u64,
) -> Option<AdmissionSnapshot> {
    let agent = state.agent(&wake.agent_id)?.clone();
    let task = wake.task_id.as_deref().and_then(|id| state.task(id));
    let admission_task = task.map(|t| AdmissionTask {
        id: t.id.clone(),
        identifier: t.identifier.clone(),
        status: t.status,
        assignee: t.assignee.clone(),
        open_blockers: t
            .blocked_by_task_ids
            .iter()
            .filter_map(|id| state.task(id))
            .filter(|b| b.status.is_open())
            .count(),
        open_children: state
            .tasks
            .iter()
            .filter(|c| c.parent_task_id.as_deref() == Some(t.id.as_str()) && c.status.is_open())
            .count(),
        checkout_agent: t.checkout.as_ref().map(|c| c.agent_id.clone()),
        running_run_id: state
            .runs
            .iter()
            .find(|r| {
                r.task_id.as_deref() == Some(t.id.as_str())
                    // A cancelled run may still be winding down.
                    && (r.status.is_active()
                        || (r.status == RunStatus::Cancelled && store.run_has_live_owner(&r.id)))
            })
            .map(|r| r.id.clone()),
        waits_for_stage: false,
        capacity_wait: false,
    });
    let now_iso = utc_now_iso();
    let today = today_utc();
    let today = today.get(..10).unwrap_or(today.as_str());
    let running_runs = state
        .runs
        .iter()
        .filter(|r| r.agent_id == wake.agent_id && r.status.is_active())
        .count();
    let runs_today = state
        .runs
        .iter()
        .filter(|r| r.agent_id == wake.agent_id && r.created_at.starts_with(today))
        .count();
    let cost_today_cents: f64 = state
        .cost_events
        .iter()
        .filter(|e| e.agent_id.as_deref() == Some(wake.agent_id.as_str()))
        .filter(|e| e.occurred_at.starts_with(today))
        .map(event_billed_cents)
        .sum();
    let mut no_progress_streak = 0usize;
    let mut last_run_finished_ms = None;
    for r in state
        .runs
        .iter()
        .rev()
        .filter(|r| r.agent_id == wake.agent_id && r.task_id == wake.task_id)
    {
        if last_run_finished_ms.is_none() {
            last_run_finished_ms = r.finished_ms;
        }
        if r.status.is_active() {
            continue;
        }
        if r.outcome.as_deref() == Some("no_progress") {
            no_progress_streak += 1;
        } else {
            break;
        }
    }
    let actionable_tasks = state
        .tasks
        .iter()
        .filter(|t| {
            t.status.is_actionable() && t.assignee.as_ref().is_some_and(|a| a.id == wake.agent_id)
        })
        .count();
    Some(AdmissionSnapshot {
        instance_draining: false,
        agent: AdmissionAgent {
            id: agent.id.clone(),
            name: agent.name.clone(),
            status: agent.status,
            pause_reason: agent.pause_reason.clone(),
            last_error: agent.last_error.clone(),
            heartbeat: agent.heartbeat.clone(),
        },
        harness_configured: company_harness_configured(&agent),
        wake: AdmissionWake {
            reason: wake.reason.clone(),
            task_id: wake.task_id.clone(),
            answered_after_done: false,
        },
        running_runs,
        runs_today,
        cost_today_cents,
        budget: budget_refusal(state, &now_iso),
        task: admission_task,
        actionable_tasks,
        no_progress_streak,
        last_run_finished_ms,
        now_ms,
    })
}

fn promote_scheduled_tasks(state: &mut CompanyState, now_ms: u64) {
    let due: Vec<(String, Option<String>)> = state
        .tasks
        .iter()
        .filter(|t| {
            t.status == TaskStatus::Scheduled && t.starts_at_ms.is_some_and(|ms| ms <= now_ms)
        })
        .map(|t| (t.id.clone(), t.assignee.clone().map(|a| a.id)))
        .collect();
    for (task_id, assignee) in due {
        if let Some(t) = state.task_mut(&task_id) {
            t.status = TaskStatus::Todo;
            t.updated_at = utc_now_iso();
            t.updated_ms = now_ms;
        }
        if let Some(aid) = assignee {
            let _ = crate::company::wakes::enqueue_wake(
                state,
                &aid,
                Some(&task_id),
                "scheduled_start",
                Some(&task_id),
            );
        }
    }
}

fn enqueue_due_timers(state: &mut CompanyState, now_ms: u64) {
    let agents: Vec<Agent> = state
        .agents
        .iter()
        .filter(|a| {
            a.status == AgentStatus::Active && a.heartbeat.enabled && a.heartbeat.interval_sec > 0
        })
        .cloned()
        .collect();
    for agent in agents {
        let interval_ms = agent.heartbeat.interval_sec.saturating_mul(1000);
        let last = state
            .wakes
            .iter()
            .filter(|w| w.agent_id == agent.id && w.reason == "timer")
            .map(|w| w.created_ms)
            .max()
            .unwrap_or(0);
        if now_ms < last.saturating_add(interval_ms) {
            continue;
        }
        let actionable = state
            .tasks
            .iter()
            .filter(|t| {
                t.status.is_actionable() && t.assignee.as_ref().is_some_and(|a| a.id == agent.id)
            })
            .count();
        if actionable == 0 && agent.heartbeat.skip_timer_when_no_actionable_work {
            continue;
        }
        let bucket = now_ms / interval_ms.max(1);
        let cause = format!("timer:{bucket}");
        let _ = crate::company::wakes::enqueue_wake(state, &agent.id, None, "timer", Some(&cause));
    }
}

fn enqueue_due_experiment_reviews(state: &mut CompanyState, now_ms: u64) -> Result<usize, String> {
    let today = utc_now_iso();
    let today = today.get(..10).unwrap_or(&today).to_string();
    let due: Vec<crate::company::model::Experiment> = state
        .experiments
        .iter()
        .filter(|e| e.status == "running" && e.review_on.as_str() <= today.as_str())
        .filter(|e| match &e.review_task_id {
            None => true,
            Some(tid) => state.task(tid).is_none_or(|t| !t.status.is_open()),
        })
        .cloned()
        .collect();
    let count = due.len();
    for exp in due {
        let owner_exists = state.agent(&exp.owner_agent_id).is_some();
        let assignee =
            owner_exists.then(|| crate::company::model::Actor::agent(&exp.owner_agent_id));
        let actor = if owner_exists {
            crate::company::model::Actor::agent(&exp.owner_agent_id)
        } else {
            crate::company::model::Actor::user("system")
        };
        let title = format!("Decide the test: {}", exp.question);
        let v0 = exp.values.first().map(String::as_str).unwrap_or("");
        let v1 = exp.values.get(1).map(String::as_str).unwrap_or("");
        let desc = format!(
            "Experiment {}\nMeasure: {}\nChoice field: {} — values: {} vs {}\nExpected: {}\nReview day: {}\nCheck the readings with flywheel_list_experiments, then call flywheel_decide_experiment with kept (and the winning value), dropped, or extended (with a new reviewOn).",
            exp.id, exp.measure_key, exp.choice_field, v0, v1, exp.expected, exp.review_on
        );
        let (task, _wake) = crate::company::tools::create_task_as(
            state,
            actor,
            None,
            &title,
            &desc,
            assignee,
            None,
            1,
            Vec::new(),
            None,
            None,
            Vec::new(),
        )?;
        if let Some(t) = state.task_mut(&task.id) {
            t.updated_at = utc_now_iso();
            t.updated_ms = now_ms;
        }
        if let Some(e) = state.experiments.iter_mut().find(|e| e.id == exp.id) {
            e.review_task_id = Some(task.id.clone());
            e.updated_at = utc_now_iso();
        }
    }
    Ok(count)
}

/// An active run whose executing process is gone.
struct InterruptedRun {
    idx: usize,
    run_id: String,
    agent_id: String,
    task_id: Option<String>,
    wake_id: Option<String>,
    prev_status: RunStatus,
}

/// Crashes in a row on one task before it is no longer retried automatically.
const MAX_CRASH_RETRIES: usize = 3;

/// Mark active runs left behind by a crash as failed, release their wakes and
/// task checkouts, and queue retry wakes for open tasks. Runs whose owner is
/// alive (`has_live_owner`) are left alone: another scheduler is on them.
pub fn recover_interrupted_runs(
    state: &mut CompanyState,
    now_ms: u64,
    has_live_owner: impl Fn(&str) -> bool,
) -> Vec<String> {
    let now = utc_now_iso();
    let active: Vec<InterruptedRun> = state
        .runs
        .iter()
        .enumerate()
        .filter(|(_, r)| r.status.is_active() && !has_live_owner(&r.id))
        .map(|(i, r)| InterruptedRun {
            idx: i,
            run_id: r.id.clone(),
            agent_id: r.agent_id.clone(),
            task_id: r.task_id.clone(),
            wake_id: r.wake_id.clone(),
            prev_status: r.status,
        })
        .collect();
    let mut notes = Vec::new();
    for run in &active {
        let InterruptedRun {
            idx,
            run_id,
            agent_id,
            task_id,
            wake_id,
            prev_status,
        } = run;
        {
            let run = &mut state.runs[*idx];
            run.status = RunStatus::Failed;
            run.outcome = Some("failed".to_string());
            run.failure_code = Some("interrupted".to_string());
            run.failure_message = Some(format!(
                "run was interrupted while {} before completion (recovered by scheduler)",
                prev_status.as_str()
            ));
            run.finished_at = Some(now.clone());
            run.finished_ms = Some(now_ms);
        }
        if let Some(wid) = wake_id {
            if let Some(w) = state.wakes.iter_mut().find(|w| w.id == *wid) {
                if w.status == WakeStatus::Claimed {
                    w.status = WakeStatus::Done;
                    w.note = Some("run interrupted; recovered by scheduler".to_string());
                    w.updated_at = now.clone();
                }
            }
        }
        if let Some(tid) = task_id {
            if let Some(task) = state.task_mut(tid) {
                if task
                    .checkout
                    .as_ref()
                    .is_some_and(|c| c.agent_id == *agent_id)
                {
                    task.checkout = None;
                    task.updated_at = now.clone();
                }
            }
        }
        notes.push(format!(
            "recovered interrupted run {run_id} (agent {agent_id}, was {})",
            prev_status.as_str()
        ));
    }
    for run in &active {
        crate::company::wakes::drain_deferred_wakes(state, &run.agent_id, run.task_id.as_deref());
        if let Some(tid) = &run.task_id {
            if state.task(tid).is_some_and(|t| t.status.is_open()) {
                let crashes = state
                    .runs
                    .iter()
                    .rev()
                    .filter(|r| r.task_id.as_deref() == Some(tid) && !r.status.is_active())
                    .take_while(|r| r.failure_code.as_deref() == Some("interrupted"))
                    .count();
                if crashes > MAX_CRASH_RETRIES {
                    stop_crashing_task(state, tid, crashes, now_ms);
                    notes.push(format!(
                        "task {tid} crashed UH {crashes} times in a row; not retrying"
                    ));
                    continue;
                }
                let cause = format!("recovered-{}", run.run_id);
                let enq = crate::company::wakes::enqueue_wake(
                    state,
                    &run.agent_id,
                    Some(tid),
                    "retry",
                    Some(&cause),
                );
                if enq.status == "pending" {
                    notes.push(format!("queued retry wake for task {tid}"));
                }
            }
        }
    }
    notes
}

/// Take a task that keeps crashing the scheduler out of rotation: a routine
/// task is cancelled (the next occurrence starts fresh), any other is blocked
/// for a person to look at.
fn stop_crashing_task(state: &mut CompanyState, task_id: &str, crashes: usize, now_ms: u64) {
    for w in state.wakes.iter_mut().filter(|w| {
        w.task_id.as_deref() == Some(task_id)
            && matches!(w.status, WakeStatus::Pending | WakeStatus::Deferred)
    }) {
        w.status = WakeStatus::Dropped;
        w.note = Some("task keeps crashing".to_string());
    }
    let why = format!(
        "UH stopped unexpectedly {crashes} times in a row while running this task; automatic retries are off."
    );
    if let Some(t) = state.task_mut(task_id) {
        if t.routine_id.is_some() {
            t.status = TaskStatus::Cancelled;
            t.resolution = Some(why);
        } else {
            t.status = TaskStatus::Blocked;
            t.blocked_reason = Some(format!("{why} Use `uh company run wake` to try again."));
        }
        t.updated_at = utc_now_iso();
        t.updated_ms = now_ms;
    }
}

/// Operator cancellation of an active run: marks it cancelled, releases the
/// claimed wake and task checkout, and optionally queues a retry wake. The
/// worker sees the cancel marker and stops; a retry waits until it has.
pub fn cancel_run(
    store: &CompanyStore,
    run_id: &str,
    reason: &str,
    retry: bool,
) -> Result<Run, String> {
    let now = utc_now_iso();
    let now_ms = crate::company::ids::now_ms();
    store.with_state(|st| {
        let idx = st
            .runs
            .iter()
            .position(|r| r.id == run_id)
            .ok_or_else(|| format!("run not found: {run_id}"))?;
        if !st.runs[idx].status.is_active() {
            return Err(format!(
                "run {run_id} is {} and cannot be cancelled",
                st.runs[idx].status.as_str()
            ));
        }
        let agent_id = st.runs[idx].agent_id.clone();
        let task_id = st.runs[idx].task_id.clone();
        let wake_id = st.runs[idx].wake_id.clone();
        store.write_private(&store.cancel_marker(run_id), reason)?;
        {
            let run = &mut st.runs[idx];
            run.status = RunStatus::Cancelled;
            run.outcome = Some("cancelled".to_string());
            run.failure_code = Some("cancelled".to_string());
            run.failure_message = Some(if reason.trim().is_empty() {
                "cancelled by operator".to_string()
            } else {
                reason.trim().to_string()
            });
            run.finished_at = Some(now.clone());
            run.finished_ms = Some(now_ms);
        }
        if let Some(wid) = &wake_id {
            if let Some(w) = st.wakes.iter_mut().find(|w| w.id == *wid) {
                if w.status == WakeStatus::Claimed {
                    w.status = WakeStatus::Done;
                    w.note = Some("run cancelled by operator".to_string());
                    w.updated_at = now.clone();
                }
            }
        }
        if let Some(tid) = &task_id {
            if let Some(task) = st.task_mut(tid) {
                if task
                    .checkout
                    .as_ref()
                    .is_some_and(|c| c.agent_id == agent_id)
                {
                    task.checkout = None;
                    task.updated_at = now.clone();
                }
            }
        }
        crate::company::wakes::drain_deferred_wakes(st, &agent_id, task_id.as_deref());
        if retry {
            if let Some(tid) = &task_id {
                if st.task(tid).is_some_and(|t| t.status.is_open()) {
                    let cause = format!("cancelled-{run_id}");
                    let _ = crate::company::wakes::enqueue_wake(
                        st,
                        &agent_id,
                        Some(tid),
                        "retry",
                        Some(&cause),
                    );
                }
            }
        }
        Ok(st.runs[idx].clone())
    })
}

/// Run one scheduler tick: promote scheduled work, fire due timers, claim and
/// run due pending wakes (optionally filtered to one agent/task).
pub fn tick_once(store: &CompanyStore, filter: Option<TickFilter>) -> Result<TickReport, String> {
    let now_ms = crate::company::ids::now_ms();
    let recovered_notes = store.with_state(|st| {
        let notes = recover_interrupted_runs(st, now_ms, |id| store.run_has_live_owner(id));
        promote_scheduled_tasks(st, now_ms);
        enqueue_due_timers(st, now_ms);
        crate::company::routine::enqueue_due_routines(st, now_ms)?;
        enqueue_due_experiment_reviews(st, now_ms)?;
        Ok(notes)
    })?;
    let state = store.load()?;
    let mut queue: Vec<Wake> = state
        .wakes
        .iter()
        .filter(|w| w.status == WakeStatus::Pending)
        .filter(|w| w.not_before_ms.is_none_or(|t| t <= now_ms))
        .filter(|w| {
            filter.as_ref().is_none_or(|f| {
                f.agent_id.as_deref().is_none_or(|a| w.agent_id == a)
                    && f.task_id
                        .as_ref()
                        .is_none_or(|t| w.task_id.as_deref() == Some(t.as_str()))
            })
        })
        .cloned()
        .collect();
    queue.sort_by_key(|w| w.created_ms);
    let mut report = TickReport {
        notes: recovered_notes,
        ..Default::default()
    };
    let mut seen: HashSet<String> = HashSet::new();
    for wake in queue {
        if !seen.insert(wake.id.clone()) {
            continue;
        }
        let now_ms = crate::company::ids::now_ms();
        let state = store.load()?;
        let Some(current) = state.wakes.iter().find(|w| w.id == wake.id) else {
            continue;
        };
        if current.status != WakeStatus::Pending {
            continue;
        }
        let Some(snapshot) = build_snapshot(store, &state, current, now_ms) else {
            continue;
        };
        match decide_admission(&snapshot) {
            AdmissionDecision::Admit => {
                // `_owner` marks the run as live until this process is done with it.
                let Some((run_id, key, _owner)) = claim_wake(store, &wake.id)? else {
                    continue; // another scheduler got there first
                };
                let _ = store.write_private(&store.run_dir(&run_id).join("key"), &key);
                report.started_runs.push(run_id.clone());
                match execute_run(store, &run_id) {
                    Ok(run) => {
                        report.processed_wakes += 1;
                        report.runs.push(run);
                    }
                    Err(e) => {
                        report.processed_wakes += 1;
                        report.notes.push(format!("run {run_id} failed: {e}"));
                    }
                }
            }
            AdmissionDecision::Refuse {
                code,
                message,
                keep,
                set_status_blocked,
                not_before_ms,
            } => {
                report.processed_wakes += 1;
                let status = if keep {
                    WakeStatus::Pending
                } else {
                    WakeStatus::Refused
                };
                store.with_state(|st| {
                    if let Some(w) = st.wakes.iter_mut().find(|w| w.id == wake.id) {
                        w.status = status;
                        w.note = Some(format!("{code}: {message}"));
                        w.not_before_ms = not_before_ms;
                        w.updated_at = utc_now_iso();
                    }
                    if set_status_blocked {
                        if let Some(task_id) = &wake.task_id {
                            if let Some(t) = st.task_mut(task_id) {
                                if t.status.is_open() {
                                    t.status = TaskStatus::Blocked;
                                    t.updated_at = utc_now_iso();
                                    t.updated_ms = now_ms;
                                }
                            }
                        }
                    }
                    Ok(())
                })?;
                report.refused.push(json!({
                    "wakeId": wake.id,
                    "code": code,
                    "message": message,
                    "keep": keep,
                }));
            }
            AdmissionDecision::Drop { why } => {
                report.processed_wakes += 1;
                store.with_state(|st| {
                    if let Some(w) = st.wakes.iter_mut().find(|w| w.id == wake.id) {
                        w.status = WakeStatus::Dropped;
                        w.note = Some(why.clone());
                        w.updated_at = utc_now_iso();
                    }
                    Ok(())
                })?;
                report.dropped.push(json!({"wakeId": wake.id, "why": why}));
            }
        }
    }
    Ok(report)
}

/// Claim a pending wake and create its run. `None` when a concurrent scheduler
/// claimed it, or started a run that makes this one inadmissible.
fn claim_wake(
    store: &CompanyStore,
    wake_id: &str,
) -> Result<Option<(String, String, FileLock)>, String> {
    let run_id = crate::company::ids::new_id("run");
    let key = crate::company::ids::token("uh_ak_");
    let key_hash = sha256_hex(key.as_bytes());
    let owner = store.own_run(&run_id)?;
    let claimed = store.with_state(|st| {
        // Admission ran on an unlocked snapshot: re-check what can have changed.
        if let Some(w) = st.wakes.iter().find(|w| w.id == wake_id) {
            let active = || {
                st.runs
                    .iter()
                    .filter(|r| r.status.is_active() && r.agent_id == w.agent_id)
            };
            let task_busy = w.task_id.is_some()
                && st
                    .runs
                    .iter()
                    .any(|r| r.status.is_active() && r.task_id == w.task_id);
            let at_limit = st
                .agent(&w.agent_id)
                .is_some_and(|a| active().count() >= a.heartbeat.max_concurrent_runs as usize);
            if w.status != WakeStatus::Pending || task_busy || at_limit {
                return Ok(false);
            }
        }
        let Some(wake) = st.wakes.iter_mut().find(|w| w.id == wake_id) else {
            return Err(format!("wake not found: {wake_id}"));
        };
        wake.status = WakeStatus::Claimed;
        wake.updated_at = utc_now_iso();
        let agent_id = wake.agent_id.clone();
        let task_id = wake.task_id.clone();
        let reason = wake.reason.clone();
        let harness = st
            .agent(&agent_id)
            .map(|a| a.harness.kind.clone())
            .unwrap_or_else(|| "uh_local".to_string());
        let model = st
            .agent(&agent_id)
            .and_then(|a| a.harness.str_config("model").map(str::to_string));
        let now = utc_now_iso();
        st.runs.push(Run {
            id: run_id.clone(),
            agent_id,
            task_id,
            wake_id: Some(wake_id.to_string()),
            wake_reason: reason,
            status: RunStatus::Queued,
            harness,
            model,
            key_hash: Some(key_hash),
            created_at: now.clone(),
            created_ms: crate::company::ids::now_ms(),
            ..Default::default()
        });
        Ok(true)
    })?;
    if !claimed {
        drop(owner);
        let _ = std::fs::remove_dir_all(store.run_dir(&run_id));
        return Ok(None);
    }
    Ok(Some((run_id, key, owner)))
}

/// Run a freshly created or manually triggered wake immediately (filtered tick).
pub fn wake_now(
    store: &CompanyStore,
    agent_ref: &str,
    task_ref: Option<&str>,
    reason: &str,
) -> Result<(Value, TickReport), String> {
    let (enqueue, agent_id, task_id) = store.with_state(|st| {
        let agent = st
            .agent(agent_ref)
            .ok_or_else(|| format!("agent not found: {agent_ref}"))?;
        let aid = agent.id.clone();
        let tid = match task_ref {
            Some(raw) => {
                let t = st
                    .task(raw)
                    .ok_or_else(|| format!("task not found: {raw}"))?;
                Some(t.id.clone())
            }
            None => {
                // Default to the agent's single actionable task if one exists.
                let mut actionable = st.tasks.iter().filter(|t| {
                    t.status.is_actionable() && t.assignee.as_ref().is_some_and(|a| a.id == aid)
                });
                let first = actionable.next().map(|t| t.id.clone());
                if actionable.next().is_some() {
                    None
                } else {
                    first
                }
            }
        };
        let enqueue = crate::company::wakes::enqueue_wake(st, &aid, tid.as_deref(), reason, None);
        Ok((enqueue, aid, tid))
    })?;
    let filter = TickFilter {
        agent_id: Some(agent_id),
        task_id,
    };
    let report = tick_once(store, Some(filter))?;
    Ok((
        serde_json::to_value(&enqueue).unwrap_or(Value::Null),
        report,
    ))
}

struct FinalizeResult {
    ok: bool,
    summary: Option<String>,
    failure_code: Option<String>,
    failure_message: Option<String>,
    usage: RunUsage,
    cost_usd: Option<f64>,
    cost_cents: Option<f64>,
    cost_status: Option<String>,
    session_id: Option<String>,
    provider: Option<String>,
    model: Option<String>,
}

pub fn execute_run(store: &CompanyStore, run_id: &str) -> Result<Run, String> {
    // Mark running and capture prompt inputs under the state lock.
    let (run, agent, task, prompt, sys) = store.with_state(|st| {
        let idx = st
            .runs
            .iter()
            .position(|r| r.id == run_id)
            .ok_or_else(|| format!("run not found: {run_id}"))?;
        if st.runs[idx].status != RunStatus::Queued {
            return Err(format!(
                "run {run_id} is {} not queued",
                st.runs[idx].status.as_str()
            ));
        }
        let now = utc_now_iso();
        let now_ms = crate::company::ids::now_ms();
        st.runs[idx].status = RunStatus::Running;
        st.runs[idx].started_at = Some(now);
        st.runs[idx].started_ms = Some(now_ms);
        let run = st.runs[idx].clone();
        let agent = st
            .agent(&run.agent_id)
            .ok_or_else(|| format!("agent not found: {}", run.agent_id))?
            .clone();
        let task = run.task_id.as_deref().and_then(|id| st.task(id)).cloned();
        let prompt = build_run_prompt(st, &agent, &run, task.as_ref());
        let sys = system_prompt(st, &agent);
        Ok((run, agent, task, prompt, sys))
    })?;

    let work_key = task
        .as_ref()
        .map(|t| t.id.clone())
        .unwrap_or_else(|| run.id.clone());
    let workdir = store.work_dir(&work_key);
    let run_dir = store.run_dir(run_id);
    crate::company::store::ensure_private_dir(&workdir)?;
    crate::company::store::ensure_private_dir(&run_dir)?;
    store.write_private(&run_dir.join("prompt.txt"), &prompt)?;
    store.write_private(
        &run_dir.join("meta.json"),
        &serde_json::to_string_pretty(&json!({
            "runId": run.id,
            "agentId": run.agent_id,
            "taskId": run.task_id,
            "wakeReason": run.wake_reason,
            "harness": run.harness,
        }))
        .unwrap_or_default(),
    )?;
    let _ = store.append_run_event(
        run_id,
        &json!({"type": "run_started", "agentId": run.agent_id, "taskId": run.task_id}),
    );

    let cfg_json = &agent.harness.config;
    let prices = company_price_table();
    let external_harness = agent.harness.kind != "uh_local";
    let finalize = if external_harness {
        let shared_dir = store.home.join("shared");
        crate::company::store::ensure_private_dir(&shared_dir)?;
        let state_snapshot = store.load()?;
        let key_from_file = std::fs::read_to_string(run_dir.join("key"))
            .ok()
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty());
        let run_key = key_from_file.unwrap_or_else(|| crate::company::ids::token("uh_ak_"));
        store.with_state(|st| {
            if let Some(r) = st.runs.iter_mut().find(|r| r.id == run_id) {
                r.key_hash = Some(sha256_hex(run_key.as_bytes()));
            }
            Ok(())
        })?;
        let _ = store.write_private(&run_dir.join("key"), &run_key);
        let input = AdapterInput {
            store,
            state: &state_snapshot,
            run: &run,
            agent: &agent,
            task: task.as_ref(),
            prompt: &prompt,
            system_prompt: &sys,
            workdir: &workdir,
            shared_dir: Some(&shared_dir),
            key: Some(&run_key),
        };
        let outcome = run_adapter(&input);
        FinalizeResult {
            ok: outcome.ok,
            summary: outcome.summary,
            failure_code: outcome.failure_code,
            failure_message: outcome.failure_message,
            usage: outcome.usage,
            cost_usd: outcome.cost_usd,
            cost_cents: outcome.cost_cents,
            cost_status: outcome.cost_status,
            session_id: outcome.session_id,
            provider: outcome.provider,
            model: outcome.model,
        }
    } else {
        let binding = AgentBinding {
            home: store.home.clone(),
            run_id: run_id.to_string(),
            agent_id: run.agent_id.clone(),
            task_id: run.task_id.clone(),
            claims: agent.claims.clone(),
        };

        let provider = cfg_json
            .get("provider")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let model = cfg_json
            .get("model")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let base_url = cfg_json
            .get("base_url")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let max_steps = cfg_json
            .get("max_steps")
            .and_then(|v| v.as_u64())
            .unwrap_or(12)
            .clamp(1, 60) as usize;
        let timeout_secs = cfg_json
            .get("timeout_secs")
            .and_then(|v| v.as_u64())
            .unwrap_or(180)
            .clamp(10, 1800);

        let config = Config {
            max_steps,
            timeout_secs,
            max_retries: 1,
            forced_final: true,
            prices: prices.clone(),
            ..Config::default()
        };
        let options = AgentOptions {
            provider,
            model,
            base_url,
            max_steps: Some(max_steps),
            approval: ApprovalMode::Auto,
            yes: true,
            quiet: true,
            timeout_secs: Some(timeout_secs),
            ..AgentOptions::default()
        };

        match AgentSession::new(&workdir, config, options) {
            Ok(mut session) => {
                session.system_prompt = sys;
                session.company = Some(binding);
                session.company_tools_only = true;
                session.stop_file = Some(store.cancel_marker(run_id));
                session.quiet = true;
                session.max_steps = max_steps;
                let before_prompt = session.total_prompt_tokens;
                let before_completion = session.total_completion_tokens;
                let before_cost = session.total_cost_usd;
                let before_cost_known = session.cost_known;
                match session.send(&prompt) {
                    Ok(out) => {
                        let prompt_tokens =
                            session.total_prompt_tokens.saturating_sub(before_prompt);
                        let completion_tokens = session
                            .total_completion_tokens
                            .saturating_sub(before_completion);
                        let cost_usd = if session.cost_known
                            && (before_cost_known || session.total_cost_usd != before_cost)
                        {
                            Some(
                                session.total_cost_usd
                                    - if before_cost_known { before_cost } else { 0.0 },
                            )
                        } else {
                            out.cost_usd
                        };
                        FinalizeResult {
                            ok: true,
                            summary: Some(out.text),
                            failure_code: None,
                            failure_message: None,
                            usage: RunUsage {
                                input_tokens: prompt_tokens,
                                output_tokens: completion_tokens,
                                cached_tokens: 0,
                                cache_write_tokens: 0,
                                provider: Some(session.provider_id.clone()),
                                model: Some(session.model.clone()),
                                billing: cfg_json
                                    .get("billing")
                                    .and_then(|v| v.as_str())
                                    .map(str::to_string),
                            },
                            cost_usd,
                            cost_cents: None,
                            cost_status: None,
                            session_id: Some(session.session_id.clone()),
                            provider: Some(session.provider_id.clone()),
                            model: Some(session.model.clone()),
                        }
                    }
                    Err(e) => {
                        let prompt_tokens =
                            session.total_prompt_tokens.saturating_sub(before_prompt);
                        let completion_tokens = session
                            .total_completion_tokens
                            .saturating_sub(before_completion);
                        FinalizeResult {
                            ok: false,
                            summary: None,
                            failure_code: Some("adapter_failed".to_string()),
                            failure_message: Some(e),
                            usage: RunUsage {
                                input_tokens: prompt_tokens,
                                output_tokens: completion_tokens,
                                provider: Some(session.provider_id.clone()),
                                model: Some(session.model.clone()),
                                billing: None,
                                ..RunUsage::default()
                            },
                            cost_usd: None,
                            cost_cents: None,
                            cost_status: None,
                            session_id: Some(session.session_id.clone()),
                            provider: Some(session.provider_id.clone()),
                            model: Some(session.model.clone()),
                        }
                    }
                }
            }
            Err(e) => FinalizeResult {
                ok: false,
                summary: None,
                failure_code: Some("configuration".to_string()),
                failure_message: Some(e),
                usage: RunUsage::default(),
                cost_usd: None,
                cost_cents: None,
                cost_status: None,
                session_id: None,
                provider: None,
                model: None,
            },
        }
    };
    let finalized = finalize_run(store, run_id, finalize, cfg_json, &prices)?;
    let _ = store.append_run_event(
        run_id,
        &json!({
            "type": "run_finished",
            "status": finalized.status.as_str(),
            "outcome": finalized.outcome,
            "costCents": finalized.cost_cents,
            "billedCents": finalized.billed_cents,
            "failureCode": finalized.failure_code,
        }),
    );
    Ok(finalized)
}

fn finalize_run(
    store: &CompanyStore,
    run_id: &str,
    res: FinalizeResult,
    harness_config: &Value,
    prices: &HashMap<String, ModelPrice>,
) -> Result<Run, String> {
    let now = utc_now_iso();
    let now_ms = crate::company::ids::now_ms();
    let run = store.with_state(|st| {
        let idx = st
            .runs
            .iter()
            .position(|r| r.id == run_id)
            .ok_or_else(|| format!("run not found: {run_id}"))?;
        let agent_id = st.runs[idx].agent_id.clone();
        let task_id = st.runs[idx].task_id.clone();
        let wake_id = st.runs[idx].wake_id.clone();

        let task_status = task_id
            .as_deref()
            .and_then(|id| st.task(id))
            .map(|t| t.status);
        let comments = st
            .comments
            .iter()
            .filter(|c| c.run_id.as_deref() == Some(run_id))
            .count();
        let task_patches = st
            .activities
            .iter()
            .filter(|a| {
                a.run_id.as_deref() == Some(run_id)
                    && matches!(a.kind.as_str(), "status_changed" | "task_updated")
            })
            .count();
        let child_tasks = st
            .activities
            .iter()
            .filter(|a| a.run_id.as_deref() == Some(run_id) && a.kind == "task_created")
            .count();
        let documents = st
            .activities
            .iter()
            .filter(|a| a.run_id.as_deref() == Some(run_id) && a.kind == "document_written")
            .count();
        let loop_effects = st
            .activities
            .iter()
            .filter(|a| {
                a.run_id.as_deref() == Some(run_id)
                    && matches!(
                        a.kind.as_str(),
                        "blocked"
                            | "wake_scheduled"
                            | "review_requested"
                            | "changes_requested"
                            | "reassigned"
                            | "handover"
                            | "reply_sent"
                            | "unblocked"
                            | "dependency_cleared"
                            | "skill_written"
                            | "skill_edited"
                            | "routine_created"
                            | "routine_updated"
                            | "routine_deleted"
                            | "measure_declared"
                            | "reading_recorded"
                            | "goal_set"
                            | "goal_changed"
                            | "goal_decided"
                            | "experiment_started"
                            | "experiment_decided"
                    )
            })
            .count();
        // Cancelled (or otherwise closed) while the worker was finishing: keep
        // that decision and only record what the work cost.
        let closed = !st.runs[idx].status.is_active();
        let outcome = if !res.ok {
            "failed".to_string()
        } else if task_status == Some(TaskStatus::Done) {
            "completed".to_string()
        } else if task_status == Some(TaskStatus::Blocked) {
            "blocked".to_string()
        } else if task_status == Some(TaskStatus::InReview) {
            "needs_followup".to_string()
        } else if comments + task_patches + child_tasks + documents + loop_effects > 0 {
            "advanced".to_string()
        } else {
            "no_progress".to_string()
        };

        let subscription = res.usage.billing.as_deref() == Some("subscription")
            || harness_config.get("billing").and_then(|v| v.as_str()) == Some("subscription");
        let (cost_cents, billed_cents, cost_status) = if subscription {
            // Subscription runs may report an equivalent API value, but they do
            // not consume the company's metered budget.
            let reported = res
                .cost_cents
                .map(|c| c.max(0.0))
                .or_else(|| res.cost_usd.map(|u| (u * 100.0).max(0.0)))
                .unwrap_or(0.0);
            (reported, 0.0, "included".to_string())
        } else if let Some(cents) = res.cost_cents {
            let cents = cents.max(0.0);
            (
                cents,
                cents,
                res.cost_status
                    .clone()
                    .unwrap_or_else(|| "reported".to_string()),
            )
        } else if let Some(usd) = res.cost_usd {
            let cents = (usd * 100.0).max(0.0);
            (
                cents,
                cents,
                res.cost_status
                    .clone()
                    .unwrap_or_else(|| "estimated".to_string()),
            )
        } else if res.cost_status.as_deref() == Some("included") {
            (0.0, 0.0, "included".to_string())
        } else if let Some(est) = priced_cost_cents(
            prices,
            res.model
                .as_deref()
                .or_else(|| harness_config.get("model").and_then(|v| v.as_str())),
            &res.usage,
        ) {
            (est, est, "estimated".to_string())
        } else if let Some(est) = estimated_unpriced_cost_cents(&res.usage) {
            (est, est, "estimated".to_string())
        } else {
            (0.0, 0.0, "unpriced".to_string())
        };

        {
            let run = &mut st.runs[idx];
            if !closed {
                run.status = if res.ok {
                    RunStatus::Completed
                } else {
                    RunStatus::Failed
                };
                run.outcome = Some(outcome.clone());
                run.failure_code = res.failure_code.clone();
                run.failure_message = res.failure_message.clone();
            }
            run.summary = res.summary.clone();
            run.session_id = res.session_id.clone();
            run.provider = res.provider.clone().or(run.provider.clone());
            run.model = res.model.clone().or(run.model.clone());
            run.usage = res.usage.clone();
            run.cost_cents = cost_cents;
            run.billed_cents = billed_cents;
            run.cost_status = Some(cost_status.clone());
            run.finished_at = Some(now.clone());
            run.finished_ms = Some(now_ms);
        }

        let usage_has_tokens = res.usage.input_tokens > 0
            || res.usage.output_tokens > 0
            || res.cost_usd.is_some()
            || res.cost_cents.is_some();
        let already_booked = st
            .cost_events
            .iter()
            .any(|e| e.run_id.as_deref() == Some(run_id));
        if usage_has_tokens && !already_booked {
            st.cost_events.push(CostEvent {
                id: crate::company::ids::new_id("cost"),
                run_id: Some(run_id.to_string()),
                agent_id: Some(agent_id.clone()),
                task_id: task_id.clone(),
                provider: res
                    .provider
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()),
                model: res.model.clone().unwrap_or_else(|| "unknown".to_string()),
                input_tokens: res.usage.input_tokens,
                output_tokens: res.usage.output_tokens,
                cached_tokens: res.usage.cached_tokens,
                cache_write_tokens: res.usage.cache_write_tokens,
                cost_cents,
                billed_cents,
                status: cost_status,
                occurred_at: now.clone(),
                occurred_ms: now_ms,
            });
        }

        if closed {
            return Ok(st.runs[idx].clone());
        }
        if let Some(wid) = &wake_id {
            if let Some(w) = st.wakes.iter_mut().find(|w| w.id == *wid) {
                if w.status == WakeStatus::Claimed {
                    w.status = WakeStatus::Done;
                    w.updated_at = now.clone();
                }
            }
        }

        // Failed runs: retry transient/adapter failures automatically with a
        // bounded attempt count. When retries are exhausted for a routine task,
        // cancel it so the routine's overlap policy does not wedge forever.
        let failed_not_cancelled =
            !res.ok && !matches!(res.failure_code.as_deref(), Some("cancelled"));
        if failed_not_cancelled {
            if let Some(tid) = task_id.as_deref() {
                let task_open = st.task(tid).is_some_and(|t| t.status.is_open());
                if task_open {
                    let prior_failures = st
                        .runs
                        .iter()
                        .filter(|r| {
                            r.id != run_id
                                && r.task_id.as_deref() == Some(tid)
                                && r.status == RunStatus::Failed
                                && !matches!(
                                    r.failure_code.as_deref(),
                                    Some("cancelled") | Some("interrupted")
                                )
                        })
                        .count();
                    let can_retry = res.failure_code.as_deref() != Some("configuration")
                        && prior_failures < MAX_RUN_RETRIES;
                    if can_retry {
                        let cause = format!("failed-run-{run_id}");
                        let _ = crate::company::wakes::enqueue_wake(
                            st,
                            &agent_id,
                            Some(tid),
                            "retry",
                            Some(&cause),
                        );
                    } else if st.task(tid).and_then(|t| t.routine_id.clone()).is_some() {
                        if let Some(t) = st.task_mut(tid) {
                            t.status = TaskStatus::Cancelled;
                            t.resolution = Some(format!(
                                "Auto-cancelled after {} failed attempt(s); the routine will create a fresh task on its next run.",
                                prior_failures + 1
                            ));
                            t.updated_at = now.clone();
                            t.updated_ms = now_ms;
                        }
                    }
                }
            }
        }
        // Release deferred wakes for this (agent, task), then queue a continuation
        // when a task run made no progress (max 2 continuations).
        crate::company::wakes::drain_deferred_wakes(st, &agent_id, task_id.as_deref());
        if res.ok && outcome == "no_progress" {
            if let Some(tid) = task_id.as_deref() {
                if st.task(tid).is_some_and(|t| t.status.is_open()) {
                    let prior_no_progress = st
                        .runs
                        .iter()
                        .filter(|r| {
                            r.id != run_id
                                && r.task_id.as_deref() == Some(tid)
                                && r.outcome.as_deref() == Some("no_progress")
                        })
                        .count();
                    if prior_no_progress < 2 {
                        let _ = crate::company::wakes::enqueue_wake(
                            st,
                            &agent_id,
                            Some(tid),
                            "continuation",
                            Some(run_id),
                        );
                    }
                }
            }
        }
        Ok(st.runs[idx].clone())
    })?;
    Ok(run)
}

/// Runtime timer wake name known to admission (kept here for tests).
pub fn is_person_wake(reason: &str) -> bool {
    PERSON_WAKES.contains(&reason)
}

/// Used by the dashboard/CLI summary; kept public so M1 can reuse it.
pub fn run_events_tail(store: &CompanyStore, run_id: &str, max: usize) -> Vec<Value> {
    let path = store.run_dir(run_id).join("events.jsonl");
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut events: Vec<Value> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect();
    if events.len() > max {
        events.drain(0..events.len() - max);
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::company::model::{Agent, Experiment};

    #[test]
    fn experiment_review_job_creates_one_task_and_respects_open_review() {
        let mut st = CompanyState::default();
        st.agents.push(Agent {
            id: "agt_1".into(),
            name: "Ada".into(),
            ..Default::default()
        });
        let today = crate::util::today_utc();
        st.experiments.push(Experiment {
            id: "exp_1".into(),
            question: "A or B?".into(),
            choice_field: "subject".into(),
            values: vec!["A".into(), "B".into()],
            measure_key: "conversion".into(),
            expected: "B".into(),
            review_on: today.clone(),
            started_at: utc_now_iso(),
            started_ms: 1,
            owner_agent_id: "agt_1".into(),
            status: "running".into(),
            ..Default::default()
        });
        let now = crate::company::ids::now_ms();
        let n = enqueue_due_experiment_reviews(&mut st, now).unwrap();
        assert_eq!(n, 1);
        assert_eq!(st.tasks.len(), 1);
        let tid = st.experiments[0].review_task_id.clone().unwrap();
        assert_eq!(
            st.experiments[0].review_task_id.as_deref(),
            Some(tid.as_str())
        );
        assert!(st.tasks[0].title.starts_with("Decide the test: A or B?"));
        assert_eq!(st.tasks[0].assignee.as_ref().unwrap().id, "agt_1");
        assert!(
            st.wakes
                .iter()
                .any(|w| w.reason == "assigned" && w.task_id.as_deref() == Some(tid.as_str()))
        );
        // Still open: no duplicate task.
        let n = enqueue_due_experiment_reviews(&mut st, now).unwrap();
        assert_eq!(n, 0);
        assert_eq!(st.tasks.len(), 1);
        // Future review day: no task.
        st.experiments[0].review_on = "2999-01-01".into();
        st.tasks[0].status = TaskStatus::Done;
        let n = enqueue_due_experiment_reviews(&mut st, now).unwrap();
        assert_eq!(n, 0);
        assert_eq!(st.tasks.len(), 1);
    }
}
