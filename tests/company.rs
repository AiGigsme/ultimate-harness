//! End-to-end tests for the `uh company` add-on (M0): real binary, isolated
//! HARNESS_HOME, scripted local model server, and MCP stdio.

use harness::util::sha256_hex;
use serde_json::{Value, json};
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

fn skip_if_nested_sandbox(test: &str) -> bool {
    if std::env::var("UH_UNDER_OS_SANDBOX").ok().as_deref() == Some("1") {
        eprintln!("SKIP {test}: nested OS sandbox is unavailable inside a UH sandbox");
        return true;
    }
    false
}

struct CompanyEnv {
    _base: TempDir,
    home: PathBuf,
    company_home: PathBuf,
}

impl CompanyEnv {
    fn new() -> Self {
        let base = tempfile::tempdir().unwrap();
        let home = base.path().join("harness-home");
        let company_home = base.path().join("company");
        fs::create_dir_all(&home).unwrap();
        Self {
            _base: base,
            home,
            company_home,
        }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(bin());
        for var in [
            "HARNESS_PROVIDER",
            "HARNESS_BASE_URL",
            "HARNESS_MODEL",
            "HARNESS_API_KEY",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "CODEX_API_KEY",
            "XAI_API_KEY",
            "GEMINI_API_KEY",
            "GROQ_API_KEY",
            "OPENROUTER_API_KEY",
            "DEEPSEEK_API_KEY",
            "HARNESS_STREAM",
        ] {
            c.env_remove(var);
        }
        c.current_dir(self._base.path())
            .env("HARNESS_HOME", &self.home)
            .env("HARNESS_SECRETS_BACKEND", "file")
            .env("HARNESS_CODEMAP_NO_SCIP", "1")
            .env("NO_COLOR", "1")
            .env("HARNESS_NO_COLOR", "1")
            .arg("company")
            .arg("--home")
            .arg(&self.company_home)
            .args(args);
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "command {:?} failed: stdout={} stderr={}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid json from {:?}: {e}\nstdout={}",
                args,
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }
}

fn write_script(path: &std::path::Path, body: &str) {
    fs::write(path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[cfg(unix)]
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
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
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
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
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&raw[header_end + 4..]).to_string()
}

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
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return,
                }
            }
        }
    });
    (format!("http://127.0.0.1:{port}/v1"), rx)
}

fn tool_call(id: &str, name: &str, args: Value) -> String {
    json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": id,
                    "type": "function",
                    "function": {"name": name, "arguments": args.to_string()}
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 21, "completion_tokens": 7, "total_tokens": 28}
    })
    .to_string()
}

fn final_msg(text: &str) -> String {
    json!({
        "choices": [{"message": {"role": "assistant", "content": text}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 30, "completion_tokens": 9, "total_tokens": 39}
    })
    .to_string()
}

#[test]
fn company_init_hire_task_local_run_and_mcp() {
    let env = CompanyEnv::new();
    let init = env.json(&["init", "Acme Inc", "--key", "ACME", "--json"]);
    assert_eq!(init["company"]["task_key"], "ACME");
    assert_eq!(init["company"]["slug"], "acme-inc");

    // Scripted uh_local model: comment, then mark done, then final answer.
    let (base_url, requests) = scripted_server(vec![
        tool_call(
            "c1",
            "flywheel_add_comment",
            json!({"body": "Flywheel smoke test OK"}),
        ),
        tool_call(
            "c2",
            "flywheel_update_task",
            json!({"status": "done", "resolution": "smoke test completed"}),
        ),
        final_msg("Commented and completed the task."),
    ]);

    let agent = env.json(&[
        "agent",
        "hire",
        "engineer",
        "--name",
        "Ada",
        "--provider",
        "ollama",
        "--model",
        "scripted-model",
        "--base-url",
        &base_url,
        "--max-steps",
        "8",
        "--json",
    ]);
    let agent_id = agent["id"].as_str().unwrap().to_string();
    assert_eq!(agent["name"], "Ada");
    assert_eq!(agent["harness"]["kind"], "uh_local");
    assert!(
        agent["claims"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "discovery:tasks:read")
    );

    let created = env.json(&[
        "task",
        "create",
        "Smoke test",
        "--description",
        "Add a comment then mark done.",
        "--assignee",
        "Ada",
        "--json",
    ]);
    let task_id = created["task"]["id"].as_str().unwrap().to_string();
    assert_eq!(created["task"]["identifier"], "ACME-1");
    assert_eq!(created["task"]["status"], "todo");
    assert_eq!(created["wake"]["status"], "pending");

    let tick = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick["runs"].as_array().unwrap().len(), 1, "tick: {tick}");
    let run = &tick["runs"][0];
    assert_eq!(run["status"], "completed", "run: {run}");
    assert_eq!(run["outcome"], "completed", "run: {run}");
    assert_eq!(run["usage"]["input_tokens"], 21 + 21 + 30);
    assert_eq!(run["usage"]["output_tokens"], 7 + 7 + 9);
    assert!(
        run["summary"]
            .as_str()
            .unwrap()
            .contains("Commented and completed"),
        "summary: {}",
        run["summary"]
    );
    let run_id = run["id"].as_str().unwrap().to_string();

    // Three model requests were made in order and each carried tool schemas.
    let r1 = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    let r2 = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    let r3 = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(r1.contains("flywheel_add_comment"));
    assert!(r2.contains("Flywheel smoke test OK"));
    assert!(r3.contains("tool") || r3.contains("Smoke test"));

    // Task is done with resolution; comment exists.
    let task = env.json(&["task", "show", &task_id, "--json"]);
    assert_eq!(task["status"], "done");
    assert_eq!(task["resolution"], "smoke test completed");
    let comments = task["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0]["body"], "Flywheel smoke test OK");

    // Cost event booked once with conservative fallback pricing for unpriced token usage.
    let show = env.json(&["show", "--json"]);
    assert_eq!(show["counts"]["runs"], 1);
    assert_eq!(show["cost"]["events"], 1);
    let state: Value =
        serde_json::from_str(&fs::read_to_string(env.company_home.join("state.json")).unwrap())
            .unwrap();
    assert_eq!(state["runs"][0]["cost_status"], "estimated");
    assert!(state["runs"][0]["billed_cents"].as_f64().unwrap() > 0.0);

    // Run artifacts exist and are private (0600).
    let run_dir = env.company_home.join("runs").join(&run_id);
    assert!(run_dir.join("prompt.txt").is_file());
    assert!(run_dir.join("meta.json").is_file());
    assert!(run_dir.join("key").is_file());
    assert!(run_dir.join("events.jsonl").is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(run_dir.join("key"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let state_mode = fs::metadata(env.company_home.join("state.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(state_mode, 0o600);
    }
    // Prompt carries the core sections and task details.
    let prompt = fs::read_to_string(run_dir.join("prompt.txt")).unwrap();
    assert!(prompt.contains("## Why you are running"));
    assert!(prompt.contains("Smoke test"));
    assert!(prompt.contains("flywheel_update_task"));

    // Audit log records both writes.
    let audit = fs::read_to_string(env.company_home.join("audit.jsonl")).unwrap();
    let lines: Vec<&str> = audit.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 2, "audit: {audit}");
    assert!(lines[0].contains("\"tool\":\"add_comment\""));
    assert!(lines[1].contains("\"tool\":\"update_task\""));

    // --- MCP stdio check on a running run with a validated key ---
    let secret = "test-run-key-secret";
    let mcp_run_id = "run_mcp_test";
    let mut state_val: Value =
        serde_json::from_str(&fs::read_to_string(env.company_home.join("state.json")).unwrap())
            .unwrap();
    state_val["runs"].as_array_mut().unwrap().push(json!({
        "id": mcp_run_id,
        "agent_id": agent_id,
        "task_id": task_id,
        "status": "running",
        "harness": "uh_local",
        "key_hash": sha256_hex(secret.as_bytes()),
    }));
    fs::write(
        env.company_home.join("state.json"),
        serde_json::to_string_pretty(&state_val).unwrap(),
    )
    .unwrap();

    let mut child = env
        .cmd(&["mcp", "--run", mcp_run_id, "--key", secret])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let lines = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"flywheel_add_comment","arguments":{"taskId":task_id,"body":"via mcp"}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"flywheel_update_task","arguments":{"taskId":task_id,"status":"in_review"}}}),
    ];
    for l in lines {
        writeln!(stdin, "{l}").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "mcp failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let msgs: Vec<Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(msgs.len(), 4, "mcp output: {stdout}");
    assert_eq!(msgs[0]["result"]["serverInfo"]["name"], "uh-company");
    let tools = msgs[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 55);
    assert!(tools.iter().any(|t| t["name"] == "flywheel_list_tasks"));
    assert_eq!(msgs[2]["result"]["isError"], false);
    // update_task without resolution is refused as tool text, not a protocol error.
    assert_eq!(msgs[3]["result"]["isError"], true);
    assert!(
        msgs[3]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("in_review")
    );

    // Wrong key is refused before serving.
    let wrong = env
        .cmd(&["mcp", "--run", mcp_run_id, "--key", "wrong"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!wrong.status.success());
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("does not match"));
}

#[test]
fn company_pause_blocks_wake_and_low_trust_has_no_tools() {
    let env = CompanyEnv::new();
    env.json(&["init", "Beta", "--key", "BETA", "--json"]);
    let agent = env.json(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Low",
        "--trust",
        "low-trust",
        "--json",
    ]);
    assert!(agent["claims"].as_array().unwrap().is_empty());
    let created = env.json(&[
        "task",
        "create",
        "Blocked work",
        "--assignee",
        "Low",
        "--json",
    ]);
    let tid = created["task"]["id"].as_str().unwrap().to_string();
    // Pause the agent, then a new wake must be refused.
    env.run(&["agent", "pause", "Low"]);
    let wake = env.json(&[
        "run", "wake", "Low", "--task", &tid, "--reason", "manual", "--json",
    ]);
    assert_eq!(wake["enqueue"]["status"], "refused");
    assert!(wake["enqueue"]["note"].as_str().unwrap().contains("paused"));

    // Inbox answer wakes the agent and stores the answer.
    env.run(&["agent", "resume", "Low"]);
    let state_path = env.company_home.join("state.json");
    let mut st: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    let agent_id = agent["id"].as_str().unwrap();
    st["inbox"].as_array_mut().unwrap().push(json!({
        "id": "int_test",
        "kind": "question",
        "agent_id": agent_id,
        "task_id": "tsk_none",
        "title": "Choose?",
        "body": "A or B?",
        "status": "pending"
    }));
    fs::write(&state_path, serde_json::to_string_pretty(&st).unwrap()).unwrap();
    let answered = env.json(&["inbox", "answer", "int_test", "--text", "A", "--json"]);
    assert_eq!(answered["item"]["status"], "answered");
    assert_eq!(answered["item"]["answer"], "A");
}

#[test]
fn company_work_product_deliverable_and_documents_cli() {
    let env = CompanyEnv::new();
    env.json(&["init", "Gamma", "--key", "GAM", "--json"]);
    let wp = env.json(&["work", "create", "Launch post", "--json"]);
    assert_eq!(wp["stage_key"], "draft");
    let wp_id = wp["id"].as_str().unwrap().to_string();
    let moved = env.json(&["work", "move", &wp_id, "--stage", "final", "--json"]);
    assert_eq!(moved["stage_key"], "final");
    let back = env.run(&["work", "move", &wp_id, "--stage", "draft"]);
    assert!(!back.status.success(), "send-back without note must fail");
    let back = env.json(&[
        "work",
        "move",
        &wp_id,
        "--stage",
        "draft",
        "--note",
        "needs fixes",
        "--json",
    ]);
    assert_eq!(back["stage_key"], "draft");

    // Task created bound to the work product; done advances it to final.
    let task = env.json(&[
        "task",
        "create",
        "Finish draft",
        "--work-product",
        &wp_id,
        "--stage",
        "draft",
        "--json",
    ]);
    let tid = task["task"]["id"].as_str().unwrap().to_string();
    let done = env.json(&[
        "task",
        "update",
        &tid,
        "--status",
        "done",
        "--resolution",
        "draft finished",
        "--json",
    ]);
    assert_eq!(done["status"], "done");
    let wp_shown = env.json(&["work", "show", &wp_id, "--json"]);
    assert_eq!(wp_shown["stage_key"], "final");
}

#[test]
fn company_tasks_documents_skills_inbox_smoke() {
    let env = CompanyEnv::new();
    env.json(&["init", "Delta", "--key", "DEL", "--json"]);
    let created = env.json(&["task", "create", "Write notes", "--json"]);
    let tid = created["task"]["id"].as_str().unwrap().to_string();
    let commented = env.json(&["task", "comment", &tid, "hello", "world", "--json"]);
    assert_eq!(commented["body"], "hello world");
    let updated = env.json(&[
        "task",
        "update",
        &tid,
        "--status",
        "done",
        "--resolution",
        "noted",
        "--json",
    ]);
    assert_eq!(updated["status"], "done");
    let skills = env.json(&["skill", "list", "--json"]);
    assert!(skills["items"].as_array().unwrap().len() >= 3);
    let skill = env.json(&["skill", "show", "memory-protocol", "--json"]);
    assert!(skill["body"].as_str().unwrap().contains("deliverable"));
}

#[test]
fn company_review_changes_and_approval_loop_e2e() {
    let env = CompanyEnv::new();
    env.json(&["init", "Loop Co", "--key", "LOOP", "--json"]);
    // Agents can be hired before the model server exists (hire does not call a model).
    let placeholder = "http://127.0.0.1:1/v1";
    let author = env.json(&[
        "agent",
        "hire",
        "engineer",
        "--name",
        "Ada",
        "--provider",
        "ollama",
        "--model",
        "scripted-model",
        "--base-url",
        placeholder,
        "--max-steps",
        "6",
        "--json",
    ]);
    let reviewer = env.json(&[
        "agent",
        "hire",
        "qa",
        "--name",
        "Bob",
        "--provider",
        "ollama",
        "--model",
        "scripted-model",
        "--base-url",
        placeholder,
        "--max-steps",
        "6",
        "--json",
    ]);
    let author_id = author["id"].as_str().unwrap().to_string();
    let reviewer_id = reviewer["id"].as_str().unwrap().to_string();

    let created = env.json(&[
        "task",
        "create",
        "Draft note",
        "--assignee",
        "Ada",
        "--json",
    ]);
    let task_id = created["task"]["id"].as_str().unwrap().to_string();

    let (base_url3, requests) = scripted_server(vec![
        tool_call(
            "r1",
            "flywheel_request_review",
            json!({"summary": "Ready for review", "reviewerAgentId": reviewer_id}),
        ),
        final_msg("Requested review."),
        tool_call(
            "r2",
            "flywheel_request_task_changes",
            json!({"authorTaskId": task_id, "instructions": "Add a date"}),
        ),
        final_msg("Requested changes."),
        tool_call(
            "r3",
            "flywheel_add_comment",
            json!({"body": "Added a date"}),
        ),
        tool_call(
            "r4",
            "flywheel_request_review",
            json!({"summary": "Fixed", "reviewerAgentId": reviewer_id}),
        ),
        final_msg("Updated and re-submitted."),
        tool_call(
            "r5",
            "flywheel_update_task",
            json!({"status": "done", "resolution": "Approved after changes"}),
        ),
        final_msg("Approved."),
    ]);
    let state_path = env.company_home.join("state.json");
    let mut st: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    for a in st["agents"].as_array_mut().unwrap() {
        a["harness"]["config"]["base_url"] = json!(base_url3);
    }
    fs::write(&state_path, serde_json::to_string_pretty(&st).unwrap()).unwrap();

    let tick1 = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick1["runs"].as_array().unwrap().len(), 1, "tick1: {tick1}");
    assert_eq!(tick1["runs"][0]["status"], "completed", "tick1: {tick1}");
    assert_eq!(tick1["runs"][0]["outcome"], "needs_followup");
    assert_eq!(tick1["runs"][0]["agent_id"], author_id);
    let task = env.json(&["task", "show", &task_id, "--json"]);
    assert_eq!(task["status"], "in_review");

    let st: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    let review_task_id = st["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["review_of_task_id"] == task_id)
        .and_then(|t| t["id"].as_str())
        .unwrap()
        .to_string();

    let tick2 = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick2["runs"].as_array().unwrap().len(), 1, "tick2: {tick2}");
    assert_eq!(tick2["runs"][0]["agent_id"], reviewer["id"]);
    assert_eq!(tick2["runs"][0]["outcome"], "completed");
    let task = env.json(&["task", "show", &task_id, "--json"]);
    assert_eq!(task["status"], "in_progress");
    assert!(
        task["comments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["body"].as_str().unwrap_or("").contains("Add a date"))
    );
    let review_task = env.json(&["task", "show", &review_task_id, "--json"]);
    assert_eq!(review_task["status"], "done");
    assert_eq!(review_task["review_decision"], "changes_requested");

    let tick3 = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick3["runs"].as_array().unwrap().len(), 1, "tick3: {tick3}");
    assert_eq!(tick3["runs"][0]["agent_id"], author_id);
    assert_eq!(tick3["runs"][0]["outcome"], "needs_followup");
    let review_task = env.json(&["task", "show", &review_task_id, "--json"]);
    assert_eq!(review_task["status"], "todo");
    assert!(review_task["review_decision"].is_null());

    let tick4 = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick4["runs"].as_array().unwrap().len(), 1, "tick4: {tick4}");
    assert_eq!(tick4["runs"][0]["agent_id"], reviewer_id);
    assert_eq!(tick4["runs"][0]["outcome"], "completed");
    let task = env.json(&["task", "show", &task_id, "--json"]);
    assert_eq!(task["status"], "done");
    assert_eq!(task["resolution"], "Approved after changes");
    let _ = requests;
}

#[test]
fn company_schedule_wake_waits_for_due_time_e2e() {
    let env = CompanyEnv::new();
    env.json(&["init", "Wake Co", "--key", "WAKE", "--json"]);
    let (base_url, requests) = scripted_server(vec![
        tool_call(
            "w1",
            "flywheel_schedule_wake",
            json!({"delaySec": 3600, "note": "check back"}),
        ),
        final_msg("Will check back later."),
        tool_call(
            "w2",
            "flywheel_add_comment",
            json!({"body": "Checked back"}),
        ),
        final_msg("Checked in."),
    ]);
    let _ = env.json(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Ada",
        "--provider",
        "ollama",
        "--model",
        "scripted-model",
        "--base-url",
        &base_url,
        "--json",
    ]);
    env.json(&["task", "create", "Follow up", "--assignee", "Ada", "--json"]);

    let tick1 = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick1["runs"].as_array().unwrap().len(), 1, "tick1: {tick1}");
    assert_eq!(tick1["runs"][0]["outcome"], "advanced");
    let state_path = env.company_home.join("state.json");
    let mut st: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    let scheduled = st["wakes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["reason"] == "scheduled")
        .expect("scheduled wake")
        .clone();
    assert_eq!(scheduled["status"], "pending");
    assert!(scheduled["not_before_ms"].as_u64().unwrap() > 0);

    let tick2 = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick2["processed_wakes"], 0, "tick2: {tick2}");
    assert_eq!(tick2["runs"].as_array().unwrap().len(), 0);

    for w in st["wakes"].as_array_mut().unwrap() {
        if w["reason"] == "scheduled" {
            w["not_before_ms"] = json!(0);
        }
    }
    fs::write(&state_path, serde_json::to_string_pretty(&st).unwrap()).unwrap();
    let tick3 = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick3["runs"].as_array().unwrap().len(), 1, "tick3: {tick3}");
    assert_eq!(tick3["runs"][0]["outcome"], "advanced");
    let task = env.json(&["task", "show", "WAKE-1", "--json"]);
    assert!(
        task["comments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["body"].as_str().unwrap_or("").contains("Checked back"))
    );
    let _ = requests;
}

#[test]
fn company_routine_create_and_due_fire_e2e() {
    let env = CompanyEnv::new();
    env.json(&["init", "Routine Co", "--key", "RTN", "--json"]);
    let (base_url, requests) = scripted_server(vec![
        tool_call(
            "rt1",
            "flywheel_add_comment",
            json!({"body": "routine ran"}),
        ),
        final_msg("Routine work finished."),
    ]);
    let _ = env.json(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Ada",
        "--provider",
        "ollama",
        "--model",
        "scripted-model",
        "--base-url",
        &base_url,
        "--json",
    ]);
    let routine = env.json(&[
        "routine",
        "create",
        "--name",
        "Hourly check",
        "--instructions",
        "Check the queue and report.",
        "--assign",
        "Ada",
        "--interval-seconds",
        "3600",
        "--json",
    ]);
    let rid = routine["id"].as_str().unwrap().to_string();
    assert_eq!(routine["trigger_kind"], "interval");
    assert!(routine["next_run_ms"].as_u64().unwrap() > 0);

    // Make the routine due, then tick: materializes a task and runs Ada.
    let state_path = env.company_home.join("state.json");
    let mut st: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    st["routines"][0]["next_run_ms"] = json!(0);
    fs::write(&state_path, serde_json::to_string_pretty(&st).unwrap()).unwrap();
    let tick = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick["runs"].as_array().unwrap().len(), 1, "tick: {tick}");
    assert_eq!(tick["runs"][0]["status"], "completed");
    let tasks = env.json(&["task", "list", "--json"]);
    assert_eq!(tasks["items"].as_array().unwrap().len(), 1);
    let task = &tasks["items"][0];
    assert_eq!(task["routine_id"], rid);
    assert!(task["title"].as_str().unwrap().contains("Hourly check"));
    let st: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(st["routine_runs"][0]["outcome"], "materialised");
    assert_eq!(st["routine_runs"][0]["task_id"], task["id"]);
    assert_eq!(st["routines"][0]["last_task_id"], task["id"]);
    assert!(st["routines"][0]["next_run_ms"].as_u64().unwrap() > 0);
    // Immediate next tick does not fire again (not due).
    let tick2 = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick2["processed_wakes"], 0, "tick2: {tick2}");
    let tasks = env.json(&["task", "list", "--json"]);
    assert_eq!(tasks["items"].as_array().unwrap().len(), 1);
    let _ = requests;
}

#[cfg(unix)]
#[test]
fn company_process_harness_e2e() {
    if skip_if_nested_sandbox("company_process_harness_e2e") { return; }
    let env = CompanyEnv::new();
    env.json(&["init", "Process Co", "--key", "PRC", "--json"]);

    // Missing required process command is rejected at hire time.
    let bad = env.run(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Bad",
        "--harness",
        "process",
        "--json",
    ]);
    assert!(!bad.status.success());
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("process harness requires config.command"),
        "stderr={}",
        String::from_utf8_lossy(&bad.stderr)
    );

    let script = env._base.path().join("proc-harness.sh");
    write_script(
        &script,
        r#"#!/bin/sh
cat > stdin.txt
{
  echo "run=$UH_COMPANY_RUN_ID"
  echo "agent=$UH_COMPANY_AGENT_ID"
  echo "task=$UH_COMPANY_TASK_ID"
  echo "reason=$UH_COMPANY_WAKE_REASON"
  echo "claims=$UH_COMPANY_AGENT_CLAIMS"
  echo "key=$UH_COMPANY_API_KEY"
  echo "home=$UH_COMPANY_HOME"
  echo "flywheel=$FLYWHEEL_RUN_ID"
  echo "args=$*"
} > env.txt
echo "process harness finished"
"#,
    );
    let cmd = script.to_string_lossy().to_string();
    let agent = env.json(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Proc",
        "--harness",
        "process",
        "--command",
        &cmd,
        "--args",
        "one two",
        "--timeout",
        "30",
        "--json",
    ]);
    let agent_id = agent["id"].as_str().unwrap().to_string();
    assert_eq!(agent["harness"]["kind"], "process");
    assert_eq!(agent["harness"]["config"]["args"], json!(["one", "two"]));

    let created = env.json(&[
        "task",
        "create",
        "Process task",
        "--assignee",
        "Proc",
        "--json",
    ]);
    let task_id = created["task"]["id"].as_str().unwrap().to_string();
    let tick = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick["runs"].as_array().unwrap().len(), 1, "tick: {tick}");
    let run = &tick["runs"][0];
    assert_eq!(run["status"], "completed", "run: {run}");
    assert_eq!(run["harness"], "process");
    assert_eq!(run["summary"], "process harness finished");
    assert_eq!(run["cost_status"], "unpriced");
    let run_id = run["id"].as_str().unwrap().to_string();

    let run_dir = env.company_home.join("runs").join(&run_id);
    let key = fs::read_to_string(run_dir.join("key"))
        .unwrap()
        .trim()
        .to_string();
    let state: Value =
        serde_json::from_str(&fs::read_to_string(env.company_home.join("state.json")).unwrap())
            .unwrap();
    assert_eq!(state["runs"][0]["key_hash"], sha256_hex(key.as_bytes()));
    assert_eq!(state["runs"][0]["cost_status"], "unpriced");

    let workdir = env.company_home.join("work").join(&task_id);
    let stdin = fs::read_to_string(workdir.join("stdin.txt")).unwrap();
    assert!(stdin.contains("Process task"), "stdin: {stdin}");
    let env_txt = fs::read_to_string(workdir.join("env.txt")).unwrap();
    assert!(env_txt.contains(&format!("run={run_id}")), "{env_txt}");
    assert!(env_txt.contains(&format!("agent={agent_id}")), "{env_txt}");
    assert!(env_txt.contains(&format!("task={task_id}")), "{env_txt}");
    assert!(env_txt.contains("reason=assigned"), "{env_txt}");
    assert!(env_txt.contains(&format!("key={key}")), "{env_txt}");
    assert!(env_txt.contains(&format!("flywheel={run_id}")), "{env_txt}");
    assert!(env_txt.contains("args=one two"), "{env_txt}");
    assert!(
        env_txt.contains(&format!("home={}", env.company_home.display())),
        "{env_txt}"
    );
}

#[test]
fn company_external_harness_gate_failure_and_http_e2e() {
    if skip_if_nested_sandbox("company_external_harness_gate_failure_and_http_e2e") { return; }
    // Vendor CLI harnesses require explicit unsandboxed opt-in.
    let vendor_env = CompanyEnv::new();
    vendor_env.json(&["init", "Vendor Co", "--key", "VNDR", "--json"]);
    let no_opt_in = vendor_env.run(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Claude",
        "--harness",
        "claude_local",
        "--json",
    ]);
    assert!(!no_opt_in.status.success());
    assert!(
        String::from_utf8_lossy(&no_opt_in.stderr).contains("allowUnsandboxed"),
        "stderr={}",
        String::from_utf8_lossy(&no_opt_in.stderr)
    );
    // Missing process binary is refused by the admission harness gate.
    let gate_env = CompanyEnv::new();
    gate_env.json(&["init", "Gate Co", "--key", "GAT", "--json"]);
    let _ = gate_env.json(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Ghost",
        "--harness",
        "process",
        "--command",
        "definitely-missing-uh-harness-binary-xyz",
        "--json",
    ]);
    let gate_created = gate_env.json(&[
        "task",
        "create",
        "Gate task",
        "--assignee",
        "Ghost",
        "--json",
    ]);
    assert_eq!(
        gate_created["wake"]["status"], "refused",
        "created: {gate_created}"
    );
    assert!(
        gate_created["wake"]["note"]
            .as_str()
            .unwrap()
            .contains("no working harness"),
        "created: {gate_created}"
    );
    let tick = gate_env.json(&["run", "tick", "--json"]);
    assert_eq!(tick["runs"].as_array().unwrap().len(), 0, "tick: {tick}");
    assert_eq!(tick["processed_wakes"], 0, "tick: {tick}");

    // Failing process command records adapter_failed + stderr detail.
    let fail_env = CompanyEnv::new();
    fail_env.json(&["init", "Fail Co", "--key", "FAIL", "--json"]);
    let fail_script = fail_env._base.path().join("fail-harness.sh");
    write_script(
        &fail_script,
        "#!/bin/sh\necho 'process blew up' >&2\nexit 2\n",
    );
    let fail_cmd = fail_script.to_string_lossy().to_string();
    let _ = fail_env.json(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Failer",
        "--harness",
        "process",
        "--command",
        &fail_cmd,
        "--json",
    ]);
    let _ = fail_env.json(&[
        "task",
        "create",
        "Fail task",
        "--assignee",
        "Failer",
        "--json",
    ]);
    let tick = fail_env.json(&["run", "tick", "--json"]);
    assert_eq!(tick["runs"].as_array().unwrap().len(), 1, "tick: {tick}");
    let run = &tick["runs"][0];
    assert_eq!(run["status"], "failed", "run: {run}");
    assert_eq!(run["failure_code"], "adapter_failed");
    assert_eq!(run["failure_message"], "process blew up");

    // HTTP webhook adapter: sends run context + key, records usage/cost.
    let env = CompanyEnv::new();
    env.json(&["init", "Http Co", "--key", "HTTP", "--json"]);
    let resp = json!({
        "summary": "http harness done",
        "usage": {"inputTokens": 12, "outputTokens": 5, "cachedInputTokens": 2},
        "costCents": 3.5
    })
    .to_string();
    let (base_url, requests) = scripted_server(vec![resp]);
    let url = format!("{base_url}/hook");
    let agent = env.json(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Web",
        "--harness",
        "http",
        "--url",
        &url,
        "--method",
        "POST",
        "--headers",
        r#"{"X-Test":"ok"}"#,
        "--json",
    ]);
    let agent_id = agent["id"].as_str().unwrap().to_string();
    assert_eq!(agent["harness"]["kind"], "http");
    assert_eq!(agent["harness"]["config"]["headers"]["X-Test"], "ok");
    let created = env.json(&[
        "task",
        "create",
        "Webhook task",
        "--assignee",
        "Web",
        "--json",
    ]);
    let task_id = created["task"]["id"].as_str().unwrap().to_string();
    let tick = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick["runs"].as_array().unwrap().len(), 1, "tick: {tick}");
    let run = &tick["runs"][0];
    assert_eq!(run["status"], "completed", "run: {run}");
    assert_eq!(run["harness"], "http");
    assert_eq!(run["provider"], "http");
    assert_eq!(run["summary"], "http harness done");
    assert_eq!(run["usage"]["input_tokens"], 12);
    assert_eq!(run["usage"]["output_tokens"], 5);
    assert_eq!(run["usage"]["cached_tokens"], 2);
    assert!((run["cost_cents"].as_f64().unwrap() - 3.5).abs() < 1e-9);
    assert!((run["billed_cents"].as_f64().unwrap() - 3.5).abs() < 1e-9);
    assert_eq!(run["cost_status"], "reported");
    let run_id = run["id"].as_str().unwrap().to_string();

    let key = fs::read_to_string(env.company_home.join("runs").join(&run_id).join("key"))
        .unwrap()
        .trim()
        .to_string();
    let body = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["runId"], run_id);
    assert_eq!(body["agentId"], agent_id);
    assert_eq!(body["taskId"], task_id);
    assert_eq!(body["companyId"], "http-co");
    assert_eq!(body["api"]["key"], key);
    assert_eq!(body["api"]["runIdHeader"], "x-uh-company-run-id");
    assert!(
        body["prompt"].as_str().unwrap().contains("Webhook task"),
        "body: {body}"
    );
}

#[cfg(unix)]
#[test]
fn company_claude_local_harness_e2e() {
    let env = CompanyEnv::new();
    env.json(&["init", "Claude Co", "--key", "CLD", "--json"]);
    let script = env._base.path().join("fake-claude.sh");
    let body = r#"#!/bin/sh
for a in "$@"; do printf '%s\n' "$a"; done > args.txt
cat > stdin.txt
{
  echo "home=$UH_COMPANY_HOME"
  echo "agent=$UH_COMPANY_AGENT_ID"
  echo "run=$UH_COMPANY_RUN_ID"
  echo "task=$UH_COMPANY_TASK_ID"
  echo "reason=$UH_COMPANY_WAKE_REASON"
  echo "key=$UH_COMPANY_API_KEY"
  echo "autmem=$CLAUDE_CODE_DISABLE_AUTO_MEMORY"
  echo "apikey=${ANTHROPIC_API_KEY:-unset}"
} > env.txt
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"flywheel_update_task","arguments":{"status":"done","resolution":"claude completed"}}}' | __BIN__ company --home "$UH_COMPANY_HOME" mcp --run "$UH_COMPANY_RUN_ID" > mcp_out.txt
printf '%s\n' '{"type":"system","subtype":"init","session_id":"sess-claude-1","model":"claude-fake","apiKeySource":"none"}'
printf '%s\n' '{"type":"assistant","message":{"id":"msg-1","model":"claude-fake","usage":{"input_tokens":10,"output_tokens":4,"cache_read_input_tokens":3,"cache_creation_input_tokens":2},"content":[{"type":"text","text":"working"}]}}'
printf '%s\n' '{"type":"result","session_id":"sess-claude-1","result":"claude harness done","total_cost_usd":0.25,"is_error":false}'
"#
    .replace("__BIN__", &shell_quote(bin()));
    write_script(&script, &body);
    let cmd = script.to_string_lossy().to_string();
    let agent = env.json(&[
        "agent",
        "hire",
        "engineer",
        "--name",
        "Claude",
        "--harness",
        "claude_local",
        "--command",
        &cmd,
        "--model",
        "claude-test",
        "--permission-mode",
        "acceptEdits",
        "--harness-config",
        r#"{"allowUnsandboxed":true}"#,
        "--json",
    ]);
    let agent_id = agent["id"].as_str().unwrap().to_string();
    assert_eq!(agent["harness"]["kind"], "claude_local");
    assert_eq!(agent["harness"]["config"]["permissionMode"], "acceptEdits");

    let created = env.json(&[
        "task",
        "create",
        "Claude task",
        "--assignee",
        "Claude",
        "--json",
    ]);
    let task_id = created["task"]["id"].as_str().unwrap().to_string();
    let tick = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick["runs"].as_array().unwrap().len(), 1, "tick: {tick}");
    let run = &tick["runs"][0];
    assert_eq!(run["status"], "completed", "run: {run}");
    assert_eq!(run["outcome"], "completed", "run: {run}");
    assert_eq!(run["harness"], "claude_local");
    assert_eq!(run["session_id"], "sess-claude-1");
    assert_eq!(run["provider"], "anthropic");
    assert_eq!(run["model"], "claude-test");
    assert_eq!(run["summary"], "claude harness done");
    assert_eq!(run["usage"]["input_tokens"], 10);
    assert_eq!(run["usage"]["output_tokens"], 4);
    assert_eq!(run["usage"]["cached_tokens"], 3);
    assert_eq!(run["usage"]["cache_write_tokens"], 2);
    assert_eq!(run["usage"]["billing"], "subscription");
    assert!((run["cost_cents"].as_f64().unwrap() - 25.0).abs() < 1e-9);
    assert_eq!(run["billed_cents"], 0.0);
    assert_eq!(run["cost_status"], "included");
    let claude_state: Value =
        serde_json::from_str(&fs::read_to_string(env.company_home.join("state.json")).unwrap())
            .unwrap();
    assert_eq!(claude_state["cost_events"][0]["billed_cents"], 0.0);
    assert_eq!(claude_state["cost_events"][0]["status"], "included");
    let run_id = run["id"].as_str().unwrap().to_string();

    let run_dir = env.company_home.join("runs").join(&run_id);
    let key = fs::read_to_string(run_dir.join("key"))
        .unwrap()
        .trim()
        .to_string();
    let workdir = env.company_home.join("work").join(&task_id);
    let args = fs::read_to_string(workdir.join("args.txt")).unwrap();
    assert!(args.contains("-p"), "args: {args}");
    assert!(args.contains("stream-json"), "args: {args}");
    assert!(args.contains("--append-system-prompt"), "args: {args}");
    assert!(args.contains("--permission-mode"), "args: {args}");
    assert!(args.contains("acceptEdits"), "args: {args}");
    assert!(args.contains("--allowedTools"), "args: {args}");
    assert!(args.contains("mcp__flywheel"), "args: {args}");
    assert!(args.contains("--disallowedTools"), "args: {args}");
    assert!(args.contains("Bash"), "args: {args}");
    assert!(args.contains("--mcp-config"), "args: {args}");
    assert!(args.contains("--strict-mcp-config"), "args: {args}");
    assert!(args.contains("claude-test"), "args: {args}");

    let stdin = fs::read_to_string(workdir.join("stdin.txt")).unwrap();
    assert!(stdin.contains("Claude task"), "stdin: {stdin}");
    let mcp_out = fs::read_to_string(workdir.join("mcp_out.txt")).unwrap();
    assert!(mcp_out.contains("\"isError\":false"), "mcp_out: {mcp_out}");
    let task = env.json(&["task", "show", &task_id, "--json"]);
    assert_eq!(task["status"], "done", "task: {task}");
    assert_eq!(task["resolution"], "claude completed");
    let env_txt = fs::read_to_string(workdir.join("env.txt")).unwrap();
    assert!(env_txt.contains(&format!("run={run_id}")), "{env_txt}");
    assert!(env_txt.contains(&format!("agent={agent_id}")), "{env_txt}");
    assert!(env_txt.contains(&format!("task={task_id}")), "{env_txt}");
    assert!(env_txt.contains("reason=assigned"), "{env_txt}");
    assert!(env_txt.contains(&format!("key={key}")), "{env_txt}");
    assert!(env_txt.contains("autmem=1"), "{env_txt}");
    assert!(env_txt.contains("apikey=unset"), "{env_txt}");

    let mcp: Value =
        serde_json::from_str(&fs::read_to_string(run_dir.join("mcp.json")).unwrap()).unwrap();
    let server = &mcp["mcpServers"]["flywheel"];
    assert!(!server["command"].as_str().unwrap().is_empty());
    assert_eq!(server["args"][0], "company");
    assert_eq!(server["args"][1], "mcp");
    assert_eq!(server["args"][2], "--run");
    assert_eq!(server["args"][3], run_id);
    assert_eq!(server["args"][4], "--home");
    assert_eq!(
        server["args"][5].as_str().unwrap(),
        env.company_home.to_string_lossy()
    );
    assert_eq!(server["env"]["UH_COMPANY_API_KEY"], key);
}

#[cfg(unix)]
#[test]
fn company_codex_local_harness_e2e() {
    let env = CompanyEnv::new();
    env.json(&["init", "Codex Co", "--key", "CDX", "--json"]);
    let script = env._base.path().join("fake-codex.sh");
    write_script(
        &script,
        r#"#!/bin/sh
if [ "$1" = "login" ]; then
  echo "Logged in with ChatGPT"
  exit 0
fi
for a in "$@"; do printf '%s\n' "$a"; done > args.txt
cat > stdin.txt
{
  echo "home=$UH_COMPANY_HOME"
  echo "agent=$UH_COMPANY_AGENT_ID"
  echo "run=$UH_COMPANY_RUN_ID"
  echo "task=$UH_COMPANY_TASK_ID"
  echo "reason=$UH_COMPANY_WAKE_REASON"
  echo "key=$UH_COMPANY_API_KEY"
} > env.txt
printf '%s\n' '{"type":"thread.started","thread_id":"thr-fake-1"}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"codex harness done"}}'
printf '%s\n' '{"type":"turn.completed","usage":{"input_tokens":50,"cached_input_tokens":5,"output_tokens":9}}'
"#,
    );
    let cmd = script.to_string_lossy().to_string();
    let agent = env.json(&[
        "agent",
        "hire",
        "engineer",
        "--name",
        "Codex",
        "--harness",
        "codex_local",
        "--command",
        &cmd,
        "--model",
        "gpt-test",
        "--harness-config",
        r#"{"reasoningEffort":"high","allowUnsandboxed":true}"#,
        "--json",
    ]);
    let agent_id = agent["id"].as_str().unwrap().to_string();
    assert_eq!(agent["harness"]["kind"], "codex_local");
    assert_eq!(agent["harness"]["config"]["reasoningEffort"], "high");

    let created = env.json(&[
        "task",
        "create",
        "Codex task",
        "--assignee",
        "Codex",
        "--json",
    ]);
    let task_id = created["task"]["id"].as_str().unwrap().to_string();
    let tick = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick["runs"].as_array().unwrap().len(), 1, "tick: {tick}");
    let run = &tick["runs"][0];
    assert_eq!(run["status"], "completed", "run: {run}");
    assert_eq!(run["harness"], "codex_local");
    assert_eq!(run["session_id"], "thr-fake-1");
    assert_eq!(run["provider"], "openai");
    assert_eq!(run["model"], "gpt-test");
    assert_eq!(run["summary"], "codex harness done");
    assert_eq!(run["usage"]["input_tokens"], 50);
    assert_eq!(run["usage"]["output_tokens"], 9);
    assert_eq!(run["usage"]["cached_tokens"], 5);
    assert_eq!(run["usage"]["billing"], "subscription");
    assert_eq!(run["cost_status"], "included");
    assert_eq!(run["cost_cents"], 0.0);
    let run_id = run["id"].as_str().unwrap().to_string();

    let key = fs::read_to_string(env.company_home.join("runs").join(&run_id).join("key"))
        .unwrap()
        .trim()
        .to_string();
    let workdir = env.company_home.join("work").join(&task_id);
    let args = fs::read_to_string(workdir.join("args.txt")).unwrap();
    let lines: Vec<&str> = args.lines().collect();
    assert_eq!(lines.first().copied(), Some("exec"));
    assert!(args.contains("--json"));
    assert!(args.contains("--skip-git-repo-check"));
    assert!(args.contains("--ignore-user-config"));
    assert!(args.contains("approval_policy=\"never\""));
    assert!(args.contains("workspace-write"));
    assert!(args.contains("sandbox_workspace_write.network_access=true"));
    assert!(args.contains("sandbox_workspace_write.writable_roots="));
    assert!(args.contains("gpt-test"));
    assert!(args.contains("model_reasoning_effort=\"high\""));
    assert!(args.contains("mcp_servers.flywheel.command="));
    assert!(args.contains("mcp_servers.flywheel.args="));
    assert!(args.contains("mcp_servers.flywheel.env="));
    assert_eq!(lines.last().copied(), Some("-"));
    assert!(!lines.contains(&"resume"), "args: {args}");

    let stdin = fs::read_to_string(workdir.join("stdin.txt")).unwrap();
    assert!(stdin.contains("Codex task"), "stdin: {stdin}");
    let env_txt = fs::read_to_string(workdir.join("env.txt")).unwrap();
    assert!(env_txt.contains(&format!("run={run_id}")), "{env_txt}");
    assert!(env_txt.contains(&format!("agent={agent_id}")), "{env_txt}");
    assert!(env_txt.contains(&format!("task={task_id}")), "{env_txt}");
    assert!(env_txt.contains("reason=assigned"), "{env_txt}");
    assert!(env_txt.contains(&format!("key={key}")), "{env_txt}");
}

#[test]
fn company_crash_recovery_and_cancel_e2e() {
    if skip_if_nested_sandbox("company_crash_recovery_and_cancel_e2e") { return; }
    let env = CompanyEnv::new();
    env.json(&["init", "Crash Co", "--key", "CRSH", "--json"]);
    let script = env._base.path().join("ok-harness.sh");
    write_script(&script, "#!/bin/sh\ncat >/dev/null\necho recovered-ok\n");
    let cmd = script.to_string_lossy().to_string();
    let agent = env.json(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Proc",
        "--harness",
        "process",
        "--command",
        &cmd,
        "--timeout",
        "10",
        "--json",
    ]);
    let agent_id = agent["id"].as_str().unwrap().to_string();
    let created = env.json(&[
        "task",
        "create",
        "Crash task",
        "--assignee",
        "Proc",
        "--json",
    ]);
    let task_id = created["task"]["id"].as_str().unwrap().to_string();
    let state_path = env.company_home.join("state.json");
    let mut st: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    let wake_id = st["wakes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["task_id"] == task_id && w["status"] == "pending")
        .and_then(|w| w["id"].as_str())
        .unwrap()
        .to_string();
    for w in st["wakes"].as_array_mut().unwrap() {
        if w["id"] == wake_id {
            w["status"] = json!("claimed");
        }
    }
    st["tasks"][0]["status"] = json!("in_progress");
    st["tasks"][0]["checkout"] = json!({"agent_id": agent_id, "since_ms": 1});
    let now = "2026-01-01T00:00:00Z";
    st["runs"].as_array_mut().unwrap().push(json!({
        "id": "run_crash",
        "agent_id": agent_id,
        "task_id": task_id,
        "wake_id": wake_id,
        "wake_reason": "assigned",
        "status": "running",
        "outcome": null,
        "harness": "process",
        "created_at": now,
        "created_ms": 1,
        "started_at": now,
        "started_ms": 2
    }));
    fs::write(&state_path, serde_json::to_string_pretty(&st).unwrap()).unwrap();

    let tick = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick["runs"].as_array().unwrap().len(), 1, "tick: {tick}");
    assert_eq!(tick["runs"][0]["wake_reason"], "retry", "tick: {tick}");
    assert_eq!(tick["runs"][0]["status"], "completed", "tick: {tick}");
    assert_eq!(tick["runs"][0]["summary"], "recovered-ok");
    assert!(
        tick["notes"]
            .to_string()
            .contains("recovered interrupted run run_crash"),
        "notes: {}",
        tick["notes"]
    );
    let st: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    let old = st["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "run_crash")
        .unwrap();
    assert_eq!(old["status"], "failed");
    assert_eq!(old["outcome"], "failed");
    assert_eq!(old["failure_code"], "interrupted");
    assert!(old["finished_at"].is_string());
    let task = env.json(&["task", "show", &task_id, "--json"]);
    assert!(task["checkout"].is_null(), "task: {task}");

    // Operator cancel of a stuck run releases the wake/checkout and does not auto-retry.
    let env2 = CompanyEnv::new();
    env2.json(&["init", "Cancel Co", "--key", "CNCL", "--json"]);
    let script2 = env2._base.path().join("sleep-harness.sh");
    write_script(&script2, "#!/bin/sh\nsleep 5\n");
    let cmd2 = script2.to_string_lossy().to_string();
    let agent2 = env2.json(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Stuck",
        "--harness",
        "process",
        "--command",
        &cmd2,
        "--timeout",
        "10",
        "--json",
    ]);
    let agent2_id = agent2["id"].as_str().unwrap().to_string();
    let created2 = env2.json(&[
        "task",
        "create",
        "Stuck task",
        "--assignee",
        "Stuck",
        "--json",
    ]);
    let task2_id = created2["task"]["id"].as_str().unwrap().to_string();
    let state2_path = env2.company_home.join("state.json");
    let mut st2: Value = serde_json::from_str(&fs::read_to_string(&state2_path).unwrap()).unwrap();
    let wake2_id = st2["wakes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["task_id"] == task2_id && w["status"] == "pending")
        .and_then(|w| w["id"].as_str())
        .unwrap()
        .to_string();
    for w in st2["wakes"].as_array_mut().unwrap() {
        if w["id"] == wake2_id {
            w["status"] = json!("claimed");
        }
    }
    st2["tasks"][0]["status"] = json!("in_progress");
    st2["tasks"][0]["checkout"] = json!({"agent_id": agent2_id, "since_ms": 1});
    st2["runs"].as_array_mut().unwrap().push(json!({
        "id": "run_stuck",
        "agent_id": agent2_id,
        "task_id": task2_id,
        "wake_id": wake2_id,
        "wake_reason": "assigned",
        "status": "running",
        "outcome": null,
        "harness": "process",
        "created_at": now,
        "created_ms": 1,
        "started_at": now,
        "started_ms": 2
    }));
    fs::write(&state2_path, serde_json::to_string_pretty(&st2).unwrap()).unwrap();
    let cancelled = env2.json(&[
        "run",
        "cancel",
        "run_stuck",
        "--reason",
        "operator stop",
        "--json",
    ]);
    assert_eq!(cancelled["status"], "cancelled", "cancel: {cancelled}");
    assert_eq!(cancelled["outcome"], "cancelled");
    assert_eq!(cancelled["failure_code"], "cancelled");
    assert_eq!(cancelled["failure_message"], "operator stop");
    let task2 = env2.json(&["task", "show", &task2_id, "--json"]);
    assert!(task2["checkout"].is_null(), "task2: {task2}");
    let st2: Value = serde_json::from_str(&fs::read_to_string(&state2_path).unwrap()).unwrap();
    assert!(
        st2["wakes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|w| w["status"] != "claimed" && w["status"] != "pending")
    );
    let tick2 = env2.json(&["run", "tick", "--json"]);
    assert_eq!(tick2["runs"].as_array().unwrap().len(), 0, "tick2: {tick2}");
}

#[cfg(unix)]
#[test]
fn company_failed_run_retries_and_routine_recovers_e2e() {
    if skip_if_nested_sandbox("company_failed_run_retries_and_routine_recovers_e2e") { return; }
    let env = CompanyEnv::new();
    env.json(&["init", "Retry Co", "--key", "RTRY", "--json"]);
    let marker = env.company_home.join("shared").join("failed-once.marker");
    let script = env._base.path().join("flaky-harness.sh");
    let shell_body = r#"#!/bin/sh
if [ ! -f __MARKER__ ]; then
  touch __MARKER__
  echo "simulated 503" >&2
  exit 2
fi
cat >/dev/null
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"flywheel_update_task","arguments":{"status":"done","resolution":"recovered after retry"}}}' | __BIN__ company --home "$UH_COMPANY_HOME" mcp --run "$UH_COMPANY_RUN_ID" >/dev/null
echo "retry succeeded"
"#
    .replace("__MARKER__", &shell_quote(&marker.to_string_lossy()))
    .replace("__BIN__", &shell_quote(bin()));
    write_script(&script, &shell_body);
    let cmd = script.to_string_lossy().to_string();
    let _ = env.json(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Retry",
        "--harness",
        "process",
        "--command",
        &cmd,
        "--timeout",
        "20",
        "--json",
    ]);
    let _ = env.json(&[
        "routine",
        "create",
        "--name",
        "Daily job",
        "--instructions",
        "Do it",
        "--assign",
        "Retry",
        "--interval-seconds",
        "3600",
        "--json",
    ]);
    let state_path = env.company_home.join("state.json");
    let mut st: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    st["routines"][0]["next_run_ms"] = json!(0);
    fs::write(&state_path, serde_json::to_string_pretty(&st).unwrap()).unwrap();

    let tick1 = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick1["runs"].as_array().unwrap().len(), 1, "tick1: {tick1}");
    assert_eq!(tick1["runs"][0]["status"], "failed", "tick1: {tick1}");
    assert_eq!(tick1["runs"][0]["failure_code"], "adapter_failed");
    let st: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert!(
        st["wakes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["reason"] == "retry" && w["status"] == "pending"),
        "retry wake missing: {}",
        st["wakes"]
    );

    let tick2 = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick2["runs"].as_array().unwrap().len(), 1, "tick2: {tick2}");
    assert_eq!(tick2["runs"][0]["status"], "completed", "tick2: {tick2}");
    assert_eq!(tick2["runs"][0]["outcome"], "completed", "tick2: {tick2}");
    let tasks = env.json(&["task", "list", "--json"]);
    assert_eq!(tasks["items"].as_array().unwrap().len(), 1);
    assert_eq!(tasks["items"][0]["status"], "done");
    assert_eq!(tasks["items"][0]["resolution"], "recovered after retry");

    // Next scheduled run fires again because the earlier task is closed.
    let mut st: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    st["routines"][0]["next_run_ms"] = json!(0);
    fs::write(&state_path, serde_json::to_string_pretty(&st).unwrap()).unwrap();
    let tick3 = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick3["runs"].as_array().unwrap().len(), 1, "tick3: {tick3}");
    assert_eq!(tick3["runs"][0]["status"], "completed", "tick3: {tick3}");
    let tasks = env.json(&["task", "list", "--json"]);
    assert_eq!(tasks["items"].as_array().unwrap().len(), 2);
    let st: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(
        st["routine_runs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["outcome"] == "materialised")
            .count(),
        2
    );
}

#[test]
fn company_budget_blocks_unpriced_token_usage() {
    let env = CompanyEnv::new();
    env.json(&["init", "Budget Co", "--key", "BGT", "--json"]);
    let _ = env.json(&[
        "budget",
        "set",
        "--limit-cents",
        "1",
        "--window",
        "month",
        "--json",
    ]);
    let resp = json!({
        "summary": "used a lot of tokens",
        "usage": {"inputTokens": 3_000_000, "outputTokens": 0}
    })
    .to_string();
    let (base_url, requests) = scripted_server(vec![resp]);
    let url = format!("{base_url}/hook");
    let _ = env.json(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Web",
        "--harness",
        "http",
        "--url",
        &url,
        "--json",
    ]);
    let _ = env.json(&["task", "create", "Big task", "--assignee", "Web", "--json"]);
    let tick1 = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick1["runs"].as_array().unwrap().len(), 1, "tick1: {tick1}");
    let run = &tick1["runs"][0];
    assert_eq!(run["status"], "completed");
    assert_eq!(run["cost_status"], "estimated", "run: {run}");
    assert!((run["billed_cents"].as_f64().unwrap() - 300.0).abs() < 1e-6);
    assert!((run["cost_cents"].as_f64().unwrap() - 300.0).abs() < 1e-6);

    let tick2 = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick2["runs"].as_array().unwrap().len(), 0, "tick2: {tick2}");
    let refused = tick2["refused"].as_array().unwrap();
    assert!(
        refused.iter().any(|r| r["code"] == "budget_hard_stop"),
        "expected budget_hard_stop: {tick2}"
    );
    let _ = requests;
}

#[test]
fn company_run_loop_ticks_due_routine() {
    let env = CompanyEnv::new();
    env.json(&["init", "Loop Co", "--key", "LOOP", "--json"]);
    let (base_url, requests) = scripted_server(vec![
        tool_call(
            "l1",
            "flywheel_update_task",
            json!({"status": "done", "resolution": "loop task done"}),
        ),
        final_msg("Loop task finished."),
    ]);
    let _ = env.json(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Ada",
        "--provider",
        "ollama",
        "--model",
        "scripted-model",
        "--base-url",
        &base_url,
        "--max-steps",
        "6",
        "--json",
    ]);
    let _ = env.json(&[
        "routine",
        "create",
        "--name",
        "Loop schedule",
        "--instructions",
        "Run the check",
        "--assign",
        "Ada",
        "--interval-seconds",
        "3600",
        "--json",
    ]);
    let state_path = env.company_home.join("state.json");
    let mut st: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    st["routines"][0]["next_run_ms"] = json!(0);
    fs::write(&state_path, serde_json::to_string_pretty(&st).unwrap()).unwrap();
    let out = env.json(&[
        "run",
        "loop",
        "--interval",
        "1",
        "--max-ticks",
        "1",
        "--json",
    ]);
    assert_eq!(out["count"], 1, "loop: {out}");
    let ticks = out["ticks"].as_array().unwrap();
    assert_eq!(ticks.len(), 1);
    assert_eq!(ticks[0]["runs"].as_array().unwrap().len(), 1, "loop: {out}");
    assert_eq!(ticks[0]["runs"][0]["status"], "completed");
    let tasks = env.json(&["task", "list", "--json"]);
    assert_eq!(tasks["items"].as_array().unwrap().len(), 1);
    assert_eq!(tasks["items"][0]["status"], "done");
    let _ = requests;
}

#[cfg(unix)]
#[test]
fn company_process_harness_timeout_holds_e2e() {
    if skip_if_nested_sandbox("company_process_harness_timeout_holds_e2e") { return; }
    let env = CompanyEnv::new();
    env.json(&["init", "Timeout Co", "--key", "TIME", "--json"]);
    let script = env._base.path().join("slow-harness.sh");
    write_script(&script, "#!/bin/sh\nsleep 10 & sleep 10\n");
    let cmd = script.to_string_lossy().to_string();
    let _ = env.json(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Slow",
        "--harness",
        "process",
        "--command",
        &cmd,
        "--timeout",
        "1",
        "--json",
    ]);
    let _ = env.json(&[
        "task",
        "create",
        "Slow task",
        "--assignee",
        "Slow",
        "--json",
    ]);
    let started = Instant::now();
    let tick = env.json(&["run", "tick", "--json"]);
    let elapsed = started.elapsed();
    assert_eq!(tick["runs"].as_array().unwrap().len(), 1, "tick: {tick}");
    let run = &tick["runs"][0];
    assert_eq!(run["status"], "failed", "run: {run}");
    assert_eq!(run["failure_code"], "deadline", "run: {run}");
    assert!(
        elapsed < Duration::from_secs(5),
        "timeout took {:.1}s",
        elapsed.as_secs_f64()
    );
}

#[cfg(unix)]
#[test]
fn company_process_harness_sandbox_confines_writes() {
    if skip_if_nested_sandbox("company_process_harness_sandbox_confines_writes") { return; }
    let env = CompanyEnv::new();
    env.json(&["init", "Sandbox Co", "--key", "SBOX", "--json"]);
    let escape = env._base.path().join("escaped.txt");
    let escape_q = shell_quote(&escape.to_string_lossy());
    let script = env._base.path().join("confined-harness.sh");
    let body = format!(
        "#!/bin/sh\ncat >/dev/null\necho inside > inside.txt\necho escaped > {escape_q} && echo escaped-ok\n"
    );
    write_script(&script, &body);
    let cmd = script.to_string_lossy().to_string();
    let _ = env.json(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Confined",
        "--harness",
        "process",
        "--command",
        &cmd,
        "--timeout",
        "10",
        "--json",
    ]);
    let created = env.json(&[
        "task",
        "create",
        "Confined task",
        "--assignee",
        "Confined",
        "--json",
    ]);
    let task_id = created["task"]["id"].as_str().unwrap().to_string();
    let tick = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick["runs"].as_array().unwrap().len(), 1, "tick: {tick}");
    let run = &tick["runs"][0];
    assert_eq!(run["status"], "failed", "run: {run}");
    assert!(
        !escape.exists(),
        "write escaped sandbox: {}",
        escape.display()
    );
    assert!(
        env.company_home
            .join("work")
            .join(&task_id)
            .join("inside.txt")
            .is_file(),
        "inside workdir write should succeed"
    );
    let msg = run["failure_message"].as_str().unwrap_or("");
    assert!(
        run["failure_code"] == "configuration"
            || msg.contains("Operation not permitted")
            || msg.contains("Permission denied")
            || msg.contains("Read-only file system"),
        "expected sandbox failure, got {run}"
    );
}

#[test]
fn company_user_price_table_prices_unpriced_model_usage() {
    let env = CompanyEnv::new();
    env.json(&["init", "Pricing Co", "--key", "PRCE", "--json"]);
    fs::write(
        env.home.join("config.json"),
        json!({
            "prices": {
                "scripted-model": {
                    "input_per_million": 1000.0,
                    "output_per_million": 2000.0
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let (base_url, requests) = scripted_server(vec![
        tool_call(
            "p1",
            "flywheel_update_task",
            json!({"status": "done", "resolution": "priced task done"}),
        ),
        final_msg("Priced task finished."),
    ]);
    let _ = env.json(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Ada",
        "--provider",
        "ollama",
        "--model",
        "scripted-model",
        "--base-url",
        &base_url,
        "--max-steps",
        "6",
        "--json",
    ]);
    let _ = env.json(&[
        "task",
        "create",
        "Priced task",
        "--assignee",
        "Ada",
        "--json",
    ]);
    let tick = env.json(&["run", "tick", "--json"]);
    assert_eq!(tick["runs"].as_array().unwrap().len(), 1, "tick: {tick}");
    let run = &tick["runs"][0];
    assert_eq!(run["status"], "completed", "run: {run}");
    assert_eq!(run["cost_status"], "estimated", "run: {run}");
    // 51 input tokens at $1000/M + 16 output tokens at $2000/M = $0.083 = 8.3 cents.
    assert!(
        (run["cost_cents"].as_f64().unwrap() - 8.3).abs() < 1e-6,
        "cost: {run}"
    );
    assert!(
        (run["billed_cents"].as_f64().unwrap() - 8.3).abs() < 1e-6,
        "billed: {run}"
    );
    let state: Value =
        serde_json::from_str(&fs::read_to_string(env.company_home.join("state.json")).unwrap())
            .unwrap();
    assert_eq!(state["cost_events"][0]["status"], "estimated");
    assert!((state["cost_events"][0]["billed_cents"].as_f64().unwrap() - 8.3).abs() < 1e-6);
    let _ = requests;
}

#[test]
fn company_run_service_print_and_status_e2e() {
    let env = CompanyEnv::new();
    env.json(&["init", "Service Co", "--key", "SRVC", "--json"]);
    let printed = env.json(&[
        "run",
        "service",
        "install",
        "--interval",
        "60",
        "--print",
        "--json",
    ]);
    assert_eq!(printed["printed"], true, "printed: {printed}");
    assert_eq!(printed["label"], "com.uh.company.service-co");
    assert!(
        printed["platform"] == "launchd" || printed["platform"] == "systemd",
        "printed: {printed}"
    );
    assert_eq!(printed["interval"], 60);
    let content = printed["content"].as_str().unwrap();
    assert!(content.contains("run"), "{content}");
    assert!(content.contains("loop"), "{content}");
    assert!(content.contains("--interval"), "{content}");
    assert!(content.contains("60"), "{content}");
    assert!(
        content.contains(&env.company_home.to_string_lossy().to_string()),
        "{content}"
    );
    assert!(
        printed["log_path"]
            .as_str()
            .unwrap()
            .ends_with("logs/loop.log"),
        "printed: {printed}"
    );
    let unit_path = printed["unit_path"].as_str().unwrap();
    assert!(
        !std::path::Path::new(unit_path).exists(),
        "print must not install"
    );
    let status = env.json(&["run", "service", "status", "--json"]);
    assert_eq!(status["label"], "com.uh.company.service-co");
    assert_eq!(status["installed"], false, "status: {status}");
}

#[cfg(unix)]
impl CompanyEnv {
    fn state(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.company_home.join("state.json")).unwrap())
            .unwrap()
    }

    /// Hire a `process` agent named Proc running `body` and give it one task.
    fn process_agent(&self, body: &str) -> String {
        let script = self._base.path().join("agent.sh");
        write_script(&script, body);
        self.json(&[
            "agent",
            "hire",
            "general",
            "--name",
            "Proc",
            "--harness",
            "process",
            "--command",
            &script.to_string_lossy(),
            "--timeout",
            "30",
            "--json",
        ]);
        let task = self.json(&["task", "create", "Job", "--assignee", "Proc", "--json"]);
        task["task"]["id"].as_str().unwrap().to_string()
    }

    fn spawn_tick(&self) -> std::process::Child {
        self.cmd(&["run", "tick", "--json"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap()
    }

    /// Wait until `done` holds for the company state.
    fn wait_for(&self, what: &str, done: impl Fn(&Value) -> bool) {
        let until = Instant::now() + Duration::from_secs(15);
        while !done(&self.state()) {
            assert!(Instant::now() < until, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Written to the task folder by an agent script once it is really running.
#[cfg(unix)]
fn wait_file(path: &std::path::Path) {
    let until = Instant::now() + Duration::from_secs(15);
    while !path.exists() {
        assert!(Instant::now() < until, "no {}", path.display());
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
#[test]
fn company_live_run_survives_other_schedulers() {
    if skip_if_nested_sandbox("company_live_run_survives_other_schedulers") { return; }
    let env = CompanyEnv::new();
    env.json(&["init", "Live Co", "--key", "LIVE", "--json"]);
    let task = env.process_agent("#!/bin/sh\ntouch started\nsleep 4\necho finished\n");
    let mut worker = env.spawn_tick();
    wait_file(&env.company_home.join("work").join(&task).join("started"));

    for args in [
        &["run", "tick", "--json"][..],
        &["run", "wake", "Proc", "--task", &task, "--json"][..],
    ] {
        env.run(args);
        let runs = env.state()["runs"].clone();
        assert_eq!(runs.as_array().unwrap().len(), 1, "{args:?}: {runs}");
        assert_eq!(runs[0]["status"], "running", "{args:?}: {runs}");
    }
    assert!(worker.wait().unwrap().success());
    let runs = env.state()["runs"].clone();
    assert_eq!(runs[0]["status"], "completed", "{runs}");
    assert_eq!(runs[0]["summary"], "finished", "{runs}");
}

#[cfg(unix)]
#[test]
fn company_repeated_crashes_stop_retrying() {
    if skip_if_nested_sandbox("company_repeated_crashes_stop_retrying") { return; }
    let env = CompanyEnv::new();
    env.json(&["init", "Loop Co", "--key", "LOOP", "--json"]);
    let task = env.process_agent("#!/bin/sh\nsleep 20\n");
    for i in 1..=4 {
        let mut worker = env.spawn_tick();
        env.wait_for("a running run", |st| {
            let runs = st["runs"].as_array().unwrap();
            runs.len() == i && runs[i - 1]["status"] == "running"
        });
        worker.kill().unwrap();
        worker.wait().unwrap();
    }
    for _ in 0..2 {
        let tick = env.json(&["run", "tick", "--json"]);
        assert_eq!(tick["runs"].as_array().unwrap().len(), 0, "tick: {tick}");
    }
    let shown = env.json(&["task", "show", &task, "--json"]);
    assert_eq!(shown["status"], "blocked", "task: {shown}");
    assert!(
        shown["blocked_reason"]
            .as_str()
            .unwrap()
            .contains("4 times in a row"),
        "task: {shown}"
    );
}

#[cfg(unix)]
#[test]
fn company_cancel_stops_the_worker_and_sticks() {
    if skip_if_nested_sandbox("company_cancel_stops_the_worker_and_sticks") { return; }
    let env = CompanyEnv::new();
    env.json(&["init", "Stop Co", "--key", "STOP", "--json"]);
    let task = env.process_agent("#!/bin/sh\ntouch started\nsleep 5\ntouch survived\n");
    let work = env.company_home.join("work").join(&task);
    let started = Instant::now();
    let mut worker = env.spawn_tick();
    wait_file(&work.join("started"));
    let run_id = env.state()["runs"][0]["id"].as_str().unwrap().to_string();
    let out = env.json(&["run", "cancel", &run_id, "--json"]);
    assert_eq!(out["status"], "cancelled", "{out}");
    assert_eq!(out["worker_stopped"], true, "{out}");
    worker.wait().unwrap();
    let runs = env.state()["runs"].clone();
    assert_eq!(runs.as_array().unwrap().len(), 1, "{runs}");
    assert_eq!(runs[0]["status"], "cancelled", "{runs}");
    assert_eq!(runs[0]["outcome"], "cancelled", "{runs}");
    std::thread::sleep(Duration::from_secs(6).saturating_sub(started.elapsed()));
    assert!(!work.join("survived").exists(), "the agent kept working");
}

#[cfg(unix)]
#[test]
fn company_process_agent_only_reaches_company_data_through_tools() {
    if skip_if_nested_sandbox("company_process_agent_only_reaches_company_data_through_tools") { return; }
    let env = CompanyEnv::new();
    env.json(&["init", "Fence Co", "--key", "FNCE", "--json"]);
    env.json(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Other",
        "--harness-config",
        r#"{"api_key":"sk-other-agent"}"#,
        "--json",
    ]);
    let uh = shell_quote(bin());
    let task = env.process_agent(&format!(
        r#"#!/bin/sh
cat >/dev/null
pwd > cwd.txt
cat "$UH_COMPANY_HOME/state.json" > stolen.txt 2>/dev/null
echo '{{}}' > "$UH_COMPANY_HOME/state.json"
echo planted > "$UH_COMPANY_HOME/planted.txt"
{{
  echo '{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{}}}}'
  echo '{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"flywheel_update_task","arguments":{{"status":"done","resolution":"closed through the tools"}}}}}}'
}} | {uh} company mcp --run "$UH_COMPANY_RUN_ID" --home "$UH_COMPANY_HOME" > mcp.txt 2>&1
UH_COMPANY_API_KEY=wrong {uh} company mcp --run "$UH_COMPANY_RUN_ID" </dev/null > wrong-key.txt 2>&1
exit 0
"#
    ));
    let tick = env.json(&["run", "tick", "--json"]);
    let run = &tick["runs"][0];
    if run["failure_code"] == "configuration" {
        eprintln!("SKIP: no OS sandbox on this machine: {run}");
        return;
    }
    assert_eq!(run["status"], "completed", "{run}");
    let work = env.company_home.join("work").join(&task);
    let read = |name: &str| fs::read_to_string(work.join(name)).unwrap_or_default();
    assert_eq!(
        fs::canonicalize(read("cwd.txt").trim()).unwrap(),
        fs::canonicalize(&work).unwrap(),
        "agents start in their task folder"
    );
    assert_eq!(read("stolen.txt"), "", "company state was readable");
    assert!(!env.company_home.join("planted.txt").exists());
    assert!(
        read("wrong-key.txt").contains("does not match"),
        "{}",
        read("wrong-key.txt")
    );
    let st = env.state();
    assert_eq!(st["agents"].as_array().unwrap().len(), 2);
    let shown = env.json(&["task", "show", &task, "--json"]);
    assert_eq!(shown["status"], "done", "{shown} mcp: {}", read("mcp.txt"));
    assert_eq!(shown["resolution"], "closed through the tools");
}

#[cfg(unix)]
#[test]
fn company_routine_replaces_a_task_its_agent_abandoned() {
    if skip_if_nested_sandbox("company_routine_replaces_a_task_its_agent_abandoned") { return; }
    let env = CompanyEnv::new();
    env.json(&["init", "Daily Co", "--key", "DALY", "--json"]);
    // The agent answers but never closes its task.
    env.process_agent("#!/bin/sh\necho all good\n");
    env.json(&[
        "routine",
        "create",
        "--name",
        "Daily",
        "--instructions",
        "Do it",
        "--assign",
        "Proc",
        "--interval-seconds",
        "3600",
        "--json",
    ]);
    let tick_when_due = || {
        let path = env.company_home.join("state.json");
        let mut st = env.state();
        st["routines"][0]["next_run_ms"] = json!(0);
        fs::write(&path, serde_json::to_string_pretty(&st).unwrap()).unwrap();
        env.json(&["run", "tick", "--json"]);
    };
    let outcomes = || -> Vec<String> {
        env.state()["routine_runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["outcome"].as_str().unwrap().to_string())
            .collect()
    };
    tick_when_due(); // first run
    tick_when_due(); // a continuation is queued: not abandoned yet
    assert_eq!(outcomes(), ["materialised", "skipped"]);
    env.json(&["run", "tick", "--json"]); // last continuation
    tick_when_due();
    assert_eq!(outcomes(), ["materialised", "skipped", "materialised"]);
    let st = env.state();
    let tasks: Vec<&Value> = st["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["routine_id"].is_string())
        .collect();
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0]["status"], "cancelled");
    assert_ne!(tasks[1]["status"], "cancelled");
}

#[cfg(unix)]
#[test]
fn company_dashboard_redacts_agent_keys() {
    let env = CompanyEnv::new();
    env.json(&["init", "Dash Co", "--key", "DASH", "--json"]);
    env.json(&[
        "agent",
        "hire",
        "general",
        "--name",
        "Ada",
        "--harness-config",
        r#"{"api_key":"sk-dashboard-leak"}"#,
        "--json",
    ]);
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut server = env
        .cmd(&["serve", "--port", &port.to_string(), "--token", "t"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut body = String::new();
    for _ in 0..100 {
        if let Ok(mut c) = TcpStream::connect(("127.0.0.1", port)) {
            c.write_all(b"GET /api/company?token=t HTTP/1.1\r\nHost: x\r\n\r\n")
                .unwrap();
            let _ = c.read_to_string(&mut body);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = server.kill();
    let _ = server.wait();
    assert!(body.contains("\"Ada\""), "{body}");
    assert!(!body.contains("sk-dashboard-leak"), "{body}");
}
