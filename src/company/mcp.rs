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
use std::io::{self, BufRead, Read, Write};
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

/// Longest request line accepted from an agent.
const MAX_LINE: u64 = 4 * 1024 * 1024;

pub fn run_mcp_stdio(store: &CompanyStore, run_id: &str, key: Option<&str>) -> i32 {
    #[cfg(unix)]
    if let Some(socket) = std::env::var_os(SOCKET_VAR).filter(|v| !v.is_empty()) {
        // Sandboxed agent: company data is out of reach here, so relay to the
        // UH process that runs it.
        return match broker::relay_stdio(Path::new(&socket), key) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("uh company mcp: {e}");
                1
            }
        };
    }
    let binding = match open_run(store, run_id, key) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("uh company mcp: {e}");
            return 1;
        }
    };
    serve_mcp(store, binding, io::stdin().lock(), io::stdout().lock());
    0
}

/// Check that the run is active and the key is its own, and bind its agent.
fn open_run(store: &CompanyStore, run_id: &str, key: Option<&str>) -> Result<AgentBinding, String> {
    let state = store.load()?;
    let run = state
        .runs
        .iter()
        .find(|r| r.id == run_id)
        .ok_or_else(|| format!("run not found: {run_id}"))?;
    if matches!(
        run.status,
        RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled
    ) {
        return Err(format!("run {run_id} is finished"));
    }
    validate_run_key(run, key)?;
    let mut binding = load_binding(&state, run)?;
    binding.home = store.home.clone();
    Ok(binding)
}

/// Serve MCP requests line by line until the client hangs up.
fn serve_mcp(
    store: &CompanyStore,
    mut binding: AgentBinding,
    mut input: impl BufRead,
    mut out: impl Write,
) {
    let allowed_names: Vec<String> = tool_definitions(&binding)
        .into_iter()
        .map(|t| t.name)
        .collect();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match (&mut input).take(MAX_LINE).read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) if n as u64 == MAX_LINE && !buf.ends_with(b"\n") => break,
            Ok(_) => {}
        }
        let line = String::from_utf8_lossy(&buf);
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
}

/// Set for sandboxed agents: `uh company mcp` relays to this socket instead of
/// opening the company home.
pub const SOCKET_VAR: &str = "UH_COMPANY_SOCKET";

/// Company tools for a sandboxed agent. The agent's sandbox hides the company
/// home; UH serves the claim-checked tools for its one run on a Unix socket.
#[cfg(unix)]
pub mod broker {
    use super::*;
    use std::collections::HashMap;
    use std::io::BufReader;
    use std::net::Shutdown;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::Duration;

    const MAX_CLIENTS: usize = 16;

    pub struct Broker {
        pub socket: PathBuf,
        stop: Arc<AtomicBool>,
        /// Open connections, so the end of the run can hang up on them.
        clients: Arc<Mutex<HashMap<usize, UnixStream>>>,
        accept: Option<JoinHandle<()>>,
    }

    impl Broker {
        pub fn start(store: &CompanyStore, run_id: &str, socket: PathBuf) -> Result<Self, String> {
            let listener = UnixListener::bind(&socket)
                .map_err(|e| format!("bind {}: {e}", socket.display()))?;
            listener
                .set_nonblocking(true)
                .map_err(|e| format!("company tools socket: {e}"))?;
            let stop = Arc::new(AtomicBool::new(false));
            let clients: Arc<Mutex<HashMap<usize, UnixStream>>> = Arc::default();
            let accept = std::thread::spawn({
                let (stop, clients) = (stop.clone(), clients.clone());
                let (store, run_id) = (store.clone(), run_id.to_string());
                move || {
                    let mut next_id = 0usize;
                    while !stop.load(Ordering::SeqCst) {
                        let Ok((stream, _)) = listener.accept() else {
                            std::thread::sleep(Duration::from_millis(20));
                            continue;
                        };
                        let Ok(copy) = stream.try_clone() else {
                            continue;
                        };
                        if stream.set_nonblocking(false).is_err() {
                            continue;
                        }
                        let id = next_id;
                        next_id += 1;
                        {
                            let mut open = clients.lock().unwrap_or_else(|e| e.into_inner());
                            if open.len() >= MAX_CLIENTS {
                                continue;
                            }
                            open.insert(id, copy);
                        }
                        let (store, run_id, clients) =
                            (store.clone(), run_id.clone(), clients.clone());
                        std::thread::spawn(move || {
                            let _ = serve_client(&store, &run_id, &stream);
                            // Drop every handle so the client sees the end. macOS
                            // may refuse shutdown() once the client half-closed.
                            let _ = stream.shutdown(Shutdown::Write);
                            clients
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .remove(&id);
                        });
                    }
                }
            });
            Ok(Self {
                socket,
                stop,
                clients,
                accept: Some(accept),
            })
        }
    }

    impl Drop for Broker {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(h) = self.accept.take() {
                let _ = h.join();
            }
            for c in self
                .clients
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .values()
            {
                let _ = c.shutdown(Shutdown::Both);
            }
        }
    }

    /// First line is the run key; the answer is `ok` or an error, then MCP.
    fn serve_client(store: &CompanyStore, run_id: &str, stream: &UnixStream) -> io::Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut key = String::new();
        (&mut reader).take(1024).read_line(&mut key)?;
        let mut out = stream;
        match open_run(store, run_id, Some(key.trim())) {
            Ok(binding) => {
                writeln!(out, "ok")?;
                serve_mcp(store, binding, reader, out);
            }
            Err(e) => writeln!(out, "{e}")?,
        }
        Ok(())
    }

    pub(super) fn relay_stdio(socket: &Path, key: Option<&str>) -> Result<(), String> {
        let key = key
            .map(str::to_string)
            .or_else(|| std::env::var("UH_COMPANY_API_KEY").ok())
            .or_else(|| std::env::var("FLYWHEEL_API_KEY").ok())
            .unwrap_or_default();
        let fail = |e: io::Error| format!("company tools socket {}: {e}", socket.display());
        let mut stream = UnixStream::connect(socket).map_err(fail)?;
        writeln!(stream, "{}", key.trim()).map_err(fail)?;
        let mut reader = BufReader::new(stream.try_clone().map_err(fail)?);
        let mut hello = String::new();
        reader.read_line(&mut hello).map_err(fail)?;
        if hello.trim() != "ok" {
            return Err(hello.trim().to_string());
        }
        std::thread::spawn(move || {
            let _ = io::copy(&mut io::stdin().lock(), &mut stream);
            let _ = stream.shutdown(Shutdown::Write);
        });
        let mut out = io::stdout().lock();
        let mut buf = Vec::new();
        while reader.read_until(b'\n', &mut buf).map_err(fail)? > 0 {
            if out.write_all(&buf).and_then(|()| out.flush()).is_err() {
                break;
            }
            buf.clear();
        }
        Ok(())
    }
}
