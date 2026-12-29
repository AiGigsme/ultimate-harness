//! MCP client: consume external MCP stdio servers configured in
//! `.harness/mcp_servers.json` (trusted workspaces only) and expose their tools
//! to the agent as `mcp_<server>__<tool>`.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use crate::VERSION;
use crate::config::HarnessPaths;
use crate::tools::ToolDefinition;
use crate::util::truncate_chars;

/// Connections presets for `.harness/mcp_servers.json`.
#[derive(Clone, Debug, Serialize)]
pub struct McpPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub command: &'static str,
    pub args: &'static [&'static str],
    pub notes: &'static str,
}

pub const PRESETS: &[McpPreset] = &[McpPreset {
    id: "spannercg",
    name: "spannercg",
    command: "spannercg",
    args: &["serve", "--mcp"],
    notes: "Optional SpannerCG bridge: when your team runs a SpannerCG index, adds spannercg_explore next to UH's local Code Map tools",
}];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ServersFile {
    #[serde(default)]
    servers: Vec<McpServerConfig>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct McpTool {
    pub exposed_name: String,
    pub server: String,
    pub tool_name: String,
    pub description: String,
    pub input_schema: Value,
    /// For cli-kind adopted tools: the registry slug (handled without a
    /// persistent MCP server process).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopted_cli: Option<String>,
    /// Hosted site (sites.json) this tool belongs to; called over HTTP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Load and validate `.harness/mcp_servers.json`.
pub fn load_server_configs(paths: &HarnessPaths) -> Result<Vec<McpServerConfig>, String> {
    let path = paths.dir.join("mcp_servers.json");
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let file: ServersFile =
        serde_json::from_str(&text).map_err(|e| format!("invalid {}: {e}", path.display()))?;
    let mut seen = std::collections::HashSet::new();
    for s in &file.servers {
        let name = s.name.trim();
        if name.is_empty()
            || name.len() > 32
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(format!(
                "MCP server name `{}` must be 1-32 chars of letters, digits, `_`, or `-`",
                s.name
            ));
        }
        if s.command.trim().is_empty() {
            return Err(format!(
                "MCP server `{name}` requires a non-empty `command`"
            ));
        }
        if !seen.insert(name.to_string()) {
            return Err(format!(
                "duplicate MCP server `{name}` in .harness/mcp_servers.json"
            ));
        }
    }
    Ok(file.servers.into_iter().filter(|s| s.enabled).collect())
}

/// Time allowed for `initialize` / `tools/list` (first runs may download the
/// server through npx or uvx).
const START_TIMEOUT: Duration = Duration::from_secs(120);
const CALL_TIMEOUT_VAR: &str = "HARNESS_MCP_TIMEOUT_SECS";

fn call_timeout() -> Duration {
    let secs = std::env::var(CALL_TIMEOUT_VAR)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(300);
    Duration::from_secs(secs.clamp(1, 3600))
}

fn read_lines(stdout: ChildStdout) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if tx.send(String::from_utf8_lossy(&buf).into_owned()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    rx
}

pub struct McpClient {
    server: String,
    child: Child,
    stdin: ChildStdin,
    /// Lines from the server, read on a separate thread so waits can time out.
    lines: Receiver<String>,
    timeout: Duration,
    next_id: u64,
}

impl McpClient {
    pub fn start(
        server: &str,
        command: &str,
        args: &[String],
        env: &HashMap<String, String>,
        root: &Path,
    ) -> Result<(Self, Vec<McpTool>), String> {
        let mut cmd = Command::new(command);
        cmd.args(args).current_dir(root);
        // Do not leak harness/provider API keys to project-configured MCP servers;
        // only the manifest's explicit `env` entries are passed.
        crate::exec::strip_secret_env(&mut cmd);
        cmd.envs(env);
        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn MCP server `{server}` ({command}): {e}"))?;
        Self::finish_start(server, child)
    }

    /// Start a server from an already sandbox-wrapped argv/env (adopted tools).
    pub fn start_program(
        server: &str,
        program: &str,
        args: &[String],
        env: &[(String, String)],
        cwd: &Path,
    ) -> Result<(Self, Vec<McpTool>), String> {
        let mut cmd = Command::new(program);
        cmd.args(args).current_dir(cwd);
        crate::exec::strip_secret_env(&mut cmd);
        for (k, v) in env {
            cmd.env(k, v);
        }
        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn adopted MCP server `{server}` ({program}): {e}"))?;
        Self::finish_start(server, child)
    }

    fn finish_start(server: &str, mut child: Child) -> Result<(Self, Vec<McpTool>), String> {
        let stdin = child.stdin.take().ok_or("MCP server missing stdin")?;
        let stdout = child.stdout.take().ok_or("MCP server missing stdout")?;
        let mut client = Self {
            server: server.to_string(),
            child,
            stdin,
            lines: read_lines(stdout),
            timeout: START_TIMEOUT.min(call_timeout()),
            next_id: 1,
        };
        let init = client.request(
            "initialize",
            json!({"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "ultimate-harness", "version": VERSION}}),
        )?;
        let _ = init;
        client.notify("notifications/initialized", json!({}))?;
        let list = client.request("tools/list", json!({}))?;
        client.timeout = call_timeout();
        let mut tools = Vec::new();
        for t in list
            .get("tools")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default()
        {
            let Some(tool_name) = t.get("name").and_then(|n| n.as_str()) else {
                continue;
            };
            if tool_name.is_empty() {
                continue;
            }
            let mut exposed = format!("mcp_{}__{}", sanitize(server), sanitize(tool_name));
            if exposed.len() > 64 {
                exposed.truncate(64);
            }
            tools.push(McpTool {
                exposed_name: exposed,
                server: server.to_string(),
                tool_name: tool_name.to_string(),
                description: t
                    .get("description")
                    .and_then(|d| d.as_str())
                    .unwrap_or("")
                    .to_string(),
                input_schema: t
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
                adopted_cli: None,
                site: None,
            });
        }
        Ok((client, tools))
    }

    fn write_message(&mut self, msg: &Value) -> Result<(), String> {
        let line = serde_json::to_string(msg).map_err(|e| e.to_string())?;
        writeln!(self.stdin, "{line}")
            .map_err(|e| format!("write to MCP server `{}`: {e}", self.server))?;
        self.stdin
            .flush()
            .map_err(|e| format!("flush to MCP server `{}`: {e}", self.server))
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        self.write_message(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.write_message(
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        )?;
        let deadline = Instant::now() + self.timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = match self.lines.recv_timeout(left) {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => {
                    // The request may still finish; a late reply is skipped by id.
                    let _ = self.notify(
                        "notifications/cancelled",
                        json!({"requestId": id, "reason": "timeout"}),
                    );
                    return Err(format!(
                        "MCP server `{}` did not answer `{method}` within {}s (set {CALL_TIMEOUT_VAR} to change this)",
                        self.server,
                        self.timeout.as_secs()
                    ));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(format!(
                        "MCP server `{}` closed stdout before responding to `{method}`",
                        self.server
                    ));
                }
            };
            let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if v.get("id").and_then(|i| i.as_u64()) != Some(id) {
                continue;
            }
            if let Some(err) = v.get("error") {
                return Err(format!(
                    "MCP server `{}` error for `{method}`: {err}",
                    self.server
                ));
            }
            return Ok(v.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    pub fn server_name(&self) -> &str {
        &self.server
    }

    pub fn call_tool(&mut self, tool_name: &str, arguments: &Value) -> Result<String, String> {
        let result = self.request(
            "tools/call",
            json!({"name": tool_name, "arguments": arguments}),
        )?;
        let mut out = String::new();
        if let Some(arr) = result.get("content").and_then(|c| c.as_array()) {
            for item in arr {
                if let Some(text) = item.get("text").and_then(|t| t.as_str()) {
                    out.push_str(text);
                    out.push('\n');
                }
            }
        }
        if out.trim().is_empty() {
            out = result.to_string();
        }
        if result
            .get("isError")
            .and_then(|b| b.as_bool())
            .unwrap_or(false)
        {
            return Err(format!(
                "MCP tool error: {}",
                truncate_chars(out.trim(), 2000)
            ));
        }
        Ok(truncate_chars(out.trim_end(), 12_000))
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct McpRegistry {
    pub clients: Vec<McpClient>,
    pub tools: Vec<McpTool>,
    pub definitions: Vec<ToolDefinition>,
}

/// Start all configured MCP servers. Caller must only invoke for trusted
/// workspaces; untrusted repos must not be allowed to launch project commands.
/// `unattended`: an Auto-approval run (Constructor workers, campaigns). Those
/// only get tools of sites set to "auto"; tools they could not call would
/// only fill the prompt.
pub fn start_registry(paths: &HarnessPaths, unattended: bool) -> Result<McpRegistry, String> {
    let configs = load_server_configs(paths)?;
    let mut clients = Vec::new();
    let mut tools = Vec::new();
    for cfg in configs {
        let (client, server_tools) =
            McpClient::start(&cfg.name, &cfg.command, &cfg.args, &cfg.env, &paths.root)?;
        clients.push(client);
        tools.extend(server_tools);
    }
    // v0.17: load adopted probe/adopted servers in trusted workspaces.
    let trusted = crate::config::is_trusted(&paths.root);
    if trusted {
        let (eff, _) = paths.load_config().effective_for_trust(trusted);
        let home = crate::util::harness_home();
        if let Ok(entries) = crate::adopted::load_registry_at(&home) {
            for entry in entries {
                if !matches!(entry.status.as_str(), "probation" | "adopted") {
                    continue;
                }
                if eff.adopted.disabled.iter().any(|d| d == &entry.slug) {
                    continue;
                }
                if entry.manifest.kind == "cli" {
                    tools.push(McpTool {
                        exposed_name: crate::adopted::adopted_cli_tool_name(&entry.slug),
                        server: format!("adopted_{}", entry.slug),
                        tool_name: "run".to_string(),
                        description: entry.manifest.description.clone(),
                        input_schema: json!({
                            "type": "object",
                            "properties": {"args": {"type": "array", "items": {"type": "string"}}}
                        }),
                        adopted_cli: Some(entry.slug.clone()),
                        site: None,
                    });
                    continue;
                }
                let server = format!("adopted_{}", entry.slug);
                match crate::adopted::prepare_adopted_launch(
                    &entry,
                    &eff.sandbox,
                    &paths.root,
                    &home,
                    &[],
                ) {
                    Ok(launch) => {
                        match McpClient::start_program(
                            &server,
                            &launch.program,
                            &launch.args,
                            &launch.env,
                            &launch.cwd,
                        ) {
                            Ok((client, mut st)) => {
                                for t in &mut st {
                                    t.exposed_name = crate::adopted::adopted_exposed_name(
                                        &entry.slug,
                                        &t.tool_name,
                                    );
                                }
                                clients.push(client);
                                tools.extend(st);
                            }
                            Err(e) => {
                                crate::adopted::log_adopted_event(
                                    paths,
                                    json!({"type": "adopted_refused", "slug": entry.slug, "detail": e}),
                                );
                            }
                        }
                    }
                    Err(e) => {
                        let typ = if e.contains("tampered") {
                            "adopted_tamper"
                        } else {
                            "adopted_refused"
                        };
                        crate::adopted::log_adopted_event(
                            paths,
                            json!({"type": typ, "slug": entry.slug, "detail": e}),
                        );
                    }
                }
            }
        }
    }
    // v0.20: signed-in hosted sites (user-level sites.json, cached tool lists).
    if trusted || crate::config::is_trusted_harness_worktree(&paths.root) {
        tools.extend(crate::sites::agent_tools(
            &crate::util::harness_home(),
            unattended,
        ));
    }
    let mut defs = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for t in &tools {
        if !seen.insert(t.exposed_name.clone()) {
            return Err(format!(
                "duplicate exposed MCP tool name `{}`",
                t.exposed_name
            ));
        }
        defs.push(ToolDefinition {
            name: t.exposed_name.clone(),
            description: format!(
                "[{}] {}{}",
                if t.server.starts_with("adopted_") {
                    "adopted".to_string()
                } else {
                    t.server.clone()
                },
                if t.description.is_empty() {
                    t.tool_name.clone()
                } else {
                    t.description.clone()
                },
                if t.site.is_some() {
                    " (hosted site tool)"
                } else {
                    " (external MCP tool; approval-gated)"
                }
            ),
            input_schema: t.input_schema.clone(),
        });
    }
    Ok(McpRegistry {
        clients,
        tools,
        definitions: defs,
    })
}

/// Resolve a `.harness/mcp_servers.json` path for docs/tests.
pub fn servers_config_path(paths: &HarnessPaths) -> PathBuf {
    paths.dir.join("mcp_servers.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_mcp_server_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let paths = HarnessPaths::new(&root);
        fs::create_dir_all(&paths.dir).unwrap();
        let f = servers_config_path(&paths);
        for bad in [
            "{bad",
            r#"{"servers":[{"name":"","command":"x"}]}"#,
            r#"{"servers":[{"name":"bad name","command":"x"}]}"#,
            r#"{"servers":[{"name":"ok","command":""}]}"#,
            r#"{"servers":[{"name":"dup","command":"x"},{"name":"dup","command":"y"}]}"#,
        ] {
            fs::write(&f, bad).unwrap();
            assert!(load_server_configs(&paths).is_err(), "should reject {bad}");
        }
        fs::write(&f, r#"{"servers":[{"name":"ok","command":"python3","enabled":false},{"name":"on","command":"python3","args":["x.py"]}]}"#).unwrap();
        let cfgs = load_server_configs(&paths).unwrap();
        assert_eq!(cfgs.len(), 1);
        assert_eq!(cfgs[0].name, "on");
    }

    #[test]
    fn silent_server_times_out_instead_of_hanging() {
        // Answers initialize and tools/list, then ignores every call.
        let script = r#"read a; echo '{"jsonrpc":"2.0","id":1,"result":{}}'
read b; read c; echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"t"}]}}'
while read x; do :; done"#;
        let tmp = tempfile::tempdir().unwrap();
        let (mut client, tools) = McpClient::start(
            "quiet",
            "sh",
            &["-c".to_string(), script.to_string()],
            &HashMap::new(),
            tmp.path(),
        )
        .unwrap();
        assert_eq!(tools.len(), 1);
        client.timeout = Duration::from_millis(300);
        let started = Instant::now();
        let err = client.call_tool("t", &json!({})).unwrap_err();
        assert!(err.contains("did not answer"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
