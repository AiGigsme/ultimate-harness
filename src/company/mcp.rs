//! Stdio MCP server for a running company agent (`uh company mcp --run <id>`).
//!
//! Mirrors Flywheel's `agent-mcp`: claim-filtered built-in tools named
//! `flywheel_<name>`, per-run key validation, errors returned as tool text
//! (`isError: true`) rather than protocol errors.

use crate::VERSION;
use crate::company::model::{AgentStatus, CompanyState, Run, RunStatus};
use crate::company::store::CompanyStore;
use crate::company::tools::{AgentBinding, execute_tool_for_binding, tool_definitions};
use crate::util::sha256_hex;
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::Path;

const PROTOCOL_VERSION: &str = "2024-11-05";

fn rpc_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn load_binding(state: &CompanyState, run: &Run) -> Result<AgentBinding, String> {
    let agent = state
        .agent(&run.agent_id)
        .ok_or_else(|| format!("agent not found for run: {}", run.agent_id))?;
    if agent.status == AgentStatus::Retired {
        return Err("agent is retired".to_string());
    }
    Ok(AgentBinding {
        home: Path::new(".").to_path_buf(),
        run_id: run.id.clone(),
        agent_id: run.agent_id.clone(),
        task_id: run.task_id.clone(),
        claims: agent.claims.clone(),
    })
}

/// Validate the run key (from `--key` argument or `UH_COMPANY_API_KEY` /
/// `FLYWHEEL_API_KEY`) against the sha256 hash stored on the run.
pub fn validate_run_key(run: &Run, key: Option<&str>) -> Result<(), String> {
    let Some(expected) = run.key_hash.as_deref() else {
        return Ok(());
    };
    let provided = key
        .map(str::to_string)
        .or_else(|| std::env::var("UH_COMPANY_API_KEY").ok())
        .or_else(|| std::env::var("FLYWHEEL_API_KEY").ok())
        .unwrap_or_default();
    if provided.is_empty() {
        return Err("run requires an agent key (pass --key or set UH_COMPANY_API_KEY)".to_string());
    }
    if sha256_hex(provided.as_bytes()) != expected {
        return Err("agent key does not match this run".to_string());
    }
    Ok(())
}

pub fn run_mcp_stdio(store: &CompanyStore, run_id: &str, key: Option<&str>) -> i32 {
    let state = match store.load() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("uh company mcp: {e}");
            return 1;
        }
    };
    let Some(run) = state.runs.iter().find(|r| r.id == run_id) else {
        eprintln!("uh company mcp: run not found: {run_id}");
        return 1;
    };
    if matches!(
        run.status,
        RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled
    ) {
        eprintln!("uh company mcp: run {run_id} is finished");
        return 1;
    }
    if let Err(e) = validate_run_key(run, key) {
        eprintln!("uh company mcp: {e}");
        return 1;
    }
    let mut binding = match load_binding(&state, run) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("uh company mcp: {e}");
            return 1;
        }
    };
    binding.home = store.home.clone();
    let allowed_names: Vec<String> = tool_definitions(&binding)
        .into_iter()
        .map(|t| t.name)
        .collect();
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let resp = rpc_error(Value::Null, -32700, &format!("parse error: {e}"));
                let _ = writeln!(out, "{resp}");
                let _ = out.flush();
                continue;
            }
        };
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let id = msg.get("id").cloned();
        if id.is_none() {
            // Notification (initialized, cancelled, ...).
            continue;
        }
        let id = id.unwrap();
        let resp = match method {
            "initialize" => rpc_result(
                id,
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "uh-company", "version": VERSION},
                    "instructions": "Ultimate Harness company agent tools. Use flywheel_* tools to read and update company tasks, work products, documents and the inbox.",
                }),
            ),
            "ping" => rpc_result(id, json!({})),
            "tools/list" => {
                let tools: Vec<Value> = tool_definitions(&binding)
                    .into_iter()
                    .map(|t| {
                        json!({
                            "name": t.name,
                            "description": t.description,
                            "inputSchema": t.input_schema,
                        })
                    })
                    .collect();
                rpc_result(id, json!({"tools": tools}))
            }
            "tools/call" => {
                let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
                match params.get("name").and_then(|n| n.as_str()) {
                    None => rpc_error(id, -32602, "invalid params: missing tool name"),
                    Some(name) if !allowed_names.iter().any(|a| a == name) => {
                        rpc_error(id, -32602, &format!("tool not available: {name}"))
                    }
                    Some(name) => {
                        let args = params
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        // Re-read claims from state each call so a pause/retire is enforced live.
                        if let Ok(st) = store.load() {
                            if let Some(a) = st.agent(&binding.agent_id) {
                                binding.claims = a.claims.clone();
                            }
                        }
                        let result = execute_tool_for_binding(&binding, name, &args);
                        rpc_result(
                            id,
                            json!({
                                "content": [{"type": "text", "text": result.content}],
                                "isError": result.is_error,
                            }),
                        )
                    }
                }
            }
            other => rpc_error(id, -32601, &format!("method not found: {other}")),
        };
        if writeln!(
            out,
            "{}",
            serde_json::to_string(&resp).unwrap_or_else(|_| "{}".into())
        )
        .is_err()
        {
            break;
        }
        let _ = out.flush();
    }
    0
}
