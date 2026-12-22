//! MCP stdio server: exposes Ultimate Harness tools to any MCP client
//! (Claude Code, Codex, Cursor, or other harnesses) with newline-delimited
//! JSON-RPC 2.0. Read-only tools are exposed by default; writes and command
//! execution require explicit flags.

use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::Path;

use crate::VERSION;
use crate::config::HarnessPaths;
use crate::sandbox::{ResolvedSandbox, SandboxMode};
use crate::tools::{self, ApprovalMode, ToolContext};
use crate::util::truncate_chars;

pub const PROTOCOL_VERSION: &str = "2024-11-05";

pub fn allowed_tool_names(allow_write: bool, allow_exec: bool) -> Vec<String> {
    let mut names: Vec<String> = tools::mcp_read_tools()
        .into_iter()
        .map(|s| s.to_string())
        .collect();
    if allow_write {
        names.extend(tools::mcp_write_tools().into_iter().map(|s| s.to_string()));
    }
    if allow_exec {
        names.extend(tools::mcp_exec_tools().into_iter().map(|s| s.to_string()));
    }
    names
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// Handle one decoded JSON-RPC message. Returns None for notifications.
pub fn handle_rpc(ctx: &ToolContext, allowed: &[String], msg: &Value) -> Option<Value> {
    let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let id = msg.get("id").cloned();
    let is_notification = id.is_none();
    if !method.is_empty() && is_notification {
        // notifications/initialized, notifications/cancelled, etc.
        return None;
    }
    let Some(id) = id else {
        return Some(rpc_error(
            Value::Null,
            -32600,
            "invalid request: missing id",
        ));
    };
    match method {
        "initialize" => Some(rpc_result(
            id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "ultimate-harness", "version": VERSION},
                "instructions": "Ultimate Harness exposes deterministic project understanding, local Code Map queries (code_find, code_explore, code_callers, code_impact, code_tests), file reads, literal search, memory recall, git inspection, skills, and (when explicitly enabled) guarded writes and build/test commands. Call project_map or code_find first for an oriented snapshot."
            }),
        )),
        "ping" => Some(rpc_result(id, json!({}))),
        "tools/list" => {
            let defs: Vec<Value> = tools::tool_definitions()
                .into_iter()
                .filter(|t| allowed.iter().any(|a| a == &t.name))
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "inputSchema": t.input_schema,
                    })
                })
                .collect();
            Some(rpc_result(id, json!({"tools": defs})))
        }
        "tools/call" => {
            let params = msg.get("params").cloned().unwrap_or(json!({}));
            let Some(name) = params.get("name").and_then(|n| n.as_str()) else {
                return Some(rpc_error(id, -32602, "invalid params: missing tool name"));
            };
            if !allowed.iter().any(|a| a == name) {
                let hint = if tools::mcp_write_tools().contains(&name) {
                    " (enable with --allow-write)"
                } else if tools::mcp_exec_tools().contains(&name) {
                    " (enable with --allow-exec)"
                } else {
                    ""
                };
                return Some(rpc_error(
                    id,
                    -32602,
                    &format!("tool not available: {name}{hint}"),
                ));
            }
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            let result = tools::execute_tool(ctx, name, &args);
            let text = truncate_chars(&result.content, 24_000);
            Some(rpc_result(
                id,
                json!({
                    "content": [{"type": "text", "text": text}],
                    "isError": result.is_error,
                }),
            ))
        }
        other => Some(rpc_error(id, -32601, &format!("method not found: {other}"))),
    }
}

pub fn parse_and_handle(ctx: &ToolContext, allowed: &[String], line: &str) -> Option<Value> {
    let msg: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => return Some(rpc_error(Value::Null, -32700, &format!("parse error: {e}"))),
    };
    handle_rpc(ctx, allowed, &msg)
}

/// Serve MCP over stdin/stdout until EOF. Never writes logs to stdout.
pub fn run_stdio(
    workspace: &Path,
    allow_write: bool,
    allow_exec: bool,
    sandbox_mode: Option<SandboxMode>,
) -> i32 {
    let root = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let paths = HarnessPaths::new(&root);
    let effective_cfg = paths.load_config().effective_for_trust(false).0;
    let requested_sandbox = sandbox_mode.unwrap_or(effective_cfg.sandbox.mode);
    let sandbox = match ResolvedSandbox::resolve(&effective_cfg.sandbox, sandbox_mode, None, &root)
    {
        Ok(s) => s,
        Err(e) => {
            eprintln!("uh mcp: {e}");
            return 1;
        }
    };
    // MCP clients are often autonomous agents; command execution is unattended
    // and must fail closed when auto resolves to no sandbox (like Campaign).
    if allow_exec {
        if let Err(e) = tools::unattended_unsandboxed_error(requested_sandbox, sandbox.backend) {
            eprintln!("uh mcp: {e}");
            return 1;
        }
    }
    let ctx = ToolContext {
        paths,
        // Read-only by default: no tools that mutate files, and tools such as
        // project_map also avoid saving reports. Writes/exec must be enabled.
        approval: if allow_write || allow_exec {
            ApprovalMode::Auto
        } else {
            ApprovalMode::ReadOnly
        },
        trusted: false,
        session_id: "mcp".into(),
        sandbox,
    };
    let allowed = allowed_tool_names(allow_write, allow_exec);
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
        if let Some(resp) = parse_and_handle(&ctx, &allowed, &line) {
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
    }
    0
}

pub fn mcp_config_json(sandbox: Option<&str>) -> String {
    let args = match sandbox.map(str::trim).filter(|s| !s.is_empty()) {
        Some(mode) => json!(["mcp", "--workspace", ".", "--sandbox", mode]),
        None => json!(["mcp", "--workspace", "."]),
    };
    let v = json!({
        "mcpServers": {
            "ultimate-harness": {
                "command": "uh",
                "args": args
            }
        }
    });
    serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn mcp_rpc_initialize_list_and_call_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::write(root.join("hello.txt"), "hello mcp\n").unwrap();
        let ctx = ToolContext {
            paths: HarnessPaths::new(&root),
            approval: ApprovalMode::Auto,
            trusted: false,
            session_id: "mcp".into(),
            sandbox: crate::sandbox::ResolvedSandbox::unsandboxed(),
        };
        let allowed = allowed_tool_names(false, false);
        let init = handle_rpc(
            &ctx,
            &allowed,
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        )
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(init["result"]["serverInfo"]["name"], "ultimate-harness");
        // Notifications produce no response.
        assert!(
            handle_rpc(
                &ctx,
                &allowed,
                &json!({"jsonrpc":"2.0","method":"notifications/initialized"})
            )
            .is_none()
        );
        let list = handle_rpc(
            &ctx,
            &allowed,
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        )
        .unwrap();
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"project_map"));
        assert!(names.contains(&"read_file"));
        for name in [
            "code_find",
            "code_explore",
            "code_callers",
            "code_impact",
            "code_tests",
        ] {
            assert!(names.contains(&name), "MCP read tools missing {name}");
        }
        assert!(!names.contains(&"write_file"));
        assert!(!names.contains(&"run_command"));
        assert!(!names.contains(&"run_test"));
        let call = handle_rpc(&ctx, &allowed, &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"read_file","arguments":{"path":"hello.txt"}}})).unwrap();
        assert_eq!(call["result"]["isError"], false);
        assert!(
            call["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("hello mcp")
        );
        // Write is refused unless enabled.
        let denied = handle_rpc(&ctx, &allowed, &json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"write_file","arguments":{"path":"x.txt","content":"x"}}})).unwrap();
        assert!(
            denied["error"]["message"]
                .as_str()
                .unwrap()
                .contains("--allow-write")
        );
        assert!(!root.join("x.txt").exists());
        // With flags, write is exposed and works; command execution too.
        let allowed_rw = allowed_tool_names(true, true);
        let list2 = handle_rpc(
            &ctx,
            &allowed_rw,
            &json!({"jsonrpc":"2.0","id":5,"method":"tools/list"}),
        )
        .unwrap();
        let names2: Vec<&str> = list2["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names2.contains(&"write_file"));
        assert!(names2.contains(&"run_command"));
        let wrote = handle_rpc(&ctx, &allowed_rw, &json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"write_file","arguments":{"path":"x.txt","content":"written"}}})).unwrap();
        assert_eq!(wrote["result"]["isError"], false);
        assert_eq!(fs::read_to_string(root.join("x.txt")).unwrap(), "written");
    }

    #[test]
    fn mcp_rejects_bad_json_and_unknown_methods() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let ctx = ToolContext {
            paths: HarnessPaths::new(&root),
            approval: ApprovalMode::Auto,
            trusted: false,
            session_id: "mcp".into(),
            sandbox: crate::sandbox::ResolvedSandbox::unsandboxed(),
        };
        let allowed = allowed_tool_names(false, false);
        let parse = parse_and_handle(&ctx, &allowed, "{oops").unwrap();
        assert_eq!(parse["error"]["code"], -32700);
        let unknown = handle_rpc(
            &ctx,
            &allowed,
            &json!({"jsonrpc":"2.0","id":9,"method":"nope"}),
        )
        .unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
    }

    #[test]
    fn config_snippet_shape() {
        let v: Value = serde_json::from_str(&mcp_config_json(None)).unwrap();
        assert_eq!(v["mcpServers"]["ultimate-harness"]["command"], "uh");
        let v2: Value = serde_json::from_str(&mcp_config_json(Some("none"))).unwrap();
        let args = v2["mcpServers"]["ultimate-harness"]["args"]
            .as_array()
            .unwrap();
        assert!(args.iter().any(|a| a == "--sandbox"));
        assert!(args.iter().any(|a| a == "none"));
    }
}
