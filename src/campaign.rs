//! Concurrent worktree campaigns: create isolated git worktrees for multiple
//! tasks up front, run budgeted child agents in parallel worker threads, commit
//! child changes, and record evidence on the task board. Parent stays untouched
//! until `uh tasks merge <id>`.

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::agent::{AgentOptions, AgentSession};
use crate::config::{Config, HarnessPaths};
use crate::sandbox::{ResolvedSandbox, SandboxMode};
use crate::tasks::{self, Task};
use crate::tools;
use crate::util::truncate_chars;

#[derive(Clone, Debug)]
pub struct CampaignOptions {
    pub model: Option<String>,
    pub provider: Option<String>,
    pub role: Option<String>,
    pub base_url: Option<String>,
    /// Explicit API key for the child agents (per-role key routing).
    pub api_key: Option<String>,
    pub max_steps: usize,
    pub concurrency: usize,
    pub sandbox_mode: Option<SandboxMode>,
    pub sandbox_network: Option<bool>,
    pub read_only_sources: Vec<crate::sandbox::ReadOnlySource>,
    pub require_writes: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CampaignOutcome {
    pub tasks: Vec<Task>,
    pub concurrency: usize,
    pub all_completed: bool,
}

pub fn run_campaign(
    root: &Path,
    raw_config: &Config,
    task_texts: &[String],
    opts: &CampaignOptions,
) -> Result<CampaignOutcome, String> {
    if task_texts.is_empty() {
        return Err("campaign requires at least one task".to_string());
    }
    let paths = Arc::new(HarnessPaths::new(root));
    if !tasks::is_git_repo(&paths.root) {
        return Err(
            "campaign requires a git repository workspace (worktree isolation)".to_string(),
        );
    }
    let trusted = crate::config::is_trusted(&paths.root);
    let (config, _) = raw_config.clone().effective_for_trust(trusted);
    let requested_sandbox = opts.sandbox_mode.unwrap_or(config.sandbox.mode);
    let resolved_sandbox = ResolvedSandbox::resolve(
        &config.sandbox,
        opts.sandbox_mode,
        opts.sandbox_network,
        &paths.root,
    )?;
    tools::unattended_unsandboxed_error(requested_sandbox, resolved_sandbox.backend)?;
    // Campaign children run headless; ask prompts would be unusable. Caller must
    // provide developer profile or --yes (approval Auto) and reject read-only.
    let mut role = opts
        .role
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    if role.is_none() && !config.hierarchy.worker.is_empty() {
        // Hierarchy default: worker model (e.g. local Ollama) executes campaign tasks.
        role = Some("worker".to_string());
    }
    let role_known = role.as_ref().map(|r| config.has_role(r)).unwrap_or(false);
    let concurrency = opts.concurrency.clamp(1, 8).min(task_texts.len());

    let mut jobs: Vec<(Task, std::path::PathBuf, String)> = Vec::new();
    for text in task_texts {
        let title = text.lines().next().unwrap_or(text);
        let task = tasks::add_task(&paths, title, role.as_deref().unwrap_or(""), "campaign")?;
        let (wt, branch) = match tasks::create_worktree(&paths.root, &paths, &task.id) {
            Ok(v) => v,
            Err(e) => {
                let _ = tasks::update_task(
                    &paths,
                    &task.id,
                    Some("failed"),
                    None,
                    Some(&format!("worktree creation failed: {e}")),
                    None,
                    None,
                    None,
                    None,
                );
                return Err(format!(
                    "campaign worktree setup failed for {}: {e}",
                    task.id
                ));
            }
        };
        let wt_s = wt.to_string_lossy().to_string();
        let _ = tasks::update_task(
            &paths,
            &task.id,
            Some("in_progress"),
            role.as_deref(),
            Some("campaign child running in isolated worktree"),
            Some(&wt_s),
            Some(&branch),
            None,
            None,
        );
        jobs.push((task, wt, branch));
    }

    let next = AtomicUsize::new(0);
    let board_lock = Mutex::new(());
    let results: Mutex<Vec<(String, String, String)>> = Mutex::new(Vec::new());
    let campaign_max_steps = opts.max_steps.clamp(1, 100);
    let base_opts = AgentOptions {
        model: if role_known { None } else { opts.model.clone() },
        provider: if role_known {
            None
        } else {
            opts.provider.clone()
        },
        role: role.clone(),
        base_url: if role_known {
            None
        } else {
            opts.base_url.clone()
        },
        api_key: opts.api_key.clone(),
        max_steps: Some(campaign_max_steps),
        approval: crate::tools::ApprovalMode::Auto,
        yes: false,
        session_id: None,
        resume: false,
        quiet: true,
        timeout_secs: None,
        stream: None,
        max_retries: None,
        retry_base_ms: None,
        sandbox_mode: opts.sandbox_mode,
        sandbox_network: opts.sandbox_network,
        project: None,
        read_only_sources: opts.read_only_sources.clone(),
        require_writes: opts.require_writes,
    };

    std::thread::scope(|scope| {
        for _ in 0..concurrency {
            let next = &next;
            let board_lock = &board_lock;
            let results = &results;
            let jobs = &jobs;
            let base_opts = base_opts.clone();
            let config = config.clone();
            let task_texts = task_texts.to_vec();
            let paths = Arc::clone(&paths);
            scope.spawn(move || loop {
                let idx = next.fetch_add(1, Ordering::SeqCst);
                if idx >= jobs.len() {
                    break;
                }
                let (task, wt, _branch) = &jobs[idx];
                let wt_s = wt.to_string_lossy().to_string();
                let text = &task_texts[idx];
                let outcome = (|| -> Result<(String, String), String> {
                    let mut child = AgentSession::new(wt, config.clone(), base_opts.clone())
                        .map_err(|e| format!("child session failed to start: {e}"))?;
                    let child_sid = child.session_id.clone();
                    let sent = child.send(text);
                    child.finish(if sent.is_ok() { "task-complete" } else { "task-error" });
                    let send_out = sent?;
                    let changed = tasks::worktree_changed_files(wt);
                    let committed = tasks::commit_worktree(
                        wt,
                        &format!("uh task {}: {}", task.id, task.title),
                    )?;
                    let files = if changed.is_empty() {
                        "(no workspace file changes)".to_string()
                    } else {
                        changed.join(", ")
                    };
                    let summary = format!(
                        "Completed in {wt_s} (committed: {}). Steps: {}/{}{} · tools: {} · tokens: {} · files: {} · Child session: {child_sid}. Summary: {}",
                        if committed { "yes" } else { "no changes" },
                        send_out.steps,
                        campaign_max_steps,
                        if send_out.budget_exhausted { " budget_exhausted" } else { "" },
                        send_out.tool_calls,
                        send_out.total_tokens,
                        files,
                        truncate_chars(&send_out.text, 1500)
                    );
                    Ok((child_sid, summary))
                })();
                let _guard = board_lock.lock().unwrap_or_else(|e| e.into_inner());
                match outcome {
                    Ok((child_sid, summary)) => {
                        let _ = tasks::update_task(
                            &paths,
                            &task.id,
                            Some("done"),
                            None,
                            Some("completed in worktree; awaiting parent review/merge"),
                            Some(&wt_s),
                            Some(_branch.as_str()),
                            Some(&child_sid),
                            Some(&summary),
                        );
                        results.lock().unwrap_or_else(|e| e.into_inner()).push((
                            task.id.clone(),
                            "done".to_string(),
                            summary,
                        ));
                    }
                    Err(e) => {
                        let summary = format!("Campaign child failed in {wt_s}: {e}");
                        let _ = tasks::update_task(
                            &paths,
                            &task.id,
                            Some("failed"),
                            None,
                            Some(&e),
                            Some(&wt_s),
                            Some(_branch.as_str()),
                            None,
                            Some(&summary),
                        );
                        results.lock().unwrap_or_else(|e| e.into_inner()).push((
                            task.id.clone(),
                            "failed".to_string(),
                            summary,
                        ));
                    }
                }
            });
        }
    });

    let ordered: Vec<Task> = jobs
        .iter()
        .filter_map(|(t, _, _)| tasks::find_task(&paths, &t.id))
        .collect();
    let all_completed = !ordered.is_empty() && ordered.iter().all(|t| t.status == "done");
    Ok(CampaignOutcome {
        tasks: ordered,
        concurrency,
        all_completed,
    })
}

/// Resolve sandbox policy for a campaign (used by CLI summaries/tests).
pub fn resolved_sandbox_label(config: &Config, root: &Path, trusted: bool) -> String {
    ResolvedSandbox::resolve(&config.sandbox, None, None, root)
        .map(|s| s.for_build(trusted).label())
        .unwrap_or_else(|e| format!("error: {e}"))
}
