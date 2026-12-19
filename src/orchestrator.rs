//! Orchestrator + Constructor state for the Control Room.
//!
//! - Orchestrator: chat with the top-level (director) model and turn a goal plus
//!   selected PC Mind Map targets into a JSON project plan.
//! - Constructor: build the plan into a fresh project workspace using the
//!   configured worker model via `campaign` worktrees + merge gate, running in a
//!   background thread and reporting progress through persisted state.
//! - State lives per-user (`~/.ultimate-harness/orchestrator.json`), never in
//!   project files; keys are never written to it.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::agent::{Message, resolve_model_for_target};
use crate::campaign::{self, CampaignOptions};
use crate::config::{self, Config, HarnessPaths};
use crate::credentials;
use crate::http;
use crate::init;
use crate::provider::{self, ApiKind, TargetRequest, provider_for};
use crate::tasks;
use crate::util::{harness_home, slugify, truncate_chars, unix_millis, utc_now_iso, write_atomic};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ChatMsg {
    pub role: String,
    pub content: String,
    #[serde(default)]
    pub at: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PlanTask {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub campaign_task_id: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Plan {
    pub id: String,
    pub project_name: String,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub stack: Vec<String>,
    #[serde(default)]
    pub targets: Vec<String>,
    #[serde(default)]
    pub tasks: Vec<PlanTask>,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub created_at: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ConstructorJob {
    pub id: String,
    #[serde(default)]
    pub plan_id: String,
    pub status: String,
    pub project_dir: String,
    pub model: String,
    #[serde(default)]
    pub started_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub log: Vec<String>,
    #[serde(default)]
    pub merged: usize,
    #[serde(default)]
    pub failed: usize,
    #[serde(default)]
    pub empty: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ControlState {
    #[serde(default)]
    pub selected: Vec<String>,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub conversation: Vec<ChatMsg>,
    #[serde(default)]
    pub plan: Option<Plan>,
    #[serde(default)]
    pub constructor: Option<ConstructorJob>,
    #[serde(default)]
    pub updated_at: String,
}

pub fn state_path() -> PathBuf {
    harness_home().join("orchestrator.json")
}

pub fn load_state() -> ControlState {
    fs::read_to_string(state_path())
        .ok()
        .and_then(|t| serde_json::from_str::<ControlState>(&t).ok())
        .unwrap_or_default()
}

pub fn save_state(state: &ControlState) -> Result<(), String> {
    let home = harness_home();
    fs::create_dir_all(&home).map_err(|e| format!("create {}: {e}", home.display()))?;
    let text = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
    let path = state_path();
    write_atomic(&path, format!("{text}\n").as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn persist_locked(state: &ControlState) {
    let mut next = state.clone();
    next.updated_at = utc_now_iso();
    let _ = save_state(&next);
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RouteInfo {
    pub role: String,
    pub provider: String,
    pub provider_name: String,
    pub model: String,
    pub base_url: String,
    pub api: String,
    pub local: bool,
    pub provider_source: String,
    pub model_source: String,
    pub label: String,
}

pub struct Route {
    pub info: RouteInfo,
    pub api: ApiKind,
    pub api_key: Option<String>,
}

fn config_for_role(root: &Path, preferred: Option<&str>, fallbacks: &[&str]) -> (Config, String) {
    let trusted = config::is_trusted(root);
    let (mut cfg, _) = HarnessPaths::new(root)
        .load_config()
        .effective_for_trust(trusted);
    let mut candidates: Vec<&str> = Vec::new();
    if let Some(p) = preferred {
        candidates.push(p);
    }
    candidates.extend_from_slice(fallbacks);
    for name in candidates {
        if let Some(rc) = cfg.role_config(name) {
            if !rc.provider.trim().is_empty() {
                cfg.provider = rc.provider.trim().to_ascii_lowercase();
            }
            if !rc.model.trim().is_empty() {
                cfg.model = rc.model.trim().to_string();
            }
            if !rc.base_url.trim().is_empty() {
                cfg.base_url = rc.base_url.trim().trim_end_matches('/').to_string();
            }
            return (cfg, name.to_string());
        }
    }
    (cfg, String::new())
}

/// Resolve provider/model/key for a role (no network beyond optional model
/// auto-detection).
pub fn resolve_route(
    root: &Path,
    preferred: Option<&str>,
    fallbacks: &[&str],
) -> Result<Route, String> {
    let (cfg, role_used) = config_for_role(root, preferred, fallbacks);
    let selection = provider::load_selection();
    let get = |k: &str| credentials::env_or_stored(k);
    let target = provider::resolve_target(
        &TargetRequest {
            provider_override: None,
            model_override: None,
            base_url_override: None,
            config: &cfg,
            selection: &selection,
        },
        &get,
    )?;
    let api_key = provider::resolve_api_key_for_target(None, &target, &get)?;
    let model = resolve_model_for_target(&target, api_key.as_deref())?;
    let role = if role_used.is_empty() {
        "selection".to_string()
    } else {
        role_used
    };
    let label = format!("{}:{}", target.provider_id, model);
    Ok(Route {
        info: RouteInfo {
            role,
            provider: target.provider_id,
            provider_name: target.provider_name,
            model,
            base_url: target.base_url,
            api: target.api.label().to_string(),
            local: target.local,
            provider_source: target.provider_source,
            model_source: target.model_source,
            label,
        },
        api: target.api,
        api_key,
    })
}

/// Resolve a route without auto-detecting a model over the network (for status
/// panels / GET endpoints).
pub fn preview_route(
    root: &Path,
    preferred: Option<&str>,
    fallbacks: &[&str],
) -> Result<RouteInfo, String> {
    let (cfg, role_used) = config_for_role(root, preferred, fallbacks);
    let selection = provider::load_selection();
    let get = |k: &str| credentials::env_or_stored(k);
    let target = provider::resolve_target(
        &TargetRequest {
            provider_override: None,
            model_override: None,
            base_url_override: None,
            config: &cfg,
            selection: &selection,
        },
        &get,
    )?;
    let explicit = target.explicit_model.clone().unwrap_or_else(|| {
        if target.default_model.is_empty() {
            "(auto-detect)".to_string()
        } else {
            target.default_model.clone()
        }
    });
    let role = if role_used.is_empty() {
        "selection".to_string()
    } else {
        role_used
    };
    Ok(RouteInfo {
        role,
        provider: target.provider_id.clone(),
        provider_name: target.provider_name,
        model: explicit.clone(),
        base_url: target.base_url,
        api: target.api.label().to_string(),
        local: target.local,
        provider_source: target.provider_source,
        model_source: target.model_source,
        label: format!("{}:{}", target.provider_id, explicit),
    })
}

struct Completion {
    text: String,
}

fn simple_complete(
    route: &Route,
    system: &str,
    history: &[ChatMsg],
    user: &str,
    max_tokens: u32,
) -> Result<Completion, String> {
    let mut messages: Vec<Message> = Vec::new();
    for m in history.iter().rev().take(10).rev() {
        let role = if m.role == "assistant" {
            "assistant"
        } else {
            "user"
        };
        messages.push(Message {
            role: role.to_string(),
            content: Some(m.content.clone()),
            ..Default::default()
        });
    }
    messages.push(Message {
        role: "user".to_string(),
        content: Some(user.to_string()),
        ..Default::default()
    });
    let provider = provider_for(route.api);
    let body = provider
        .build_body(&provider::ModelRequest {
            model: &route.info.model,
            system,
            messages: &messages,
            tools: None,
            budget_note: None,
            max_tokens,
            temperature: 0.2,
            stream: false,
        })
        .map_err(|e| format!("build model request: {e}"))?;
    let url = provider.endpoint_url(&route.info.base_url);
    let headers = provider.request_headers(route.api_key.as_deref());
    let timeout = Duration::from_secs(180);
    let mut last_err = String::new();
    for attempt in 0..2 {
        match http::post_json(&url, &headers, &body.to_string(), timeout) {
            Ok(resp) if (200..300).contains(&resp.status) => {
                let reply = provider
                    .parse_response(&resp.body, false)
                    .map_err(|e| format!("model response error: {e}"))?;
                let text = reply.content.trim().to_string();
                if text.is_empty() {
                    return Err("model returned an empty response".to_string());
                }
                return Ok(Completion { text });
            }
            Ok(resp) => {
                let msg = format!(
                    "model endpoint returned HTTP {}: {}",
                    resp.status,
                    truncate_chars(resp.body.trim(), 800)
                );
                let retryable = matches!(resp.status, 408 | 409 | 429) || resp.status >= 500;
                last_err = msg;
                if !retryable || attempt == 1 {
                    break;
                }
            }
            Err(e) => {
                last_err = format!("model request failed: {e}");
                if attempt == 1 {
                    break;
                }
            }
        }
        thread::sleep(Duration::from_millis(400));
    }
    Err(last_err)
}

fn selected_context(selected: &[String]) -> String {
    if selected.is_empty() {
        return "(no PC Mind Map targets selected — design a greenfield project)".to_string();
    }
    let mut out = String::new();
    for path in selected.iter().take(12) {
        let p = Path::new(path);
        let name = p
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| path.clone());
        let entries: Vec<String> = fs::read_dir(p)
            .map(|rd| {
                rd.flatten()
                    .take(12)
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .collect()
            })
            .unwrap_or_default();
        out.push_str(&format!(
            "- {} ({}) — top entries: {}\n",
            name,
            path,
            if entries.is_empty() {
                "(none / unreadable)".to_string()
            } else {
                entries.join(", ")
            }
        ));
    }
    out
}

const ORCH_SYSTEM: &str = "You are the Orchestrator for Ultimate Harness on the user's computer. \
You analyze the selected PC Mind Map targets and help design a new project plan. \
Be concise and practical. When asked for a plan, return ONLY strict JSON with this shape: \
{\"project_name\":\"short-kebab-name\",\"summary\":\"2-4 sentences\",\"stack\":[\"language/tools\"],\
\"tasks\":[{\"title\":\"short task title\",\"description\":\"self-contained coding task for a worker agent\"}]}. \
Provide 2-6 concrete, independent tasks suitable for a local worker coding agent in a fresh git repo. \
No markdown fences, no extra keys outside the JSON.";

pub fn chat(
    root: &Path,
    selected: &[String],
    history: &[ChatMsg],
    message: &str,
) -> Result<(String, ChatMsg, RouteInfo), String> {
    let route = resolve_route(root, Some("director"), &[])?;
    let system = format!(
        "{ORCH_SYSTEM}\n\nSelected PC targets:\n{}",
        selected_context(selected)
    );
    let user = format!(
        "User goal/message: {}\nTalk through architecture/design or ask clarifying questions. If the user wants a buildable plan, remind them to click Analyze & Design Plan.",
        message.trim()
    );
    let comp = simple_complete(&route, &system, history, &user, 1200)?;
    let text = comp.text;
    let reply = ChatMsg {
        role: "assistant".to_string(),
        content: text.clone(),
        at: utc_now_iso(),
    };
    Ok((text, reply, route.info))
}

#[derive(Deserialize)]
struct RawTask {
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: String,
}

#[derive(Deserialize)]
struct RawPlan {
    #[serde(default)]
    project_name: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    stack: Vec<String>,
    #[serde(default)]
    tasks: Vec<RawTask>,
}

fn parse_plan(text: &str) -> Result<RawPlan, String> {
    let cleaned = text
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    let json_slice = match (cleaned.find('{'), cleaned.rfind('}')) {
        (Some(a), Some(b)) if b >= a => &cleaned[a..=b],
        _ => cleaned,
    };
    let v: Value = serde_json::from_str(json_slice).map_err(|e| {
        format!(
            "model did not return valid plan JSON ({e}): {}",
            truncate_chars(cleaned, 400)
        )
    })?;
    let plan: RawPlan =
        serde_json::from_value(v).map_err(|e| format!("plan JSON shape was invalid: {e}"))?;
    Ok(plan)
}

pub fn generate_plan(
    root: &Path,
    selected: &[String],
    goal: &str,
) -> Result<(Plan, RouteInfo), String> {
    let goal = goal.trim();
    if goal.is_empty() {
        return Err("enter a goal or design brief for the Orchestrator first".to_string());
    }
    let route = resolve_route(root, Some("director"), &[])?;
    let system = format!(
        "{ORCH_SYSTEM}\n\nSelected PC targets:\n{}",
        selected_context(selected)
    );
    let user =
        format!("Design a new project for this goal: {goal}\nReturn the strict JSON plan now.");
    let comp = simple_complete(&route, &system, &[], &user, 1800)?;
    let raw = parse_plan(&comp.text)?;
    let raw_name = if raw.project_name.trim().is_empty() {
        "uh-project"
    } else {
        raw.project_name.trim()
    };
    let slug = slugify(raw_name);
    let project_name = if slug.is_empty() {
        "uh-project".to_string()
    } else {
        slug
    };
    let summary = if raw.summary.trim().is_empty() {
        truncate_chars(comp.text.trim(), 400)
    } else {
        raw.summary.trim().to_string()
    };
    let mut tasks_out: Vec<PlanTask> = Vec::new();
    for (i, t) in raw.tasks.into_iter().enumerate().take(8) {
        let title = if t.title.trim().is_empty() {
            format!("Task {}", i + 1)
        } else {
            t.title.trim().to_string()
        };
        let description = if t.description.trim().is_empty() {
            title.clone()
        } else {
            t.description.trim().to_string()
        };
        tasks_out.push(PlanTask {
            id: format!("p{}-{}", i + 1, crate::util::unix_secs()),
            title,
            description,
            status: "pending".to_string(),
            note: String::new(),
            campaign_task_id: String::new(),
        });
    }
    if tasks_out.is_empty() {
        tasks_out.push(PlanTask {
            id: "p1".to_string(),
            title: format!("Implement {}", project_name),
            description: format!("Implement the goal from scratch: {goal}"),
            status: "pending".to_string(),
            note: String::new(),
            campaign_task_id: String::new(),
        });
    }
    let stack: Vec<String> = raw
        .stack
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .take(12)
        .collect();
    let plan = Plan {
        id: format!("plan-{}", unix_millis()),
        project_name,
        goal: goal.to_string(),
        summary,
        stack,
        targets: selected.to_vec(),
        tasks: tasks_out,
        model: route.info.label.clone(),
        created_at: utc_now_iso(),
    };
    Ok((plan, route.info))
}

pub fn suggested_destination(plan: &Plan) -> String {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    format!(
        "{}/uh-constructs/{}",
        home.trim_end_matches('/'),
        plan.project_name
    )
}

pub fn expand_destination(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("destination path is required".to_string());
    }
    let expanded = if trimmed == "~" {
        std::env::var("HOME").map_err(|_| "HOME is not set".to_string())?
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        format!(
            "{}/{}",
            std::env::var("HOME")
                .map_err(|_| "HOME is not set".to_string())?
                .trim_end_matches('/'),
            rest
        )
    } else {
        trimmed.to_string()
    };
    let p = PathBuf::from(expanded);
    if !p.is_absolute() {
        return Err("destination path must be absolute or start with ~/".to_string());
    }
    Ok(p)
}

fn log_job(state: &Arc<Mutex<ControlState>>, line: impl Into<String>) {
    if let Ok(mut st) = state.lock() {
        let now = utc_now_iso();
        if let Some(job) = st.constructor.as_mut() {
            job.log.push(format!("[{}] {}", now, line.into()));
            if job.log.len() > 120 {
                let drop = job.log.len() - 120;
                job.log.drain(0..drop);
            }
            job.updated_at = now;
        }
        persist_locked(&st);
    }
}

fn run_constructor_job(state: Arc<Mutex<ControlState>>, dest: PathBuf, plan: Plan, route: Route) {
    let task_texts: Vec<String> = plan
        .tasks
        .iter()
        .map(|t| {
            format!(
                "Task: {}\n{}\nYou must actually create or edit the required files in this workspace using the write_file/edit_file tools, run relevant checks when possible, and finish with a concise summary of the files changed. Do not only describe a plan.",
                t.title, t.description
            )
        })
        .collect();
    log_job(
        &state,
        format!(
            "Starting {} task(s) with {} in {}",
            task_texts.len(),
            route.info.label,
            dest.display()
        ),
    );
    let cfg = Config::default();
    let opts = CampaignOptions {
        model: Some(route.info.model.clone()),
        provider: Some(route.info.provider.clone()),
        role: None,
        base_url: Some(route.info.base_url.clone()),
        max_steps: 8,
        concurrency: 2,
        sandbox_mode: None,
        sandbox_network: None,
    };
    let outcome = campaign::run_campaign(&dest, &cfg, &task_texts, &opts);
    match outcome {
        Err(e) => {
            log_job(&state, format!("Constructor failed: {e}"));
            if let Ok(mut st) = state.lock() {
                if let Some(job) = st.constructor.as_mut() {
                    job.status = "failed".to_string();
                    job.updated_at = utc_now_iso();
                }
                if let Some(p) = st.plan.as_mut() {
                    for t in p.tasks.iter_mut() {
                        if t.status != "done" {
                            t.status = "failed".to_string();
                            if t.note.is_empty() {
                                t.note = format!("constructor failed: {e}");
                            }
                        }
                    }
                }
                persist_locked(&st);
            }
        }
        Ok(out) => {
            let paths = HarnessPaths::new(&dest);
            let mut merged = 0usize;
            let mut failed = 0usize;
            let mut empty = 0usize;
            for (i, task) in out.tasks.iter().enumerate() {
                let mut final_status = task.status.clone();
                let mut final_note = if task.result.trim().is_empty() {
                    task.note.clone()
                } else {
                    truncate_chars(task.result.trim(), 600)
                };
                let campaign_task_id = task.id.clone();
                if task.status == "done" {
                    let ahead = tasks::git(
                        &dest,
                        &["rev-list", "--count", &format!("HEAD..{}", task.branch)],
                    )
                    .ok()
                    .and_then(|s| s.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                    if ahead == 0 {
                        // Worker finished but committed nothing: do not pretend this merged.
                        empty += 1;
                        final_status = "no_changes".to_string();
                        final_note = format!(
                            "worker produced no committed file changes — needs retry/follow-up. {}",
                            final_note
                        );
                        let msg = format!(
                            "No changes from {} ({}); worktree/branch cleaned up",
                            task.id, task.title
                        );
                        if !task.worktree.is_empty() {
                            let _ = tasks::git(
                                &dest,
                                &["worktree", "remove", "--force", &task.worktree],
                            );
                            let _ = tasks::git(&dest, &["worktree", "prune"]);
                        }
                        if !task.branch.is_empty() {
                            let _ = tasks::git(&dest, &["branch", "-D", &task.branch]);
                        }
                        log_job(&state, msg);
                    } else {
                        match tasks::merge_task(&dest, &paths, &task.id) {
                            Ok(_) => {
                                merged += 1;
                                final_note = format!(
                                    "merged into {} project; {}",
                                    dest.display(),
                                    final_note
                                );
                                log_job(&state, format!("Merged task {}: {}", task.id, task.title));
                            }
                            Err(e) => {
                                let msg = format!("merge failed for {}: {e}", task.id);
                                failed += 1;
                                log_job(&state, msg.clone());
                                final_note = format!("{final_note} | {msg}");
                            }
                        }
                    }
                } else {
                    failed += 1;
                    log_job(
                        &state,
                        format!("Worker task {} {}: {}", task.id, task.status, task.note),
                    );
                }
                if let Ok(mut st) = state.lock() {
                    if let Some(job) = st.constructor.as_mut() {
                        job.merged = merged;
                        job.failed = failed;
                        job.empty = empty;
                        job.updated_at = utc_now_iso();
                    }
                    if let Some(p) = st.plan.as_mut() {
                        if let Some(pt) = p.tasks.get_mut(i) {
                            pt.status = final_status;
                            pt.note = final_note;
                            pt.campaign_task_id = campaign_task_id;
                        }
                    }
                    persist_locked(&st);
                }
            }
            let status = if failed == 0 && empty == 0 {
                "done"
            } else if merged > 0 || empty > 0 {
                "partial"
            } else {
                "failed"
            };
            log_job(
                &state,
                format!(
                    "Construction {} — {} merged, {} failed, {} no-change. Project: {}",
                    status,
                    merged,
                    failed,
                    empty,
                    dest.display()
                ),
            );
            if let Ok(mut st) = state.lock() {
                if let Some(job) = st.constructor.as_mut() {
                    job.status = status.to_string();
                    job.merged = merged;
                    job.failed = failed;
                    job.empty = empty;
                    job.updated_at = utc_now_iso();
                }
                persist_locked(&st);
            }
        }
    }
}

/// Start a background constructor job for the current plan. Creates and
/// initializes a fresh git project at `destination`.
pub fn start_constructor(
    root: &Path,
    state: Arc<Mutex<ControlState>>,
    destination: &str,
) -> Result<ConstructorJob, String> {
    let plan = {
        let st = state
            .lock()
            .map_err(|_| "state lock poisoned".to_string())?;
        let plan = st.plan.clone().ok_or_else(|| {
            "no plan yet — design a plan in the Orchestrator panel first".to_string()
        })?;
        if let Some(job) = &st.constructor {
            if job.status == "running" {
                return Err("a constructor job is already running".to_string());
            }
        }
        plan
    };
    let route = resolve_route(root, Some("worker"), &["director"])?;
    let dest = expand_destination(destination)?;
    if dest.exists() {
        let non_empty = fs::read_dir(&dest)
            .map(|mut rd| rd.next().is_some())
            .unwrap_or(true);
        if non_empty {
            return Err(format!(
                "destination {} already exists and is not empty; choose a new or empty path",
                dest.display()
            ));
        }
    }
    fs::create_dir_all(&dest).map_err(|e| format!("create {}: {e}", dest.display()))?;
    init::init_workspace(&dest)?;
    if !tasks::is_git_repo(&dest) {
        tasks::git(&dest, &["init", "-q", "-b", "main"])?;
    }
    // Worktree task commits need a configured identity even on fresh machines /
    // CI runners with no global git user; keep it repo-local.
    if tasks::git(&dest, &["config", "user.name"]).is_err() {
        let _ = tasks::git(&dest, &["config", "user.name", "Ultimate Harness"]);
    }
    if tasks::git(&dest, &["config", "user.email"]).is_err() {
        let _ = tasks::git(&dest, &["config", "user.email", "uh@localhost"]);
    }
    tasks::git(&dest, &["add", "-A"])?;
    // New repos have no HEAD yet; provide a local fallback identity if needed.
    if tasks::git(&dest, &["rev-parse", "--verify", "HEAD"]).is_err() {
        tasks::git(
            &dest,
            &[
                "-c",
                "user.name=Ultimate Harness",
                "-c",
                "user.email=uh@localhost",
                "commit",
                "-qm",
                "Initialize project from Ultimate Harness constructor",
            ],
        )?;
    } else {
        let _ = tasks::git(
            &dest,
            &[
                "-c",
                "user.name=Ultimate Harness",
                "-c",
                "user.email=uh@localhost",
                "commit",
                "-qm",
                "Update harness scaffold",
            ],
        );
    }
    let now = utc_now_iso();
    let job = ConstructorJob {
        id: format!("construct-{}", unix_millis()),
        plan_id: plan.id.clone(),
        status: "running".to_string(),
        project_dir: dest.to_string_lossy().to_string(),
        model: route.info.label.clone(),
        started_at: now.clone(),
        updated_at: now,
        log: vec![format!("Created project at {}", dest.display())],
        merged: 0,
        failed: 0,
        empty: 0,
    };
    {
        let mut st = state
            .lock()
            .map_err(|_| "state lock poisoned".to_string())?;
        st.constructor = Some(job.clone());
        if let Some(p) = st.plan.as_mut() {
            for t in p.tasks.iter_mut() {
                t.status = "running".to_string();
                t.note.clear();
            }
        }
        persist_locked(&st);
    }
    let state2 = Arc::clone(&state);
    let dest2 = dest.clone();
    let plan2 = plan.clone();
    thread::spawn(move || run_constructor_job(state2, dest2, plan2, route));
    Ok(job)
}
