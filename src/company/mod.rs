//! Flywheel-style company/team orchestration add-on for Ultimate Harness (M0).
//!
//! A standalone, Rust-native control plane: durable wakes, admission gates,
//! local `uh_local` agent runs through UH's provider seam, company tools over
//! MCP/in-process, claim-filtered tool access, tasks, work products, documents,
//! inbox requests, costs and budgets.

pub mod admission;
pub mod agents;
pub mod claims;
pub mod cli;
pub mod executor;
pub mod harness;
pub mod ids;
pub mod mcp;
pub mod model;
pub mod prompt;
pub mod routine;
pub mod schedule;
pub mod service;
pub mod store;
pub mod tools;
pub mod wakes;

pub use tools::{AgentBinding, execute_tool_for_binding, tool_definitions};

use crate::company::model::Agent;

/// Whether an agent's harness is configured and runnable (`uh_local`, `claude_local`,
/// `codex_local`, `process`, `http`).
pub fn harness_configured(agent: &Agent) -> bool {
    executor::company_harness_configured(agent)
}

pub fn run_cli(args: &[String]) -> i32 {
    cli::run_cli(args)
}
