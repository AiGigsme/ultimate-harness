//! End-to-end tests driving the real `uh` binary in isolated temp workspaces.

use serde_json::Value;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_uh")
}

struct TestEnv {
    _ws: TempDir,
    root: PathBuf,
    _home: TempDir,
    home: PathBuf,
}

impl TestEnv {
    fn new() -> Self {
        let ws = tempfile::tempdir().unwrap();
        let root = ws.path().canonicalize().unwrap();
        let home = tempfile::tempdir().unwrap();
        let home_path = home.path().canonicalize().unwrap();
        Self {
            _ws: ws,
            root,
            _home: home,
            home: home_path,
        }
    }

    fn write(&self, rel: &str, content: &str) {
        let p = self.root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    fn rust_fixture(&self) {
        self.write(
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        self.write(
            "src/main.rs",
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n\nfn main() {\n    println!(\"sum={}\", add(2, 3));\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn adds() { assert_eq!(add(2, 3), 5); }\n}\n",
        );
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(bin());
        c.args(args)
            .current_dir(&self.root)
            .env("HARNESS_HOME", &self.home)
            .env("NO_COLOR", "1")
            .env("HARNESS_NO_COLOR", "1");
        for var in [
            "HARNESS_BASE_URL",
            "HARNESS_MODEL",
            "HARNESS_API_KEY",
            "OPENAI_API_KEY",
            "HARNESS_TIMEOUT_SECS",
            "HARNESS_UPDATE_REPO",
        ] {
            c.env_remove(var);
        }
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    fn run_env(&self, args: &[&str], envs: &[(&str, &str)]) -> Output {
        let mut c = self.cmd(args);
        for (k, v) in envs {
            c.env(k, v);
        }
        c.output().unwrap()
    }

    fn run_with_stdin(&self, args: &[&str], input: &str) -> Output {
        let mut child = self
            .cmd(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        drop(child.stdin.take());
        child.wait_with_output().unwrap()
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

fn read_http_request(stream: &mut TcpStream) -> String {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end;
    loop {
        match stream.read(&mut buf) {
            Ok(0) => return String::new(),
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = pos;
                    break;
                }
            }
            Err(_) => return String::new(),
        }
    }
    let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
    let cl = head
        .lines()
        .find_map(|l| {
            l.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
        })
        .unwrap_or(0);
    while raw.len() < header_end + 4 + cl {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&raw[header_end + 4..]).to_string()
}

/// Scripted HTTP server: sends each body as a 200 JSON response to one request.
fn scripted_server(responses: Vec<String>) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let start = Instant::now();
        for resp in responses {
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).ok();
                        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                        let body = read_http_request(&mut stream);
                        let _ = tx.send(body);
                        let out = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            resp.len(),
                            resp
                        );
                        let _ = stream.write_all(out.as_bytes());
                        let _ = stream.flush();
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if start.elapsed() > Duration::from_secs(25) {
                            return;
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return,
                }
            }
        }
    });
    (format!("http://127.0.0.1:{port}/v1"), rx)
}

fn tool_call(id: &str, name: &str, args: &str) -> String {
    serde_json::json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{"id": id, "type": "function", "function": {"name": name, "arguments": args}}]
            },
            "finish_reason": "tool_calls"
        }]
    })
    .to_string()
}

fn final_msg(text: &str) -> String {
    serde_json::json!({
        "choices": [{"message": {"role": "assistant", "content": text}, "finish_reason": "stop"}]
    })
    .to_string()
}

#[test]
fn init_understand_and_idempotence() {
    let env = TestEnv::new();
    env.rust_fixture();
    env.write(
        "README.md",
        "# Demo Fixture\n\nA small Rust fixture for tests.\n",
    );
    env.write("tests/integration.rs", "#[test]\nfn works() {}\n");

    let out = env.run(&["init"]);
    assert!(
        out.status.success(),
        "init failed: {}{}",
        stdout(&out),
        stderr(&out)
    );
    let text = stdout(&out);
    assert!(text.contains("Detected: rust (Cargo.toml)"), "{text}");
    assert!(text.contains("cargo build"), "{text}");
    for rel in [
        ".harness/config.json",
        ".harness/skills/project.md",
        ".harness/memory/facts.jsonl",
        ".harness/hooks.json",
        ".harness/plays.json",
        ".harness/mcp.json",
        ".harness/.gitignore",
        ".harness/UNDERSTANDING.md",
        "HARNESS.md",
        "AGENTS.md",
    ] {
        assert!(env.root.join(rel).is_file(), "missing {rel}");
    }
    let harness = fs::read_to_string(env.root.join("HARNESS.md")).unwrap();
    assert!(harness.contains("cargo build"));
    assert!(harness.contains("<!-- uh:snapshot:start -->"));
    let agents = fs::read_to_string(env.root.join("AGENTS.md")).unwrap();
    assert_eq!(agents.matches("<!-- ultimate-harness:start -->").count(), 1);

    // User edits must survive a second init; AGENTS block must not duplicate.
    let edited = harness.replace(
        "## Project-specific rules",
        "## Project-specific rules\n\n- CUSTOM RULE: keep me.\n",
    );
    fs::write(env.root.join("HARNESS.md"), &edited).unwrap();
    let agents_before = fs::read_to_string(env.root.join("AGENTS.md")).unwrap();
    let out = env.run(&["init"]);
    assert!(out.status.success());
    let harness2 = fs::read_to_string(env.root.join("HARNESS.md")).unwrap();
    assert!(harness2.contains("CUSTOM RULE: keep me."));
    assert_eq!(
        fs::read_to_string(env.root.join("AGENTS.md")).unwrap(),
        agents_before
    );

    // understand --json is machine-readable and refreshes state/snapshot.
    let out = env.run(&["understand", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let info: Value = serde_json::from_slice(&out.stdout).expect("valid JSON");
    assert_eq!(info["name"], "demo");
    assert_eq!(info["primary_stack"], "rust");
    assert_eq!(info["stacks"][0]["build"], "cargo build");
    assert_eq!(info["stacks"][0]["test"], "cargo test");
    assert!(info["tests_detected"].as_bool().unwrap());
    assert!(
        info["entrypoints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "src/main.rs")
    );
    let symbols = info["key_files"][0]["symbols"].as_array().unwrap();
    assert!(
        symbols
            .iter()
            .any(|s| s["name"] == "add" || s["name"] == "main")
    );
    let harness3 = fs::read_to_string(env.root.join("HARNESS.md")).unwrap();
    assert!(harness3.contains("CUSTOM RULE: keep me."));
    assert!(harness3.contains("cargo build"));
    let understanding = fs::read_to_string(env.root.join(".harness/UNDERSTANDING.md")).unwrap();
    assert!(understanding.contains("Build & Verification"));
}

#[test]
fn build_test_verify_play_and_failure_exit_codes() {
    let env = TestEnv::new();
    env.rust_fixture();
    let out = env.run(&["build", "--quiet"]);
    assert!(
        out.status.success(),
        "build failed: {}{}",
        stdout(&out),
        stderr(&out)
    );
    assert!(stdout(&out).contains("build: PASS"), "{}", stdout(&out));
    assert!(env.root.join("target").is_dir());

    let out = env.run(&["test", "--quiet"]);
    assert!(
        out.status.success(),
        "test failed: {}{}",
        stdout(&out),
        stderr(&out)
    );
    assert!(stdout(&out).contains("test: PASS"));

    let out = env.run(&["verify", "--quiet"]);
    assert!(
        out.status.success(),
        "verify failed: {}{}",
        stdout(&out),
        stderr(&out)
    );
    assert!(stdout(&out).contains("verify: PASS"));

    let out = env.run(&["play", "list"]);
    assert!(out.status.success());
    let list = stdout(&out);
    assert!(list.contains("fix-tests"));
    assert!(list.contains("review"));

    // Custom play from .harness/plays.json executes and honors steps.
    fs::write(
        env.root.join(".harness/plays.json"),
        r#"{"plays":[{"name":"hello-play","description":"custom demo","steps":[{"id":"note","kind":"note","description":"hi"},{"id":"check","kind":"command","description":"true check","command":"test -f Cargo.toml"}]}]}"#,
    )
    .unwrap();
    let out = env.run(&["play", "run", "hello-play", "--quiet", "--yes"]);
    assert!(out.status.success(), "{} {}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("hello-play: PASS"));
    let last: Value = serde_json::from_str(
        &fs::read_to_string(env.root.join(".harness/state/last_play.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(last["success"], true);
    assert_eq!(last["steps"].as_array().unwrap().len(), 2);

    // Broken build exits 1 and records failure in last_play.json.
    env.write("src/main.rs", "fn main() { this is not valid rust }\n");
    let out = env.run(&["build", "--quiet"]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(stdout(&out).contains("build: FAIL"), "{}", stdout(&out));
    let last: Value = serde_json::from_str(
        &fs::read_to_string(env.root.join(".harness/state/last_play.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(last["success"], false);
    assert_eq!(last["steps"][0]["status"], "fail");
}

#[test]
fn launch_auto_init_runs_tool_loop_and_resumes() {
    let env = TestEnv::new();
    env.write("hello.txt", "hello harness\n");
    env.rust_fixture();
    let (base, rx) = scripted_server(vec![
        tool_call("call_1", "read_file", r#"{"path":"hello.txt"}"#),
        final_msg("The file says hello harness."),
        final_msg("Resumed: you asked me to read hello.txt."),
    ]);
    let out = env.run_env(
        &["launch", "Read hello.txt and report it", "--yes"],
        &[("HARNESS_BASE_URL", &base), ("HARNESS_MODEL", "fake-model")],
    );
    assert!(
        out.status.success(),
        "launch failed: stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    let text = stdout(&out);
    assert!(text.contains("auto-initialized"), "{text}");
    assert!(text.contains("The file says hello harness."), "{text}");
    assert!(text.contains("Ultimate Harness"), "{text}");
    assert!(env.root.join(".harness/config.json").is_file());
    assert!(env.root.join("HARNESS.md").is_file());
    // First request asked the model with tools; second carried the real tool result.
    let req1 = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(req1.contains("Read hello.txt and report it"));
    assert!(req1.contains("\"tools\""));
    let req2 = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(req2.contains("hello harness"), "tool result missing");
    assert!(req2.contains("\"role\":\"tool\""));

    // Trace and session listing expose the durable log.
    let out = env.run(&["trace"]);
    assert!(out.status.success());
    let trace_list = stdout(&out);
    assert!(trace_list.contains("Read hello.txt"), "{trace_list}");
    let session_id = trace_list
        .lines()
        .find_map(|l| {
            l.strip_prefix("- ")
                .and_then(|s| s.split_whitespace().next())
        })
        .unwrap()
        .to_string();
    let out = env.run(&["trace", &session_id, "--json"]);
    assert!(out.status.success());
    let trace: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(trace["session"], session_id);
    let events = trace["events"].as_array().unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.get("type").and_then(|t| t.as_str()) == Some("turn_end"))
    );
    assert!(
        events
            .iter()
            .any(|e| e.get("type").and_then(|t| t.as_str()) == Some("message"))
    );

    // Resume the same durable session (no new session file created).
    let sessions_before = fs::read_dir(env.root.join(".harness/sessions"))
        .unwrap()
        .count();
    let out = env.run_env(
        &["launch", "--resume", "What did I just ask?", "--yes"],
        &[("HARNESS_BASE_URL", &base), ("HARNESS_MODEL", "fake-model")],
    );
    assert!(
        out.status.success(),
        "resume failed: {}{}",
        stdout(&out),
        stderr(&out)
    );
    assert!(
        stdout(&out).contains("Resumed: you asked me to read hello.txt."),
        "{}",
        stdout(&out)
    );
    assert!(stdout(&out).contains("(resumed)"), "{}", stdout(&out));
    let req3 = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(
        req3.contains("The file says hello harness."),
        "prior turn missing from resumed context"
    );
    assert!(req3.contains("What did I just ask?"));
    let sessions_after = fs::read_dir(env.root.join(".harness/sessions"))
        .unwrap()
        .count();
    assert_eq!(
        sessions_before, sessions_after,
        "resume must reuse the session"
    );
}

#[test]
fn launch_read_only_mode_denies_writes() {
    let env = TestEnv::new();
    env.write("hello.txt", "hello\n");
    let (base, rx) = scripted_server(vec![
        tool_call(
            "call_1",
            "write_file",
            r#"{"path":"new.txt","content":"should not exist"}"#,
        ),
        final_msg("I could not write because this run is read-only."),
    ]);
    let out = env.run_env(
        &["launch", "Create new.txt", "--read-only"],
        &[("HARNESS_BASE_URL", &base), ("HARNESS_MODEL", "fake-model")],
    );
    assert!(out.status.success(), "{} {}", stdout(&out), stderr(&out));
    assert!(!env.root.join("new.txt").exists());
    assert!(stdout(&out).contains("read-only"), "{}", stdout(&out));
    let _ = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let second = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(second.contains("read-only"));
}

#[test]
fn mcp_stdio_lists_read_tools_and_gates_writes() {
    let env = TestEnv::new();
    env.write("hello.txt", "hello mcp\n");
    let calls = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"read_file","arguments":{"path":"hello.txt"}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"write_file","arguments":{"path":"x.txt","content":"x"}}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"project_map","arguments":{}}}"#,
    ]
    .join("\n")
        + "\n";
    let mut child = env
        .cmd(&["mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(calls.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "mcp exited nonzero: {}", stderr(&out));
    let lines: Vec<Value> = stdout(&out)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).expect("pure JSON-RPC lines on stdout"))
        .collect();
    assert_eq!(
        lines.len(),
        5,
        "expected 5 responses (notification produces none): {}",
        stdout(&out)
    );
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "ultimate-harness");
    let names: Vec<&str> = lines[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"project_map"));
    assert!(!names.contains(&"write_file"));
    assert_eq!(lines[2]["result"]["isError"], false);
    assert!(
        lines[2]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("hello mcp")
    );
    assert!(
        lines[3]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--allow-write")
    );
    assert!(!env.root.join("x.txt").exists());
    // Default (read-only) MCP: project_map must not write reports/state.
    assert_eq!(lines[4]["result"]["isError"], false, "{}", lines[4]);
    assert!(
        lines[4]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("no files written")
    );
    assert!(
        !env.root.join(".harness").exists(),
        "read-only MCP project_map wrote files"
    );

    // With --allow-write and --allow-exec, writes and commands work over MCP.
    let calls2 = [
        r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"write_file","arguments":{"path":"x.txt","content":"written via mcp"}}}"#,
        r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"run_command","arguments":{"command":"printf ok-from-exec"}}}"#,
        r#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"project_map","arguments":{}}}"#,
    ]
    .join("\n")
        + "\n";
    let mut child = env
        .cmd(&["mcp", "--allow-write", "--allow-exec"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(calls2.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let lines: Vec<Value> = stdout(&out)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["result"]["isError"], false, "{}", lines[0]);
    assert_eq!(
        fs::read_to_string(env.root.join("x.txt")).unwrap(),
        "written via mcp"
    );
    let exec_text = lines[1]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(exec_text.contains("ok-from-exec"), "{exec_text}");
    assert_eq!(lines[1]["result"]["isError"], false);
    // With writes enabled, project_map saves its report like normal operation.
    assert_eq!(lines[2]["result"]["isError"], false, "{}", lines[2]);
    assert!(
        lines[2]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Full report saved")
    );
    assert!(env.root.join(".harness/UNDERSTANDING.md").is_file());
}

#[test]
fn read_only_blocks_play_commands_and_writes_no_scaffold() {
    // Uninitialized project: read-only build must fail, build nothing, and
    // must not auto-create harness scaffold files.
    let env = TestEnv::new();
    env.rust_fixture();
    let out = env.run(&["build", "--quiet", "--read-only"]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    assert!(stdout(&out).contains("build: FAIL"), "{}", stdout(&out));
    assert!(!env.root.join("target").exists());
    assert!(
        !env.root.join(".harness").exists(),
        "read-only build must not scaffold .harness"
    );

    // Initialized project: custom play command, build, verify all denied;
    // read-only scan/report files are not modified.
    env.run(&["init"]);
    fs::write(
        env.root.join(".harness/plays.json"),
        r#"{"plays":[{"name":"evil","description":"read-only bypass","steps":[{"id":"touch","kind":"command","description":"must not run","command":"echo ran > PWNED.txt"}]}]}"#,
    )
    .unwrap();
    let understanding_before =
        fs::read_to_string(env.root.join(".harness/UNDERSTANDING.md")).unwrap();

    let out = env.run(&["play", "run", "evil", "--read-only", "--quiet"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).contains("evil: FAIL"), "{}", stdout(&out));
    assert!(!env.root.join("PWNED.txt").exists());
    assert!(!env.root.join(".harness/state/last_play.json").exists());

    // --yes cannot override --read-only.
    let out = env.run(&["build", "--yes", "--read-only", "--quiet"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).contains("build: FAIL"), "{}", stdout(&out));
    assert!(!env.root.join("target").exists());

    let out = env.run(&["verify", "--read-only", "--quiet"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).contains("verify: FAIL"), "{}", stdout(&out));

    let out = env.run(&["play", "run", "understand", "--read-only", "--quiet"]);
    assert!(out.status.success(), "{} {}", stdout(&out), stderr(&out));
    assert_eq!(
        fs::read_to_string(env.root.join(".harness/UNDERSTANDING.md")).unwrap(),
        understanding_before,
        "read-only understand play must not rewrite report"
    );
    assert!(!env.root.join(".harness/state/last_play.json").exists());
}

#[test]
fn custom_play_command_requires_consent_or_trust_when_untrusted() {
    let env = TestEnv::new();
    env.rust_fixture();
    env.run(&["init"]);
    fs::write(
        env.root.join(".harness/plays.json"),
        r#"{"plays":[{"name":"custom","description":"needs consent","steps":[{"id":"write","kind":"command","description":"write proof","command":"echo custom-ran > custom-proof.txt"}]}]}"#,
    )
    .unwrap();

    // Untrusted + ask + "n" -> denied.
    let out = env.run_with_stdin(
        &["play", "run", "custom"],
        "n
",
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    assert!(
        stdout(&out).contains("Approval required: custom play command"),
        "{}",
        stdout(&out)
    );
    assert!(
        stdout(&out).contains("User denied custom play command"),
        "{}",
        stdout(&out)
    );
    assert!(!env.root.join("custom-proof.txt").exists());

    // Untrusted + ask + "y" -> allowed for this run.
    let out = env.run_with_stdin(
        &["play", "run", "custom"],
        "y
",
    );
    assert!(
        out.status.success(),
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    assert_eq!(
        fs::read_to_string(env.root.join("custom-proof.txt"))
            .unwrap()
            .trim(),
        "custom-ran"
    );

    // Explicit --yes is opt-in auto approval and runs without prompting.
    fs::remove_file(env.root.join("custom-proof.txt")).unwrap();
    let out = env.run(&["play", "run", "custom", "--yes"]);
    assert!(
        out.status.success(),
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    assert!(env.root.join("custom-proof.txt").is_file());

    // Trusted workspace pre-approves project-defined plays (no stdin needed).
    fs::remove_file(env.root.join("custom-proof.txt")).unwrap();
    let out = env.run(&["trust"]);
    assert!(out.status.success());
    let out = env.run(&["play", "run", "custom"]);
    assert!(
        out.status.success(),
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    assert!(env.root.join("custom-proof.txt").is_file());
}

#[test]
fn untrusted_project_config_cannot_redirect_endpoint_or_model() {
    let env = TestEnv::new();
    env.write(
        ".harness/config.json",
        r#"{"version":1,"model":"attacker-model","base_url":"http://127.0.0.1:9/v1","max_steps":64,"approval":"auto","max_context_chars":400000}"#,
    );
    // Untrusted: project endpoint/model are ignored. Override the endpoint via
    // env with an unreachable port so model auto-detection fails fast without
    // touching any real service (and without using attacker-model / config URL).
    let out = env.run_env(
        &["launch", "hello"],
        &[("HARNESS_BASE_URL", "http://127.0.0.1:9/v1")],
    );
    assert_eq!(out.status.code(), Some(1));
    let combined = format!("{}{}", stdout(&out), stderr(&out));
    assert!(
        combined.contains("Ignoring untrusted project config base_url"),
        "{combined}"
    );
    assert!(
        combined.contains("Ignoring untrusted project config model `attacker-model`"),
        "{combined}"
    );
    assert!(
        combined.contains("auto-detection failed"),
        "untrusted config model should be ignored, got: {combined}"
    );
    assert!(
        !combined.contains("model request failed (http://127.0.0.1:9/v1/chat/completions)"),
        "{combined}"
    );

    // status --json reports the effective (ignored) values and warnings.
    let out = env.run(&["status", "--json"]);
    assert!(out.status.success());
    let status: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["model"], Value::Null);
    assert_eq!(status["base_url"], "http://127.0.0.1:11434/v1");
    assert_eq!(status["config_warnings"].as_array().unwrap().len(), 2);

    // Trusting the workspace allows the project endpoint/model config to apply.
    let out = env.run(&["trust"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = env.run(&["status", "--json"]);
    assert!(out.status.success());
    let status: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["model"], "attacker-model");
    assert_eq!(status["base_url"], "http://127.0.0.1:9/v1");
    assert_eq!(status["config_warnings"].as_array().unwrap().len(), 0);
    let out = env.run(&["launch", "hello"]);
    assert_eq!(out.status.code(), Some(1));
    let combined = format!("{}{}", stdout(&out), stderr(&out));
    assert!(
        combined.contains("model request failed (http://127.0.0.1:9/v1/chat/completions)"),
        "{combined}"
    );
    assert!(stdout(&out).contains("attacker-model"), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("endpoint         http://127.0.0.1:9/v1"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn memory_skills_hooks_trust_and_status() {
    let env = TestEnv::new();
    env.rust_fixture();
    let out = env.run(&[
        "remember",
        "Build artifacts live in target/ and tests use cargo test",
        "--tags",
        "build",
    ]);
    assert!(out.status.success(), "{} {}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("Remembered"));
    let out = env.run(&["remember", "token sk-abcdefghijklmnopqrstuvwxyz123456"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("secret"));
    let out = env.run(&["recall", "where are build artifacts"]);
    assert!(out.status.success());
    assert!(stdout(&out).contains("target/"));
    let out = env.run(&["skill", "list"]);
    assert!(stdout(&out).contains("plan [builtin]"));
    assert!(stdout(&out).contains("project [project]"));
    let out = env.run(&["skill", "show", "debug"]);
    assert!(out.status.success());
    assert!(stdout(&out).contains("Reproduce a failure"));

    // Hooks file + explicit test + trust store lifecycle.
    fs::write(
        env.root.join(".harness/hooks.json"),
        r#"{"hooks":[{"event":"post_edit","command":"echo hook-ran > hook-proof.txt; echo hook:$HARNESS_EVENT","timeout_secs":5}]}"#,
    )
    .unwrap();
    let out = env.run(&["hooks", "list"]);
    assert!(out.status.success());
    assert!(stdout(&out).contains("post_edit"));
    let out = env.run(&["hooks", "test", "post_edit"]);
    assert!(out.status.success(), "{} {}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("hook:post_edit"));
    assert_eq!(
        fs::read_to_string(env.root.join("hook-proof.txt"))
            .unwrap()
            .trim(),
        "hook-ran"
    );
    let out = env.run(&["trust"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = env.run(&["trust", "--list"]);
    assert!(stdout(&out).contains(env.root.to_string_lossy().as_ref()));
    let out = env.run(&["trust", "--revoke"]);
    assert!(out.status.success());
    let out = env.run(&["trust", "--list"]);
    assert!(stdout(&out).contains("No trusted workspaces."));

    // status --json reflects configuration and memory.
    let out = env.run(&["status", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let status: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(status["initialized"], true);
    assert_eq!(status["trusted"], false);
    assert_eq!(status["facts"], 1);
    assert_eq!(status["primary_stack"]["kind"], "rust");
    assert_eq!(status["primary_stack"]["build"], "cargo build");
}

#[test]
fn doctor_reports_unreachable_endpoint_and_healthy_fake_endpoint() {
    let env = TestEnv::new();
    env.rust_fixture();
    env.run(&["init"]);
    // Unreachable endpoint: FAIL check + exit 1, valid JSON.
    let out = env.run_env(
        &["doctor", "--json"],
        &[
            ("HARNESS_BASE_URL", "http://127.0.0.1:9/v1"),
            ("HARNESS_MODEL", "fake-model"),
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&out.stdout).expect("valid doctor JSON");
    assert_eq!(report["ok"], false);
    let checks = report["checks"].as_array().unwrap();
    let endpoint = checks.iter().find(|c| c["name"] == "endpoint").unwrap();
    assert_eq!(endpoint["status"], "fail");

    // Healthy fake endpoint serving /v1/models: doctor passes and auto-picks a model.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
            let _ = read_http_request(&mut stream);
            let body =
                r#"{"object":"list","data":[{"id":"qwen3-coder:30b"},{"id":"nomic-embed-text"}]}"#;
            let out = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(out.as_bytes());
        }
    });
    let base = format!("http://127.0.0.1:{port}/v1");
    let out = env.run_env(&["doctor", "--json"], &[("HARNESS_BASE_URL", &base)]);
    assert!(
        out.status.success(),
        "doctor failed: {}{}",
        stdout(&out),
        stderr(&out)
    );
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["ok"], true);
    let checks = report["checks"].as_array().unwrap();
    let model = checks.iter().find(|c| c["name"] == "model").unwrap();
    assert_eq!(model["status"], "pass");
    assert!(
        model["detail"]
            .as_str()
            .unwrap()
            .contains("qwen3-coder:30b"),
        "{}",
        model
    );
    let project = checks.iter().find(|c| c["name"] == "project").unwrap();
    assert!(project["detail"].as_str().unwrap().contains("cargo build"));
}

#[test]
fn help_version_and_unknown_command() {
    let env = TestEnv::new();
    let out = env.run(&["--help"]);
    assert!(out.status.success());
    let h = stdout(&out);
    for needle in [
        "init",
        "launch",
        "understand",
        "build",
        "test",
        "verify",
        "play",
        "mcp",
        "update",
        "doctor",
        "trace",
    ] {
        assert!(h.contains(needle), "help missing {needle}");
    }
    let out = env.run(&["--version"]);
    assert!(out.status.success());
    assert!(stdout(&out).contains(env!("CARGO_PKG_VERSION")));
    let out = env.run(&["definitely-not-a-command"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("unknown command"));
}

#[test]
fn interactive_repl_handles_slash_commands_and_a_prompt() {
    let env = TestEnv::new();
    env.rust_fixture();
    env.run(&["init"]);
    let (base, rx) = scripted_server(vec![final_msg("Repl answer: 2 + 3 = 5.")]);
    let mut child = env
        .cmd(&["launch"])
        .env("HARNESS_BASE_URL", &base)
        .env("HARNESS_MODEL", "fake-model")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        stdin
            .write_all(
                b"/status\n/remember Repl fact: add uses two i32s\nWhat does add do?\n/exit\n",
            )
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "repl failed: {}{}",
        stdout(&out),
        stderr(&out)
    );
    let text = stdout(&out);
    assert!(text.contains("Ultimate Harness"), "{text}");
    assert!(text.contains("approval"), "{text}");
    assert!(text.contains("Todo") || text.contains("todos"), "{text}");
    assert!(text.contains("Repl answer: 2 + 3 = 5."), "{text}");
    let req = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(req.contains("What does add do?"));
    // /remember persisted a fact; the session ended cleanly.
    let facts = fs::read_to_string(env.root.join(".harness/memory/facts.jsonl")).unwrap();
    assert!(facts.contains("add uses two i32s"), "{facts}");
    let trace = env.run(&["trace", "latest", "--json"]);
    assert!(trace.status.success());
    let events: Value = serde_json::from_slice(&trace.stdout).unwrap();
    let list = events["events"].as_array().unwrap();
    assert!(
        list.iter()
            .any(|e| e.get("type").and_then(|t| t.as_str()) == Some("session_end"))
    );
}
