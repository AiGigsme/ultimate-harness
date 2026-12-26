//! Deterministic play graphs: repeatable mechanics run as checked steps; the
//! model is invoked only for decisions or repairs (`agent` steps, often gated
//! by `when_failed` on a failing check).

use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::time::Instant;

use crate::agent::{self, AgentOptions};
use crate::config::{Config, HarnessPaths};
use crate::detect::{self, ProjectInfo};
use crate::exec::run_shell_sandboxed;
use crate::hooks;
use crate::sandbox::{ResolvedSandbox, SandboxMode};
use crate::tools::{self, ApprovalMode};
use crate::ui;
use crate::util::{head_tail_chars, truncate_chars, utc_now_iso, write_atomic};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Command,
    Agent,
    Scan,
    Note,
}

impl StepKind {
    pub fn label(&self) -> &'static str {
        match self {
            StepKind::Command => "command",
            StepKind::Agent => "agent",
            StepKind::Scan => "scan",
            StepKind::Note => "note",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlayStep {
    pub id: String,
    #[serde(default)]
    pub description: String,
    pub kind: StepKind,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub verify: Option<String>,
    #[serde(default)]
    pub needs: Vec<String>,
    #[serde(default)]
    pub when_failed: Option<String>,
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Play {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub steps: Vec<PlayStep>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PlaysFile {
    #[serde(default)]
    pub plays: Vec<Play>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StepResult {
    pub id: String,
    pub kind: String,
    pub description: String,
    pub status: String,
    pub message: String,
    pub exit_code: Option<i32>,
    pub output_tail: String,
    pub duration_ms: u128,
    pub optional: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlayReport {
    pub play: String,
    pub success: bool,
    pub started_at: String,
    pub finished_at: String,
    pub steps: Vec<StepResult>,
}

impl PlayReport {
    pub fn failed_step(&self) -> Option<&StepResult> {
        self.steps
            .iter()
            .rev()
            .find(|s| s.status == "fail" && !s.optional)
    }
}

#[derive(Clone, Debug)]
pub struct PlayRunOptions {
    pub config: Config,
    pub project: ProjectInfo,
    pub approval: ApprovalMode,
    pub yes: bool,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub role: Option<String>,
    pub base_url: Option<String>,
    pub quiet: bool,
    pub stream: Option<bool>,
    pub sandbox_mode: Option<SandboxMode>,
    pub sandbox_network: Option<bool>,
    /// True when the play came from `.harness/plays.json` (repository-controlled)
    /// rather than the built-in detector-generated play set.
    pub custom_play: bool,
}

fn step(id: &str, description: &str, kind: StepKind) -> PlayStep {
    PlayStep {
        id: id.into(),
        description: description.into(),
        kind,
        command: None,
        prompt: None,
        verify: None,
        needs: Vec::new(),
        when_failed: None,
        optional: false,
        timeout_secs: None,
    }
}

fn cmd_step(id: &str, description: &str, command: &str) -> PlayStep {
    let mut s = step(id, description, StepKind::Command);
    s.command = Some(command.to_string());
    s
}

pub const BUILTIN_NAMES: &[&str] = &[
    "understand",
    "build",
    "test",
    "verify",
    "fix",
    "fix-tests",
    "review",
];

pub fn builtin_description(name: &str) -> &'static str {
    match name {
        "understand" => {
            "Scan the repo deterministically and refresh UNDERSTANDING.md + HARNESS.md snapshot"
        }
        "build" => "Run the detected build command for the primary stack",
        "test" => "Run the detected test command for the primary stack",
        "verify" => "Run build, test, and optional lint as a checked chain",
        "fix" => "Run build; if it fails, the agent fixes the cause and build is re-verified",
        "fix-tests" => {
            "Run tests; if they fail, the agent fixes the cause and tests are re-verified"
        }
        "review" => "Agent reviews pending git changes and reports findings (no edits required)",
        _ => "",
    }
}

pub fn load_custom_plays(paths: &HarnessPaths) -> Result<Vec<Play>, String> {
    if !paths.plays.is_file() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(&paths.plays)
        .map_err(|e| format!("read {}: {e}", paths.plays.display()))?;
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let file: PlaysFile = serde_json::from_str(&text)
        .map_err(|e| format!("invalid {}: {e}", paths.plays.display()))?;
    for play in &file.plays {
        validate_play(play)?;
    }
    Ok(file.plays)
}

fn validate_play(play: &Play) -> Result<(), String> {
    if play.name.trim().is_empty() {
        return Err("play has an empty name".to_string());
    }
    if play.steps.is_empty() {
        return Err(format!("play `{}` has no steps", play.name));
    }
    let mut seen: Vec<&str> = Vec::new();
    for (idx, s) in play.steps.iter().enumerate() {
        if s.id.trim().is_empty() {
            return Err(format!("play `{}`: step {idx} has an empty id", play.name));
        }
        if seen.contains(&s.id.as_str()) {
            return Err(format!(
                "play `{}`: duplicate step id `{}`",
                play.name, s.id
            ));
        }
        for dep in s.needs.iter().chain(s.when_failed.iter()) {
            if !seen.contains(&dep.as_str()) {
                return Err(format!(
                    "play `{}`: step `{}` references `{dep}` before it is defined",
                    play.name, s.id
                ));
            }
        }
        if s.kind == StepKind::Command
            && s.command
                .as_deref()
                .map(|c| c.trim().is_empty())
                .unwrap_or(true)
        {
            return Err(format!(
                "play `{}`: command step `{}` needs a `command`",
                play.name, s.id
            ));
        }
        if s.kind == StepKind::Agent
            && s.prompt
                .as_deref()
                .map(|p| p.trim().is_empty())
                .unwrap_or(true)
        {
            return Err(format!(
                "play `{}`: agent step `{}` needs a `prompt`",
                play.name, s.id
            ));
        }
        seen.push(&s.id);
    }
    Ok(())
}

/// Build a built-in play for the detected project.
pub fn builtin_play(name: &str, info: &ProjectInfo) -> Result<Play, String> {
    let primary = info.primary();
    let build = primary.and_then(|s| s.build.clone());
    let test = primary.and_then(|s| s.test.clone());
    let lint = primary.and_then(|s| s.lint.clone());
    match name {
        "understand" => Ok(Play {
            name: "understand".into(),
            description: builtin_description("understand").into(),
            steps: vec![step(
                "scan",
                "Scan languages, stacks, commands, entrypoints, symbols, git state, and refresh reports",
                StepKind::Scan,
            )],
        }),
        "build" => {
            let cmd = build.ok_or_else(|| {
                "No build command detected for the primary stack. Add a custom play in .harness/plays.json or set up a recognized manifest.".to_string()
            })?;
            Ok(Play {
                name: "build".into(),
                description: builtin_description("build").into(),
                steps: vec![cmd_step("build", "Run the detected build command", &cmd)],
            })
        }
        "test" => {
            let cmd = test.ok_or_else(|| {
                "No test command detected for the primary stack. Add a custom play in .harness/plays.json.".to_string()
            })?;
            Ok(Play {
                name: "test".into(),
                description: builtin_description("test").into(),
                steps: vec![cmd_step("test", "Run the detected test command", &cmd)],
            })
        }
        "verify" => {
            if build.is_none() && test.is_none() {
                return Err("No build or test command detected for the primary stack. Add a custom play in .harness/plays.json.".to_string());
            }
            let mut steps = Vec::new();
            if let Some(b) = &build {
                steps.push(cmd_step("build", "Run the detected build command", b));
            }
            if let Some(t) = &test {
                steps.push(cmd_step("test", "Run the detected test command", t));
            }
            if let Some(l) = &lint {
                let mut s = cmd_step("lint", "Run the detected lint command (optional)", l);
                s.optional = true;
                steps.push(s);
            }
            Ok(Play {
                name: "verify".into(),
                description: builtin_description("verify").into(),
                steps,
            })
        }
        "fix" => {
            let cmd = build.ok_or_else(|| {
                "No build command detected; `fix` needs a build check. Add a custom play in .harness/plays.json.".to_string()
            })?;
            let mut fix = step(
                "fix",
                "Agent diagnoses and fixes the failing build, then the build is re-verified",
                StepKind::Agent,
            );
            fix.when_failed = Some("check".into());
            fix.prompt = Some(format!(
                "The build command `{cmd}` failed. Diagnose the failure from the captured error output, inspect the relevant files, apply the smallest correct fix, and ensure the build succeeds. Do not weaken checks, delete tests, or hide errors. When finished, summarize the cause and the fix."
            ));
            fix.verify = Some(cmd.clone());
            fix.timeout_secs = Some(300);
            Ok(Play {
                name: "fix".into(),
                description: builtin_description("fix").into(),
                steps: vec![
                    cmd_step(
                        "check",
                        "Run the build check; if it passes no model is called",
                        &cmd,
                    ),
                    fix,
                ],
            })
        }
        "fix-tests" => {
            let cmd = test.ok_or_else(|| {
                "No test command detected; `fix-tests` needs a test check. Add a custom play in .harness/plays.json.".to_string()
            })?;
            let mut fix = step(
                "fix",
                "Agent fixes failing tests, then tests are re-verified",
                StepKind::Agent,
            );
            fix.when_failed = Some("check".into());
            fix.prompt = Some(format!(
                "The test command `{cmd}` failed. Diagnose the real cause from the captured test output, inspect the affected code, apply the smallest correct fix, and make the failing tests pass without deleting or weakening them. When finished, summarize the cause and the fix."
            ));
            fix.verify = Some(cmd.clone());
            fix.timeout_secs = Some(600);
            Ok(Play {
                name: "fix-tests".into(),
                description: builtin_description("fix-tests").into(),
                steps: vec![
                    cmd_step("check", "Run tests; if they pass no model is called", &cmd),
                    fix,
                ],
            })
        }
        "review" => {
            let mut s = step(
                "review",
                "Agent inspects git status/diff and reports findings by severity",
                StepKind::Agent,
            );
            s.prompt = Some(
                "Review the pending changes in this repository like a careful senior engineer. Use git_status and git_diff, then read the surrounding code where needed. Check for broken callers, error-handling gaps, security issues (secrets, path escapes, command injection), missing tests, and stale docs. Do not edit files unless the user explicitly asked for fixes. Report concrete findings ordered by severity with file paths and evidence; if you find nothing serious, say so clearly."
                    .to_string(),
            );
            Ok(Play {
                name: "review".into(),
                description: builtin_description("review").into(),
                steps: vec![s],
            })
        }
        other => Err(format!("unknown built-in play `{other}`")),
    }
}

/// Resolve a play by name and report whether it came from `.harness/plays.json`.
/// Custom plays override built-ins of the same name.
pub fn resolve_play_with_origin(
    name: &str,
    info: &ProjectInfo,
    paths: &HarnessPaths,
) -> Result<(Play, bool), String> {
    let custom = load_custom_plays(paths)?;
    if let Some(p) = custom.into_iter().find(|p| p.name == name) {
        return Ok((p, true));
    }
    if BUILTIN_NAMES.contains(&name) {
        return Ok((builtin_play(name, info)?, false));
    }
    let mut names: Vec<String> = BUILTIN_NAMES.iter().map(|s| s.to_string()).collect();
    for p in load_custom_plays(paths).unwrap_or_default() {
        names.push(p.name);
    }
    Err(format!(
        "unknown play `{name}`. Available: {}",
        names.join(", ")
    ))
}

/// Resolve a play by name: custom plays override built-ins.
pub fn resolve_play(name: &str, info: &ProjectInfo, paths: &HarnessPaths) -> Result<Play, String> {
    resolve_play_with_origin(name, info, paths).map(|(p, _)| p)
}

pub fn render_play_list(info: &ProjectInfo, paths: &HarnessPaths) -> Result<String, String> {
    let mut lines = Vec::new();
    lines.push("Built-in plays:".to_string());
    for name in BUILTIN_NAMES {
        let status = match builtin_play(name, info) {
            Ok(_) => String::new(),
            Err(reason) => format!("  (unavailable: {reason})"),
        };
        lines.push(format!(
            "  {:<10} {}{}",
            name,
            builtin_description(name),
            status
        ));
    }
    let custom = load_custom_plays(paths)?;
    if !custom.is_empty() {
        lines.push("Custom plays (.harness/plays.json):".to_string());
        for p in custom {
            lines.push(format!(
                "  {:<10} {} ({} step(s))",
                p.name,
                if p.description.is_empty() {
                    "(no description)"
                } else {
                    &p.description
                },
                p.steps.len()
            ));
        }
    }
    Ok(lines.join("\n"))
}

#[allow(clippy::too_many_arguments)]
fn run_command_step(
    paths: &HarnessPaths,
    play: &str,
    step: &PlayStep,
    command: &str,
    timeout_secs: u64,
    quiet: bool,
    trusted: bool,
    sandbox: &ResolvedSandbox,
) -> (bool, String, Option<i32>, String, u128) {
    let start = Instant::now();
    if trusted {
        let pre = hooks::run_event_in(
            paths,
            "pre_build",
            &json!({"play": play, "step": step.id, "command": command}),
            true,
            sandbox,
        );
        if pre.blocked() {
            return (
                false,
                format!("pre_build hook blocked the step:\n{}", pre.format_results()),
                None,
                pre.format_results(),
                start.elapsed().as_millis(),
            );
        }
    }
    let out = run_shell_sandboxed(
        &paths.root,
        command,
        timeout_secs,
        !quiet,
        None,
        &[],
        sandbox,
    );
    let combined = out.combined();
    let mut message = format!("$ {command} — {}", out.summary_line());
    if trusted {
        let post = hooks::run_event_in(
            paths,
            "post_build",
            &json!({"play": play, "step": step.id, "command": command, "ok": out.success(), "exit_code": out.exit_code}),
            true,
            sandbox,
        );
        if post.ran() {
            message.push_str(&format!("\nhooks: {}", post.format_results()));
        }
    }
    let output_tail = head_tail_chars(combined.trim_end(), 2000, 5000);
    (
        out.success(),
        message,
        out.exit_code,
        output_tail,
        start.elapsed().as_millis(),
    )
}

/// Execute a play graph in declaration order, honoring `needs`, `when_failed`,
/// and `optional` gating. Persists the report to .harness/state/last_play.json.
pub fn run_play(
    play: &Play,
    paths: &HarnessPaths,
    opts: &PlayRunOptions,
) -> Result<PlayReport, String> {
    validate_play(play)?;
    let started_at = utc_now_iso();
    let mut statuses: HashMap<String, String> = HashMap::new();
    let mut outputs: HashMap<String, String> = HashMap::new();
    let mut results: Vec<StepResult> = Vec::new();
    let trusted = crate::config::is_trusted(&paths.root);
    let sandbox = ResolvedSandbox::resolve(
        &opts.config.sandbox,
        opts.sandbox_mode,
        opts.sandbox_network,
        &paths.root,
    )?;
    let requested_sandbox = opts.sandbox_mode.unwrap_or(opts.config.sandbox.mode);
    let (approval, guard_warning) =
        tools::guard_unsandboxed_auto(opts.approval, requested_sandbox, sandbox.backend, opts.yes);
    if let Some(warning) = &guard_warning {
        if opts.quiet {
            eprintln!("uh: warning: {warning}");
        } else {
            ui::warn(warning);
        }
    }
    let build_sandbox = sandbox.for_build(trusted);

    if !opts.quiet {
        ui::header(&format!("Play: {} — {}", play.name, play.description));
    }

    for (idx, step) in play.steps.iter().enumerate() {
        let desc = if step.description.is_empty() {
            step.id.clone()
        } else {
            step.description.clone()
        };
        let mut skip_reason: Option<String> = None;
        if let Some(wf) = &step.when_failed {
            match statuses.get(wf).map(|s| s.as_str()) {
                Some("fail") => {}
                Some(_) => skip_reason = Some(format!("skipped: `{wf}` passed")),
                None => return Err(format!("play `{}`: unknown step `{wf}`", play.name)),
            }
        }
        if skip_reason.is_none() {
            for dep in &step.needs {
                match statuses.get(dep).map(|s| s.as_str()) {
                    Some("pass") => {}
                    Some(_) => {
                        skip_reason = Some(format!("skipped: dependency `{dep}` did not pass"));
                        break;
                    }
                    None => return Err(format!("play `{}`: unknown step `{dep}`", play.name)),
                }
            }
        }
        if let Some(reason) = skip_reason {
            if !opts.quiet {
                println!(
                    "  {} [{}] {} — {}",
                    ui::dim("↷"),
                    idx + 1,
                    ui::bold(&step.id),
                    ui::dim(&reason)
                );
            }
            statuses.insert(step.id.clone(), "skip".into());
            results.push(StepResult {
                id: step.id.clone(),
                kind: step.kind.label().into(),
                description: desc,
                status: "skip".into(),
                message: reason,
                exit_code: None,
                output_tail: String::new(),
                duration_ms: 0,
                optional: step.optional,
            });
            continue;
        }

        if !opts.quiet {
            ui::step(idx + 1, &format!("{} — {}", step.id, desc));
        }
        let start = Instant::now();
        let mut exit_code: Option<i32> = None;
        let mut output_tail = String::new();
        let passed;
        let mut message;

        match step.kind {
            StepKind::Scan => match detect::scan_project(&paths.root) {
                Ok(info) => {
                    let mut msg = format!(
                        "{} — {} file(s), {} source, {} stack(s)",
                        info.name,
                        info.file_count,
                        info.source_files,
                        info.stacks.len()
                    );
                    if approval == ApprovalMode::ReadOnly {
                        msg.push_str("; read-only: no files written");
                        passed = true;
                    } else {
                        match detect::write_understanding(paths, &info) {
                            Ok(()) => {
                                msg.push_str("; wrote .harness/UNDERSTANDING.md");
                                passed = true;
                            }
                            Err(e) => {
                                msg = e;
                                passed = false;
                            }
                        }
                    }
                    message = msg;
                    if !opts.quiet && passed {
                        let report = detect::render_report(&info);
                        println!("{report}");
                    }
                }
                Err(e) => {
                    passed = false;
                    message = e;
                }
            },
            StepKind::Note => {
                passed = true;
                message = step
                    .command
                    .clone()
                    .or_else(|| step.prompt.clone())
                    .unwrap_or_else(|| desc.clone());
                if !opts.quiet {
                    ui::info(&message);
                }
            }
            StepKind::Command => {
                let command = step.command.clone().unwrap_or_default();
                if approval == ApprovalMode::ReadOnly {
                    passed = false;
                    let msg =
                        format!("read-only mode: command execution denied (would run `{command}`)");
                    message = msg.clone();
                    exit_code = None;
                    output_tail = msg;
                } else {
                    // Repository-controlled custom plays in an untrusted workspace
                    // need explicit consent in ask mode; --yes is opt-in auto
                    // approval and `uh trust` pre-approves project-defined plays.
                    let allowed = if opts.custom_play && !trusted {
                        if approval == ApprovalMode::Auto {
                            true
                        } else {
                            ui::warn(
                                "Approval required: custom play command from .harness/plays.json in an untrusted workspace",
                            );
                            println!(
                                "{}",
                                ui::dim(&format!(
                                    "play `{}` step `{}`:\n$ {command}",
                                    play.name, step.id
                                ))
                            );
                            ui::confirm(&format!(
                                "Allow custom play `{}` to run this command?",
                                play.name
                            ))
                        }
                    } else {
                        true
                    };
                    if !allowed {
                        passed = false;
                        let msg = format!(
                            "User denied custom play command in untrusted workspace: `{command}` (run `uh trust` to pre-approve project plays)"
                        );
                        message = msg.clone();
                        exit_code = None;
                        output_tail = msg;
                    } else {
                        let timeout = step.timeout_secs.unwrap_or(300).clamp(1, 3600);
                        let step_sandbox = if !opts.custom_play
                            || matches!(
                                play.name.as_str(),
                                "build" | "test" | "verify" | "fix" | "fix-tests"
                            ) {
                            &build_sandbox
                        } else {
                            &sandbox
                        };
                        let (ok, msg, code, tail, _ms) = run_command_step(
                            paths,
                            &play.name,
                            step,
                            &command,
                            timeout,
                            opts.quiet,
                            trusted,
                            step_sandbox,
                        );
                        passed = ok;
                        message = msg;
                        exit_code = code;
                        output_tail = tail;
                        if !ok {
                            let stack = opts
                                .project
                                .primary()
                                .map(|s| s.kind.clone())
                                .unwrap_or_else(|| "play".to_string());
                            let check = format!("{}.{}", play.name, step.id);
                            if let Err(e) = crate::mind::observe_failure_with_command(
                                &stack,
                                &check,
                                Some(&command),
                                &output_tail,
                                &paths.root,
                                None,
                            ) {
                                if !opts.quiet {
                                    ui::warn(&format!("mind: {e}"));
                                }
                            }
                        }
                    }
                }
            }
            StepKind::Agent => {
                let mut prompt = step.prompt.clone().unwrap_or_default();
                if let Some(wf) = &step.when_failed {
                    let failure = outputs.get(wf).cloned().unwrap_or_default();
                    prompt.push_str(&format!(
                        "\n\nCaptured output from failing step `{wf}`:\n```\n{}\n```\nWork in the current workspace, use your tools to inspect and fix the cause, and verify the result before finishing.",
                        head_tail_chars(&failure, 1500, 4000)
                    ));
                }
                let agent_opts = AgentOptions {
                    model: opts.model.clone(),
                    provider: opts.provider.clone(),
                    role: opts.role.clone().or_else(|| match play.name.as_str() {
                        "fix" | "fix-tests" => Some("edit".to_string()),
                        "review" => Some("review".to_string()),
                        _ => None,
                    }),
                    base_url: opts.base_url.clone(),
                    api_key: None,
                    max_steps: None,
                    approval,
                    yes: opts.yes,
                    session_id: None,
                    resume: false,
                    quiet: opts.quiet,
                    timeout_secs: None,
                    stream: opts.stream,
                    max_retries: None,
                    retry_base_ms: None,
                    sandbox_mode: opts.sandbox_mode,
                    sandbox_network: opts.sandbox_network,
                    project: None,
                    read_only_sources: Vec::new(),
                    require_writes: false,
                };
                match agent::AgentSession::new(&paths.root, opts.config.clone(), agent_opts) {
                    Ok(mut session) => {
                        let send_res = session.send(&prompt);
                        session.finish(if send_res.is_ok() {
                            "play-complete"
                        } else {
                            "play-error"
                        });
                        match send_res {
                            Ok(outcome) => {
                                message = format!(
                                    "agent finished in {} step(s), {} tool call(s) (session {})",
                                    outcome.steps, outcome.tool_calls, session.session_id
                                );
                                output_tail = truncate_chars(&outcome.text, 1500);
                                if let Some(verify_cmd) = step.verify.as_deref() {
                                    if !opts.quiet {
                                        ui::info(&format!("verifying with `{verify_cmd}`"));
                                    }
                                    let verify_sandbox = if !opts.custom_play
                                        || matches!(
                                            play.name.as_str(),
                                            "build" | "test" | "verify" | "fix" | "fix-tests"
                                        ) {
                                        &build_sandbox
                                    } else {
                                        &sandbox
                                    };
                                    let (ok, vmsg, code, tail, _ms) = run_command_step(
                                        paths,
                                        &play.name,
                                        step,
                                        verify_cmd,
                                        step.timeout_secs.unwrap_or(600).clamp(1, 3600),
                                        opts.quiet,
                                        trusted,
                                        verify_sandbox,
                                    );
                                    passed = ok;
                                    message = format!("{message}; verify: {vmsg}");
                                    exit_code = code;
                                    output_tail = tail;
                                } else {
                                    passed = true;
                                }
                            }
                            Err(e) => {
                                passed = false;
                                message = format!("agent step failed: {e}");
                            }
                        }
                    }
                    Err(e) => {
                        passed = false;
                        message = format!("could not start agent for step: {e}");
                    }
                }
            }
        }

        let duration_ms = start.elapsed().as_millis();
        let status = if passed { "pass" } else { "fail" };
        statuses.insert(step.id.clone(), status.into());
        outputs.insert(step.id.clone(), output_tail.clone());
        if !opts.quiet {
            if passed {
                println!(
                    "  {} {} passed in {}",
                    ui::green("✓"),
                    step.id,
                    ui::dim(&format!("{:.1}s", duration_ms as f64 / 1000.0))
                );
            } else {
                println!(
                    "  {} {} failed ({}) in {}",
                    ui::red("✗"),
                    step.id,
                    exit_code
                        .map(|c| format!("exit {c}"))
                        .unwrap_or_else(|| "error".into()),
                    ui::dim(&format!("{:.1}s", duration_ms as f64 / 1000.0))
                );
                if !step.optional {
                    if !output_tail.trim().is_empty() {
                        println!(
                            "{}",
                            ui::dim(&format!(
                                "--- {} output (tail) ---\n{}",
                                step.id,
                                head_tail_chars(&output_tail, 1200, 3000)
                            ))
                        );
                    }
                    if let Some(err) = step.error_hint() {
                        println!("{}", ui::dim(&err));
                    }
                } else {
                    println!(
                        "  {} optional step `{}` failed; continuing",
                        ui::yellow("!"),
                        step.id
                    );
                }
            }
        }
        results.push(StepResult {
            id: step.id.clone(),
            kind: step.kind.label().into(),
            description: desc,
            status: status.into(),
            message,
            exit_code,
            output_tail,
            duration_ms,
            optional: step.optional,
        });
    }

    // A failing step is resolved when a later `when_failed` step ran and passed
    // (for example: build check fails, the fix agent repairs it, verify passes).
    let repaired: HashSet<String> = results
        .iter()
        .filter(|r| r.status == "pass")
        .filter_map(|r| {
            play.steps
                .iter()
                .find(|s| s.id == r.id)
                .and_then(|s| s.when_failed.clone())
        })
        .collect();
    let success = results
        .iter()
        .all(|r| r.status != "fail" || r.optional || repaired.contains(&r.id));
    let report = PlayReport {
        play: play.name.clone(),
        success,
        started_at,
        finished_at: utc_now_iso(),
        steps: results,
    };
    if approval != ApprovalMode::ReadOnly {
        fs::create_dir_all(&paths.state)
            .map_err(|e| format!("create {}: {e}", paths.state.display()))?;
        let json = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
        write_atomic(&paths.last_play, format!("{json}\n").as_bytes())?;
        // Trust ladder: watch → correct → save → let go. Best effort, advisory.
        match crate::trust_ladder::record_play_run(paths, &play.name, success) {
            Ok(ladder) if ladder.promotion_ready && !opts.quiet => {
                ui::info(&ladder.message);
            }
            Ok(_) => {}
            Err(e) => {
                if !opts.quiet {
                    ui::warn(&format!("trust ladder: {e}"));
                }
            }
        }
    }
    if !opts.quiet {
        if success {
            let fixed: Vec<&str> = report
                .steps
                .iter()
                .filter(|r| r.status == "fail" && repaired.contains(&r.id))
                .map(|r| r.id.as_str())
                .collect();
            if fixed.is_empty() {
                ui::ok(&format!("Play `{}` completed successfully.", play.name));
            } else {
                ui::ok(&format!(
                    "Play `{}` completed successfully (repaired step `{}`).",
                    play.name,
                    fixed.join("`, `")
                ));
            }
        } else {
            let failed = report.failed_step().map(|s| s.id.as_str()).unwrap_or("?");
            ui::err(&format!("Play `{}` failed at step `{failed}`.", play.name));
        }
    }
    Ok(report)
}

impl PlayStep {
    /// Optional note rendered when a failing command step has no agent repair.
    fn error_hint(&self) -> Option<String> {
        if self.kind == StepKind::Command {
            Some("Hint: fix the cause, then re-run; use `--fix` on build/test for an agent repair loop, or `uh launch`.".to_string())
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fixture() -> (tempfile::TempDir, HarnessPaths, ProjectInfo) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"playdemo\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        crate::init::init_workspace(&root).unwrap();
        let paths = HarnessPaths::new(&root);
        let info = detect::scan_project(&root).unwrap();
        (tmp, paths, info)
    }

    fn opts(info: ProjectInfo) -> PlayRunOptions {
        PlayRunOptions {
            config: Config::default(),
            project: info,
            approval: ApprovalMode::Auto,
            yes: false,
            model: Some("fake".into()),
            provider: None,
            role: None,
            base_url: Some("http://127.0.0.1:9/v1".into()),
            quiet: true,
            stream: None,
            sandbox_mode: Some(SandboxMode::None),
            sandbox_network: None,
            custom_play: false,
        }
    }

    #[test]
    fn builtin_plays_follow_detected_stack() {
        let (_tmp, paths, info) = fixture();
        let build = builtin_play("build", &info).unwrap();
        assert_eq!(build.steps[0].command.as_deref(), Some("cargo build"));
        let verify = builtin_play("verify", &info).unwrap();
        assert!(verify.steps.iter().any(|s| s.id == "build"));
        assert!(verify.steps.iter().any(|s| s.id == "test"));
        let fix = builtin_play("fix", &info).unwrap();
        assert_eq!(fix.steps[1].when_failed.as_deref(), Some("check"));
        assert_eq!(fix.steps[1].verify.as_deref(), Some("cargo build"));
        let understand = builtin_play("understand", &info).unwrap();
        assert_eq!(understand.steps[0].kind, StepKind::Scan);
        let list = render_play_list(&info, &paths).unwrap();
        assert!(list.contains("fix-tests"));
        assert!(resolve_play("nope", &info, &paths).is_err());
    }

    #[test]
    fn custom_play_runs_needs_and_when_failed_gating() {
        let (_tmp, paths, info) = fixture();
        let play = Play {
            name: "gate-demo".into(),
            description: "tests".into(),
            steps: vec![
                PlayStep {
                    id: "ok".into(),
                    description: "passes".into(),
                    kind: StepKind::Command,
                    command: Some("true".into()),
                    prompt: None,
                    verify: None,
                    needs: vec![],
                    when_failed: None,
                    optional: false,
                    timeout_secs: None,
                },
                PlayStep {
                    id: "after".into(),
                    description: "needs ok".into(),
                    kind: StepKind::Command,
                    command: Some("true".into()),
                    prompt: None,
                    verify: None,
                    needs: vec!["ok".into()],
                    when_failed: None,
                    optional: false,
                    timeout_secs: None,
                },
                PlayStep {
                    id: "repair".into(),
                    description: "only after failure".into(),
                    kind: StepKind::Command,
                    command: Some("false".into()),
                    prompt: None,
                    verify: None,
                    needs: vec![],
                    when_failed: Some("ok".into()),
                    optional: false,
                    timeout_secs: None,
                },
            ],
        };
        let report = run_play(&play, &paths, &opts(info)).unwrap();
        assert!(report.success);
        assert_eq!(report.steps[0].status, "pass");
        assert_eq!(report.steps[1].status, "pass");
        assert_eq!(report.steps[2].status, "skip");
        assert!(paths.last_play.is_file());
    }

    #[test]
    fn failing_required_step_fails_play_but_optional_lint_does_not() {
        let (_tmp, paths, info) = fixture();
        let play = Play {
            name: "fail-demo".into(),
            description: String::new(),
            steps: vec![
                PlayStep {
                    id: "bad".into(),
                    description: "fails".into(),
                    kind: StepKind::Command,
                    command: Some("echo nope >&2; exit 4".into()),
                    prompt: None,
                    verify: None,
                    needs: vec![],
                    when_failed: None,
                    optional: false,
                    timeout_secs: None,
                },
                PlayStep {
                    id: "never".into(),
                    description: "depends on bad".into(),
                    kind: StepKind::Command,
                    command: Some("true".into()),
                    prompt: None,
                    verify: None,
                    needs: vec!["bad".into()],
                    when_failed: None,
                    optional: false,
                    timeout_secs: None,
                },
            ],
        };
        let report = run_play(&play, &paths, &opts(info.clone())).unwrap();
        assert!(!report.success);
        assert_eq!(report.steps[0].exit_code, Some(4));
        assert!(report.steps[0].output_tail.contains("nope"));
        assert_eq!(report.steps[1].status, "skip");

        let lint_play = Play {
            name: "lint".into(),
            description: String::new(),
            steps: vec![PlayStep {
                id: "lint".into(),
                description: "optional".into(),
                kind: StepKind::Command,
                command: Some("exit 1".into()),
                prompt: None,
                verify: None,
                needs: vec![],
                when_failed: None,
                optional: true,
                timeout_secs: None,
            }],
        };
        let report = run_play(&lint_play, &paths, &opts(info)).unwrap();
        assert!(report.success);
    }

    #[test]
    fn when_failed_repair_passing_marks_play_successful() {
        let (_tmp, paths, info) = fixture();
        let play = Play {
            name: "repair-demo".into(),
            description: String::new(),
            steps: vec![
                PlayStep {
                    id: "check".into(),
                    description: "fails first".into(),
                    kind: StepKind::Command,
                    command: Some("exit 1".into()),
                    prompt: None,
                    verify: None,
                    needs: vec![],
                    when_failed: None,
                    optional: false,
                    timeout_secs: None,
                },
                PlayStep {
                    id: "repair".into(),
                    description: "repair runs after failure".into(),
                    kind: StepKind::Command,
                    command: Some("true".into()),
                    prompt: None,
                    verify: None,
                    needs: vec![],
                    when_failed: Some("check".into()),
                    optional: false,
                    timeout_secs: None,
                },
            ],
        };
        let report = run_play(&play, &paths, &opts(info)).unwrap();
        assert!(report.success, "repaired check should count as resolved");
        assert_eq!(report.steps[0].status, "fail");
        assert_eq!(report.steps[1].status, "pass");
    }

    #[test]
    fn read_only_blocks_commands_scans_and_report_writes() {
        let (_tmp, paths, info) = fixture();
        let cmd_play = Play {
            name: "blocked".into(),
            description: String::new(),
            steps: vec![PlayStep {
                id: "touch".into(),
                description: "must not run in read-only".into(),
                kind: StepKind::Command,
                command: Some("echo ran > pwned.txt".into()),
                prompt: None,
                verify: None,
                needs: vec![],
                when_failed: None,
                optional: false,
                timeout_secs: None,
            }],
        };
        let mut ro = opts(info.clone());
        ro.approval = ApprovalMode::ReadOnly;
        let report = run_play(&cmd_play, &paths, &ro).unwrap();
        assert!(!report.success);
        assert_eq!(report.steps[0].status, "fail");
        assert!(
            report.steps[0].message.contains("read-only"),
            "{}",
            report.steps[0].message
        );
        assert!(!paths.root.join("pwned.txt").exists());
        assert!(
            !paths.last_play.exists(),
            "read-only must not persist play report"
        );

        // Scan play in read-only mode scans in memory and writes nothing.
        let _ = fs::remove_file(&paths.understanding_md);
        let scan = builtin_play("understand", &info).unwrap();
        let report = run_play(&scan, &paths, &ro).unwrap();
        assert!(report.success);
        assert!(
            report.steps[0].message.contains("no files written"),
            "{}",
            report.steps[0].message
        );
        assert!(!paths.understanding_md.exists());
        assert!(!paths.last_play.exists());
    }

    #[test]
    fn invalid_custom_plays_report_clear_errors() {
        let (_tmp, paths, _info) = fixture();
        fs::write(&paths.plays, r#"{"plays":[{"name":"bad","steps":[{"id":"a","kind":"command","needs":["missing"],"command":"true"}]}]}"#).unwrap();
        let err = load_custom_plays(&paths).unwrap_err();
        assert!(err.contains("references `missing`"));
        fs::write(
            &paths.plays,
            r#"{"plays":[{"name":"ok","steps":[{"id":"a","kind":"note","description":"hello"}]}]}"#,
        )
        .unwrap();
        let loaded = load_custom_plays(&paths).unwrap();
        assert_eq!(loaded.len(), 1);
    }

    #[test]
    fn scan_play_refreshes_understanding() {
        let (_tmp, paths, info) = fixture();
        let play = builtin_play("understand", &info).unwrap();
        let report = run_play(&play, &paths, &opts(info)).unwrap();
        assert!(report.success);
        assert!(paths.understanding_md.is_file());
        assert_eq!(report.steps[0].status, "pass");
    }
}
