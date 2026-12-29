//! Prompt builder for company runs, ported from Flywheel's ordered prompt
//! sections (`apps/server/src/runtime/prompt/`), trimmed to M0 entities.

use crate::company::model::{Agent, CompanyState, Run, Task, TaskStatus};
use crate::company::tools::specs;

pub fn role_default_title(role: &str) -> String {
    match role.trim().to_ascii_lowercase().as_str() {
        "ceo" => "CEO",
        "cto" => "CTO",
        "cmo" => "CMO",
        "cfo" => "CFO",
        "security" => "Security Lead",
        "engineer" => "Engineer",
        "designer" => "Designer",
        "pm" => "Product Manager",
        "qa" => "QA Engineer",
        "devops" => "DevOps Engineer",
        "researcher" => "Researcher",
        _ => "Generalist",
    }
    .to_string()
}

pub fn system_prompt(state: &CompanyState, agent: &Agent) -> String {
    format!(
        "You are {}, {} at {}.\n\n{}\n\nYou operate through the `flywheel_*` tools. Read the task, do the work, keep durable notes and deliverables in documents/deliverables, and report back through comments and task status. Never claim an action you did not perform with a tool.",
        agent.name, agent.title, state.company.name, agent.charter
    )
}

fn task_line(t: &Task, state: &CompanyState) -> String {
    let assignee = match &t.assignee {
        Some(a) => format!(
            "{}:{}",
            match a.kind {
                crate::company::model::ActorKind::Agent => "agent",
                crate::company::model::ActorKind::User => "user",
                crate::company::model::ActorKind::System => "system",
            },
            agent_name_if_any(state, &a.id)
        ),
        None => "(unassigned)".to_string(),
    };
    format!(
        "- {} [{}] {} (assignee: {})",
        t.identifier,
        t.status.as_str(),
        t.title,
        assignee
    )
}

fn agent_name_if_any(state: &CompanyState, id: &str) -> String {
    state
        .agents
        .iter()
        .find(|a| a.id == id)
        .map(|a| a.name.clone())
        .unwrap_or_else(|| id.to_string())
}

pub fn build_run_prompt(
    state: &CompanyState,
    agent: &Agent,
    run: &Run,
    task: Option<&Task>,
) -> String {
    let mut out: Vec<String> = Vec::new();
    out.push(format!("# {} — run {}", state.company.name, run.id));
    out.push(String::new());

    // Wake section.
    out.push("## Why you are running".to_string());
    out.push(format!(
        "You were woken with reason `{}`{}.",
        run.wake_reason,
        task.map(|t| format!(" for task {}", t.identifier))
            .unwrap_or_default()
    ));
    out.push(String::new());

    // Agent / team.
    out.push("## You".to_string());
    out.push(format!("{} — {} ({})", agent.name, agent.title, agent.role));
    out.push("Your claims:".to_string());
    out.push(format!("- {}", agent.claims.join(", ")));
    out.push(String::new());

    // Task section.
    if let Some(t) = task {
        out.push("## Your task".to_string());
        out.push(task_line(t, state));
        if !t.description.trim().is_empty() {
            out.push(String::new());
            out.push(t.description.clone());
        }
        if let Some(skill) = &t.skill {
            out.push(format!(
                "\nThis task uses skill `{skill}`. Read it with flywheel_get_skill."
            ));
        }
        if let Some(res) = &t.resolution {
            out.push(format!("\nCurrent resolution: {res}"));
        }
        if let Some(reason) = &t.blocked_reason {
            out.push(format!("\nBlocked: {reason}"));
            if !t.blocked_by_task_ids.is_empty() {
                let waits: Vec<String> = t
                    .blocked_by_task_ids
                    .iter()
                    .map(|id| {
                        state
                            .task(id)
                            .map(|b| format!("{} [{}]", b.identifier, b.status.as_str()))
                            .unwrap_or_else(|| id.clone())
                    })
                    .collect();
                out.push(format!("Waiting on: {}", waits.join(", ")));
            }
        }
        if let Some(orig_id) = &t.review_of_task_id {
            let orig_label = state
                .task(orig_id)
                .map(|o| format!("{} ({})", o.identifier, o.title))
                .unwrap_or_else(|| orig_id.clone());
            out.push(format!(
                "\nThis is a review task for {orig_label}. To approve, mark this review task done with a resolution (the author task is completed). To send it back, call flywheel_request_task_changes with authorTaskId \"{orig_id}\" and clear instructions."
            ));
        }
        if t.status == TaskStatus::InReview {
            out.push("\nThis task is in review. Wait for the reviewer or a person; do not mark in_review via update_task.".to_string());
        }
        out.push(String::new());
        let children: Vec<&Task> = state
            .tasks
            .iter()
            .filter(|c| c.parent_task_id.as_deref() == Some(t.id.as_str()))
            .collect();
        if !children.is_empty() {
            out.push("### Subtasks".to_string());
            for c in children.iter().take(30) {
                out.push(task_line(c, state));
            }
            out.push(String::new());
        }
        let open_blockers: Vec<&Task> = t
            .blocked_by_task_ids
            .iter()
            .filter_map(|id| state.task(id))
            .filter(|b| b.status.is_open())
            .collect();
        if !open_blockers.is_empty() {
            out.push("### Open blockers".to_string());
            for b in open_blockers {
                out.push(task_line(b, state));
            }
            out.push(String::new());
        }
    } else {
        out.push("## Your work".to_string());
        out.push("No task is bound to this run. Read your inbox with flywheel_inbox and pick an actionable task, or report that there is nothing to do.".to_string());
        out.push(String::new());
    }

    // Work product section.
    if let Some(wp) = task
        .and_then(|t| t.work_product_id.as_deref())
        .and_then(|id| state.work_product(id))
    {
        out.push("## Work product".to_string());
        out.push(format!("- Title: {}", wp.title));
        out.push(format!("- Stage: {}", wp.stage_key));
        if let Some(wt) = state.wp_type(&wp.type_id) {
            out.push(format!("- Type: {} ({})", wt.name, wt.key));
            let stages: Vec<String> = wt
                .stages
                .iter()
                .map(|s| {
                    format!(
                        "{} ({}){}",
                        s.key,
                        s.name,
                        s.owner_agent_id
                            .as_ref()
                            .map(|id| format!(", owner {}", agent_name_if_any(state, id)))
                            .unwrap_or_default()
                    )
                })
                .collect();
            out.push(format!("- Stages: {}", stages.join(" -> ")));
            if let Some(stage) = wt.stages.iter().find(|s| s.key == wp.stage_key) {
                if !stage.description.is_empty() {
                    out.push(format!("- Stage description: {}", stage.description));
                }
            }
        }
        if wp.fields.as_object().is_some_and(|m| !m.is_empty()) {
            out.push(format!(
                "- Fields: {}",
                serde_json::to_string(&wp.fields).unwrap_or_default()
            ));
        }
        out.push(String::new());
    }

    // Rules.
    let rules: Vec<&crate::company::model::Rule> =
        state.rules.iter().filter(|r| r.active).collect();
    if !rules.is_empty() {
        out.push("## Rules".to_string());
        for r in rules {
            out.push(format!("- {}", r.text));
        }
        out.push(String::new());
    }

    // North star, goals and running experiments.
    if let Some(ns) = state.active_north_star() {
        out.push("## North star".to_string());
        out.push(ns.statement.clone());
        if !ns.body.trim().is_empty() {
            out.push(ns.body.clone());
        }
        for key in &ns.measure_keys {
            let latest = state
                .readings
                .iter()
                .filter(|r| r.measure_key == *key)
                .max_by_key(|r| r.read_at_ms);
            let label = state
                .measure(key)
                .map(|m| format!("{} ({})", m.name, m.unit))
                .unwrap_or_else(|| key.clone());
            match latest {
                Some(r) => out.push(format!(
                    "- {key} — {label}: current {} (read {})",
                    r.value, r.read_at
                )),
                None => out.push(format!("- {key} — {label}: no readings yet")),
            }
        }
        out.push(String::new());
    }
    let active_goals: Vec<&crate::company::model::Goal> = state
        .goals
        .iter()
        .filter(|g| g.status == "active")
        .collect();
    if !active_goals.is_empty() {
        out.push("## Active goals".to_string());
        for g in active_goals {
            let latest = state
                .readings
                .iter()
                .filter(|r| r.measure_key == g.measure_key)
                .max_by_key(|r| r.read_at_ms)
                .map(|r| format!(", latest reading {}", r.value))
                .unwrap_or_default();
            out.push(format!(
                "- {} ({}) target {} by {} [status {}{}]",
                g.title, g.measure_key, g.target, g.end_on, g.status, latest
            ));
        }
        out.push(String::new());
    }
    let running_exps: Vec<&crate::company::model::Experiment> = state
        .experiments
        .iter()
        .filter(|e| e.status == "running")
        .collect();
    if !running_exps.is_empty() {
        out.push("## Running experiments".to_string());
        for e in running_exps {
            out.push(format!(
                "- {} ({}) measure {} values {} vs {} review on {}",
                e.question,
                e.id,
                e.measure_key,
                e.values.first().map(String::as_str).unwrap_or(""),
                e.values.get(1).map(String::as_str).unwrap_or(""),
                e.review_on
            ));
        }
        out.push(String::new());
    }

    // Skills.
    if !state.skills.is_empty() {
        out.push("## Skills".to_string());
        out.push(
            "Skills are instructions. Use flywheel_get_skill to read one before doing that work."
                .to_string(),
        );
        for s in &state.skills {
            out.push(format!("- {}: {}", s.slug, s.description));
        }
        out.push(String::new());
    }

    // Tools section.
    out.push("## Tools".to_string());
    out.push("The tools with the `flywheel_` prefix are the company tools available to you. Use them to read state and record results; do not describe actions without calling them.".to_string());
    for spec in specs() {
        if crate::company::claims::holds_claims(&agent.claims, spec.claims) {
            out.push(format!(
                "- flywheel_{}: {} — {}",
                spec.name, spec.title, spec.description
            ));
        }
    }
    out.push(String::new());

    // Thread section.
    if let Some(t) = task {
        let mut comments: Vec<&crate::company::model::Comment> = state
            .comments
            .iter()
            .filter(|c| c.task_id == t.id)
            .collect();
        comments.sort_by_key(|c| c.created_ms);
        if !comments.is_empty() {
            out.push("## Recent comments".to_string());
            let start = comments.len().saturating_sub(20);
            for c in &comments[start..] {
                out.push(format!(
                    "{} ({}): {}",
                    c.author.label(),
                    c.created_at,
                    c.body
                ));
            }
            out.push(String::new());
        }
        let docs: Vec<&crate::company::model::Document> = state
            .documents
            .iter()
            .filter(|d| d.owner_kind == "task" && d.owner_id == t.id)
            .collect();
        if !docs.is_empty() {
            out.push("## Task documents".to_string());
            for d in docs {
                out.push(format!(
                    "- {} ({}): {} ({} chars, revision {})",
                    d.key,
                    d.id,
                    d.title,
                    d.body.chars().count(),
                    d.revision
                ));
            }
            out.push(String::new());
        }
    }

    // This run.
    out.push("## This run".to_string());
    out.push(format!("- Run id: {}", run.id));
    out.push(format!(
        "- Task id: {}",
        task.map(|t| t.id.as_str()).unwrap_or("(none)")
    ));
    out.push("- When your work is complete: call flywheel_update_task with status `done` and a one-sentence `resolution` (and write the deliverable first if this task belongs to a work product). For partial progress, post a comment with flywheel_report_progress. If a person's choice is needed, use flywheel_ask_user_questions or flywheel_request_approval.".to_string());
    out.push(
        "- Finish with a short summary of what you did. Do not claim actions you did not perform."
            .to_string(),
    );
    let open: Vec<&Task> = state
        .tasks
        .iter()
        .filter(|t| {
            t.status.is_actionable() && t.assignee.as_ref().is_some_and(|a| a.id == agent.id)
        })
        .collect();
    if !open.is_empty() {
        out.push(String::new());
        out.push("Your open actionable tasks:".to_string());
        for t in open.iter().take(20) {
            out.push(task_line(t, state));
        }
    }
    out.push(String::new());
    out.join("\n")
}

pub fn task_is_actionable_for(_state: &CompanyState, agent_id: &str, task: &Task) -> bool {
    task.status == TaskStatus::Todo
        || (task.status == TaskStatus::InProgress
            && task.assignee.as_ref().is_some_and(|a| a.id == agent_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::company::model::{Agent, CompanyState, Run, Task};

    #[test]
    fn prompt_has_core_sections() {
        let mut st = CompanyState::default();
        let a = Agent {
            id: "agt_1".into(),
            name: "Ada".into(),
            title: "Engineer".into(),
            charter: "Do good work.".into(),
            claims: crate::company::claims::standard_claims(),
            ..Default::default()
        };
        st.agents.push(a.clone());
        let t = Task {
            id: "tsk_1".into(),
            identifier: "CO-1".into(),
            title: "Write spec".into(),
            assignee: Some(crate::company::model::Actor::agent("agt_1")),
            ..Default::default()
        };
        let run = Run {
            id: "run_1".into(),
            agent_id: "agt_1".into(),
            task_id: Some("tsk_1".into()),
            ..Default::default()
        };
        let p = build_run_prompt(&st, &a, &run, Some(&t));
        for needle in [
            "Why you are running",
            "Your task",
            "Tools",
            "flywheel_add_comment",
            "This run",
            "CO-1",
        ] {
            assert!(p.contains(needle), "missing {needle}");
        }
        let sp = system_prompt(&st, &a);
        assert!(sp.contains("Ada"));
        assert!(sp.contains("Do good work."));
    }
}
