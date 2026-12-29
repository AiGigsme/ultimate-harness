//! Pure admission gate, ported from Flywheel `apps/server/src/runtime/admission.ts`.
//!
//! `decide_admission` takes a snapshot loaded under the state lock and answers
//! whether a pending wake may start a run. Order matters and is tested.

use crate::company::model::{Actor, ActorKind, AgentStatus, Heartbeat, TaskStatus};

pub const PERSON_WAKES: &[&str] = &["commented", "mentioned", "question_answered", "manual"];
const THROTTLED: &[&str] = &["assigned", "retry"];
const CHILDREN_GATED: &[&str] = &["continuation", "children_completed", "timer"];
pub const REWAKE_BASE_COOLDOWN_MS: u64 = 120_000;
pub const REWAKE_MAX_COOLDOWN_MS: u64 = 30 * 60_000;
pub const REWAKE_STREAK_THRESHOLD: usize = 2;

pub fn rewake_cooldown_ms(streak: usize) -> u64 {
    if streak <= REWAKE_STREAK_THRESHOLD {
        return REWAKE_BASE_COOLDOWN_MS;
    }
    let exp = (streak - REWAKE_STREAK_THRESHOLD).min(16) as u32;
    REWAKE_BASE_COOLDOWN_MS
        .saturating_mul(1u64 << exp)
        .min(REWAKE_MAX_COOLDOWN_MS)
}

#[derive(Clone, Debug)]
pub struct AdmissionAgent {
    pub id: String,
    pub name: String,
    pub status: AgentStatus,
    pub pause_reason: Option<String>,
    pub last_error: Option<String>,
    pub heartbeat: Heartbeat,
}

#[derive(Clone, Debug)]
pub struct AdmissionWake {
    pub reason: String,
    pub task_id: Option<String>,
    pub answered_after_done: bool,
}

#[derive(Clone, Debug)]
pub struct AdmissionTask {
    pub id: String,
    pub identifier: String,
    pub status: TaskStatus,
    pub assignee: Option<Actor>,
    pub open_blockers: usize,
    pub open_children: usize,
    pub checkout_agent: Option<String>,
    pub running_run_id: Option<String>,
    pub waits_for_stage: bool,
    pub capacity_wait: bool,
}

#[derive(Clone, Debug)]
pub struct BudgetRefusal {
    pub code: String,
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct AdmissionSnapshot {
    pub instance_draining: bool,
    pub agent: AdmissionAgent,
    pub harness_configured: bool,
    pub wake: AdmissionWake,
    pub running_runs: usize,
    pub runs_today: usize,
    pub cost_today_cents: f64,
    pub budget: Option<BudgetRefusal>,
    pub task: Option<AdmissionTask>,
    pub actionable_tasks: usize,
    pub no_progress_streak: usize,
    pub last_run_finished_ms: Option<u64>,
    pub now_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdmissionDecision {
    Admit,
    Refuse {
        code: String,
        message: String,
        keep: bool,
        set_status_blocked: bool,
        not_before_ms: Option<u64>,
    },
    Drop {
        why: String,
    },
}

fn refuse(code: &str, message: impl Into<String>, keep: bool) -> AdmissionDecision {
    AdmissionDecision::Refuse {
        code: code.to_string(),
        message: message.into(),
        keep,
        set_status_blocked: false,
        not_before_ms: None,
    }
}

fn drop_wake(why: &str, message: impl Into<String>) -> AdmissionDecision {
    AdmissionDecision::Drop {
        why: format!("{why}: {}", message.into()),
    }
}

pub fn decide_admission(s: &AdmissionSnapshot) -> AdmissionDecision {
    if s.instance_draining {
        return refuse("instance_draining", "the instance is draining", true);
    }
    if let Some(task) = &s.task {
        if task.capacity_wait {
            return refuse(
                "wip_cap",
                "the function is at its work-in-progress cap",
                true,
            );
        }
    }
    match s.agent.status {
        AgentStatus::Retired => return drop_wake("agent_gone", "the agent is retired"),
        AgentStatus::PendingApproval => {
            return refuse(
                "hire_pending_approval",
                format!("{} is waiting for hire approval", s.agent.name),
                false,
            );
        }
        AgentStatus::Paused => {
            if s.agent.pause_reason.as_deref() == Some("budget") {
                return refuse(
                    "budget_hard_stop",
                    format!("{} is paused by a budget hard stop", s.agent.name),
                    true,
                );
            }
            return refuse("agent_paused", format!("{} is paused", s.agent.name), true);
        }
        AgentStatus::Active => {}
    }
    if s.agent.last_error.is_some() {
        return refuse(
            "agent_error",
            format!("{} has an unresolved error", s.agent.name),
            false,
        );
    }
    if !s.harness_configured {
        return refuse(
            "no_harness",
            format!("{} has no working harness", s.agent.name),
            false,
        );
    }
    if let Some(task) = &s.task {
        if task.status == TaskStatus::Done && !s.wake.answered_after_done {
            return drop_wake("task_closed", format!("{} is done", task.identifier));
        }
        if task.status == TaskStatus::Cancelled {
            return drop_wake("task_closed", format!("{} is cancelled", task.identifier));
        }
        if matches!(
            task.status,
            TaskStatus::Triage | TaskStatus::Backlog | TaskStatus::Scheduled
        ) {
            return drop_wake(
                "task_not_started",
                format!("{} is not actionable yet", task.identifier),
            );
        }
        if task.waits_for_stage {
            return drop_wake(
                "task_waits_for_stage",
                format!("{} waits for its work product stage", task.identifier),
            );
        }
        if let Some(assignee) = &task.assignee {
            if assignee.kind == ActorKind::Agent && assignee.id != s.agent.id {
                return drop_wake(
                    "task_reassigned",
                    format!("{} is assigned to another agent", task.identifier),
                );
            }
        } else if !PERSON_WAKES.contains(&s.wake.reason.as_str()) {
            return drop_wake(
                "task_reassigned",
                format!("{} is not assigned to {}", task.identifier, s.agent.name),
            );
        }
        if let Some(other) = &task.checkout_agent {
            if other != &s.agent.id {
                return refuse(
                    "checked_out",
                    format!("{} is checked out by another agent", task.identifier),
                    true,
                );
            }
        }
        if let Some(run_id) = &task.running_run_id {
            return refuse(
                "task_busy",
                format!("{} already has an open run {run_id}", task.identifier),
                true,
            );
        }
        if task.open_blockers > 0 {
            return AdmissionDecision::Refuse {
                code: "dependency".to_string(),
                message: format!(
                    "{} has {} open blocker(s)",
                    task.identifier, task.open_blockers
                ),
                keep: false,
                set_status_blocked: true,
                not_before_ms: None,
            };
        }
        if CHILDREN_GATED.contains(&s.wake.reason.as_str()) && task.open_children > 0 {
            return refuse(
                "children_active",
                format!(
                    "{} still has {} open subtask(s)",
                    task.identifier, task.open_children
                ),
                true,
            );
        }
    }
    if s.wake.reason == "timer"
        && s.agent.heartbeat.skip_timer_when_no_actionable_work
        && s.actionable_tasks == 0
    {
        return refuse(
            "no_actionable_work",
            "no actionable task for this check-in",
            false,
        );
    }
    if s.wake.reason == "timer"
        && s.task.is_none()
        && s.actionable_tasks == 0
        && s.agent.heartbeat.skip_timer_when_no_actionable_work
    {
        return refuse(
            "no_actionable_work",
            "no actionable task for this check-in",
            false,
        );
    }
    let person = PERSON_WAKES.contains(&s.wake.reason.as_str());
    if !person {
        if let Some(max_runs) = s.agent.heartbeat.max_daily_runs {
            if s.runs_today >= max_runs as usize {
                return refuse(
                    "daily_run_cap",
                    format!(
                        "{} reached its daily run cap ({}/{max_runs})",
                        s.agent.name, s.runs_today
                    ),
                    true,
                );
            }
        }
        if let Some(max_cost) = s.agent.heartbeat.max_daily_cost_cents {
            if s.cost_today_cents >= max_cost {
                return refuse(
                    "daily_cost_cap",
                    format!(
                        "{} reached its daily cost cap ({:.2}/{max_cost:.2} cents)",
                        s.agent.name, s.cost_today_cents
                    ),
                    true,
                );
            }
        }
    }
    if let Some(budget) = &s.budget {
        return refuse(&budget.code, budget.message.clone(), true);
    }
    if s.running_runs >= s.agent.heartbeat.max_concurrent_runs as usize {
        return refuse(
            "concurrency_limit",
            format!(
                "{} already has {} run(s) open (limit {})",
                s.agent.name, s.running_runs, s.agent.heartbeat.max_concurrent_runs
            ),
            true,
        );
    }
    if THROTTLED.contains(&s.wake.reason.as_str())
        && s.no_progress_streak >= REWAKE_STREAK_THRESHOLD
    {
        if let Some(finished) = s.last_run_finished_ms {
            let cooldown = rewake_cooldown_ms(s.no_progress_streak);
            let until = finished.saturating_add(cooldown);
            if s.now_ms < until {
                return AdmissionDecision::Refuse {
                    code: "cooldown".to_string(),
                    message: format!(
                        "{} is cooling down after {} no-progress runs",
                        s.agent.name, s.no_progress_streak
                    ),
                    keep: true,
                    set_status_blocked: false,
                    not_before_ms: Some(until),
                };
            }
        }
    }
    AdmissionDecision::Admit
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent() -> AdmissionAgent {
        AdmissionAgent {
            id: "agt_1".into(),
            name: "Ada".into(),
            status: AgentStatus::Active,
            pause_reason: None,
            last_error: None,
            heartbeat: Heartbeat::default(),
        }
    }

    fn task() -> AdmissionTask {
        AdmissionTask {
            id: "tsk_1".into(),
            identifier: "CO-1".into(),
            status: TaskStatus::Todo,
            assignee: Some(Actor::agent("agt_1")),
            open_blockers: 0,
            open_children: 0,
            checkout_agent: None,
            running_run_id: None,
            waits_for_stage: false,
            capacity_wait: false,
        }
    }

    fn snapshot() -> AdmissionSnapshot {
        AdmissionSnapshot {
            instance_draining: false,
            agent: agent(),
            harness_configured: true,
            wake: AdmissionWake {
                reason: "assigned".into(),
                task_id: Some("tsk_1".into()),
                answered_after_done: false,
            },
            running_runs: 0,
            runs_today: 0,
            cost_today_cents: 0.0,
            budget: None,
            task: Some(task()),
            actionable_tasks: 1,
            no_progress_streak: 0,
            last_run_finished_ms: None,
            now_ms: 1_000_000,
        }
    }

    fn code(d: AdmissionDecision) -> String {
        match d {
            AdmissionDecision::Admit => "admit".into(),
            AdmissionDecision::Refuse { code, .. } => code,
            AdmissionDecision::Drop { why } => format!("drop:{why}"),
        }
    }

    #[test]
    fn admits_normal_wake() {
        assert_eq!(decide_admission(&snapshot()), AdmissionDecision::Admit);
    }

    #[test]
    fn retired_agent_is_dropped() {
        let mut s = snapshot();
        s.agent.status = AgentStatus::Retired;
        assert!(code(decide_admission(&s)).starts_with("drop:agent_gone"));
    }

    #[test]
    fn pending_approval_refuses_without_keeping() {
        let mut s = snapshot();
        s.agent.status = AgentStatus::PendingApproval;
        match decide_admission(&s) {
            AdmissionDecision::Refuse { code, keep, .. } => {
                assert_eq!(code, "hire_pending_approval");
                assert!(!keep);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn paused_budget_is_hard_stop() {
        let mut s = snapshot();
        s.agent.status = AgentStatus::Paused;
        s.agent.pause_reason = Some("budget".into());
        assert_eq!(code(decide_admission(&s)), "budget_hard_stop");
    }

    #[test]
    fn closed_task_drops_except_answered_after_done() {
        let mut s = snapshot();
        s.task.as_mut().unwrap().status = TaskStatus::Done;
        assert!(code(decide_admission(&s)).starts_with("drop:task_closed"));
        s.wake.answered_after_done = true;
        assert_eq!(decide_admission(&s), AdmissionDecision::Admit);
    }

    #[test]
    fn blockers_refuse_and_mark_blocked() {
        let mut s = snapshot();
        s.task.as_mut().unwrap().open_blockers = 2;
        match decide_admission(&s) {
            AdmissionDecision::Refuse {
                code,
                keep,
                set_status_blocked,
                ..
            } => {
                assert_eq!(code, "dependency");
                assert!(!keep);
                assert!(set_status_blocked);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn daily_caps_skip_person_wakes() {
        let mut s = snapshot();
        s.agent.heartbeat.max_daily_runs = Some(1);
        s.runs_today = 1;
        s.wake.reason = "timer".into();
        assert_eq!(code(decide_admission(&s)), "daily_run_cap");
        s.wake.reason = "commented".into();
        assert_eq!(decide_admission(&s), AdmissionDecision::Admit);
        s.wake.reason = "manual".into();
        assert_eq!(decide_admission(&s), AdmissionDecision::Admit);
    }

    #[test]
    fn timer_without_actionable_work_is_refused() {
        let mut s = snapshot();
        s.wake.reason = "timer".into();
        s.actionable_tasks = 0;
        assert_eq!(code(decide_admission(&s)), "no_actionable_work");
    }

    #[test]
    fn budget_refusal_keeps_wake() {
        let mut s = snapshot();
        s.budget = Some(BudgetRefusal {
            code: "budget_hard_stop".into(),
            message: "budget".into(),
        });
        match decide_admission(&s) {
            AdmissionDecision::Refuse { code, keep, .. } => {
                assert_eq!(code, "budget_hard_stop");
                assert!(keep);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn concurrency_and_cooldown() {
        let mut s = snapshot();
        s.running_runs = 5;
        assert_eq!(code(decide_admission(&s)), "concurrency_limit");
        let mut s = snapshot();
        s.no_progress_streak = 3;
        s.last_run_finished_ms = Some(999_000);
        s.now_ms = 1_000_000;
        match decide_admission(&s) {
            AdmissionDecision::Refuse {
                code,
                keep,
                not_before_ms,
                ..
            } => {
                assert_eq!(code, "cooldown");
                assert!(keep);
                assert_eq!(not_before_ms, Some(999_000 + 240_000));
            }
            other => panic!("unexpected {other:?}"),
        }
        s.now_ms = 1_300_000;
        assert_eq!(decide_admission(&s), AdmissionDecision::Admit);
    }
}
