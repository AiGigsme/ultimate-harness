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

    // Cost event booked once (unpriced: no model price table in M0).
    let show = env.json(&["show", "--json"]);
    assert_eq!(show["counts"]["runs"], 1);
    assert_eq!(show["cost"]["events"], 1);
    let state: Value =
        serde_json::from_str(&fs::read_to_string(env.company_home.join("state.json")).unwrap())
            .unwrap();
    assert_eq!(state["runs"][0]["cost_status"], "unpriced");
    assert_eq!(state["runs"][0]["billed_cents"], 0.0);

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
