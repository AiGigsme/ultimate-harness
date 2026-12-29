//! Durable wake queue, ported from Flywheel `apps/server/src/services/wakes.ts`.
//!
//! Enqueue order: refused → duplicate → deferred (agent already running on the
//! same task) → coalesced (pending wake for the same agent+task) → pending.

use crate::company::model::{AgentStatus, CompanyState, Wake, WakeStatus};
use crate::util::{sha256_hex, utc_now_iso};
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct WakeEnqueue {
    pub status: String,
    pub wake_id: Option<String>,
    pub note: String,
}

impl WakeEnqueue {
    fn new(status: &str, wake_id: Option<String>, note: impl Into<String>) -> Self {
        Self {
            status: status.to_string(),
            wake_id,
            note: note.into(),
        }
    }
}

pub fn wake_key(
    reason: &str,
    agent_id: &str,
    task_id: Option<&str>,
    cause: Option<&str>,
) -> String {
    sha256_hex(
        format!(
            "{reason}|{agent_id}|{}|{}",
            task_id.unwrap_or(""),
            cause.unwrap_or("")
        )
        .as_bytes(),
    )
}

fn same_agent_task(w: &Wake, agent_id: &str, task_id: Option<&str>) -> bool {
    w.agent_id == agent_id && w.task_id.as_deref() == task_id
}

pub fn enqueue_wake(
    state: &mut CompanyState,
    agent_id: &str,
    task_id: Option<&str>,
    reason: &str,
    cause: Option<&str>,
) -> WakeEnqueue {
    let Some(agent) = state.agent(agent_id) else {
        return WakeEnqueue::new("refused", None, format!("agent not found: {agent_id}"));
    };
    let canonical_agent = agent.id.clone();
    let agent_status = agent.status;
    let agent_error = agent.last_error.is_some();
    let harness_ok = crate::company::harness_configured(agent);
    if agent_status != AgentStatus::Active {
        return WakeEnqueue::new(
            "refused",
            None,
            format!("agent is {}", agent_status.as_str()),
        );
    }
    if agent_error {
        return WakeEnqueue::new("refused", None, "agent has an unresolved error");
    }
    if !harness_ok {
        return WakeEnqueue::new("refused", None, "agent has no working harness");
    }
    let canonical_task = match task_id {
        Some(raw) => match state.task(raw) {
            Some(t) => Some(t.id.clone()),
            None => {
                return WakeEnqueue::new("refused", None, format!("task not found: {raw}"));
            }
        },
        None => None,
    };
    let task_ref = canonical_task.as_deref();
    let reason = if reason.trim().is_empty() {
        "manual"
    } else {
        reason.trim()
    };
    let key = wake_key(reason, &canonical_agent, task_ref, cause);
    if let Some(existing) = state.wakes.iter().find(|w| {
        w.idempotency_key == key
            && matches!(
                w.status,
                WakeStatus::Pending | WakeStatus::Deferred | WakeStatus::Claimed
            )
    }) {
        return WakeEnqueue::new(
            "duplicate",
            Some(existing.id.clone()),
            "wake already queued",
        );
    }

    let running_same_task = state.runs.iter().any(|r| {
        r.status.is_active() && r.agent_id == canonical_agent && r.task_id == canonical_task
    });
    if running_same_task {
        let wake = new_wake(
            &canonical_agent,
            canonical_task.clone(),
            reason,
            WakeStatus::Deferred,
            key,
            "agent already running on this task",
        );
        let id = wake.id.clone();
        state.wakes.push(wake);
        return WakeEnqueue::new(
            "deferred",
            Some(id),
            "agent already running on this task; wake deferred and will merge when the run ends",
        );
    }
    if let Some(existing) = state
        .wakes
        .iter_mut()
        .find(|w| w.status == WakeStatus::Pending && same_agent_task(w, &canonical_agent, task_ref))
    {
        existing.note = Some(format!(
            "{}; coalesced another {reason} wake",
            existing.note.clone().unwrap_or_default()
        ));
        existing.updated_at = utc_now_iso();
        return WakeEnqueue::new(
            "coalesced",
            Some(existing.id.clone()),
            "merged into an existing pending wake for this agent and task",
        );
    }
    let wake = new_wake(
        &canonical_agent,
        canonical_task,
        reason,
        WakeStatus::Pending,
        key,
        "",
    );
    let id = wake.id.clone();
    state.wakes.push(wake);
    WakeEnqueue::new("pending", Some(id), "wake queued")
}

/// Schedule a timed check-in wake for `agent_id` on `task_id`, optionally making the task depend on
/// `wait_for_task_ids` (cycle-checked like Flywheel's schedule_wake). A pending scheduled wake for
/// the same agent+task is replaced so repeated calls keep the latest delay.
pub fn schedule_timed_wake(
    state: &mut CompanyState,
    agent_id: &str,
    task_id: Option<&str>,
    delay_sec: u64,
    note: Option<&str>,
    wait_for_task_ids: &[String],
) -> Result<Wake, String> {
    let agent = state
        .agent(agent_id)
        .ok_or_else(|| format!("agent not found: {agent_id}"))?;
    if agent.status != AgentStatus::Active {
        return Err(format!("agent is {}", agent.status.as_str()));
    }
    let canonical_agent = agent.id.clone();
    let delay_sec = delay_sec.clamp(1, 7 * 24 * 3600);
    let canonical_task = match task_id {
        Some(raw) => Some(
            state
                .task(raw)
                .ok_or_else(|| format!("task not found: {raw}"))?
                .id
                .clone(),
        ),
        None => None,
    };
    if !wait_for_task_ids.is_empty() && canonical_task.is_none() {
        return Err("waitForTaskIds needs a taskId".to_string());
    }
    let mut waits = Vec::new();
    for raw in wait_for_task_ids {
        let id = state
            .task(raw)
            .ok_or_else(|| format!("waited-for task not found: {raw}"))?
            .id
            .clone();
        if canonical_task.as_deref() == Some(id.as_str()) {
            return Err("a task cannot wait for itself".to_string());
        }
        if waits.contains(&id) {
            continue;
        }
        if let Some(tid) = canonical_task.as_deref() {
            if task_reaches(state, &id, tid) {
                return Err(format!("circular wait: {raw} already waits on {tid}"));
            }
            if let Some(t) = state.task_mut(tid) {
                if !t.blocked_by_task_ids.contains(&id) {
                    t.blocked_by_task_ids.push(id.clone());
                }
                t.updated_at = utc_now_iso();
            }
        }
        waits.push(id);
    }
    let now_ms = crate::company::ids::now_ms();
    let due_ms = now_ms.saturating_add(delay_sec.saturating_mul(1000));
    let key = wake_key(
        "scheduled",
        &canonical_agent,
        canonical_task.as_deref(),
        Some(&format!("{due_ms}:{delay_sec}")),
    );
    let note_text = match note.map(str::trim).filter(|s| !s.is_empty()) {
        Some(n) => format!("scheduled check: {n}"),
        None => format!("scheduled check in {delay_sec}s"),
    };
    if let Some(existing) = state.wakes.iter_mut().find(|w| {
        w.status == WakeStatus::Pending
            && w.reason == "scheduled"
            && same_agent_task(w, &canonical_agent, canonical_task.as_deref())
    }) {
        existing.not_before_ms = Some(due_ms);
        existing.note = Some(note_text);
        existing.idempotency_key = key;
        existing.updated_at = utc_now_iso();
        return Ok(existing.clone());
    }
    let mut wake = new_wake(
        &canonical_agent,
        canonical_task,
        "scheduled",
        WakeStatus::Pending,
        key,
        &note_text,
    );
    wake.not_before_ms = Some(due_ms);
    let out = wake.clone();
    state.wakes.push(wake);
    Ok(out)
}

fn task_reaches(state: &CompanyState, from: &str, target: &str) -> bool {
    let mut stack = vec![from.to_string()];
    let mut seen = std::collections::HashSet::new();
    while let Some(id) = stack.pop() {
        if id == target {
            return true;
        }
        if !seen.insert(id.clone()) {
            continue;
        }
        if let Some(t) = state.task(&id) {
            for blocker in &t.blocked_by_task_ids {
                stack.push(blocker.clone());
            }
        }
    }
    false
}

fn new_wake(
    agent_id: &str,
    task_id: Option<String>,
    reason: &str,
    status: WakeStatus,
    key: String,
    note: &str,
) -> Wake {
    let now = utc_now_iso();
    Wake {
        id: crate::company::ids::new_id("wke"),
        agent_id: agent_id.to_string(),
        task_id,
        reason: reason.to_string(),
        status,
        idempotency_key: key,
        note: if note.is_empty() {
            None
        } else {
            Some(note.to_string())
        },
        not_before_ms: None,
        created_at: now.clone(),
        updated_at: now,
        created_ms: crate::company::ids::now_ms(),
    }
}

/// After a run finishes, promote deferred wakes for the same (agent, task) to
/// one pending wake (or merge them into an existing pending wake).
pub fn drain_deferred_wakes(
    state: &mut CompanyState,
    agent_id: &str,
    task_id: Option<&str>,
) -> Option<String> {
    let deferred: Vec<usize> = state
        .wakes
        .iter()
        .enumerate()
        .filter(|(_, w)| w.status == WakeStatus::Deferred && same_agent_task(w, agent_id, task_id))
        .map(|(i, _)| i)
        .collect();
    if deferred.is_empty() {
        return None;
    }
    if let Some(pending) = state
        .wakes
        .iter_mut()
        .find(|w| w.status == WakeStatus::Pending && same_agent_task(w, agent_id, task_id))
    {
        let pending_id = pending.id.clone();
        for i in deferred {
            state.wakes[i].status = WakeStatus::Done;
            state.wakes[i].note = Some(format!("merged into pending wake {pending_id}"));
            state.wakes[i].updated_at = utc_now_iso();
        }
        return Some(pending_id);
    }
    let first = deferred[0];
    let mut merged_note = String::new();
    for (n, &i) in deferred.iter().enumerate() {
        let reason = state.wakes[i].reason.clone();
        if n == 0 {
            state.wakes[i].status = WakeStatus::Pending;
            state.wakes[i].updated_at = utc_now_iso();
            merged_note = format!("deferred wake promoted ({reason})");
        } else {
            state.wakes[i].status = WakeStatus::Done;
            state.wakes[i].note = Some(format!(
                "merged into promoted wake {}",
                state.wakes[first].id
            ));
            state.wakes[i].updated_at = utc_now_iso();
            merged_note.push_str(&format!(" + {reason}"));
        }
    }
    let id = state.wakes[first].id.clone();
    state.wakes[first].note = Some(merged_note);
    Some(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::company::model::{Agent, AgentHarness, CompanyState, Run};

    fn state_with_agent() -> (CompanyState, String) {
        let mut st = CompanyState::default();
        let a = Agent {
            id: "agt_1".into(),
            name: "Ada".into(),
            harness: AgentHarness::default(),
            ..Default::default()
        };
        st.agents.push(a);
        (st, "agt_1".into())
    }

    #[test]
    fn enqueue_pending_then_coalesce_and_duplicate() {
        let (mut st, aid) = state_with_agent();
        let first = enqueue_wake(&mut st, &aid, None, "manual", Some("c1"));
        assert_eq!(first.status, "pending");
        assert_eq!(st.wakes.len(), 1);
        let dup = enqueue_wake(&mut st, &aid, None, "manual", Some("c1"));
        assert_eq!(dup.status, "duplicate");
        assert_eq!(st.wakes.len(), 1);
        let other_cause = enqueue_wake(&mut st, &aid, None, "manual", Some("c2"));
        assert_eq!(other_cause.status, "coalesced");
        assert_eq!(st.wakes.len(), 1);
        assert_eq!(st.wakes[0].id, first.wake_id.unwrap());
    }

    #[test]
    fn paused_agent_is_refused() {
        let (mut st, aid) = state_with_agent();
        st.agents[0].status = AgentStatus::Paused;
        let r = enqueue_wake(&mut st, &aid, None, "manual", None);
        assert_eq!(r.status, "refused");
        assert!(st.wakes.is_empty());
    }

    #[test]
    fn running_same_task_defers_then_promotes() {
        let (mut st, aid) = state_with_agent();
        let run = Run {
            id: "run_1".into(),
            agent_id: aid.clone(),
            status: crate::company::model::RunStatus::Running,
            ..Default::default()
        };
        st.runs.push(run);
        let r = enqueue_wake(&mut st, &aid, None, "manual", Some("c1"));
        assert_eq!(r.status, "deferred");
        assert_eq!(st.wakes[0].status, WakeStatus::Deferred);
        let promoted = drain_deferred_wakes(&mut st, &aid, None);
        assert_eq!(promoted, Some(st.wakes[0].id.clone()));
        assert_eq!(st.wakes[0].status, WakeStatus::Pending);
    }

    #[test]
    fn deferred_wakes_merge_into_existing_pending() {
        let (mut st, aid) = state_with_agent();
        let run = Run {
            id: "run_1".into(),
            agent_id: aid.clone(),
            status: crate::company::model::RunStatus::Running,
            ..Default::default()
        };
        st.runs.push(run);
        let r = enqueue_wake(&mut st, &aid, None, "commented", Some("c1"));
        assert_eq!(r.status, "deferred");
        st.wakes.push(Wake {
            id: "wke_p".into(),
            agent_id: aid.clone(),
            task_id: None,
            reason: "manual".into(),
            status: WakeStatus::Pending,
            idempotency_key: "k".into(),
            note: None,
            not_before_ms: None,
            created_at: String::new(),
            updated_at: String::new(),
            created_ms: 0,
        });
        let merged = drain_deferred_wakes(&mut st, &aid, None);
        assert_eq!(merged.as_deref(), Some("wke_p"));
        assert!(st.wakes.iter().any(|w| w.status == WakeStatus::Done));
    }
}
