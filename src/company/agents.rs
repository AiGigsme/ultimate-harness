//! Agent lifecycle helpers and role defaults for `uh company` (M0).

use crate::company::claims::preset_claims;
use crate::company::model::{
    Agent, AgentHarness, AgentStatus, CompanyState, Heartbeat, TrustPreset,
};
use crate::company::prompt::role_default_title;
use crate::util::utc_now_iso;
use serde_json::Value;

pub fn default_charter(state: &CompanyState, name: &str, role: &str) -> String {
    format!(
        "You are {name}, {role} at {}. Work only from the task you are given and the company state you can read through the flywheel tools. Be concise, do not invent facts, and finish by updating the task with a short resolution. If something blocks you, say what is missing in a comment or question.",
        state.company.name
    )
}

#[allow(clippy::too_many_arguments)]
pub fn hire_agent(
    state: &mut CompanyState,
    name: &str,
    role: &str,
    title: Option<&str>,
    charter: Option<&str>,
    harness_kind: &str,
    harness_config: Value,
    trust_preset: TrustPreset,
    heartbeat: Heartbeat,
) -> Result<Agent, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("agent name is required".to_string());
    }
    crate::company::harness::validate_config(harness_kind, &harness_config)?;
    let now = utc_now_iso();
    let agent = Agent {
        id: crate::company::ids::new_id("agt"),
        name: name.to_string(),
        role: role.trim().to_string(),
        title: title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| role_default_title(role)),
        charter: charter
            .map(str::to_string)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| default_charter(state, name, role)),
        status: AgentStatus::Active,
        harness: AgentHarness {
            kind: harness_kind.to_string(),
            config: harness_config,
        },
        heartbeat,
        trust_preset,
        claims: preset_claims(trust_preset),
        pause_reason: None,
        last_error: None,
        created_at: now.clone(),
        updated_at: now,
        created_ms: crate::company::ids::now_ms(),
    };
    state.agents.push(agent.clone());
    Ok(agent)
}

pub fn set_status(
    state: &mut CompanyState,
    agent_ref: &str,
    status: AgentStatus,
) -> Result<Agent, String> {
    let agent = state
        .agent_mut(agent_ref)
        .ok_or_else(|| format!("agent not found: {agent_ref}"))?;
    agent.status = status;
    agent.pause_reason = if status == AgentStatus::Paused {
        Some("manual".to_string())
    } else {
        None
    };
    agent.updated_at = utc_now_iso();
    Ok(agent.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::company::model::CompanyState;

    #[test]
    fn hire_and_status() {
        let mut st = CompanyState::default();
        let a = hire_agent(
            &mut st,
            "Ada",
            "engineer",
            None,
            None,
            "uh_local",
            serde_json::json!({}),
            TrustPreset::Standard,
            Heartbeat::default(),
        )
        .unwrap();
        assert!(a.id.starts_with("agt_"));
        assert_eq!(a.title, "Engineer");
        assert!(a.claims.iter().any(|c| c == "discovery:tasks:read"));
        let paused = set_status(&mut st, &a.id, AgentStatus::Paused).unwrap();
        assert_eq!(paused.status, AgentStatus::Paused);
        let bob = hire_agent(
            &mut st,
            "Bob",
            "general",
            None,
            None,
            "claude_local",
            serde_json::json!({"allowUnsandboxed": true}),
            TrustPreset::Standard,
            Heartbeat::default(),
        )
        .unwrap();
        assert_eq!(bob.harness.kind, "claude_local");
        assert!(
            hire_agent(
                &mut st,
                "Cara",
                "general",
                None,
                None,
                "bogus_harness",
                serde_json::json!({}),
                TrustPreset::Standard,
                Heartbeat::default(),
            )
            .is_err()
        );
        assert!(
            hire_agent(
                &mut st,
                "Dan",
                "general",
                None,
                None,
                "process",
                serde_json::json!({}),
                TrustPreset::Standard,
                Heartbeat::default(),
            )
            .is_err()
        );
    }
}
