//! Routine scheduler (M1b): due routines materialize a task and wake their agent.

use crate::company::model::{Actor, AgentStatus, CompanyState, Routine, RoutineRun};
use crate::company::schedule::cron_next_after;
use crate::util::{today_utc, utc_now_iso};

fn next_run_after(routine: &Routine, now_ms: u64) -> u64 {
    match routine.trigger_kind.as_str() {
        "interval" => {
            let secs = routine.interval_seconds.max(1);
            now_ms.saturating_add(secs.saturating_mul(1000))
        }
        "cron" => cron_next_after(now_ms, &routine.cron).unwrap_or_else(|_| now_ms + 60_000),
        _ => now_ms + 60_000,
    }
}

fn record_run(
    state: &mut CompanyState,
    routine: &Routine,
    task_id: Option<String>,
    outcome: &str,
    reason: &str,
) {
    state.routine_runs.push(RoutineRun {
        id: crate::company::ids::new_id("rtr"),
        routine_id: routine.id.clone(),
        task_id,
        outcome: outcome.to_string(),
        reason: reason.to_string(),
        created_at: utc_now_iso(),
        created_ms: crate::company::ids::now_ms(),
    });
}

/// Fire every enabled routine whose `next_run_ms` is due. Overlap policy is `skip`:
/// an open task previously created by the routine blocks a new firing.
pub fn enqueue_due_routines(state: &mut CompanyState, now_ms: u64) -> Result<usize, String> {
    let due_ids: Vec<String> = state
        .routines
        .iter()
        .filter(|r| r.enabled && r.next_run_ms <= now_ms)
        .map(|r| r.id.clone())
        .collect();
    let mut fired = 0usize;
    for rid in due_ids {
        let Some(routine) = state.routines.iter().find(|r| r.id == rid).cloned() else {
            continue;
        };
        let next = next_run_after(&routine, now_ms);
        let agent_ok = state.agent(&routine.agent_id).map(|a| {
            a.status == AgentStatus::Active
                && a.last_error.is_none()
                && crate::company::harness_configured(a)
        });
        if agent_ok != Some(true) {
            let reason = match state.agent(&routine.agent_id) {
                None => "agent not found",
                Some(a) if a.status != AgentStatus::Active => {
                    if a.status == AgentStatus::Paused {
                        "agent is paused"
                    } else {
                        "agent is not active"
                    }
                }
                Some(_) => "agent has no working harness",
            };
            if let Some(r) = state.routines.iter_mut().find(|r| r.id == rid) {
                r.next_run_ms = next;
                r.updated_at = utc_now_iso();
            }
            record_run(state, &routine, None, "refused", reason);
            continue;
        }
        let overlap = state
            .tasks
            .iter()
            .any(|t| t.routine_id.as_deref() == Some(rid.as_str()) && t.status.is_open());
        if overlap {
            if let Some(r) = state.routines.iter_mut().find(|r| r.id == rid) {
                r.next_run_ms = next;
                r.updated_at = utc_now_iso();
            }
            record_run(
                state,
                &routine,
                None,
                "skipped",
                "an earlier task of this routine is still open",
            );
            continue;
        }
        let date = today_utc();
        let title = routine
            .task_title
            .clone()
            .unwrap_or_else(|| format!("{}: {{date}}", routine.name))
            .replace("{date}", &date);
        let (task, _wake) = crate::company::tools::create_task_as(
            state,
            Actor::agent(&routine.agent_id),
            None,
            &title,
            &routine.instructions,
            Some(Actor::agent(&routine.agent_id)),
            None,
            0,
            Vec::new(),
            None,
            None,
            routine.document_ids.clone(),
        )?;
        let task_id = task.id.clone();
        if let Some(t) = state.task_mut(&task_id) {
            t.routine_id = Some(routine.id.clone());
            if let Some(skill) = routine.skills.first() {
                t.skill = Some(skill.clone());
            }
            t.updated_at = utc_now_iso();
            t.updated_ms = now_ms;
        }
        if let Some(r) = state.routines.iter_mut().find(|r| r.id == rid) {
            r.next_run_ms = next;
            r.last_run_ms = Some(now_ms);
            r.last_task_id = Some(task_id.clone());
            r.updated_at = utc_now_iso();
        }
        record_run(state, &routine, Some(task_id), "materialised", "");
        fired += 1;
    }
    Ok(fired)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::company::model::{Agent, Routine};

    fn routine_state(interval: u64) -> (CompanyState, String) {
        let mut st = CompanyState::default();
        st.agents.push(Agent {
            id: "agt_1".into(),
            name: "Ada".into(),
            ..Default::default()
        });
        let r = Routine {
            id: "rtn_1".into(),
            name: "Daily check".into(),
            instructions: "Check the queue".into(),
            agent_id: "agt_1".into(),
            enabled: true,
            trigger_kind: "interval".into(),
            interval_seconds: interval,
            next_run_ms: 0,
            ..Default::default()
        };
        st.routines.push(r);
        (st, "rtn_1".into())
    }

    #[test]
    fn due_routine_materializes_task_then_skips_overlap() {
        let (mut st, rid) = routine_state(60);
        let fired = enqueue_due_routines(&mut st, 1_000_000).unwrap();
        assert_eq!(fired, 1);
        assert_eq!(st.tasks.len(), 1);
        let task = &st.tasks[0];
        assert_eq!(task.assignee.as_ref().unwrap().id, "agt_1");
        assert_eq!(task.routine_id.as_deref(), Some(rid.as_str()));
        assert!(task.title.contains(&today_utc()));
        assert_eq!(st.routine_runs.last().unwrap().outcome, "materialised");
        assert_eq!(
            st.wakes.iter().filter(|w| w.reason == "assigned").count(),
            1
        );
        assert_eq!(st.routines[0].next_run_ms, 1_060_000);

        // Next due time: task still open -> skipped overlap.
        let fired = enqueue_due_routines(&mut st, 1_100_000).unwrap();
        assert_eq!(fired, 0);
        assert_eq!(st.routine_runs.last().unwrap().outcome, "skipped");
        assert_eq!(st.tasks.len(), 1);

        // Close the task -> next due materializes another.
        st.tasks[0].status = crate::company::model::TaskStatus::Done;
        st.routines[0].next_run_ms = 0;
        let fired = enqueue_due_routines(&mut st, 2_000_000).unwrap();
        assert_eq!(fired, 1);
        assert_eq!(st.tasks.len(), 2);
    }

    #[test]
    fn paused_agent_refuses_routine() {
        let (mut st, _rid) = routine_state(60);
        st.agents[0].status = AgentStatus::Paused;
        let fired = enqueue_due_routines(&mut st, 1_000_000).unwrap();
        assert_eq!(fired, 0);
        assert!(st.tasks.is_empty());
        assert_eq!(st.routine_runs.last().unwrap().outcome, "refused");
        assert_eq!(st.routines[0].next_run_ms, 1_060_000);
    }
}
