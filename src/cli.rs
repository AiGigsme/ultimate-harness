//! Command-line interface for the `uh` binary.

use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::VERSION;
use crate::agent::{self, AgentOptions, AgentSession};
use crate::audit;
use crate::campaign;
use crate::config::{self, AutonomyProfile, Config, HarnessPaths};
use crate::corrections;
use crate::dashboard;
use crate::detect;
use crate::hooks;
use crate::init;
use crate::learn;
use crate::mcp;
use crate::mcp_client;
use crate::memory;
use crate::mind;
use crate::plays::{self, PlayRunOptions};
use crate::provider::{self, ApiKind, TargetRequest, UserSelection};
use crate::sandbox::{self, ResolvedSandbox, SandboxMode};
use crate::scout;
use crate::skills;
use crate::tasks;
use crate::tools::{self, ApprovalMode};
use crate::ui;
use crate::update;
use crate::util::{
    harness_home, rel_display, resolve_for_write, slugify, truncate_chars, unix_millis,
    workspace_root, write_atomic,
};

struct Parsed {
    flags: HashSet<String>,
    values: HashMap<String, String>,
    multi_values: HashMap<String, Vec<String>>,
    positionals: Vec<String>,
}

impl Parsed {
    fn flag(&self, name: &str) -> bool {
        self.flags.contains(name)
    }
    fn value(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(|s| s.as_str())
    }
    fn values(&self, name: &str) -> Vec<&str> {
        self.multi_values
            .get(name)
            .map(|v| v.iter().map(String::as_str).collect())
            .unwrap_or_default()
    }
    fn workspace(&self) -> Option<&str> {
        self.value("--workspace")
    }
}

fn parse_args(
    args: &[String],
    bools: &[(&str, &str)],
    values: &[(&str, &str)],
) -> Result<Parsed, String> {
    let mut flags = HashSet::new();
    let mut vals = HashMap::new();
    let mut multi_vals: HashMap<String, Vec<String>> = HashMap::new();
    let mut positionals = Vec::new();
    let mut i = 0usize;
    let mut after_dd = false;
    while i < args.len() {
        let a = &args[i];
        if after_dd {
            positionals.push(a.clone());
            i += 1;
            continue;
        }
        if a == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if let Some((canon, _)) = bools
            .iter()
            .find(|(c, al)| a == c || (!al.is_empty() && a == al))
        {
            flags.insert(canon.to_string());
            i += 1;
            continue;
        }
        if let Some((k, v)) = a.split_once('=') {
            if let Some((canon, _)) = values
                .iter()
                .find(|(c, al)| k == *c || (!al.is_empty() && k == *al))
            {
                vals.insert(canon.to_string(), v.to_string());
                multi_vals
                    .entry(canon.to_string())
                    .or_default()
                    .push(v.to_string());
                i += 1;
                continue;
            }
            if bools
                .iter()
                .any(|(c, al)| k == *c || (!al.is_empty() && k == *al))
            {
                return Err(format!("option `{k}` does not take a value"));
            }
            return Err(format!("unknown option `{k}`"));
        }
        if let Some((canon, _)) = values
            .iter()
            .find(|(c, al)| a == *c || (!al.is_empty() && a == *al))
        {
            if i + 1 >= args.len() {
                return Err(format!("option `{a}` requires a value"));
            }
            vals.insert(canon.to_string(), args[i + 1].clone());
            multi_vals
                .entry(canon.to_string())
                .or_default()
                .push(args[i + 1].clone());
            i += 2;
            continue;
        }
        if a.starts_with('-') && a.len() > 1 {
            return Err(format!("unknown option `{a}`"));
        }
        positionals.push(a.clone());
        i += 1;
    }
    Ok(Parsed {
        flags,
        values: vals,
        multi_values: multi_vals,
        positionals,
    })
}

fn help_text() -> String {
    format!(
        r#"Ultimate Harness v{VERSION} — universal plug-and-play agent harness

USAGE
  uh                              Auto-init (if needed) and launch the interactive agent here
  uh <command> [options]

CORE
  init [path] [--build]           Scaffold .harness/, HARNESS.md, AGENTS.md block, skills, memory
  launch [prompt...]              Launch a durable agent session (one-shot if prompt given)
  run ...                         Alias for launch
  understand [--json]             Deterministic project scan → UNDERSTANDING.md + rules snapshot
  build [--fix]                   Run detected build; --fix lets the agent repair failures
  test [--fix]                    Run detected tests; --fix lets the agent repair failures
  verify [--fix]                  Build + tests + optional lint
  play list | run <name>          List or run deterministic play graphs (custom: .harness/plays.json)
  providers [--json]              List built-in provider profiles (Ollama, OpenAI, Anthropic, ...)
  keys|secrets [list|set <provider>|remove <provider>]
  site [list|presets|add|login|tools|call|access|logout|remove]  hosted MCP sites (OAuth sign-in once)
  self [status|init|research|sync|verify|install|rollback|push|unschedule]  UH researches and improves itself
                                  Store provider API keys per-user (macOS Keychain or 0600 secrets file; grok/claude/chatgpt aliases)
  model [name] [--provider ID] [--reset] [--json]
                                  Show or persist user-level model/provider selection
  models [--provider ID] [--base-url URL] [--json]
                                  Test connection and list available models (Grok/Claude/Ollama/...)
  hierarchy [set --director P[:M] --worker P[:M]|clear|--json]
                                  Director model + worker model hierarchy for delegate/campaign
  eval [--suite NAME] [--json] [--save]
                                  Run deterministic offline policy/behavior evaluation scenarios

MEMORY & SKILLS
  remember <text> [--tags a,b]    Save a durable project fact
  correct <mistake> [--fix TEXT]  Record a correction; repeats flag fixing the source
  corrections [--json]            List corrections (repeated first)
  recall [query]                  Search saved facts
  memory list|add|edit|forget|search|compact|sessions|export [path]
                                  Export memory hub (default: .harness/memory-hub/ with chat/skills/wiki/code_graph JSON)
  gap <text...> [--json]          Record a user gap in the persistent user-level Mind graph
  codemap index|sync|status|find|explore|callers|impact|tests|drop [--json]
                                  Local code map: symbols, references, callers, impact and affected tests
  mind [stats|lifecycle|list|show|query|gaps|candidates|proposals|confirm|reject|promote|promotion verify|link|archive|sync|compact] [--json]
                                  Inspect/manage the persistent Mind graph (gaps, capabilities, notes, candidates)
  scout [--dry-run] [--gap ID] [--explore-only] [--no-explore] [--targets N] [--json]
                                  Research top Mind Gaps into Candidates + Sheets (GET-only allowlisted HTTPS)
  scout status [--json]           Recent scout runs, eligible gaps/cooldowns, source health
  scout schedule --print [--hour H]
                                  Print (never install) a launchd plist / crontab line for daily scout
  attract [--dry-run] [--json] [--workspace PATH]
                                  Recompute Mind pull, propose/decay edges, promote Proposed Candidates
  bench import <file|-> | list [--json] | run <pack> [approval flags] | report <run> | history | stop
                                  Workbench: approval-gated sandbox checks, streaming logs, repair, reports
  adopted list|show|start|smoke|check-manifest|decide|adopt|retire|purge
                                  Lifecycle: snapshot isolated tools, evidence, adopt/retire decisions (see `uh adopted --help`)
  constructor resume <job-id> [--json] [--workspace PATH]
                                  Resume failed/no_changes/skipped tasks of a stopped Constructor job on current HEAD
  mind candidates [--eligible] [--proposed] [--gap ID] [--limit N] [--json]
                                  List researched Candidates sorted by relevance then stars (pull column)
  tasks [list|show|add|set|merge] Durable campaign board + worktree merge gate
  learn [latest|SESSION] [--json] Distill a session into a learned skill + memory fact
  campaign <task>... [--concurrency N] [--background] [--json]
                                  Run isolated worktree child agents concurrently (developer/--yes)
  capabilities [--json]            Inventory all wired tools/MCP/skills/hooks/plays/roles/profile
  dashboard [--port 7788] [--workspace PATH]
                                  Local Control Room admin panel + token-protected JSON API
  gc [--days N] [--dry-run] [--yes]  Apply retention policy to sessions/checkpoints
  restore [--session S] [--list] [--yes] <file>
                                  List or restore pre-edit file checkpoints
  skill list|show|add|remove        Skills (built-ins + .harness/skills/*.md with when/steps/never/proof)

INTEGRATIONS & OPS
  mcp [--allow-write] [--allow-exec] [--sandbox MODE] [--print-config]
                                  Serve tools over MCP stdio (read-only by default; --allow-exec fails closed without a sandbox unless --sandbox none)
  hooks list | test <event>       Inspect or explicitly test .harness/hooks.json hooks
  trust [--revoke] [--list]       One consent boundary: trust workspace → developer profile
  profile [plan|developer|locked] Show/set per-workspace autonomy profile
  status [--json]                 Show harness/project/session status
  audit [--json]                  Read-only Monday report: Broke/Fixed/Noisy/Merge/Ask
  ladder [promote|reset] <play>   Trust ladder: clean-run streaks (watch → let go)
  doctor [--json]                 Audit config, endpoint, model, tools, trust, detection
  trace [session] [--limit N]     List sessions or inspect a session event trace
  update [--check] [--apply] [--force] [--json]
                                  Check GitHub releases; --apply installs a verified binary
  completions <bash|zsh|fish>      Print a shell completion script
  help | version

COMMON OPTIONS
  --workspace <path>, -C <path>   Project directory (default: current directory)
  --yes, -y                       Auto-approve mutating tools for this run (use deliberately)
  --read-only                     Deny writes and command execution (plan/inspect mode)
  --provider <id>                 Provider profile (else HARNESS_PROVIDER, config, user selection, inference)
  --model <name>                  Model id (else HARNESS_MODEL, config, user selection, or auto-detect)
  --base-url <url>                OpenAI-compatible or Anthropic API root (overrides profile URL)
  --stream                        Enable SSE streaming responses (also HARNESS_STREAM=1 / config)
  --sandbox <mode>                auto | none | sandbox-exec | bwrap | docker (also config sandbox.mode)
  --sandbox-network               Allow network inside sandboxed commands (default denied)
  --quiet                         Suppress progress output (still prints final summary/answer)
  --resume [SESSION]              Resume latest or named session (launch)
  --help, -h                      Show help

ENVIRONMENT
  HARNESS_PROVIDER, HARNESS_BASE_URL, HARNESS_MODEL, HARNESS_STREAM, HARNESS_MAX_RETRIES
  Provider API keys: ANTHROPIC_API_KEY, OPENAI_API_KEY, OPENROUTER_API_KEY, DEEPSEEK_API_KEY,
  GROQ_API_KEY, MISTRAL_API_KEY, XAI_API_KEY, TOGETHER_API_KEY, FIREWORKS_API_KEY, GEMINI_API_KEY
  (HARNESS_API_KEY overrides any provider key), HARNESS_TIMEOUT_SECS, HARNESS_RETRY_BASE_MS
  HARNESS_HOME (trust + user model selection, default ~/.ultimate-harness), HARNESS_UPDATE_REPO
  HARNESS_NO_COLOR=1 / NO_COLOR  Disable ANSI colors

NOTES
  - Provider keys are read from environment variables or the per-user credential store (`uh keys set <provider>`, mode 0600), never from project files, memory, or logs.
  - The default model is auto-detected from a local Ollama/OpenAI-compatible endpoint.
  - Project hooks run only after `uh trust`; untrusted repos cannot self-trust.
  - Shell commands run with your user permissions via `sh -c` (there is no OS sandbox).
"#
    )
}

fn ensure_harness(root: &Path) -> Result<(HarnessPaths, bool), String> {
    let paths = HarnessPaths::new(root);
    let auto = !paths.is_initialized();
    if auto {
        init::init_workspace(root)?;
    }
    Ok((HarnessPaths::new(root), auto))
}

/// Like `ensure_harness`, but read-only runs must not create scaffold files.
fn ensure_harness_for_mode(root: &Path, read_only: bool) -> Result<(HarnessPaths, bool), String> {
    if read_only {
        Ok((HarnessPaths::new(root), false))
    } else {
        ensure_harness(root)
    }
}

/// Refresh project state only for writable runs; read-only runs use cached
/// state if present or scan in memory without writing UNDERSTANDING.md/state.
fn load_project_for_mode(
    paths: &HarnessPaths,
    read_only: bool,
) -> Result<detect::ProjectInfo, String> {
    if read_only {
        if let Some(info) = detect::load_project_state(paths) {
            return Ok(info);
        }
        detect::scan_project(&paths.root)
    } else {
        detect::refresh_and_save(paths)
    }
}

fn effective_mode(
    cfg: &Config,
    trusted: bool,
    profile: AutonomyProfile,
    yes: bool,
    read_only: bool,
) -> ApprovalMode {
    tools::effective_approval_with_profile(&cfg.approval, trusted, profile, yes, read_only)
}

fn sandbox_mode_from(p: &Parsed) -> Result<Option<SandboxMode>, String> {
    p.value("--sandbox").map(SandboxMode::parse).transpose()
}

fn play_opts_from_flags(
    p: &Parsed,
    cfg: Config,
    info: crate::detect::ProjectInfo,
    approval: ApprovalMode,
    quiet: bool,
    custom_play: bool,
) -> Result<PlayRunOptions, String> {
    Ok(PlayRunOptions {
        config: cfg,
        project: info,
        approval,
        yes: p.flag("--yes"),
        model: p.value("--model").map(|s| s.to_string()),
        provider: p.value("--provider").map(|s| s.to_string()),
        role: p.value("--role").map(|s| s.to_string()),
        base_url: p.value("--base-url").map(|s| s.to_string()),
        quiet,
        stream: if p.flag("--stream") { Some(true) } else { None },
        sandbox_mode: sandbox_mode_from(p)?,
        sandbox_network: if p.flag("--sandbox-network") {
            Some(true)
        } else {
            None
        },
        custom_play,
    })
}

// ---------------------------------------------------------------------------
// init / understand / build / test / verify / play
// ---------------------------------------------------------------------------

fn cmd_init(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[
            ("--help", "-h"),
            ("--build", ""),
            ("--quiet", ""),
            ("--allow-home", ""),
        ],
        &[("--workspace", "-C")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh init [path] [--build] [--workspace PATH] [--quiet]\n\nScaffold .harness/, HARNESS.md, AGENTS.md managed block, skills, memory, hooks, custom-play file, and MCP snippet. Never overwrites user-owned files; refreshes the managed snapshot block."
        );
        return 0;
    }
    let path_arg = p.positionals.first().map(|s| s.as_str()).or(p.workspace());
    let root = match workspace_root(path_arg) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    if is_protected_location(&root)
        && p.positionals.is_empty()
        && p.workspace().is_none()
        && !p.flag("--allow-home")
    {
        ui::err(
            "Refusing to scaffold a harness in the filesystem root or HOME directory. cd into a project or pass an explicit path (or --allow-home).",
        );
        return 1;
    }
    let quiet = p.flag("--quiet");
    let outcome = match init::init_workspace(&root) {
        Ok(o) => o,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    if !quiet {
        println!("{}", init::render_init_summary(&outcome));
        println!("\nNext steps:");
        println!(
            "  {}  Refresh project map and rules snapshot",
            ui::cyan("uh understand")
        );
        println!(
            "  {}  Launch the interactive agent (or `uh launch \"task\"`)",
            ui::cyan("uh launch")
        );
        println!(
            "  {}  Run detected build/tests",
            ui::cyan("uh build && uh test")
        );
    }
    if p.flag("--build") {
        let paths = HarnessPaths::new(&root);
        let cfg = paths.load_config();
        let info = match detect::refresh_and_save(&paths) {
            Ok(i) => i,
            Err(e) => {
                ui::err(&e);
                return 1;
            }
        };
        let play = match plays::builtin_play("build", &info) {
            Ok(pl) => pl,
            Err(e) => {
                ui::err(&e);
                return 1;
            }
        };
        let opts = PlayRunOptions {
            config: cfg,
            project: info,
            approval: ApprovalMode::ReadOnly,
            yes: false,
            model: None,
            provider: None,
            role: None,
            base_url: None,
            quiet,
            stream: None,
            sandbox_mode: None,
            sandbox_network: None,
            custom_play: false,
        };
        match plays::run_play(&play, &paths, &opts) {
            Ok(report) => {
                if quiet {
                    println!("build: {}", if report.success { "PASS" } else { "FAIL" });
                }
                return if report.success { 0 } else { 1 };
            }
            Err(e) => {
                ui::err(&e);
                return 1;
            }
        }
    }
    0
}

fn cmd_understand(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", ""), ("--quiet", "")],
        &[("--workspace", "-C")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh understand [--json] [--workspace PATH] [--quiet]\n\nRun the deterministic scanner: languages, stacks, build/test/lint/run commands, entry points, structure, key-file symbols, git state, test signals, and notes. Writes .harness/UNDERSTANDING.md + state and refreshes the managed snapshot in HARNESS.md."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let (paths, auto) = match ensure_harness(&root) {
        Ok(v) => v,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let info = match detect::refresh_and_save(&paths) {
        Ok(i) => i,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    if p.flag("--json") {
        match serde_json::to_string_pretty(&info) {
            Ok(s) => println!("{s}"),
            Err(e) => {
                ui::err(&e.to_string());
                return 1;
            }
        }
    } else if !p.flag("--quiet") {
        if auto {
            ui::info("Auto-initialized Ultimate Harness for this workspace.");
        }
        println!("{}", detect::render_report(&info));
        println!(
            "\n{}",
            ui::dim(
                "Saved: .harness/UNDERSTANDING.md and .harness/state/project.json (managed snapshot refreshed in HARNESS.md)"
            )
        );
    }
    0
}

fn cmd_build_like(kind: &str, args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[
            ("--help", "-h"),
            ("--fix", ""),
            ("--yes", "-y"),
            ("--read-only", ""),
            ("--quiet", ""),
            ("--stream", ""),
            ("--sandbox-network", ""),
            ("--no-init", ""),
            ("--allow-home", ""),
        ],
        &[
            ("--workspace", "-C"),
            ("--model", ""),
            ("--provider", ""),
            ("--role", ""),
            ("--base-url", ""),
            ("--sandbox", ""),
        ],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh {kind} [--fix] [--workspace PATH] [--yes] [--read-only] [--model M] [--base-url URL] [--quiet]\n\n{}",
            if kind == "build" {
                "Run the detected build command. --fix runs the deterministic build check first; only if it fails, an agent session diagnoses and fixes the cause, then the build is re-verified."
            } else {
                "Run the detected test command. --fix runs tests first; only if they fail, an agent session diagnoses and fixes the cause, then tests are re-verified."
            }
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let read_only = p.flag("--read-only");
    let (paths, auto) = match ensure_harness_for_mode(&root, read_only) {
        Ok(v) => v,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    if auto && !p.flag("--quiet") && !p.flag("--fix") {
        ui::info("Auto-initialized Ultimate Harness for this workspace.");
    }
    let cfg = paths.load_config();
    let quiet = p.flag("--quiet");
    let info = match load_project_for_mode(&paths, read_only) {
        Ok(i) => i,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let trusted = config::is_trusted(&paths.root);
    let profile = config::workspace_profile(&paths.root);
    let approval = effective_mode(&cfg, trusted, profile, p.flag("--yes"), read_only);
    let play_name = if p.flag("--fix") {
        if kind == "build" { "fix" } else { "fix-tests" }
    } else {
        kind
    };
    let play = match plays::builtin_play(play_name, &info) {
        Ok(pl) => pl,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let opts = match play_opts_from_flags(&p, cfg, info, approval, quiet, false) {
        Ok(o) => o,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    match plays::run_play(&play, &paths, &opts) {
        Ok(report) => {
            if quiet {
                println!("{kind}: {}", if report.success { "PASS" } else { "FAIL" });
            }
            if report.success { 0 } else { 1 }
        }
        Err(e) => {
            ui::err(&e);
            1
        }
    }
}

fn cmd_verify(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[
            ("--help", "-h"),
            ("--fix", ""),
            ("--yes", "-y"),
            ("--read-only", ""),
            ("--quiet", ""),
            ("--stream", ""),
            ("--sandbox-network", ""),
        ],
        &[
            ("--workspace", "-C"),
            ("--model", ""),
            ("--provider", ""),
            ("--role", ""),
            ("--base-url", ""),
            ("--sandbox", ""),
        ],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh verify [--fix] [--workspace PATH] [--yes] [--read-only] [--model M] [--base-url URL] [--quiet]\n\nRun build, tests, and optional lint as a checked chain. With --fix, failing build/tests trigger the fix play first, then a clean verify pass runs."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let read_only = p.flag("--read-only");
    let (paths, _auto) = match ensure_harness_for_mode(&root, read_only) {
        Ok(v) => v,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let cfg = paths.load_config();
    let quiet = p.flag("--quiet");
    let info = match load_project_for_mode(&paths, read_only) {
        Ok(i) => i,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let trusted = config::is_trusted(&paths.root);
    let profile = config::workspace_profile(&paths.root);
    let approval = effective_mode(&cfg, trusted, profile, p.flag("--yes"), read_only);
    let opts = match play_opts_from_flags(&p, cfg, info.clone(), approval, quiet, false) {
        Ok(o) => o,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--fix") {
        let build = info.primary().and_then(|s| s.build.clone());
        let test = info.primary().and_then(|s| s.test.clone());
        if build.is_none() && test.is_none() {
            ui::err(
                "No build or test command detected for the primary stack. Add a custom play in .harness/plays.json.",
            );
            return 1;
        }
        if build.is_some() {
            let play = match plays::builtin_play("fix", &info) {
                Ok(pl) => pl,
                Err(e) => {
                    ui::err(&e);
                    return 1;
                }
            };
            match plays::run_play(&play, &paths, &opts) {
                Ok(r) if r.success => {}
                Ok(_) => return 1,
                Err(e) => {
                    ui::err(&e);
                    return 1;
                }
            }
        }
        if test.is_some() {
            let play = match plays::builtin_play("fix-tests", &info) {
                Ok(pl) => pl,
                Err(e) => {
                    ui::err(&e);
                    return 1;
                }
            };
            match plays::run_play(&play, &paths, &opts) {
                Ok(r) if r.success => {}
                Ok(_) => return 1,
                Err(e) => {
                    ui::err(&e);
                    return 1;
                }
            }
        }
    }
    let play = match plays::builtin_play("verify", &info) {
        Ok(pl) => pl,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    match plays::run_play(&play, &paths, &opts) {
        Ok(report) => {
            if quiet {
                println!("verify: {}", if report.success { "PASS" } else { "FAIL" });
            }
            if report.success { 0 } else { 1 }
        }
        Err(e) => {
            ui::err(&e);
            1
        }
    }
}

fn cmd_play(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[
            ("--help", "-h"),
            ("--yes", "-y"),
            ("--read-only", ""),
            ("--quiet", ""),
            ("--stream", ""),
            ("--sandbox-network", ""),
        ],
        &[
            ("--workspace", "-C"),
            ("--model", ""),
            ("--provider", ""),
            ("--role", ""),
            ("--base-url", ""),
            ("--sandbox", ""),
        ],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh play list | run <name> [--workspace PATH] [--yes] [--read-only] [--model M] [--base-url URL] [--quiet]\n\nBuilt-in plays: understand, build, test, verify, fix, fix-tests, review. Add custom DAGs in .harness/plays.json (steps: command | agent | scan | note, with needs / when_failed / optional)."
        );
        return 0;
    }
    let sub = p.positionals.first().map(|s| s.as_str()).unwrap_or("list");
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    match sub {
        "list" | "ls" => {
            let (paths, _) = match ensure_harness(&root) {
                Ok(v) => v,
                Err(e) => {
                    ui::err(&e);
                    return 1;
                }
            };
            let info = match detect::refresh_and_save(&paths) {
                Ok(i) => i,
                Err(e) => {
                    ui::err(&e);
                    return 1;
                }
            };
            match plays::render_play_list(&info, &paths) {
                Ok(s) => {
                    println!("{s}");
                    0
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        "run" => {
            let Some(name) = p.positionals.get(1) else {
                ui::err("play run requires a play name: uh play run <name>");
                return 2;
            };
            let read_only = p.flag("--read-only");
            let (paths, _) = match ensure_harness_for_mode(&root, read_only) {
                Ok(v) => v,
                Err(e) => {
                    ui::err(&e);
                    return 1;
                }
            };
            let cfg = paths.load_config();
            let quiet = p.flag("--quiet");
            let info = match load_project_for_mode(&paths, read_only) {
                Ok(i) => i,
                Err(e) => {
                    ui::err(&e);
                    return 1;
                }
            };
            let trusted = config::is_trusted(&paths.root);
            let profile = config::workspace_profile(&paths.root);
            let approval = effective_mode(&cfg, trusted, profile, p.flag("--yes"), read_only);
            let (play, custom_play) = match plays::resolve_play_with_origin(name, &info, &paths) {
                Ok(pl) => pl,
                Err(e) => {
                    ui::err(&e);
                    return 1;
                }
            };
            let opts = match play_opts_from_flags(&p, cfg, info, approval, quiet, custom_play) {
                Ok(o) => o,
                Err(e) => {
                    ui::err(&e);
                    return 2;
                }
            };
            match plays::run_play(&play, &paths, &opts) {
                Ok(report) => {
                    if quiet {
                        println!("{name}: {}", if report.success { "PASS" } else { "FAIL" });
                    }
                    if report.success { 0 } else { 1 }
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        other => {
            ui::err(&format!(
                "unknown play subcommand `{other}` (use `uh play list` or `uh play run <name>`)"
            ));
            2
        }
    }
}

// ---------------------------------------------------------------------------
// launch / REPL
// ---------------------------------------------------------------------------

fn build_launch_options(
    p: &Parsed,
    approval: ApprovalMode,
    resume: bool,
    session_id: Option<String>,
    quiet: bool,
) -> Result<AgentOptions, String> {
    let max_steps = match p.value("--max-steps") {
        Some(v) => Some(
            v.parse::<usize>()
                .map_err(|_| format!("--max-steps must be a positive integer (got `{v}`)"))?
                .clamp(1, 64),
        ),
        None => None,
    };
    let sandbox_mode = sandbox_mode_from(p)?;
    let max_retries = match p.value("--max-retries") {
        Some(v) => Some(
            v.parse::<u32>()
                .map_err(|_| format!("--max-retries must be an integer 0-10 (got `{v}`)"))?
                .clamp(0, 10),
        ),
        None => None,
    };
    Ok(AgentOptions {
        model: p.value("--model").map(|s| s.to_string()),
        provider: p.value("--provider").map(|s| s.to_string()),
        role: p.value("--role").map(|s| s.to_string()),
        base_url: p.value("--base-url").map(|s| s.to_string()),
        api_key: None,
        max_steps,
        approval,
        yes: p.flag("--yes"),
        session_id,
        resume,
        quiet,
        timeout_secs: None,
        stream: if p.flag("--stream") { Some(true) } else { None },
        max_retries,
        retry_base_ms: None,
        sandbox_mode,
        sandbox_network: if p.flag("--sandbox-network") {
            Some(true)
        } else {
            None
        },
        project: None,
        read_only_sources: Vec::new(),
        require_writes: false,
    })
}

fn mind_stats_info(cfg: &Config) -> Value {
    let dir = harness_home().join("mind");
    match mind::Mind::load_at(&dir) {
        Ok(m) => {
            let st = m.stats();
            json!({
                "enabled": cfg.mind.enabled,
                "inject": cfg.mind.inject,
                "inject_max_chars": cfg.mind.inject_max_chars,
                "gap_capture": cfg.mind.gap_capture,
                "nodes": st.nodes,
                "edges": st.edges,
                "gaps": st.by_kind.get("gap").copied().unwrap_or(0),
                "by_kind": st.by_kind,
                "by_status": st.by_status,
                "edges_by_kind": st.edges_by_kind,
                "skipped_lines": st.skipped_lines,
                "top_gaps": st.top_gaps,
                "schema_version": st.schema_version,
                "last_capability_sync": st.last_capability_sync,
            })
        }
        Err(e) => json!({
            "enabled": cfg.mind.enabled,
            "inject": cfg.mind.inject,
            "gap_capture": cfg.mind.gap_capture,
            "error": e,
        }),
    }
}

fn mind_info_line(info: &Value) -> String {
    if let Some(err) = info.get("error").and_then(|v| v.as_str()) {
        return format!("unavailable ({err})");
    }
    let nodes = info.get("nodes").and_then(|v| v.as_u64()).unwrap_or(0);
    let edges = info.get("edges").and_then(|v| v.as_u64()).unwrap_or(0);
    let gaps = info.get("gaps").and_then(|v| v.as_u64()).unwrap_or(0);
    let enabled = info
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let inject = info
        .get("inject")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let capture = info
        .get("gap_capture")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let last = info
        .get("last_capability_sync")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    format!(
        "{nodes} node(s) · {edges} edge(s) · {gaps} gap(s) · enabled={enabled} · inject={inject} · gap_capture={capture} · last sync={}",
        if last.is_empty() { "(never)" } else { last }
    )
}

fn nearest_existing_writable(path: &Path) -> bool {
    let mut cur = path.to_path_buf();
    loop {
        if cur.exists() {
            return fs::metadata(&cur)
                .map(|m| !m.permissions().readonly())
                .unwrap_or(false);
        }
        match cur.parent() {
            Some(parent) if parent != cur => cur = parent.to_path_buf(),
            _ => return false,
        }
    }
}

fn mind_home_summary() -> Option<String> {
    match mind::Mind::load_at(&harness_home().join("mind")) {
        Ok(m) => {
            let st = m.stats();
            Some(format!(
                "{} node(s) · {} edge(s) · {} gap(s)",
                st.nodes,
                st.edges,
                st.by_kind.get("gap").copied().unwrap_or(0)
            ))
        }
        Err(e) => Some(format!("unavailable ({e})")),
    }
}

fn print_launch_banner(session: &AgentSession, interactive: bool) {
    ui::header(&format!(
        "Ultimate Harness v{} — {}",
        VERSION, session.project.name
    ));
    ui::key_value(
        "provider",
        &format!(
            "{} ({}) [{}]",
            session.provider_name, session.provider_id, session.provider_source
        ),
    );
    ui::key_value(
        "model",
        &format!("{} ({})", session.model, session.model_source),
    );
    ui::key_value(
        "endpoint",
        &format!("{} ({})", session.base_url, session.base_url_source),
    );
    ui::key_value(
        "session",
        &format!(
            "{}{}",
            session.session_id,
            if session.resumed { " (resumed)" } else { "" }
        ),
    );
    ui::key_value(
        "mode",
        &format!(
            "profile={} · approval={} · auto-edits={} · sandbox={} · stream={} · workspace={} · hooks={}",
            session.profile.label(),
            session.approval.label(),
            if session.approval == ApprovalMode::Auto {
                "on"
            } else {
                "off"
            },
            session.sandbox.label(),
            if session.stream { "on" } else { "off" },
            if session.trusted {
                "trusted"
            } else {
                "untrusted"
            },
            if session.trusted {
                "enabled"
            } else {
                "skipped"
            }
        ),
    );
    let facts = memory::load_facts(&session.paths).len();
    let skills = skills::list_skills(&session.paths).len();
    ui::key_value(
        "harness",
        &format!(
            "{facts} fact(s) · {skills} skill(s) · {} · {}",
            session
                .project
                .primary()
                .map(|s| format!("stack={}", s.kind))
                .unwrap_or_else(|| "stack=unknown".into()),
            if session.resumed {
                format!("{} message(s) restored", session.messages.len())
            } else {
                "new session".into()
            }
        ),
    );
    if let Some(line) = mind_home_summary() {
        ui::key_value(
            "mind",
            &format!(
                "{line} · enabled={} · inject={} · gap_capture={}",
                session.config.mind.enabled,
                session.config.mind.inject,
                session.config.mind.gap_capture
            ),
        );
    }
    if interactive {
        println!(
            "\n{}",
            ui::dim(
                "  Type a task, or /help for commands. /exit quits. Approvals are requested before writes and shell commands."
            )
        );
    }
    ui::line();
}

fn print_repl_help() {
    println!(
        "{}\n  /help                 Show this help\n  /status               Session, provider/model sources, sandbox, context, memory, todos, stack\n  /usage                Session token totals, optional cost, estimated context usage\n  /model [name]         Change the model for this session (persist with `uh model`)\n  /approval [mode]      Show or set approval mode: ask | auto | read-only\n  /stream [on|off]      Show or toggle SSE streaming for this session\n  /understand           Refresh deterministic project map + rules snapshot\n  /build [--fix]        Run build play (optionally with agent repair)\n  /test [--fix]         Run test play (optionally with agent repair)\n  /verify               Run build + tests + optional lint\n  /memory [query]       Search project facts (empty = recent)\n  /remember <text>      Save a durable project fact\n  /gap <text>           Record a gap in the persistent Mind graph\n  /mind [query]         Show Mind stats or query Mind notes\n  /skills               List skills\n  /skill <name>         Load a skill\n  /todo                 Show session todo list\n  /compact              Drop earlier turns from active context (log is preserved)\n  /learn                Distill this session into a learned skill + memory fact\n  /new                  Start a fresh session\n  /resume [session]     Resume latest or named session\n  /exit, /quit          End session and exit",
        ui::bold("Slash commands:")
    );
}

fn print_repl_status(session: &AgentSession) {
    ui::line();
    ui::key_value(
        "session",
        &format!(
            "{}{}",
            session.session_id,
            if session.resumed { " (resumed)" } else { "" }
        ),
    );
    ui::key_value(
        "provider",
        &format!(
            "{} ({}) [{}]",
            session.provider_name, session.provider_id, session.provider_source
        ),
    );
    ui::key_value(
        "model",
        &format!("{} ({})", session.model, session.model_source),
    );
    ui::key_value(
        "endpoint",
        &format!("{} ({})", session.base_url, session.base_url_source),
    );
    ui::key_value(
        "profile",
        &format!(
            "{} · approval={} · auto-edits={}",
            session.profile.label(),
            session.approval.label(),
            if session.approval == ApprovalMode::Auto {
                "on"
            } else {
                "off"
            }
        ),
    );
    ui::key_value(
        "sandbox",
        &format!(
            "{} · stream={} · retries={}",
            session.sandbox.label(),
            if session.stream { "on" } else { "off" },
            session.max_retries
        ),
    );
    ui::key_value(
        "tokens",
        &format!(
            "{} prompt + {} completion = {} · est context ~{}/{} tok (budget {} chars)",
            session.total_prompt_tokens,
            session.total_completion_tokens,
            session.total_prompt_tokens + session.total_completion_tokens,
            session.estimated_context_tokens(),
            session.context_tokens,
            session.context_budget_chars
        ),
    );
    if session.cost_known {
        ui::key_value("cost", &format!("${:.6}", session.total_cost_usd));
    }
    ui::key_value(
        "trust",
        if session.trusted {
            "trusted (hooks enabled)"
        } else {
            "untrusted (hooks skipped)"
        },
    );
    ui::key_value("messages", &session.messages.len().to_string());
    ui::key_value(
        "facts",
        &memory::load_facts(&session.paths).len().to_string(),
    );
    ui::key_value(
        "skills",
        &skills::list_skills(&session.paths).len().to_string(),
    );
    if let Some(line) = mind_home_summary() {
        ui::key_value("mind", &line);
    }
    if let Some(s) = session.project.primary() {
        ui::key_value("stack", &format!("{} ({})", s.kind, s.manifest));
        ui::key_value("build", s.build.as_deref().unwrap_or("none"));
        ui::key_value("test", s.test.as_deref().unwrap_or("none"));
    }
    if session.todos.is_empty() {
        ui::key_value("todos", "(none)");
    } else {
        ui::key_value("todos", "");
        for t in &session.todos {
            let mark = match t.status.as_str() {
                "done" => "[x]",
                "in_progress" => "[~]",
                _ => "[ ]",
            };
            println!("    {mark} {}", t.text);
        }
    }
    ui::line();
}

fn repl_play(session: &mut AgentSession, play_name: &str) -> Result<bool, String> {
    let paths = HarnessPaths::new(&session.paths.root);
    let info = load_project_for_mode(&paths, session.approval == ApprovalMode::ReadOnly)?;
    let play = plays::builtin_play(play_name, &info)?;
    let opts = PlayRunOptions {
        config: session.config.clone(),
        project: info,
        approval: session.approval,
        yes: session.yes,
        model: Some(session.model.clone()),
        provider: Some(session.provider_id.clone()),
        role: session.role.clone(),
        base_url: Some(session.base_url.clone()),
        quiet: false,
        stream: Some(session.stream),
        sandbox_mode: Some(session.sandbox.backend),
        sandbox_network: Some(session.sandbox.network),
        custom_play: false,
    };
    let report = plays::run_play(&play, &paths, &opts)?;
    session.refresh_system_prompt();
    Ok(report.success)
}

enum ReplAction {
    Continue,
    Exit,
    New,
    Resume(Option<String>),
}

fn handle_slash(session: &mut AgentSession, line: &str) -> ReplAction {
    let mut parts = line.split_whitespace();
    let cmd = parts.next().unwrap_or("");
    let rest: Vec<&str> = parts.collect();
    let arg = rest.join(" ");
    match cmd {
        "/help" | "/?" => print_repl_help(),
        "/exit" | "/quit" | "/q" => return ReplAction::Exit,
        "/new" => return ReplAction::New,
        "/resume" => {
            return ReplAction::Resume(if arg.trim().is_empty() {
                None
            } else {
                Some(arg.trim().to_string())
            });
        }
        "/status" => print_repl_status(session),
        "/model" => {
            if arg.trim().is_empty() {
                ui::info(&format!(
                    "model: {} (endpoint {})",
                    session.model, session.base_url
                ));
            } else {
                session.set_model(arg.trim());
                ui::ok(&format!(
                    "Session model set to {}. Use `uh model` to persist across sessions.",
                    session.model
                ));
            }
        }
        "/approval" => {
            if arg.trim().is_empty() {
                ui::info(&format!("approval mode: {}", session.approval.label()));
            } else {
                let a = arg.trim().to_ascii_lowercase();
                if ["ask", "auto", "yes", "read-only", "readonly", "plan"].contains(&a.as_str()) {
                    let mode = ApprovalMode::parse(&a);
                    session.set_approval(mode);
                    ui::ok(&format!("Approval mode set to {}.", mode.label()));
                } else {
                    ui::warn("usage: /approval ask | auto | read-only");
                }
            }
        }
        "/usage" => {
            println!(
                "tokens: {} prompt + {} completion = {} total{}",
                session.total_prompt_tokens,
                session.total_completion_tokens,
                session.total_prompt_tokens + session.total_completion_tokens,
                if session.cost_known {
                    format!(" · cost ${:.6}", session.total_cost_usd)
                } else {
                    String::new()
                }
            );
            println!(
                "context: estimated ~{} / {} tokens (effective char budget {})",
                session.estimated_context_tokens(),
                session.context_tokens,
                session.context_budget_chars
            );
        }
        "/stream" => match arg.trim().to_ascii_lowercase().as_str() {
            "" => ui::info(&format!(
                "streaming: {}",
                if session.stream { "on" } else { "off" }
            )),
            "on" | "true" | "1" | "yes" => {
                session.stream = true;
                ui::ok("Streaming enabled for this session.");
            }
            "off" | "false" | "0" | "no" => {
                session.stream = false;
                ui::ok("Streaming disabled for this session.");
            }
            _ => ui::warn("usage: /stream [on|off]"),
        },
        "/learn" => match learn::distill_session(&session.paths, &session.session_id) {
            Ok(out) => ui::ok(&format!(
                "Learned skill `{}` → {} (+ memory fact {})",
                out.skill_name,
                out.skill_path,
                out.fact_id.as_deref().unwrap_or("(none)")
            )),
            Err(e) => ui::err(&e),
        },
        "/understand" => match repl_play(session, "understand") {
            Ok(_) => {}
            Err(e) => ui::err(&e),
        },
        "/build" => {
            let name = if rest.contains(&"--fix") {
                "fix"
            } else {
                "build"
            };
            if let Err(e) = repl_play(session, name) {
                ui::err(&e);
            }
        }
        "/test" => {
            let name = if rest.contains(&"--fix") {
                "fix-tests"
            } else {
                "test"
            };
            if let Err(e) = repl_play(session, name) {
                ui::err(&e);
            }
        }
        "/verify" => {
            if let Err(e) = repl_play(session, "verify") {
                ui::err(&e);
            }
        }
        "/memory" => {
            let facts = memory::search_facts(&session.paths, arg.trim(), 12);
            println!("{}", memory::format_facts(&facts));
        }
        "/remember" => {
            if arg.trim().is_empty() {
                ui::warn("usage: /remember <durable fact>");
            } else {
                match memory::add_fact(&session.paths, arg.trim(), &[], "cli") {
                    Ok(f) => ui::ok(&format!("Remembered ({}).", f.id)),
                    Err(e) => ui::err(&e),
                }
            }
        }
        "/gap" => {
            if arg.trim().is_empty() {
                ui::warn("usage: /gap <missing capability or workflow gap>");
            } else {
                match record_gap_text(
                    arg.trim(),
                    &session.paths.root,
                    Some(&session.session_id),
                    session.approval == ApprovalMode::ReadOnly,
                ) {
                    Ok((node, eff)) => {
                        let _ = memory::log_event(
                            &session.paths,
                            &session.session_id,
                            json!({
                                "type": mind::events::MIND_GAP,
                                "key": node.key,
                                "node_id": node.id,
                                "demand_delta": 2.0,
                                "effective_demand": eff,
                            }),
                        );
                        ui::ok(&format!(
                            "Recorded gap `{}` ({}) — demand +2 (effective {:.2}).",
                            node.title, node.id, eff
                        ));
                    }
                    Err(e) => ui::err(&e),
                }
            }
        }
        "/mind" => match mind::Mind::load_at(&harness_home().join("mind")) {
            Ok(m) => {
                if arg.trim().is_empty() {
                    let st = m.stats();
                    ui::key_value(
                        "mind",
                        &format!(
                            "{} node(s) · {} edge(s) · {} gap(s) · schema v{}",
                            st.nodes,
                            st.edges,
                            st.by_kind.get("gap").copied().unwrap_or(0),
                            st.schema_version
                        ),
                    );
                } else {
                    let nodes = m.search(arg.trim(), None, 10);
                    let ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
                    let _ = memory::log_event(
                        &session.paths,
                        &session.session_id,
                        json!({
                            "type": mind::events::MIND_QUERY,
                            "query": arg.trim(),
                            "result_count": nodes.len(),
                            "node_ids": ids,
                        }),
                    );
                    print_mind_nodes(&nodes, arg.trim(), Some(&m));
                }
            }
            Err(e) => ui::err(&format!("mind: {e}")),
        },
        "/skills" => println!(
            "{}",
            skills::render_index(&skills::list_skills(&session.paths))
        ),
        "/skill" => {
            if arg.trim().is_empty() {
                ui::warn("usage: /skill <name>");
            } else {
                match skills::load_skill(&session.paths, arg.trim()) {
                    Some(s) => println!("{}", skills::render_skill(&s)),
                    None => ui::err(&format!(
                        "unknown skill `{}`; use /skills to list",
                        arg.trim()
                    )),
                }
            }
        }
        "/todo" => {
            if session.todos.is_empty() {
                println!("{}", ui::dim("No todos in this session."));
            } else {
                for t in &session.todos {
                    let mark = match t.status.as_str() {
                        "done" => "[x]",
                        "in_progress" => "[~]",
                        _ => "[ ]",
                    };
                    println!("{mark} {}", t.text);
                }
            }
        }
        "/compact" => {
            let dropped = session.compact_now();
            if dropped == 0 {
                ui::info("Nothing to compact (only the current turn is in context).");
            } else {
                ui::ok(&format!(
                    "Compacted {dropped} older message(s); full transcript remains in the session log."
                ));
            }
        }
        other => {
            ui::warn(&format!(
                "Unknown command `{other}`. Type /help for available commands."
            ));
        }
    }
    ReplAction::Continue
}

fn cmd_launch(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[
            ("--help", "-h"),
            ("--yes", "-y"),
            ("--read-only", ""),
            ("--resume", ""),
            ("--new", ""),
            ("--quiet", ""),
            ("--stream", ""),
            ("--sandbox-network", ""),
            ("--no-init", ""),
            ("--allow-home", ""),
        ],
        &[
            ("--workspace", "-C"),
            ("--model", ""),
            ("--provider", ""),
            ("--role", ""),
            ("--base-url", ""),
            ("--max-steps", ""),
            ("--max-retries", ""),
            ("--session", ""),
            ("--sandbox", ""),
        ],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh launch [prompt...] [options]\n\n\
Launch the durable agent harness. With no prompt it starts an interactive REPL; with a prompt it runs one turn and exits. If the workspace has no harness yet, it is auto-initialized.\n\n\
OPTIONS:\n  --workspace PATH, -C PATH   Project directory\n  --provider ID               Provider profile id (see `uh providers`; else HARNESS_PROVIDER / config / user selection)\n  --role NAME                 Role routing (plan/edit/review from trusted config roles.*)\n  --model NAME                Model id (else HARNESS_MODEL / config / user selection / auto-detect)\n  --base-url URL              OpenAI-compatible or Anthropic API root (overrides profile URL)\n  --yes, -y                   Auto-approve writes/commands for this run\n  --read-only                 Deny writes/commands (inspect/plan mode)\n  --resume [SESSION]          Resume latest or named session\n  --session ID                Resume a specific session id\n  --new                       Force a new session even if resuming\n  --max-steps N               Tool model-call budget per user turn (default 16)\n  --max-retries N             Retries for transient HTTP 429/5xx/transport errors (0-10)\n  --stream                    Enable SSE streaming responses (also HARNESS_STREAM=1 / config stream)\n  --sandbox MODE              auto | none | sandbox-exec | bwrap | docker\n  --sandbox-network           Allow network inside sandboxed commands (default denied)\n  --no-init                   Do not auto-create harness scaffold files on launch\n  --allow-home                Allow init/launch in HOME or filesystem root (explicit opt-in)\n  --quiet                     Suppress banner/progress; single-shot prints only the answer\n\n\
Interactive slash commands: /help /status /usage /model /approval /stream /understand /build /test /verify /memory /remember /gap /mind /skills /skill /todo /compact /new /resume /exit"
        );
        return 0;
    }
    if p.flag("--new") && (p.flag("--resume") || p.value("--session").is_some()) {
        ui::err("--new cannot be combined with --resume or --session");
        return 2;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let quiet = p.flag("--quiet");
    let no_init = p.flag("--no-init");
    let explicit_workspace = p.workspace().is_some();
    if !no_init
        && !HarnessPaths::new(&root).is_initialized()
        && is_protected_location(&root)
        && !explicit_workspace
        && !p.flag("--allow-home")
    {
        ui::err(
            "Refusing to auto-initialize a harness in the filesystem root or HOME directory. cd into a project, pass --workspace PATH, or use --no-init.",
        );
        return 1;
    }
    let (paths, auto) = if no_init {
        (HarnessPaths::new(&root), false)
    } else {
        match ensure_harness(&root) {
            Ok(v) => v,
            Err(e) => {
                ui::err(&e);
                return 1;
            }
        }
    };
    if !no_init && auto && !quiet {
        ui::info(
            "No harness found here — auto-initialized .harness/, HARNESS.md, and AGENTS.md block.",
        );
        let _ = detect::refresh_and_save(&paths);
    }
    let cfg = paths.load_config();
    let trusted = config::is_trusted(&paths.root);
    let profile = config::workspace_profile(&paths.root);
    let approval = effective_mode(
        &cfg,
        trusted,
        profile,
        p.flag("--yes"),
        p.flag("--read-only"),
    );

    let mut session_id = p.value("--session").map(|s| s.to_string());
    let resume = p.flag("--resume") || session_id.is_some();
    let mut prompt_parts = p.positionals.clone();
    if p.flag("--resume")
        && session_id.is_none()
        && !prompt_parts.is_empty()
        && memory::session_exists(&paths, &prompt_parts[0])
    {
        session_id = Some(prompt_parts.remove(0));
    }
    let prompt = prompt_parts.join(" ");
    let launch_opts = match build_launch_options(&p, approval, resume, session_id, quiet) {
        Ok(o) => o,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };

    if !prompt.trim().is_empty() {
        let mut session = match AgentSession::new(&root, cfg, launch_opts) {
            Ok(s) => s,
            Err(e) => {
                ui::err(&e);
                return 1;
            }
        };
        if !quiet {
            print_launch_banner(&session, false);
            println!("\n{} {}", ui::blue("you›"), prompt);
        }
        let result = session.send(&prompt);
        let reason = if result.is_ok() { "exit" } else { "error" };
        session.finish(reason);
        return match result {
            Ok(outcome) => {
                if quiet {
                    println!("{}", outcome.text);
                } else {
                    println!(
                        "{}",
                        ui::dim(&format!(
                            "\n  [session {} · {} step(s) · {} tool call(s) · {} tok{}{}{}]",
                            session.session_id,
                            outcome.steps,
                            outcome.tool_calls,
                            outcome.total_tokens,
                            outcome
                                .cost_usd
                                .map(|c| format!(" · ${c:.6}"))
                                .unwrap_or_default(),
                            if outcome.budget_exhausted {
                                " · final answer after step budget"
                            } else {
                                ""
                            },
                            if session.resumed { " · resumed" } else { "" }
                        ))
                    );
                }
                0
            }
            Err(e) => {
                ui::err(&e);
                1
            }
        };
    }

    // Interactive REPL
    let mut session = match AgentSession::new(&root, cfg, launch_opts) {
        Ok(s) => s,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    if !quiet {
        print_launch_banner(&session, true);
    }
    loop {
        let Some(line) = ui::prompt_line(&format!("{} ", ui::cyan("uh›"))) else {
            println!();
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('/') {
            match handle_slash(&mut session, trimmed) {
                ReplAction::Continue => {}
                ReplAction::Exit => break,
                ReplAction::New => {
                    let opts = match build_launch_options(&p, session.approval, false, None, quiet)
                    {
                        Ok(o) => o,
                        Err(e) => {
                            ui::err(&e);
                            continue;
                        }
                    };
                    match AgentSession::new(&root, session.config.clone(), opts) {
                        Ok(fresh) => {
                            session.finish("new-session");
                            if !quiet {
                                print_launch_banner(&fresh, true);
                            }
                            session = fresh;
                        }
                        Err(e) => ui::err(&format!("could not start new session: {e}")),
                    }
                }
                ReplAction::Resume(id) => {
                    if let Some(ref sid) = id {
                        if !memory::session_exists(&session.paths, sid) {
                            ui::err(&format!(
                                "session not found: {sid}. Use /status or `uh trace` to list sessions."
                            ));
                            continue;
                        }
                    }
                    let opts =
                        match build_launch_options(&p, session.approval, true, id.clone(), quiet) {
                            Ok(o) => o,
                            Err(e) => {
                                ui::err(&e);
                                continue;
                            }
                        };
                    match AgentSession::new(&root, session.config.clone(), opts) {
                        Ok(resumed) => {
                            if !quiet {
                                print_launch_banner(&resumed, true);
                            }
                            session = resumed;
                        }
                        Err(e) => ui::err(&format!("could not resume session: {e}")),
                    }
                }
            }
            continue;
        }
        if let Err(e) = session.send(trimmed) {
            ui::err(&e);
        }
    }
    session.finish("exit");
    0
}

// ---------------------------------------------------------------------------
// memory / skills / hooks / trust
// ---------------------------------------------------------------------------

fn cmd_memory(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--quiet", "")],
        &[("--workspace", "-C"), ("--tags", ""), ("--limit", "")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh memory list | add <text> [--tags a,b] | search <query> | compact | sessions | recall [query] | export [path]\n\nAliases: `uh remember <text>` = memory add; `uh recall [query]` = memory search.\nFacts live in .harness/memory/facts.jsonl; sessions live in .harness/sessions/*.jsonl. Credential-looking text is refused.\n`uh memory export [path]` writes a portable hub bundle (facts + session summaries, secret-redacted) to [path] (default: .harness/memory-hub/ directory with chat.json, skills.json, wiki.json and code_graph.json; a `.json` file path writes the legacy single-file bundle)."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let (paths, _) = match ensure_harness(&root) {
        Ok(v) => v,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let sub = p.positionals.first().map(|s| s.as_str()).unwrap_or("list");
    let rest = if p.positionals.len() > 1 {
        p.positionals[1..].join(" ")
    } else {
        String::new()
    };
    match sub {
        "list" | "ls" => {
            let facts = memory::load_facts(&paths);
            if facts.is_empty() {
                println!("No saved facts yet. Add one with `uh remember \"...\"`.");
            } else {
                for f in facts {
                    let tags = if f.tags.is_empty() {
                        String::new()
                    } else {
                        format!(" [{}]", f.tags.join(", "))
                    };
                    println!("- ({}, {}) {}{}", f.id, f.created_at, f.text, tags);
                }
            }
            0
        }
        "add" | "remember" => {
            if rest.trim().is_empty() {
                ui::err("usage: uh remember <text> [--tags a,b]");
                return 2;
            }
            let tags: Vec<String> = p
                .value("--tags")
                .map(|s| {
                    s.split(',')
                        .map(|t| t.trim().to_string())
                        .filter(|t| !t.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            match memory::add_fact(&paths, &rest, &tags, "cli") {
                Ok(f) => {
                    if p.flag("--quiet") {
                        println!("{}", f.id);
                    } else {
                        println!("Remembered ({}): {}", f.id, f.text);
                    }
                    0
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        "search" | "recall" => {
            let limit = p
                .value("--limit")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(10)
                .clamp(1, 50);
            let facts = memory::search_facts(&paths, &rest, limit);
            println!("{}", memory::format_facts(&facts));
            0
        }
        "edit" => {
            let Some(id) = p.positionals.get(1) else {
                ui::err("usage: uh memory edit <fact-id> <new text> [--tags a,b]");
                return 2;
            };
            let new_text = if p.positionals.len() > 2 {
                p.positionals[2..].join(" ")
            } else {
                String::new()
            };
            if new_text.trim().is_empty() {
                ui::err("usage: uh memory edit <fact-id> <new text> [--tags a,b]");
                return 2;
            }
            let tags: Option<Vec<String>> = p.value("--tags").map(|s| {
                s.split(',')
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty())
                    .collect()
            });
            match memory::update_fact(&paths, id, &new_text, tags.as_deref()) {
                Ok(f) => {
                    println!("Updated ({}): {}", f.id, f.text);
                    0
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        "forget" | "delete" | "remove" => {
            let Some(id) = p.positionals.get(1) else {
                ui::err("usage: uh memory forget <fact-id>");
                return 2;
            };
            match memory::forget_fact(&paths, id) {
                Ok(f) => {
                    println!("Forgot ({}): {}", f.id, f.text);
                    0
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        "compact" => match memory::compact_facts(&paths) {
            Ok((removed, kept)) => {
                println!("Memory compacted: removed {removed} duplicate(s), kept {kept} fact(s).");
                0
            }
            Err(e) => {
                ui::err(&e);
                1
            }
        },
        "sessions" => {
            let sessions = memory::list_sessions(&paths);
            println!("{}", memory::format_session_summaries(&sessions));
            0
        }
        "export" => {
            let out = match p.positionals.get(1) {
                Some(path) => std::path::PathBuf::from(path),
                None => paths.dir.join("memory-hub"),
            };
            match memory::export_hub(&paths, &out) {
                Ok(bundle) => {
                    if p.flag("--quiet") {
                        println!("{}", out.display());
                    } else {
                        println!(
                            "Exported memory hub to {} ({} fact(s), {} session(s)).",
                            out.display(),
                            bundle.facts.len(),
                            bundle.sessions.len()
                        );
                    }
                    0
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        other => {
            ui::err(&format!("unknown memory subcommand `{other}`"));
            2
        }
    }
}

fn cmd_gc(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[
            ("--help", "-h"),
            ("--dry-run", ""),
            ("--yes", "-y"),
            ("--json", ""),
        ],
        &[("--workspace", "-C"), ("--days", "")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh gc [--days N] [--dry-run] [--yes] [--json] [--workspace PATH]\n\nApply the retention policy to .harness/sessions/*.jsonl and .harness/checkpoints/**. Default days comes from trusted config retention_days (default 30; 0 removes all existing files). Always preview with --dry-run first; deleting requires confirmation or --yes."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let paths = HarnessPaths::new(&root);
    let trusted = config::is_trusted(&paths.root);
    let (cfg, _) = paths.load_config().effective_for_trust(trusted);
    let days = match p.value("--days") {
        Some(v) => match v.parse::<u64>() {
            Ok(n) => n,
            Err(_) => {
                ui::err(&format!(
                    "--days must be a non-negative integer (got `{v}`)"
                ));
                return 2;
            }
        },
        None => cfg.retention_days as u64,
    };
    let dry_run = p.flag("--dry-run");
    if !dry_run && !p.flag("--yes") {
        let sessions = memory::prune_old_files(&paths, days, true)
            .map(|r| r.sessions_removed)
            .unwrap_or(0);
        if !ui::confirm(&format!(
            "Delete session/checkpoint files older than {days} day(s)? (preview: {sessions} session file(s))"
        )) {
            ui::err("Aborted (use --dry-run to preview without deleting).");
            return 1;
        }
    }
    match memory::prune_old_files(&paths, days, dry_run) {
        Ok(report) => {
            if p.flag("--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
                );
            } else if dry_run {
                ui::info(&format!(
                    "dry run: would remove {} session file(s) and {} checkpoint file(s), freeing {} bytes (retention {} day(s))",
                    report.sessions_removed,
                    report.checkpoints_removed,
                    report.bytes_freed,
                    report.retention_days
                ));
            } else {
                ui::ok(&format!(
                    "removed {} session file(s) and {} checkpoint file(s), freed {} bytes (retention {} day(s))",
                    report.sessions_removed,
                    report.checkpoints_removed,
                    report.bytes_freed,
                    report.retention_days
                ));
            }
            0
        }
        Err(e) => {
            ui::err(&e);
            1
        }
    }
}

#[allow(clippy::collapsible_if)]
fn cmd_restore(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--list", ""), ("--yes", "-y")],
        &[("--workspace", "-C"), ("--session", "")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh restore [--list] [--session SESSION] [--yes] [--workspace PATH] <file>\n\nList or restore pre-edit file checkpoints from .harness/checkpoints/<session>/<file>. Without --session, the most recently modified backup for <file> is restored. Existing targets require confirmation or --yes; path containment and symlink checks apply."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let paths = HarnessPaths::new(&root);
    if p.flag("--list") {
        let mut rows: Vec<(String, String, u64, std::time::SystemTime)> = Vec::new();
        if let Ok(sessions) = std::fs::read_dir(&paths.checkpoints) {
            for s in sessions.flatten() {
                let sp = s.path();
                if !sp.is_dir() {
                    continue;
                }
                let sid = s.file_name().to_string_lossy().to_string();
                fn walk(
                    base: &std::path::Path,
                    dir: &std::path::Path,
                    out: &mut Vec<(String, String, u64, std::time::SystemTime)>,
                ) {
                    let Ok(rd) = std::fs::read_dir(dir) else {
                        return;
                    };
                    for e in rd.flatten() {
                        let path = e.path();
                        if path.is_dir() {
                            walk(base, &path, out);
                        } else if let (Ok(meta), Ok(rel)) = (e.metadata(), path.strip_prefix(base))
                        {
                            let mtime =
                                meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                            out.push((
                                String::new(),
                                rel.to_string_lossy().replace('\\', "/"),
                                meta.len(),
                                mtime,
                            ));
                        }
                    }
                }
                let mut found = Vec::new();
                walk(&sp, &sp, &mut found);
                for (_, rel, size, mtime) in found {
                    rows.push((sid.clone(), rel, size, mtime));
                }
            }
        }
        rows.sort_by(|a, b| b.3.cmp(&a.3).then(a.1.cmp(&b.1)));
        if rows.is_empty() {
            println!("No checkpoints found.");
        } else {
            for (sid, rel, size, _) in rows {
                println!("{rel}  [{sid}]  ({size} bytes)");
            }
        }
        return 0;
    }
    let Some(file) = p.positionals.first() else {
        ui::err("usage: uh restore [--session SESSION] <file>");
        return 2;
    };
    let rel = file.trim_start_matches("./").to_string();
    let backup = if let Some(sid) = p.value("--session") {
        let Some(p_path) = memory::session_path(&paths, sid) else {
            ui::err(&format!("invalid session id `{sid}`"));
            return 2;
        };
        let _ = p_path;
        paths.checkpoints.join(sid).join(&rel)
    } else {
        let mut best: Option<(std::time::SystemTime, std::path::PathBuf, String)> = None;
        if let Ok(rd) = std::fs::read_dir(&paths.checkpoints) {
            for s in rd.flatten() {
                let sp = s.path();
                if !sp.is_dir() {
                    continue;
                }
                let candidate = sp.join(&rel);
                if candidate.is_file() {
                    if let Ok(meta) = std::fs::metadata(&candidate) {
                        let mt = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                        if best.as_ref().map(|(t, _, _)| mt > *t).unwrap_or(true) {
                            best =
                                Some((mt, candidate, s.file_name().to_string_lossy().to_string()));
                        }
                    }
                }
            }
        }
        match best {
            Some((_, pth, _sid)) => pth,
            None => {
                ui::err(&format!(
                    "no checkpoint found for `{rel}` (run `uh restore --list`)"
                ));
                return 1;
            }
        }
    };
    if !backup.is_file() {
        ui::err(&format!("checkpoint not found: {}", backup.display()));
        return 1;
    }
    let root_canon = std::fs::canonicalize(&root).unwrap_or(root.clone());
    let (target, rel_out) = match resolve_for_write(&root, &root_canon, &rel) {
        Ok(v) => v,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let bytes = match std::fs::read(&backup) {
        Ok(b) => b,
        Err(e) => {
            ui::err(&format!("read checkpoint: {e}"));
            return 1;
        }
    };
    if target.exists() && !p.flag("--yes") {
        if !ui::confirm(&format!(
            "Overwrite existing `{rel_out}` with checkpoint ({} bytes)?",
            bytes.len()
        )) {
            ui::err("Aborted.");
            return 1;
        }
    }
    if let Err(e) = write_atomic(&target, &bytes) {
        ui::err(&e);
        return 1;
    }
    ui::ok(&format!(
        "Restored `{rel_out}` from checkpoint ({} bytes).",
        bytes.len()
    ));
    0
}

fn cmd_completions(args: &[String]) -> i32 {
    let p = match parse_args(args, &[("--help", "-h")], &[]) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") || p.positionals.is_empty() {
        println!(
            "USAGE: uh completions <bash|zsh|fish>\n\nPrint a shell completion script. Example: `uh completions zsh > ~/.zfunc/_uh` (ensure ~/.zfunc is in fpath and run compinit)."
        );
        return if p.flag("--help") { 0 } else { 2 };
    }
    let subs = "init launch run understand build test verify play providers model models keys secrets auth hierarchy eval memory remember recall gap mind scout attract bench adopted constructor skill hooks trust profile mcp status doctor update trace gc restore tasks learn campaign capabilities dashboard completions help version";
    let sub_hints = "stats lifecycle list show query gaps candidates proposals confirm reject promote promotion verify link archive sync compact import run report history stop resume check-manifest smoke start decide adopt retire purge --item --approve-safe --approve-item --approve-network --approve-writes --approve-repair --dry-run --json --workspace";
    match p.positionals[0].as_str() {
        "bash" => println!(
            "_uh_completions() {{\n  local cur=\"${{COMP_WORDS[COMP_CWORD]}}\"\n  if [[ $COMP_CWORD -eq 1 ]]; then\n    COMPREPLY=( $(compgen -W \"{subs}\" -- \"$cur\") )\n  else\n    COMPREPLY=( $(compgen -W \"{sub_hints}\" -- \"$cur\") )\n  fi\n}}\ncomplete -F _uh_completions uh"
        ),
        "zsh" => println!(
            "#compdef uh\n_uh() {{\n  local -a subcommands\n  subcommands=({})\n  _describe 'command' subcommands\n}}\ncompdef _uh uh",
            format!("{} {}", subs, sub_hints)
                .split_whitespace()
                .map(|s| format!("'{s}:{s} command'"))
                .collect::<Vec<_>>()
                .join(" ")
        ),
        "fish" => {
            println!("complete -c uh -f");
            for s in subs.split_whitespace() {
                println!("complete -c uh -n '__fish_use_subcommand' -a {s}");
            }
            for s in sub_hints.split_whitespace() {
                println!("complete -c uh -a {s}");
            }
        }
        other => {
            ui::err(&format!("unknown shell `{other}` (use bash, zsh, or fish)"));
            return 2;
        }
    }
    0
}

fn cmd_learn(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", "")],
        &[("--workspace", "-C")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh learn [latest|SESSION] [--json] [--workspace PATH]\n\nDeterministically distill a durable session into a reusable learned skill (.harness/skills/learned-<id>.md) plus a deduplicated project memory fact (tags distilled/session). Sessions with tool activity in auto-approved non-read-only runs are distilled automatically on finish when config auto_learn=true (default)."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let paths = HarnessPaths::new(&root);
    let id = match learn::resolve_session_arg(&paths, p.positionals.first().map(|s| s.as_str())) {
        Ok(id) => id,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    match learn::distill_session(&paths, &id) {
        Ok(out) => {
            if p.flag("--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".into())
                );
            } else {
                ui::ok(&format!(
                    "Learned skill `{}` → {}",
                    out.skill_name, out.skill_path
                ));
                ui::info(&format!(
                    "memory fact: {} · files touched: {} · tools: {}",
                    out.fact_id.as_deref().unwrap_or("(none)"),
                    if out.files_touched.is_empty() {
                        "(none)".to_string()
                    } else {
                        out.files_touched.join(", ")
                    },
                    if out.tools_used.is_empty() {
                        "(none)".to_string()
                    } else {
                        out.tools_used.join(", ")
                    }
                ));
            }
            0
        }
        Err(e) => {
            ui::err(&e);
            1
        }
    }
}

fn cmd_correct(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", "")],
        &[("--workspace", "-C"), ("--fix", ""), ("--source", "")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh correct <mistake...> [--fix TEXT] [--source S] [--json] [--workspace PATH]\n\nRecord a user correction in .harness/corrections.jsonl (mistake + the real fix). The second occurrence of the same correction is flagged as repeated and returns the source-fix escalation: make it impossible or add a failing check/test/script first, then a skill, then a rule. Never store secrets."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let paths = HarnessPaths::new(&root);
    let mistake = p.positionals.join(" ");
    if mistake.trim().is_empty() {
        ui::err(
            "provide the mistake text: `uh correct \"what went wrong\" --fix \"what to do instead\"`",
        );
        return 2;
    }
    let fix = p.value("--fix").unwrap_or("");
    let source = p.value("--source").unwrap_or("user");
    match corrections::record(&paths, &mistake, fix, source) {
        Ok(out) => {
            if p.flag("--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".into())
                );
            } else if out.repeat {
                ui::warn(&format!(
                    "Correction repeated ({}×): {}",
                    out.correction.count, out.correction.mistake
                ));
                if let Some(hint) = out.escalation {
                    println!("{hint}");
                }
            } else {
                ui::ok(&format!("Recorded correction: {}", out.correction.mistake));
            }
            0
        }
        Err(e) => {
            ui::err(&e);
            1
        }
    }
}

fn cmd_corrections(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", "")],
        &[("--workspace", "-C")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh corrections [--json] [--workspace PATH]\n\nList recorded corrections from .harness/corrections.jsonl (repeated corrections first)."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let paths = HarnessPaths::new(&root);
    let mut items = corrections::load(&paths);
    items.sort_by(|a, b| b.count.cmp(&a.count).then(b.date.cmp(&a.date)));
    if p.flag("--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "count": items.len(),
                "repeated": items.iter().filter(|c| c.count >= 2).count(),
                "corrections": items,
            }))
            .unwrap_or_else(|_| "{}".into())
        );
    } else {
        println!("{}", corrections::format_list(&items));
    }
    0
}

fn cmd_campaign(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[
            ("--help", "-h"),
            ("--json", ""),
            ("--yes", "-y"),
            ("--read-only", ""),
            ("--background", ""),
            ("--stream", ""),
            ("--sandbox-network", ""),
        ],
        &[
            ("--workspace", "-C"),
            ("--model", ""),
            ("--provider", ""),
            ("--role", ""),
            ("--base-url", ""),
            ("--max-steps", ""),
            ("--concurrency", ""),
            ("--sandbox", ""),
        ],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh campaign <task> [<task>...] [--role ROLE] [--max-steps N] [--concurrency N] [--yes] [--workspace PATH] [--json] [--background]\n\nRun multiple isolated worktree child agents concurrently (default concurrency 2, max 8; steps default 4, max 32). Requires a git repo and developer profile (`uh trust`) or --yes; read-only/ask are refused. Each task gets a worktree/branch + task-board entry; child changes are committed; parent stays untouched until `uh tasks merge <id>`. --background spawns a detached campaign process and prints pid/log path."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let paths = HarnessPaths::new(&root);
    let trusted = config::is_trusted(&paths.root);
    let profile = config::workspace_profile(&paths.root);
    let cfg = paths.load_config();
    let approval = effective_mode(
        &cfg,
        trusted,
        profile,
        p.flag("--yes"),
        p.flag("--read-only"),
    );
    if approval != ApprovalMode::Auto {
        ui::err(
            "campaign requires developer profile (`uh trust`) or --yes; read-only/ask are not supported for headless children.",
        );
        return 1;
    }
    if p.positionals.is_empty() {
        ui::err("usage: uh campaign <task> [<task>...]");
        return 2;
    }
    if p.flag("--background") {
        let exe = match std::env::current_exe() {
            Ok(e) => e,
            Err(e) => {
                ui::err(&format!("current_exe: {e}"));
                return 1;
            }
        };
        let state = paths.state.clone();
        if let Err(e) = std::fs::create_dir_all(&state) {
            ui::err(&format!("create {}: {e}", state.display()));
            return 1;
        }
        let log_path = state.join(format!("campaign-{}.log", crate::util::unix_millis()));
        let log = match std::fs::File::create(&log_path) {
            Ok(f) => f,
            Err(e) => {
                ui::err(&format!("create log: {e}"));
                return 1;
            }
        };
        let err_log = match log.try_clone() {
            Ok(f) => f,
            Err(e) => {
                ui::err(&format!("clone log: {e}"));
                return 1;
            }
        };
        let fwd: Vec<String> = std::env::args()
            .skip(1)
            .filter(|a| a != "--background")
            .collect();
        let mut cmd = Command::new(exe);
        cmd.args(&fwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(log))
            .stderr(std::process::Stdio::from(err_log));
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        match cmd.spawn() {
            Ok(child) => {
                if p.flag("--json") {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(
                            &json!({"background": true, "pid": child.id(), "log": log_path})
                        )
                        .unwrap()
                    );
                } else {
                    ui::ok(&format!(
                        "Campaign started in background (pid {}). Log: {}. Track with `uh tasks list`; merge with `uh tasks merge <id>`.",
                        child.id(),
                        log_path.display()
                    ));
                }
                0
            }
            Err(e) => {
                ui::err(&format!("spawn background campaign: {e}"));
                1
            }
        }
    } else {
        let parse_opt =
            |val: Option<&str>, default: usize, max: usize, name: &str| -> Result<usize, String> {
                match val {
                    Some(v) => v
                        .parse::<usize>()
                        .map(|n| n.clamp(1, max))
                        .map_err(|_| format!("{name} must be a positive integer (got `{v}`)")),
                    None => Ok(default),
                }
            };
        let max_steps = match parse_opt(p.value("--max-steps"), 4, 32, "--max-steps") {
            Ok(v) => v,
            Err(e) => {
                ui::err(&e);
                return 2;
            }
        };
        let concurrency = match parse_opt(p.value("--concurrency"), 2, 8, "--concurrency") {
            Ok(v) => v,
            Err(e) => {
                ui::err(&e);
                return 2;
            }
        };
        let sandbox_mode = match sandbox_mode_from(&p) {
            Ok(v) => v,
            Err(e) => {
                ui::err(&e);
                return 2;
            }
        };
        let config = cfg.effective_for_trust(trusted).0;
        let opts = campaign::CampaignOptions {
            model: p.value("--model").map(|s| s.to_string()),
            provider: p.value("--provider").map(|s| s.to_string()),
            role: p.value("--role").map(|s| s.to_string()),
            base_url: p.value("--base-url").map(|s| s.to_string()),
            api_key: None,
            max_steps,
            concurrency,
            sandbox_mode,
            sandbox_network: if p.flag("--sandbox-network") {
                Some(true)
            } else {
                None
            },
            read_only_sources: Vec::new(),
            require_writes: false,
        };
        match campaign::run_campaign(&root, &config, &p.positionals, &opts) {
            Ok(out) => {
                if p.flag("--json") {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".into())
                    );
                } else {
                    ui::header(&format!(
                        "Campaign — {} task(s), concurrency {}",
                        out.tasks.len(),
                        out.concurrency
                    ));
                    for t in &out.tasks {
                        println!(
                            "- {} [{}] {} · worktree {} (branch {})",
                            t.id, t.status, t.title, t.worktree, t.branch
                        );
                        if !t.note.is_empty() {
                            println!("    note: {}", t.note);
                        }
                    }
                    ui::info(
                        "Parent workspace untouched. Review and merge with `uh tasks merge <id>`.",
                    );
                }
                if out.all_completed { 0 } else { 1 }
            }
            Err(e) => {
                ui::err(&e);
                1
            }
        }
    }
}

fn cmd_capabilities(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", "")],
        &[("--workspace", "-C")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh capabilities [--json] [--workspace PATH]\n\nInventory all capabilities wired into this project: built-in tools, .harness/tools.json custom tools, MCP client servers, MCP server allowlists, skills (built-in/project/learned), hooks, plays, roles, profile and sandbox policy."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let paths = HarnessPaths::new(&root);
    let trusted = config::is_trusted(&paths.root);
    let profile = config::workspace_profile(&paths.root);
    let (cfg, _) = paths.load_config().effective_for_trust(trusted);
    let builtin: Vec<String> = tools::tool_definitions()
        .into_iter()
        .map(|t| t.name)
        .collect();
    let custom = match tools::load_custom_tools(&paths) {
        Ok(v) => v
            .into_iter()
            .map(|t| format!("custom_{}", t.name))
            .collect::<Vec<_>>(),
        Err(e) => vec![format!("ERROR: {e}")],
    };
    let custom_error = tools::load_custom_tools(&paths).err();
    let client_servers = match mcp_client::load_server_configs(&paths) {
        Ok(cfgs) => cfgs
            .into_iter()
            .map(|c| json!({"name": c.name, "command": c.command, "args": c.args}))
            .collect::<Vec<_>>(),
        Err(e) => vec![json!({"error": e})],
    };
    let skill_list: Vec<serde_json::Value> = skills::list_skills(&paths)
        .into_iter()
        .map(|s| json!({"name": s.name, "source": s.source, "description": s.description}))
        .collect();
    let learned_count = skills::list_skills(&paths)
        .into_iter()
        .filter(|s| s.name.starts_with("learned-"))
        .count();
    let hooks_file = hooks::load_hooks(&paths);
    let hook_list: Vec<serde_json::Value> = match &hooks_file {
        Ok(f) => f
            .hooks
            .iter()
            .map(|h| json!({"event": h.event, "command": h.command, "enabled": h.enabled}))
            .collect(),
        Err(e) => vec![json!({"error": e})],
    };
    let custom_plays = plays::load_custom_plays(&paths)
        .map(|p| p.into_iter().map(|x| x.name).collect::<Vec<_>>())
        .unwrap_or_default();
    let builtin_plays: Vec<String> = plays::BUILTIN_NAMES.iter().map(|s| s.to_string()).collect();
    let mut roles: Vec<String> = cfg.roles.keys().cloned().collect();
    if !cfg.hierarchy.director.is_empty() {
        roles.push("director".to_string());
    }
    if !cfg.hierarchy.worker.is_empty() {
        roles.push("worker".to_string());
    }
    let hierarchy = json!({
        "director": cfg.hierarchy.director.label(),
        "worker": cfg.hierarchy.worker.label(),
    });
    let sandbox_label = campaign::resolved_sandbox_label(&cfg, &root, trusted);
    let auto_learned_skills: Vec<String> = skills::list_skills(&paths)
        .into_iter()
        .filter(|s| s.name.starts_with("learned-"))
        .map(|s| s.name)
        .collect();
    let mind_caps = mind_stats_info(&cfg);
    let mut company_items = Vec::new();
    let companies_dir = harness_home().join("companies");
    if let Ok(entries) = fs::read_dir(&companies_dir) {
        for entry in entries.flatten() {
            let store = crate::company::store::CompanyStore::new(entry.path());
            if store.is_initialized() {
                if let Ok(summary) = store.summary() {
                    company_items.push(summary);
                }
            }
        }
    }
    let company_block = json!({
        "addon": "m1b",
        "harnesses": crate::company::harness::supported_kinds(),
        "companies": company_items,
    });
    let inv = json!({
        "workspace": root,
        "profile": profile.label(),
        "trusted": trusted,
        "sandbox": sandbox_label,
        "tools": {
            "builtin": builtin,
            "custom": custom,
            "custom_error": custom_error,
            "count": builtin.len(),
        },
        "mcp_client_servers": client_servers,
        "mcp_server_surfaces": {
            "read_only_default": tools::mcp_read_tools(),
            "allow_write": tools::mcp_write_tools(),
            "allow_exec": tools::mcp_exec_tools(),
        },
        "skills": {"all": skill_list, "learned": auto_learned_skills, "learned_count": learned_count},
        "hooks": hook_list,
        "plays": {"builtin": builtin_plays, "custom": custom_plays},
        "roles": roles,
        "hierarchy": hierarchy,
        "mind": mind_caps.clone(),
        "company": company_block,
        "config": {"auto_learn": cfg.auto_learn, "stream": cfg.stream, "max_retries": cfg.max_retries, "build_network": cfg.sandbox.build_network},
    });
    if p.flag("--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&inv).unwrap_or_else(|_| "{}".into())
        );
    } else {
        ui::header(&format!(
            "Capabilities — {} (profile={}, trusted={})",
            root.display(),
            profile.label(),
            trusted
        ));
        ui::key_value("sandbox", &sandbox_label);
        ui::key_value("built-in tools", &builtin.join(", "));
        ui::key_value(
            "custom tools",
            &if custom.is_empty() {
                "(none — add .harness/tools.json)".into()
            } else {
                custom.join(", ")
            },
        );
        ui::key_value(
            "MCP client",
            &if client_servers.is_empty() {
                "(no .harness/mcp_servers.json servers)".into()
            } else {
                format!("{} configured", client_servers.len())
            },
        );
        ui::key_value(
            "MCP server",
            &format!(
                "read-only default: {}; write: {}; exec: {}",
                tools::mcp_read_tools().join(", "),
                tools::mcp_write_tools().join(", "),
                tools::mcp_exec_tools().join(", ")
            ),
        );
        ui::key_value(
            "skills",
            &format!("{} total, {} learned", skill_list.len(), learned_count),
        );
        ui::key_value("hooks", &format!("{} configured", hook_list.len()));
        ui::key_value(
            "plays",
            &format!(
                "built-in {} · custom {}",
                builtin_plays.join(", "),
                if custom_plays.is_empty() {
                    "(none)".into()
                } else {
                    custom_plays.join(", ")
                }
            ),
        );
        ui::key_value(
            "roles",
            &if roles.is_empty() {
                "(none — define roles.* or `uh hierarchy set` in trusted config)".into()
            } else {
                roles.join(", ")
            },
        );
        ui::key_value(
            "hierarchy",
            &format!(
                "director={} · worker={}",
                cfg.hierarchy.director.label(),
                cfg.hierarchy.worker.label()
            ),
        );
        ui::key_value("mind", &mind_info_line(&mind_caps));
        ui::key_value(
            "company add-on",
            &format!(
                "M1b · {} initialized company state(s) under {}",
                company_items.len(),
                companies_dir.display()
            ),
        );
    }
    0
}

fn resolve_mind_node(mind: &mind::Mind, target: &str) -> Result<mind::Node, String> {
    let t = target.trim();
    if t.is_empty() {
        return Err("node id or key is required".to_string());
    }
    if let Some(node) = mind.get(t) {
        return Ok(node.clone());
    }
    mind.all_nodes()
        .into_iter()
        .find(|n| n.key.as_deref() == Some(t))
        .cloned()
        .ok_or_else(|| format!("mind node not found for `{t}` (use `uh mind list`)"))
}

fn mind_kind_arg(raw: Option<&str>) -> Result<Option<mind::NodeKind>, String> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => mind::NodeKind::parse(s)
            .map(Some)
            .ok_or_else(|| {
                format!(
                    "unknown mind node kind `{s}` (expected capability, gap, project, skill, fact, candidate, or sheet)"
                )
            }),
    }
}

fn print_mind_nodes(nodes: &[&mind::Node], query: &str, ctx_mind: Option<&mind::Mind>) {
    if nodes.is_empty() {
        if query.is_empty() {
            println!("{}", ui::dim("Mind is empty."));
        } else {
            println!(
                "{}",
                ui::dim(&format!("No matching mind nodes for `{query}`."))
            );
        }
        return;
    }
    let now = unix_millis();
    for n in nodes {
        let eff = mind::effective_demand(n, now, 14.0);
        println!(
            "- [{}:{}] {} (id {}, demand {:.2})",
            n.kind.label(),
            n.status.label(),
            n.title,
            n.id,
            eff
        );
        if let Some(hm) = ctx_mind {
            if let Some(hint) = mind::probation_hint_for(hm, n) {
                println!("    {}", hint.trim());
            }
        }
        if let Some(k) = &n.key {
            println!("    key: {k}");
        }
        if !n.body.trim().is_empty() {
            println!("    {}", truncate_chars(&n.body.replace('\n', " "), 240));
        }
    }
}

fn record_gap_text(
    text: &str,
    root: &Path,
    session: Option<&str>,
    read_only: bool,
) -> Result<(mind::Node, f64), String> {
    if read_only {
        return Err(
            "gap capture is disabled in read-only mode (no mind changes were written)".to_string(),
        );
    }
    let paths = HarnessPaths::new(root);
    let trusted = config::is_trusted(&paths.root);
    let (cfg, _) = paths.load_config().effective_for_trust(trusted);
    if !cfg.mind.enabled || !cfg.mind.gap_capture {
        return Err(
            "Mind gap capture is disabled (mind.enabled or mind.gap_capture is false)".to_string(),
        );
    }
    let title = truncate_chars(text.trim(), mind::TITLE_LIMIT);
    if title.trim().is_empty() {
        return Err("gap text must not be empty".to_string());
    }
    let slug = slugify(&title);
    let slug = if slug.is_empty() {
        "gap".to_string()
    } else {
        slug
    };
    let signal = mind::GapSignal {
        key: format!("user:{slug}"),
        title: title.clone(),
        body: format!("Reported via uh gap: {title}"),
        demand: 2.0,
        origin: mind::Origin::User,
    };
    let node = mind::record_gap(signal, root, session)?;
    let eff = mind::effective_demand(&node, unix_millis(), 14.0);
    Ok((node, eff))
}

fn cmd_gap(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", ""), ("--read-only", "")],
        &[("--workspace", "-C")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh gap <text...> [--json] [--read-only] [--workspace PATH]\n\nRecord a user gap (missing capability, tool, or repeated workflow) in the persistent user-level Mind graph (~/.ultimate-harness/mind, HARNESS_HOME overrides). The gap is linked to the current workspace Project and increments demand by 1.0; repeats bump the same key. Read-only runs never write the mind."
        );
        return 0;
    }
    let text = p.positionals.join(" ");
    if text.trim().is_empty() {
        ui::err("usage: uh gap <text...>");
        return 2;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    match record_gap_text(&text, &root, None, p.flag("--read-only")) {
        Ok((node, eff)) => {
            if p.flag("--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "id": node.id,
                        "key": node.key,
                        "title": node.title,
                        "demand": node.demand,
                        "occurrences": node.occurrences,
                        "effective_demand": eff,
                        "node": node,
                    }))
                    .unwrap_or_else(|_| "{}".into())
                );
            } else {
                ui::ok(&format!(
                    "Recorded gap `{}` ({}) — demand +2 (effective {:.2}).",
                    node.title, node.id, eff
                ));
            }
            0
        }
        Err(e) => {
            ui::err(&e);
            1
        }
    }
}

fn cmd_codemap(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[
            ("--help", "-h"),
            ("--json", ""),
            ("--no-scip", ""),
            ("--read-only", ""),
        ],
        &[
            ("--workspace", "-C"),
            ("--limit", ""),
            ("--hops", ""),
            ("--depth", ""),
        ],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh codemap index|sync|status|find <q>|explore <symbol>|callers <symbol>|impact <symbol|file>|tests <symbol|file...>|drop [--json] [--limit N] [--hops N] [--depth N] [--no-scip] [--workspace PATH]\n\nLocal code map stored in ~/.ultimate-harness/codemap/<repo-id>/ (meta/files/symbols/refs JSONL; no source text copied). Lite indexer always works (unverified edges); installed SCIP indexers (rust-analyzer scip, scip-python, scip-typescript, scip-go) replace guesses with compiler-verified edges. Auto-indexes when missing or stale; codemap.enabled=false disables automatic tools/Constructor context."
        );
        return 0;
    }
    let action = p.positionals.first().map(|s| s.as_str()).unwrap_or("");
    if action.is_empty() {
        ui::err("usage: uh codemap <index|sync|status|find|explore|callers|impact|tests|drop>");
        return 2;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let base_opts = crate::codemap::options_for_status(&root);
    let opts = crate::codemap::CodeMapOptions {
        scip: base_opts.scip && !p.flag("--no-scip"),
        max_context_tokens: base_opts.max_context_tokens,
    };
    let json_out = p.flag("--json");
    let query = p.positionals.get(1).cloned().unwrap_or_default();
    let rest_queries: Vec<String> = p.positionals.iter().skip(1).cloned().collect();
    let num = |name: &str, default: usize| -> usize {
        p.value(name)
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(default)
    };
    let print_val = |v: &Value, human: String| -> i32 {
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(v).unwrap_or_else(|_| "{}".into())
            );
        } else {
            println!("{human}");
        }
        0
    };
    match action {
        "index" => match crate::codemap::index_at(&harness_home(), &root, &opts) {
            Ok(map) => {
                let v = json!({"ok": true, "indexed": true, "meta": map.meta});
                let human = format!(
                    "Code map indexed: {} file(s), {} symbol(s), {} ref(s), {:.0}% verified edges (git {}) — {}",
                    map.meta.files,
                    map.meta.symbols,
                    map.meta.refs,
                    map.meta.verified_share * 100.0,
                    map.meta.git_head.chars().take(10).collect::<String>(),
                    crate::codemap::map_dir_at(&harness_home(), &root).display()
                );
                print_val(&v, human)
            }
            Err(e) => {
                ui::err(&e);
                1
            }
        },
        "sync" => match crate::codemap::sync_at(&harness_home(), &root, &opts) {
            Ok(r) => {
                let v = serde_json::to_value(&r).unwrap_or_else(|_| json!({"ok": true}));
                let human = format!(
                    "Code map synced: {} file(s) ({} new, {} reindexed, {} removed, {} unchanged), {} symbol(s), {} ref(s), {:.0}% verified",
                    r.files,
                    r.added_files.len(),
                    r.reindexed_files.len(),
                    r.removed_files.len(),
                    r.unchanged_files,
                    r.symbols,
                    r.refs,
                    r.verified_share * 100.0
                );
                print_val(&v, human)
            }
            Err(e) => {
                ui::err(&e);
                1
            }
        },
        "status" => {
            let v = crate::codemap::status_at(&harness_home(), &root);
            let human = if v["indexed"] == true {
                format!(
                    "Code map: {} file(s), {} symbol(s), {} ref(s), {:.0}% verified · indexers {:?} · stale={} · {}",
                    v["files"],
                    v["symbols"],
                    v["refs"],
                    v["verified_share"].as_f64().unwrap_or(0.0) * 100.0,
                    v["indexers"],
                    v["stale"],
                    v["map_dir"].as_str().unwrap_or("")
                )
            } else {
                format!(
                    "Code map not indexed yet (enabled={}). Run `uh codemap index`.",
                    v["enabled"]
                )
            };
            print_val(&v, human)
        }
        "drop" => match crate::codemap::drop_map(&root) {
            Ok(removed) => {
                let v = json!({"ok": true, "removed": removed});
                print_val(
                    &v,
                    if removed {
                        "Code map dropped.".into()
                    } else {
                        "No code map to drop.".into()
                    },
                )
            }
            Err(e) => {
                ui::err(&e);
                1
            }
        },
        "find" => {
            if query.is_empty() {
                ui::err("usage: uh codemap find <name>");
                return 2;
            }
            match crate::codemap::load_fresh_at(&harness_home(), &root, &opts) {
                Ok((map, warn)) => {
                    let limit = num("--limit", 10);
                    let mut v = crate::codemap::query::find(&map, &query, limit);
                    if !warn.is_empty() {
                        v["warnings"] = json!(warn);
                    }
                    let human = if v["results"]
                        .as_array()
                        .map(|a| a.is_empty())
                        .unwrap_or(true)
                    {
                        format!("No symbols matching `{query}`.")
                    } else {
                        v["results"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|r| {
                                format!(
                                    "- {} [{}] — {}:{}  {}",
                                    r["name"].as_str().unwrap_or(""),
                                    r["kind"].as_str().unwrap_or(""),
                                    r["file"].as_str().unwrap_or(""),
                                    r["line"],
                                    r["signature"].as_str().unwrap_or("")
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    };
                    print_val(&v, human)
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        "explore" => {
            if query.is_empty() {
                ui::err("usage: uh codemap explore <symbol>");
                return 2;
            }
            match crate::codemap::load_fresh_at(&harness_home(), &root, &opts) {
                Ok((map, warn)) => {
                    let mut v = crate::codemap::query::explore(&map, &root, &query);
                    if !warn.is_empty() {
                        v["warnings"] = json!(warn);
                    }
                    let human = if let Some(s) = v.get("symbol").filter(|s| s.is_object()) {
                        let mut out = format!(
                            "{} [{}] — {}:{}\n",
                            s["name"].as_str().unwrap_or(""),
                            s["kind"].as_str().unwrap_or(""),
                            s["file"].as_str().unwrap_or(""),
                            s["line"]
                        );
                        if let Some(snip) = v["snippet"].as_str() {
                            out.push_str(snip);
                            out.push('\n');
                        }
                        out.push_str(&format!(
                            "Callers: {} · Callees: {} · Blast radius: {}\n",
                            v["callers"].as_array().map(|a| a.len()).unwrap_or(0),
                            v["callees"].as_array().map(|a| a.len()).unwrap_or(0),
                            v["blast_radius"]
                        ));
                        if let Some(tc) = v["test_command"].as_str() {
                            out.push_str(&format!("Tests: {tc}"));
                        }
                        out
                    } else {
                        v["error"]
                            .as_str()
                            .unwrap_or("symbol not found")
                            .to_string()
                    };
                    print_val(&v, human)
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        "callers" => {
            if query.is_empty() {
                ui::err("usage: uh codemap callers <symbol>");
                return 2;
            }
            match crate::codemap::load_fresh_at(&harness_home(), &root, &opts) {
                Ok((map, warn)) => {
                    let hops = num("--hops", 2);
                    let mut v = crate::codemap::query::callers(&map, &query, hops);
                    if !warn.is_empty() {
                        v["warnings"] = json!(warn);
                    }
                    let human = if let Some(cs) = v["callers"].as_array() {
                        if cs.is_empty() {
                            format!("No callers found for `{query}`.")
                        } else {
                            cs.iter()
                                .map(|c| {
                                    format!(
                                        "- hop {}: {} [{}] — {}:{}",
                                        c["hop"],
                                        c["symbol"].as_str().unwrap_or(""),
                                        c["kind"].as_str().unwrap_or(""),
                                        c["file"].as_str().unwrap_or(""),
                                        c["line"]
                                    )
                                })
                                .collect::<Vec<_>>()
                                .join("\n")
                        }
                    } else {
                        "No callers.".into()
                    };
                    print_val(&v, human)
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        "impact" => {
            if query.is_empty() {
                ui::err("usage: uh codemap impact <symbol|file>");
                return 2;
            }
            match crate::codemap::load_fresh_at(&harness_home(), &root, &opts) {
                Ok((map, warn)) => {
                    let depth = num("--depth", 3);
                    let mut v = crate::codemap::query::impact(&map, &root, &query, depth);
                    if !warn.is_empty() {
                        v["warnings"] = json!(warn);
                    }
                    let human = format!(
                        "Blast radius for `{query}`: {} dependent(s){}{}",
                        v["blast_radius"],
                        if let Some(cmd) = v["test_command"].as_str() {
                            format!(" · filtered tests: {cmd}")
                        } else {
                            String::new()
                        },
                        if v["tests_run_all"] == true {
                            format!(
                                " · full suite ({})",
                                v["test_reason"].as_str().unwrap_or("")
                            )
                        } else {
                            String::new()
                        }
                    );
                    print_val(&v, human)
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        "tests" => {
            if rest_queries.is_empty() {
                ui::err("usage: uh codemap tests <symbol|file...>");
                return 2;
            }
            match crate::codemap::load_fresh_at(&harness_home(), &root, &opts) {
                Ok((map, warn)) => {
                    let mut v = crate::codemap::query::tests_query(&map, &root, &rest_queries);
                    if !warn.is_empty() {
                        v["warnings"] = json!(warn);
                    }
                    let human = if v["run_all"] == true {
                        format!(
                            "Full test suite required: {}",
                            v["reason"].as_str().unwrap_or("")
                        )
                    } else if let Some(cmd) = v["command"].as_str() {
                        format!(
                            "Affected tests ({}):\n{}\nCommand: {}",
                            v["tests"].as_array().map(|a| a.len()).unwrap_or(0),
                            v["tests"]
                                .as_array()
                                .map(|a| a
                                    .iter()
                                    .map(|t| format!(
                                        "- {} — {}:{}",
                                        t["name"].as_str().unwrap_or(""),
                                        t["file"].as_str().unwrap_or(""),
                                        t["line"]
                                    ))
                                    .collect::<Vec<_>>()
                                    .join("\n"))
                                .unwrap_or_default(),
                            cmd
                        )
                    } else {
                        v["reason"]
                            .as_str()
                            .unwrap_or("no affected tests")
                            .to_string()
                    };
                    print_val(&v, human)
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        other => {
            ui::err(&format!("unknown codemap subcommand `{other}`"));
            2
        }
    }
}

fn cmd_mind_lifecycle(home: &std::path::Path, json_out: bool) -> i32 {
    let mind = mind::Mind::load_at(&home.join("mind")).ok();
    let reg = crate::adopted::load_registry_at(home).unwrap_or_default();
    let mut total = 0usize;
    let mut proposed = 0usize;
    let mut built = 0usize;
    let mut probation = 0usize;
    let mut adopted = 0usize;
    let mut retired = 0usize;
    if let Some(m) = &mind {
        for n in m.all_nodes() {
            if n.kind != mind::NodeKind::Candidate {
                continue;
            }
            total += 1;
            if n.status == mind::NodeStatus::Proposed {
                proposed += 1;
            }
            if n.meta
                .get("promotion")
                .and_then(|p| p.get("status"))
                .and_then(|s| s.as_str())
                == Some("built")
            {
                built += 1;
            }
            match n.status {
                mind::NodeStatus::Probation => probation += 1,
                mind::NodeStatus::Adopted => adopted += 1,
                mind::NodeStatus::Retired => retired += 1,
                _ => {}
            }
        }
    }
    let expired_retired = reg
        .iter()
        .filter(|e| e.status == "retired")
        .count()
        .saturating_sub(
            std::fs::read_dir(home.join("adopted/_retired"))
                .map(|rd| rd.count())
                .unwrap_or(0),
        );
    if json_out {
        println!("{}", serde_json::to_string_pretty(&json!({
            "ok": true,
            "funnel": {"candidates": total, "proposed": proposed, "built": built, "probation": probation, "adopted": adopted, "retired": retired},
            "probation": reg.iter().filter(|e| e.status == "probation").count(),
            "adopted": reg.iter().filter(|e| e.status == "adopted").count(),
            "retired": reg.iter().filter(|e| e.status == "retired").count(),
            "tools": reg.iter().map(|e| json!({"slug": e.slug, "status": e.status, "candidate_id": e.candidate_id, "evidence": e.evidence})).collect::<Vec<_>>(),
            "retired_pending_purge": expired_retired,
        })).unwrap_or_else(|_| "{}".into()));
    } else {
        println!(
            "Lifecycle funnel: {} candidate(s) → {} proposed → {} built → {} probation → {} adopted / {} retired",
            total, proposed, built, probation, adopted, retired
        );
        for e in &reg {
            let ev = e.evidence.as_ref();
            println!(
                "- {} [{}] calls {}/{} sessions {} recurrences {} · {}",
                e.slug,
                e.status,
                ev.map(|x| x.ok).unwrap_or(0),
                ev.map(|x| x.calls).unwrap_or(0),
                ev.map(|x| x.sessions_called).unwrap_or(0),
                ev.map(|x| x.recurrences).unwrap_or(0),
                e.decision_reason
            );
        }
    }
    0
}

fn promotion_prompt_yes(question: &str) -> bool {
    use std::io::Write;
    print!("{question} [y/N] ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn cmd_mind(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[
            ("--help", "-h"),
            ("--json", ""),
            ("--read-only", ""),
            ("--all", ""),
            ("--eligible", ""),
            ("--proposed", ""),
            ("--force", ""),
            ("--yes", "-y"),
            ("--approve-all", ""),
        ],
        &[
            ("--workspace", "-C"),
            ("--limit", ""),
            ("--kind", ""),
            ("--confidence", ""),
            ("--gap", ""),
            ("--dest", ""),
            ("--sandbox", ""),
            ("--approve-item", ""),
        ],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh mind [stats|lifecycle|list|show|query|gaps|candidates|proposals|confirm|reject|promote|promotion verify <candidate-id>|link|archive|sync|compact] [options]\n\n\
Inspect and manage the persistent user-level Mind graph (~/.ultimate-harness/mind, HARNESS_HOME overrides). Reads are always allowed; --read-only denies mutations (link/archive/sync/compact).\n\n\
SUBCOMMANDS:\n  stats                         Graph counts, top gaps, skipped lines, last capability sync\n  lifecycle                     Lifecycle funnel + adopted tool status/evidence/decisions\n  list [--kind K] [--limit N] [--all]\n                                List nodes (archived hidden unless --all)\n  show <id|key>                 Show one node and its edges/neighbors\n  query <terms...> [--kind K] [--limit N]\n                                Lexical search over Mind nodes\n  gaps [--limit N] [--all]      Top gaps by decayed effective demand for this project (or all)\n  candidates [--eligible] [--gap ID] [--limit N]\n                                List Candidate nodes sorted by relevance-to-gap then stars\n  proposals [--kind K]\n                                List Candidate-status edges (highest score first)\n  confirm <edge-id>             Confirm a proposed edge (User/Confirmed)\n  reject <edge-id>              Reject a proposed edge (Decayed, meta.rejected=true)\n  promote <candidate-id> [--dest PATH] [--force]\n                                Turn Proposed Candidate into stored Constructor plan (does not start Construction)\n  link <from> <to> <kind> [--confidence F]\n                                Add an edge (belongs_to, addresses, similar_to, requires, used_in, failed_in, supersedes)\n  archive <id|key>              Archive a node (hidden from search/injection)\n  sync                          Sync built-in/custom/MCP tools and skills into Mind capabilities\n  compact                       Rewrite op logs to snapshots without losing state\n\n\
OPTIONS: --json, --read-only, --workspace PATH, --kind K, --limit N, --confidence F, --all, --eligible, --gap ID, --dest PATH, --force"
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let dir = harness_home().join("mind");
    let sub = p.positionals.first().map(|s| s.as_str()).unwrap_or("stats");
    let json_out = p.flag("--json");
    if sub == "lifecycle" {
        return cmd_mind_lifecycle(&harness_home(), json_out);
    }
    let rest: &[String] = if p.positionals.len() > 1 {
        &p.positionals[1..]
    } else {
        &[]
    };
    let read_only = p.flag("--read-only");
    let deny_ro = |action: &str| -> i32 {
        ui::err(&format!(
            "{action} is disabled in read-only mode (no mind changes were written)"
        ));
        1
    };
    match sub {
        "stats" | "summary" => match mind::Mind::load_at(&dir) {
            Ok(m) => {
                let st = m.stats();
                if json_out {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&st).unwrap_or_else(|_| "{}".into())
                    );
                } else {
                    ui::header(&format!("Mind — {}", dir.display()));
                    ui::key_value("nodes", &st.nodes.to_string());
                    ui::key_value("edges", &st.edges.to_string());
                    ui::key_value("schema", &format!("v{}", st.schema_version));
                    ui::key_value(
                        "gaps",
                        &st.by_kind.get("gap").copied().unwrap_or(0).to_string(),
                    );
                    ui::key_value("skipped lines", &st.skipped_lines.to_string());
                    ui::key_value(
                        "last capability sync",
                        if st.last_capability_sync.is_empty() {
                            "(never)"
                        } else {
                            &st.last_capability_sync
                        },
                    );
                    let kinds: Vec<String> =
                        st.by_kind.iter().map(|(k, v)| format!("{k}={v}")).collect();
                    if !kinds.is_empty() {
                        ui::key_value("by kind", &kinds.join(" · "));
                    }
                    if !st.top_gaps.is_empty() {
                        ui::key_value("top gaps", "");
                        for g in &st.top_gaps {
                            println!(
                                "    - {} (demand {:.2}{})",
                                g.title,
                                g.effective_demand,
                                g.project
                                    .as_ref()
                                    .map(|p| format!(", project {p}"))
                                    .unwrap_or_default()
                            );
                        }
                    }
                }
                0
            }
            Err(e) => {
                ui::err(&format!("mind: {e}"));
                1
            }
        },
        "list" | "ls" => {
            let kind = match mind_kind_arg(p.value("--kind")) {
                Ok(k) => k,
                Err(e) => {
                    ui::err(&e);
                    return 1;
                }
            };
            let limit = match p.value("--limit") {
                Some(raw) => match raw.parse::<usize>() {
                    Ok(n) => n.clamp(1, 500),
                    Err(_) => {
                        ui::err(&format!("invalid --limit `{raw}`"));
                        return 2;
                    }
                },
                None => 50,
            };
            match mind::Mind::load_at(&dir) {
                Ok(m) => {
                    let all = p.flag("--all");
                    let mut nodes: Vec<&mind::Node> = m
                        .all_nodes()
                        .into_iter()
                        .filter(|n| kind.map(|k| n.kind == k).unwrap_or(true))
                        .filter(|n| all || n.status != mind::NodeStatus::Archived)
                        .collect();
                    nodes.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
                    nodes.truncate(limit);
                    if json_out {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(
                                &json!({"nodes": nodes, "count": nodes.len()})
                            )
                            .unwrap_or_else(|_| "{}".into())
                        );
                    } else if nodes.is_empty() {
                        println!("{}", ui::dim("No matching mind nodes."));
                    } else {
                        print_mind_nodes(&nodes, "", Some(&m));
                    }
                }
                Err(e) => {
                    ui::err(&format!("mind: {e}"));
                    return 1;
                }
            }
            0
        }
        "show" => {
            let Some(target) = rest.first() else {
                ui::err("usage: uh mind show <id|key>");
                return 2;
            };
            match mind::Mind::load_at(&dir) {
                Ok(m) => match resolve_mind_node(&m, target) {
                    Ok(node) => {
                        let neighbors: Vec<Value> = m
                            .neighbors_ranked(&node.id, usize::MAX)
                            .into_iter()
                            .map(|(e, n)| json!({"edge": e, "node": n}))
                            .collect();
                        if json_out {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(
                                    &json!({"node": node, "neighbors": neighbors})
                                )
                                .unwrap_or_else(|_| "{}".into())
                            );
                        } else {
                            ui::header(&format!("Mind node {}", node.id));
                            ui::key_value(
                                "kind",
                                &format!("{} / {}", node.kind.label(), node.status.label()),
                            );
                            ui::key_value("title", &node.title);
                            if let Some(k) = &node.key {
                                ui::key_value("key", k);
                            }
                            ui::key_value(
                                "demand",
                                &format!(
                                    "{:.2} (effective {:.2}), occurrences {}",
                                    node.demand,
                                    mind::effective_demand(&node, unix_millis(), 14.0),
                                    node.occurrences
                                ),
                            );
                            if !node.body.trim().is_empty() {
                                ui::key_value("body", &truncate_chars(&node.body, 2000));
                            }
                            if neighbors.is_empty() {
                                ui::key_value("edges", "(none)");
                            } else {
                                ui::key_value("edges", "");
                                for (e, n) in m.neighbors_ranked(&node.id, 3) {
                                    println!(
                                        "    - {} → [{}:{}] {} ({})",
                                        e.kind.label(),
                                        n.kind.label(),
                                        n.status.label(),
                                        n.title,
                                        n.id
                                    );
                                }
                            }
                        }
                    }
                    Err(e) => {
                        ui::err(&e);
                        return 1;
                    }
                },
                Err(e) => {
                    ui::err(&format!("mind: {e}"));
                    return 1;
                }
            }
            0
        }
        "query" | "search" => {
            let query = rest.join(" ");
            let kind = match mind_kind_arg(p.value("--kind")) {
                Ok(k) => k,
                Err(e) => {
                    ui::err(&e);
                    return 1;
                }
            };
            let limit = match p.value("--limit") {
                Some(raw) => match raw.parse::<usize>() {
                    Ok(n) => n.clamp(1, 50),
                    Err(_) => {
                        ui::err(&format!("invalid --limit `{raw}`"));
                        return 2;
                    }
                },
                None => 10,
            };
            match mind::Mind::load_at(&dir) {
                Ok(m) => {
                    let nodes = m.search(&query, kind, limit);
                    if json_out {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(
                                &json!({"query": query, "nodes": nodes, "count": nodes.len()})
                            )
                            .unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        print_mind_nodes(&nodes, &query, Some(&m));
                    }
                }
                Err(e) => {
                    ui::err(&format!("mind: {e}"));
                    return 1;
                }
            }
            0
        }
        "gaps" => {
            let limit = match p.value("--limit") {
                Some(raw) => match raw.parse::<usize>() {
                    Ok(n) => n.clamp(1, 100),
                    Err(_) => {
                        ui::err(&format!("invalid --limit `{raw}`"));
                        return 2;
                    }
                },
                None => 20,
            };
            match mind::Mind::load_at(&dir) {
                Ok(m) => {
                    let all = p.flag("--all");
                    let gaps = m.top_gaps(
                        if all { None } else { Some(root.as_path()) },
                        limit,
                        unix_millis(),
                    );
                    if json_out {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(
                                &json!({"gaps": gaps, "count": gaps.len()})
                            )
                            .unwrap_or_else(|_| "{}".into())
                        );
                    } else if gaps.is_empty() {
                        println!("{}", ui::dim("No gaps recorded for this project yet."));
                    } else {
                        ui::header(if all {
                            "Mind gaps (all projects)"
                        } else {
                            "Mind gaps (this project)"
                        });
                        for g in &gaps {
                            println!(
                                "- {} [{}] demand {:.2}, occurrences {}{}",
                                g.title,
                                g.key.as_deref().unwrap_or("-"),
                                g.effective_demand,
                                g.occurrences,
                                g.project
                                    .as_ref()
                                    .map(|p| format!(" · project {p}"))
                                    .unwrap_or_default()
                            );
                        }
                    }
                }
                Err(e) => {
                    ui::err(&format!("mind: {e}"));
                    return 1;
                }
            }
            0
        }
        "candidates" => {
            let mut limit = 50usize;
            if let Some(raw) = p.value("--limit") {
                match raw.parse::<usize>() {
                    Ok(n) => limit = n.clamp(1, 500),
                    Err(_) => {
                        ui::err(&format!("invalid --limit `{raw}`"));
                        return 2;
                    }
                }
            }
            match mind::Mind::load_at(&dir) {
                Ok(m) => {
                    let mut rows =
                        scout::candidate_rows(&m, p.flag("--eligible"), p.value("--gap"), limit);
                    if p.flag("--proposed") {
                        rows.retain(|r| r["status"].as_str() == Some("proposed"));
                    }
                    if json_out {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(
                                &json!({"candidates": rows, "count": rows.len()})
                            )
                            .unwrap_or_else(|_| "{}".into())
                        );
                    } else if rows.is_empty() {
                        println!("{}", ui::dim("No matching candidates."));
                    } else {
                        for row in &rows {
                            let meta = &row["meta"];
                            let name = row["title"].as_str().unwrap_or("?");
                            let url = row["url"].as_str().unwrap_or("");
                            let stars = row["stars"].as_u64().unwrap_or(0);
                            let rel = row["relevance"].as_f64().unwrap_or(0.0);
                            let pull = row["pull"].as_f64().unwrap_or(0.0);
                            let status = row["status"].as_str().unwrap_or("active");
                            let lic = if row["license_verified"].as_bool().unwrap_or(false) {
                                "license ✓"
                            } else {
                                "license ✗"
                            };
                            let elig = if row["build_eligible"].as_bool().unwrap_or(false) {
                                "eligible"
                            } else {
                                "not eligible"
                            };
                            let gaps: Vec<String> = row["linked_gaps"]
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|g| g["title"].as_str().map(|s| s.to_string()))
                                        .collect()
                                })
                                .unwrap_or_default();
                            println!(
                                "- {} [{}] · pull≈{:.1} · {} · stars {} · {} · {} · relevance {:.2}{}",
                                name,
                                status,
                                pull,
                                url,
                                stars,
                                lic,
                                elig,
                                rel,
                                if gaps.is_empty() {
                                    String::new()
                                } else {
                                    format!(" · gaps: {}", gaps.join(", "))
                                }
                            );
                            if let Some(ls) = meta.get("license_source").and_then(|v| v.as_str()) {
                                println!("    license_source: {ls}");
                            }
                        }
                    }
                }
                Err(e) => {
                    ui::err(&format!("mind: {e}"));
                    return 1;
                }
            }
            0
        }
        "proposals" => {
            let kind = match p.value("--kind") {
                Some(raw) => match mind::EdgeKind::parse(raw) {
                    Some(k) => Some(k),
                    None => {
                        ui::err(&format!("unknown edge kind `{raw}`"));
                        return 2;
                    }
                },
                None => None,
            };
            match mind::Mind::load_at(&dir) {
                Ok(m) => {
                    let mut edges: Vec<&mind::Edge> = m
                        .all_edges()
                        .into_iter()
                        .filter(|e| e.status == mind::EdgeStatus::Candidate)
                        .filter(|e| kind.map(|k| e.kind == k).unwrap_or(true))
                        .collect();
                    edges.sort_by(|a, b| {
                        let sa = a.meta.get("score").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let sb = b.meta.get("score").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        sb.partial_cmp(&sa)
                            .unwrap_or(std::cmp::Ordering::Equal)
                            .then_with(|| b.last_reinforced.cmp(&a.last_reinforced))
                            .then_with(|| a.id.cmp(&b.id))
                    });
                    if json_out {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(
                                &json!({"proposals": edges, "count": edges.len()})
                            )
                            .unwrap_or_else(|_| "{}".into())
                        );
                    } else if edges.is_empty() {
                        println!("{}", ui::dim("No proposed edges."));
                    } else {
                        for e in edges {
                            println!(
                                "- {} {} -> [{}] {} (conf {:.2}{})",
                                e.id,
                                m.get(&e.from)
                                    .map(|n| n.title.clone())
                                    .unwrap_or_else(|| e.from.clone()),
                                e.kind.label(),
                                m.get(&e.to)
                                    .map(|n| n.title.clone())
                                    .unwrap_or_else(|| e.to.clone()),
                                e.confidence,
                                e.meta
                                    .get("basis")
                                    .and_then(|v| v.as_str())
                                    .map(|b| format!(", {b}"))
                                    .unwrap_or_default()
                            );
                        }
                    }
                    0
                }
                Err(e) => {
                    ui::err(&format!("mind: {e}"));
                    1
                }
            }
        }
        "confirm" | "reject" => {
            if read_only {
                return deny_ro(&format!("mind {sub}"));
            }
            let Some(edge_id) = rest.first() else {
                ui::err(&format!("usage: uh mind {sub} <edge-id>"));
                return 2;
            };
            let confirm = sub == "confirm";
            match mind::with_mind_lock(&dir, |m| {
                let mut edge = m
                    .all_edges()
                    .into_iter()
                    .find(|e| e.id == *edge_id)
                    .cloned()
                    .ok_or_else(|| format!("edge not found: {edge_id}"))?;
                if confirm {
                    edge.origin = mind::EdgeOrigin::User;
                    edge.status = mind::EdgeStatus::Confirmed;
                } else {
                    edge.status = mind::EdgeStatus::Decayed;
                    edge.meta.insert("rejected".into(), json!(true));
                }
                edge.last_reinforced = crate::util::utc_now_iso();
                let saved = m.upsert_edge(edge)?;
                Ok(saved)
            }) {
                Ok(saved) => {
                    if json_out {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({"ok": true, "edge": saved}))
                                .unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        ui::ok(&format!(
                            "Edge {} {} ({})",
                            saved.id,
                            if confirm { "confirmed" } else { "rejected" },
                            saved.status.label()
                        ));
                    }
                    0
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        "promotion" => {
            if read_only {
                return deny_ro("mind promotion verify");
            }
            if rest.first().map(|s| s.as_str()) != Some("verify") {
                ui::err(
                    "usage: uh mind promotion verify <candidate-id> [--yes|--approve-item ID] [--sandbox MODE] [--json]",
                );
                return 2;
            }
            let Some(target) = rest.get(1) else {
                ui::err(
                    "usage: uh mind promotion verify <candidate-id> [--yes|--approve-item ID] [--sandbox MODE] [--json]",
                );
                return 2;
            };
            let sandbox_mode = match p.value("--sandbox") {
                Some(raw) => match SandboxMode::parse(raw) {
                    Ok(m) => Some(m),
                    Err(e) => {
                        ui::err(&e);
                        return 2;
                    }
                },
                None => None,
            };
            let prep =
                match crate::orchestrator::prepare_promotion_verify(&root, target, sandbox_mode) {
                    Ok(p) => p,
                    Err(e) => {
                        ui::err(&e);
                        return 1;
                    }
                };
            let auto_all = p.flag("--yes") || p.flag("--approve-all");
            let approve_one = p.value("--approve-item");
            let mut approvals: crate::bench::run::Approvals = std::collections::BTreeMap::new();
            for item in &prep.pack.items {
                let Ok(class) =
                    crate::bench::risk::effective_class(&item.command, item.risk.as_deref())
                else {
                    continue;
                };
                let approved = auto_all
                    || approve_one == Some(item.id.as_str())
                    || promotion_prompt_yes(&format!(
                        "Approve {} verify step `{}`?\n  cwd: {}\n  command: {}",
                        class.label(),
                        item.title,
                        item.cwd,
                        item.command
                    ));
                if approved {
                    approvals.insert(item.id.clone(), vec![class]);
                }
            }
            match crate::orchestrator::run_promotion_verify(&root, &prep, &approvals) {
                Ok(res) => {
                    let ok = res["ok"].as_bool().unwrap_or(false);
                    if json_out {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".into())
                        );
                    } else if ok {
                        ui::ok(&format!(
                            "Promotion verified: {} built at HEAD {} (pack {}, run {})",
                            res["candidate_id"].as_str().unwrap_or(target),
                            res["head_commit"].as_str().unwrap_or(""),
                            res["pack_id"].as_str().unwrap_or(""),
                            res["run_id"].as_str().unwrap_or("")
                        ));
                    } else {
                        ui::err(&format!(
                            "Promotion verification failed (run {}): {}",
                            res["run_id"].as_str().unwrap_or(""),
                            res["failing_step"]
                                .as_str()
                                .unwrap_or("verification did not pass")
                        ));
                        if !res["tail"].as_str().unwrap_or("").is_empty() {
                            println!("{}", res["tail"].as_str().unwrap_or(""));
                        }
                    }
                    if ok { 0 } else { 1 }
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        "promote" => {
            if read_only {
                return deny_ro("mind promote");
            }
            let Some(target) = rest.first() else {
                ui::err("usage: uh mind promote <candidate-id> [--dest PATH] [--force] [--json]");
                return 2;
            };
            let now_ms = crate::util::effective_now_ms();
            match crate::orchestrator::promote_candidate(
                &root,
                target,
                p.value("--dest"),
                p.flag("--force"),
                now_ms,
            ) {
                Ok(res) => {
                    if json_out {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        let name = res["candidate_name"].as_str().unwrap_or(target);
                        let plan_id = res["plan"]["id"].as_str().unwrap_or("");
                        let tasks = res["plan"]["tasks"]
                            .as_array()
                            .map(|a| a.len())
                            .unwrap_or(0);
                        ui::ok(&format!(
                            "Promoted {} -> plan {} ({} task(s)); stored as current Orchestrator plan. Construction not started.",
                            name, plan_id, tasks
                        ));
                    }
                    0
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        "link" => {
            if read_only {
                return deny_ro("mind link");
            }
            if rest.len() < 3 {
                ui::err("usage: uh mind link <from> <to> <kind> [--confidence F]");
                return 2;
            }
            let kind = match mind::EdgeKind::parse(&rest[2]) {
                Some(k) => k,
                None => {
                    ui::err(&format!(
                        "unknown edge kind `{}` (valid: belongs_to, addresses, similar_to, requires, used_in, failed_in, supersedes)",
                        rest[2]
                    ));
                    return 1;
                }
            };
            let confidence = match p.value("--confidence") {
                Some(raw) => match raw.parse::<f64>() {
                    Ok(v) if v.is_finite() => v.clamp(0.0, 1.0),
                    _ => {
                        ui::err(&format!("invalid --confidence `{raw}`"));
                        return 2;
                    }
                },
                None => 1.0,
            };
            match mind::with_mind_lock(&dir, |m| {
                let from = resolve_mind_node(m, &rest[0])?;
                let to = resolve_mind_node(m, &rest[1])?;
                let edge = mind::Edge {
                    id: String::new(),
                    from: from.id.clone(),
                    to: to.id.clone(),
                    kind,
                    confidence,
                    origin: mind::EdgeOrigin::User,
                    status: mind::EdgeStatus::Confirmed,
                    created: String::new(),
                    last_reinforced: String::new(),
                    meta: serde_json::Map::new(),
                };
                let saved = m.upsert_edge(edge)?;
                Ok((saved, from, to))
            }) {
                Ok((saved, from, to)) => {
                    if json_out {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({"ok": true, "edge": saved}))
                                .unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        ui::ok(&format!(
                            "Linked {} —{}→ {} ({})",
                            from.title,
                            saved.kind.label(),
                            to.title,
                            saved.id
                        ));
                    }
                    0
                }
                Err(e) => {
                    ui::err(&format!("mind: {e}"));
                    1
                }
            }
        }
        "archive" => {
            if read_only {
                return deny_ro("mind archive");
            }
            let Some(target) = rest.first() else {
                ui::err("usage: uh mind archive <id|key>");
                return 2;
            };
            match mind::with_mind_lock(&dir, |m| {
                let node = resolve_mind_node(m, target)?;
                m.archive(&node.id)?;
                Ok(node)
            }) {
                Ok(node) => {
                    if json_out {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(
                                &json!({"ok": true, "archived": node.id, "title": node.title})
                            )
                            .unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        ui::ok(&format!("Archived {} ({})", node.title, node.id));
                    }
                    0
                }
                Err(e) => {
                    ui::err(&format!("mind: {e}"));
                    1
                }
            }
        }
        "sync" => {
            if read_only {
                return deny_ro("mind sync");
            }
            let paths = HarnessPaths::new(&root);
            match mind::sync_capabilities(&paths) {
                Ok(count) => {
                    if json_out {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(
                                &json!({"ok": true, "synced": count, "capabilities": count})
                            )
                            .unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        ui::ok(&format!("Synced {count} Mind capabilities."));
                    }
                    0
                }
                Err(e) => {
                    ui::err(&format!("mind sync: {e}"));
                    1
                }
            }
        }
        "compact" => {
            if read_only {
                return deny_ro("mind compact");
            }
            let mut m = match mind::Mind::load_at(&dir) {
                Ok(m) => m,
                Err(e) => {
                    ui::err(&format!("mind: {e}"));
                    return 1;
                }
            };
            match m.compact() {
                Ok((nodes, edges)) => {
                    if json_out {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(
                                &json!({"ok": true, "nodes": nodes, "edges": edges})
                            )
                            .unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        ui::ok(&format!("Compacted mind: {nodes} node(s), {edges} edge(s)"));
                    }
                    0
                }
                Err(e) => {
                    ui::err(&format!("mind compact: {e}"));
                    1
                }
            }
        }
        other => {
            ui::err(&format!("unknown mind subcommand `{other}`"));
            eprintln!("Run `uh mind --help` for subcommands.");
            2
        }
    }
}

fn cmd_attract(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--dry-run", ""), ("--json", "")],
        &[("--workspace", "-C")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh attract [--dry-run] [--json] [--workspace PATH]\n\nRun the Attractor pass: decay stale Proposed/Candidate edges, propose Candidate->Gap Addresses and Gap/Gap, Candidate/Candidate SimilarTo edges, recompute pull for Active/Proposed Candidates, promote eligible Active Candidates with pull >= threshold to Proposed, and demote Proposed Candidates below threshold*demote_ratio. Live runs require mind.attractor.enabled=true; --dry-run computes and reports without writing."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let mut opts = crate::mind::attract::AttractOptions::for_workspace(&root, p.flag("--dry-run"));
    opts.now_ms = Some(crate::util::effective_now_ms());
    match crate::mind::attract::run_pass(opts) {
        Ok(report) => {
            if p.flag("--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
                );
            } else {
                ui::header(&format!(
                    "Attractor {} {}",
                    report.run_id,
                    if report.dry_run {
                        "(dry run — no mind writes)"
                    } else {
                        ""
                    }
                ));
                ui::key_value(
                    "edges proposed",
                    &format!(
                        "{} (addresses {}, similar gap {}, similar candidate {}; lexical {}, model {})",
                        report.edges_proposed,
                        report.proposed_addresses,
                        report.proposed_similar_gap,
                        report.proposed_similar_candidate,
                        report.proposed_lexical,
                        report.proposed_model
                    ),
                );
                ui::key_value("edges decayed", &report.edges_decayed.to_string());
                ui::key_value("model calls used", &report.model_calls_used.to_string());
                ui::key_value("candidates scored", &report.candidates_scored.to_string());
                ui::key_value("newly proposed", &report.newly_proposed.to_string());
                ui::key_value("demoted", &report.demoted.to_string());
                for t in &report.top_pull {
                    println!(
                        "    - {} [{}] pull {:.2} (demand {:.2}, novelty {:.2}, overlap {:.2}, risk {:.2}){}",
                        t.name,
                        if t.eligible { "eligible" } else { "ineligible" },
                        t.pull,
                        t.demand,
                        t.novelty,
                        t.overlap,
                        t.risk,
                        if t.reasons.is_empty() {
                            String::new()
                        } else {
                            format!(" · {}", t.reasons.join("; "))
                        }
                    );
                }
            }
            0
        }
        Err(e) => {
            ui::err(&e);
            1
        }
    }
}

fn bench_expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()));
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(rest);
    }
    PathBuf::from(trimmed)
}

fn bench_prompt_yes(question: &str) -> bool {
    use std::io::{IsTerminal, Write};
    if !std::io::stdin().is_terminal() {
        return false;
    }
    print!("{question} [y/N] ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn bench_cli_context(
    workspace: Option<&str>,
) -> Result<(PathBuf, Config, ResolvedSandbox, PathBuf, PathBuf), String> {
    let root = workspace_root(workspace)?;
    let paths = HarnessPaths::new(&root);
    let trusted = config::is_trusted(&paths.root);
    let (cfg, _) = paths.load_config().effective_for_trust(trusted);
    let sandbox = ResolvedSandbox::resolve(&cfg.sandbox, None, None, &root)
        .unwrap_or_else(|_| ResolvedSandbox::unsandboxed());
    let home = harness_home();
    let user_home = std::env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .map(PathBuf::from);
    Ok((root, cfg, sandbox, home, user_home.unwrap_or_default()))
}

fn cmd_constructor(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", "")],
        &[("--workspace", "-C")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh constructor resume <job-id> [--json] [--workspace PATH]\n\nResume a stopped Constructor job on the destination's current HEAD: re-runs only tasks with status failed, no_changes, skipped or needs_tests in plan order (same verify chain, attempt budget reset), updating the same job record and origin promotion status. Refuses if the base is red."
        );
        return 0;
    }
    let Some(sub) = p.positionals.first().map(|s| s.as_str()) else {
        ui::err("usage: uh constructor resume <job-id>");
        return 2;
    };
    if sub != "resume" {
        ui::err(&format!("unknown constructor subcommand `{sub}`"));
        return 2;
    }
    let Some(job_id) = p.positionals.get(1) else {
        ui::err("usage: uh constructor resume <job-id>");
        return 2;
    };
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let _state_lock = match crate::orchestrator::acquire_state_lock() {
        Ok(l) => l,
        Err(e) => {
            ui::err(&format!(
                "{e}. Stop the running dashboard (or use its Resume failed tasks button) and retry."
            ));
            return 1;
        }
    };
    let state = std::sync::Arc::new(std::sync::Mutex::new(crate::orchestrator::load_state()));
    match crate::orchestrator::resume_constructor_job_sync(&root, state, job_id, None) {
        Ok(job) => {
            if p.flag("--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"ok": true, "job": job}))
                        .unwrap_or_else(|_| "{}".into())
                );
            } else {
                ui::ok(&format!(
                    "Constructor job {} finished with status {} ({}/{} verified, {} failed, {} no-change)",
                    job.id, job.status, job.verified, job.total_tasks, job.failed, job.empty
                ));
                if !job.note.trim().is_empty() {
                    println!("{}", job.note);
                }
            }
            if matches!(
                job.status.as_str(),
                "done" | "partial" | "base_failing" | "needs_tests" | "failed"
            ) {
                0
            } else {
                1
            }
        }
        Err(e) => {
            ui::err(&e);
            1
        }
    }
}

fn cmd_bench(args: &[String]) -> i32 {
    // Bench CLI supports repeated id flags (--item, --approve-network,
    // --approve-writes), so it uses its own small parser.
    let mut flags: HashSet<String> = HashSet::new();
    let mut workspace: Option<String> = None;
    let mut sandbox_arg: Option<String> = None;
    let mut items: Vec<String> = Vec::new();
    let mut approve_network: Vec<String> = Vec::new();
    let mut approve_writes: Vec<String> = Vec::new();
    let mut approve_item: Vec<String> = Vec::new();
    let mut positionals: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "-h" | "--help" => {
                flags.insert("--help".into());
                i += 1;
            }
            "--json" | "--approve-safe" | "--approve-repair" => {
                flags.insert(a.clone());
                i += 1;
            }
            "--workspace" | "-C" | "--sandbox" => {
                if i + 1 >= args.len() {
                    ui::err(&format!("option `{a}` requires a value"));
                    return 2;
                }
                if a == "--workspace" || a == "-C" {
                    workspace = Some(args[i + 1].clone());
                } else {
                    sandbox_arg = Some(args[i + 1].clone());
                }
                i += 2;
            }
            "--item" | "--approve-network" | "--approve-writes" | "--approve-item" => {
                if i + 1 >= args.len() {
                    ui::err(&format!("option `{a}` requires a value"));
                    return 2;
                }
                let val = args[i + 1].clone();
                match a.as_str() {
                    "--item" => items.push(val),
                    "--approve-network" => approve_network.push(val),
                    "--approve-writes" => approve_writes.push(val),
                    _ => approve_item.push(val),
                }
                i += 2;
            }
            other if other.starts_with("--workspace=") || other.starts_with("-C=") => {
                workspace = Some(other.split_once('=').unwrap().1.to_string());
                i += 1;
            }
            other if other.starts_with("--sandbox=") => {
                sandbox_arg = Some(other.split_once('=').unwrap().1.to_string());
                i += 1;
            }
            other if other.starts_with("--item=") => {
                items.push(other.split_once('=').unwrap().1.to_string());
                i += 1;
            }
            other if other.starts_with("--approve-network=") => {
                approve_network.push(other.split_once('=').unwrap().1.to_string());
                i += 1;
            }
            other if other.starts_with("--approve-writes=") => {
                approve_writes.push(other.split_once('=').unwrap().1.to_string());
                i += 1;
            }
            other if other.starts_with("--approve-item=") => {
                approve_item.push(other.split_once('=').unwrap().1.to_string());
                i += 1;
            }
            other if other.starts_with('-') && other.len() > 1 => {
                ui::err(&format!("unknown option `{other}`"));
                return 2;
            }
            other => {
                positionals.push(other.to_string());
                i += 1;
            }
        }
    }
    let json_out = flags.contains("--json");
    let sub = positionals.first().map(|s| s.as_str()).unwrap_or("");
    if sub.is_empty() || (flags.contains("--help") && sub.is_empty()) {
        println!(
            "USAGE:\n  uh bench import <file|->\n  uh bench list [--json]\n  uh bench run <pack> [--item ID]... [--approve-safe] [--approve-item ID]... [--approve-network ID]... [--approve-writes ID]... [--approve-repair] [--sandbox MODE] [--json]\n  uh bench report <run-id> [--json]\n  uh bench history [--json]\n  uh bench stop\n\nWorkbench CLI: raw URLs/packs are untrusted input. Nothing runs without approval; --approve-safe covers only read_only/build items, writes/network/items need their own flag (or an interactive prompt). With no sandbox backend, batch --approve-safe is disabled (every item needs its own approval) and auto-repair is ignored. Non-TTY without flags refuses unapproved items. Repairs are code-gated; --approve-repair applies gate-passing repairs, otherwise they wait for a click."
        );
        return if flags.contains("--help") { 0 } else { 2 };
    }
    if flags.contains("--help") {
        println!(
            "USAGE:\n  uh bench import <file|->\n  uh bench list [--json]\n  uh bench run <pack> [--item ID]... [--approve-safe] [--approve-item ID]... [--approve-network ID]... [--approve-writes ID]... [--approve-repair] [--sandbox MODE] [--json]\n  uh bench report <run-id> [--json]\n  uh bench history [--json]\n  uh bench stop"
        );
        return 0;
    }
    match sub {
        "import" => {
            let Some(src) = positionals.get(1) else {
                ui::err("usage: uh bench import <file|->");
                return 2;
            };
            let text = if src == "-" {
                use std::io::Read;
                let mut buf = String::new();
                if let Err(e) = std::io::stdin().read_to_string(&mut buf) {
                    ui::err(&format!("read stdin: {e}"));
                    return 1;
                }
                buf
            } else {
                let path = bench_expand_tilde(src);
                match fs::read_to_string(&path) {
                    Ok(t) => t,
                    Err(e) => {
                        ui::err(&format!("read bench pack {}: {e}", path.display()));
                        return 1;
                    }
                }
            };
            let (root, cfg, _sandbox, home, user_home) =
                match bench_cli_context(workspace.as_deref()) {
                    Ok(v) => v,
                    Err(e) => {
                        ui::err(&e);
                        return 1;
                    }
                };
            let _ = root;
            let allowed = crate::bench::allowed_roots(
                &root,
                &cfg.bench,
                &home,
                if user_home.as_os_str().is_empty() {
                    None
                } else {
                    Some(user_home.as_path())
                },
            );
            match crate::bench::import_pack_text_at(&home, &allowed, &text) {
                Ok(pack) => {
                    if json_out {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({"ok": true, "pack": pack}))
                                .unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        ui::ok(&format!(
                            "Imported bench pack `{}` ({} item(s), source {})",
                            pack.id,
                            pack.items.len(),
                            pack.source
                        ));
                    }
                    0
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        "list" => {
            let (root, cfg, _sandbox, home, user_home) =
                match bench_cli_context(workspace.as_deref()) {
                    Ok(v) => v,
                    Err(e) => {
                        ui::err(&e);
                        return 1;
                    }
                };
            let allowed = crate::bench::allowed_roots(
                &root,
                &cfg.bench,
                &home,
                if user_home.as_os_str().is_empty() {
                    None
                } else {
                    Some(user_home.as_path())
                },
            );
            let _ = crate::bench::suggest::refresh_gap_packs(&home, &allowed);
            let _ = crate::bench::suggest::refresh_probation_packs(&home, &allowed);
            let packs = crate::bench::list_packs_at(&home).unwrap_or_default();
            if json_out {
                let suggestions: Vec<_> = packs.iter().filter(|p| p.source == "uh").collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "enabled": cfg.bench.enabled,
                        "packs": packs,
                        "suggestions": suggestions,
                        "count": packs.len(),
                    }))
                    .unwrap_or_else(|_| "{}".into())
                );
            } else if packs.is_empty() {
                println!(
                    "{}",
                    ui::dim(
                        "No bench packs yet. Import a JSON pack or markdown spec with uh bench import <file>."
                    )
                );
            } else {
                println!("bench {}", if cfg.bench.enabled { "ON" } else { "OFF" });
                for p in &packs {
                    println!(
                        "- {} · {} · source {} · {} item(s)",
                        p.id,
                        p.title,
                        p.source,
                        p.items.len()
                    );
                }
            }
            0
        }
        "run" => {
            let Some(pack_id) = positionals.get(1) else {
                ui::err(
                    "usage: uh bench run <pack> [--item ID]... [--approve-safe] [--approve-item ID]... [--approve-network ID]... [--approve-writes ID]... [--approve-repair] [--json]",
                );
                return 2;
            };
            let (root, cfg, mut sandbox, home, user_home) =
                match bench_cli_context(workspace.as_deref()) {
                    Ok(v) => v,
                    Err(e) => {
                        ui::err(&e);
                        return 1;
                    }
                };
            if !cfg.bench.enabled {
                ui::err(
                    "bench is disabled: enable Bench ON / set bench.enabled=true in trusted workspace config",
                );
                return 1;
            }
            let requested_mode = if let Some(raw) = &sandbox_arg {
                match SandboxMode::parse(raw) {
                    Ok(m) => m,
                    Err(e) => {
                        ui::err(&e);
                        return 2;
                    }
                }
            } else {
                cfg.sandbox.mode
            };
            if let Some(m) = &sandbox_arg {
                match SandboxMode::parse(m) {
                    Ok(mode) => {
                        match ResolvedSandbox::resolve(&cfg.sandbox, Some(mode), None, &root) {
                            Ok(s) => sandbox = s,
                            Err(e) => {
                                ui::err(&e);
                                return 1;
                            }
                        }
                    }
                    Err(e) => {
                        ui::err(&e);
                        return 2;
                    }
                }
            }
            let pack = match crate::bench::load_pack_at(&home, pack_id) {
                Ok(p) => p,
                Err(e) => {
                    ui::err(&e);
                    return 1;
                }
            };
            let selected: Vec<String> = if items.is_empty() {
                pack.items.iter().map(|i| i.id.clone()).collect()
            } else {
                for id in &items {
                    if !pack.items.iter().any(|i| &i.id == id) {
                        ui::err(&format!("unknown bench item `{id}`"));
                        return 1;
                    }
                }
                pack.items
                    .iter()
                    .filter(|i| items.iter().any(|id| id == &i.id))
                    .map(|i| i.id.clone())
                    .collect()
            };
            for id in approve_network
                .iter()
                .chain(approve_writes.iter())
                .chain(approve_item.iter())
            {
                if !selected.iter().any(|s| s == id) {
                    ui::err(&format!("unknown or unselected bench item `{id}`"));
                    return 1;
                }
            }
            let mut approvals: crate::bench::run::Approvals = std::collections::BTreeMap::new();
            let approve_safe_requested = flags.contains("--approve-safe");
            let mut approve_safe_blocked = false;
            for it in pack
                .items
                .iter()
                .filter(|i| selected.iter().any(|s| s == &i.id))
            {
                let class =
                    match crate::bench::risk::effective_class(&it.command, it.risk.as_deref()) {
                        Ok(c) => c,
                        Err(_) => continue,
                    };
                let mut approved = false;
                if approve_item.iter().any(|id| id == &it.id) {
                    approvals.insert(it.id.clone(), vec![class]);
                    approved = true;
                }
                if approve_safe_requested
                    && matches!(
                        class,
                        crate::bench::risk::RiskClass::ReadOnly
                            | crate::bench::risk::RiskClass::Build
                    )
                {
                    if sandbox.backend == SandboxMode::None {
                        approve_safe_blocked = true;
                    } else {
                        approvals.insert(it.id.clone(), vec![class]);
                        approved = true;
                    }
                }
                if class == crate::bench::risk::RiskClass::Network
                    && approve_network.iter().any(|id| id == &it.id)
                {
                    approvals.insert(it.id.clone(), vec![crate::bench::risk::RiskClass::Network]);
                    approved = true;
                }
                if class == crate::bench::risk::RiskClass::Writes
                    && approve_writes.iter().any(|id| id == &it.id)
                {
                    approvals.insert(it.id.clone(), vec![crate::bench::risk::RiskClass::Writes]);
                    approved = true;
                }
                if !approved {
                    // Interactive TTY prompts per non-safe item (and for safe
                    // items without --approve-safe); non-TTY leaves refused.
                    let ok = bench_prompt_yes(&format!(
                        "Approve {} item `{}`?\n  cwd: {}\n  command: {}",
                        class.label(),
                        it.id,
                        it.cwd,
                        it.command
                    ));
                    if ok {
                        approvals.insert(it.id.clone(), vec![class]);
                    }
                }
            }
            let mut opts =
                crate::bench::run::RunOptions::new(&root, &cfg.bench, sandbox, requested_mode);
            opts.home = home.clone();
            opts.user_home = if user_home.as_os_str().is_empty() {
                None
            } else {
                Some(user_home.clone())
            };
            opts.batch_approve_safe_attempted = approve_safe_blocked;
            opts.repair.approve_repairs = flags.contains("--approve-repair");
            if !opts.repair.approve_repairs {
                use std::io::IsTerminal;
                if std::io::stdin().is_terminal() {
                    opts.repair.decider = Some(std::sync::Arc::new(
                        |proposal: &crate::bench::repair::RepairProposal,
                         gated: &crate::bench::repair::GatedRepair| {
                            bench_prompt_yes(&format!(
                                "Approve repair? [{}]\n  cwd: {} -> {}\n  command: {} -> {}\n  reason: {}",
                                gated.class.label(),
                                proposal.cwd.as_deref().unwrap_or("(unchanged)"),
                                gated.cwd,
                                proposal.command,
                                gated.command,
                                proposal.reason
                            ))
                        },
                    ));
                }
            }
            let handle = match crate::bench::run::run_items(&pack, &selected, &approvals, opts) {
                Ok(h) => h,
                Err(e) => {
                    ui::err(&e);
                    return 1;
                }
            };
            let run_id = handle.run_id.clone();
            let run = match handle.wait() {
                Ok(r) => r,
                Err(e) => {
                    ui::err(&e);
                    return 1;
                }
            };
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &json!({"ok": run.status != "refused", "run": run})
                    )
                    .unwrap_or_else(|_| "{}".into())
                );
            } else {
                ui::header(&format!("Bench run {run_id} — {}", run.status));
                for it in &run.items {
                    println!(
                        "- {} [{}] {} ({}){}",
                        it.id,
                        it.class.map(|c| c.label()).unwrap_or("refused"),
                        it.title,
                        it.status,
                        if it.reasons.is_empty() {
                            String::new()
                        } else {
                            format!(" — {}", it.reasons.join("; "))
                        }
                    );
                }
                println!("Report: uh bench report {run_id}");
            }
            if run.status == "passed" { 0 } else { 1 }
        }
        "report" => {
            let Some(run_id) = positionals.get(1) else {
                ui::err("usage: uh bench report <run-id> [--json]");
                return 2;
            };
            let home = harness_home();
            match crate::bench::report::report_at(&home, run_id) {
                Ok((id, md)) => {
                    if json_out {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(
                                &json!({"ok": true, "run_id": id, "markdown": md})
                            )
                            .unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        print!("{md}");
                    }
                    0
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        "history" => {
            let home = harness_home();
            let runs = crate::bench::run::list_runs_at(&home, 20);
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &json!({"ok": true, "runs": runs, "count": runs.len()})
                    )
                    .unwrap_or_else(|_| "{}".into())
                );
            } else if runs.is_empty() {
                println!("{}", ui::dim("No bench runs yet."));
            } else {
                for r in &runs {
                    println!(
                        "- {} · {} · {} · {} item(s) · {}",
                        r.id,
                        r.pack_id,
                        r.status,
                        r.items.len(),
                        crate::util::format_duration_ms(r.duration_ms as u128)
                    );
                }
            }
            0
        }
        "stop" => {
            let home = harness_home();
            let lock = crate::bench::runs_dir_at(&home).join(".lock");
            let lock_text = fs::read_to_string(&lock).unwrap_or_default();
            let run_id = serde_json::from_str::<Value>(&lock_text)
                .ok()
                .and_then(|v| v.get("run_id").and_then(|x| x.as_str()).map(str::to_string))
                .or_else(|| {
                    crate::bench::run::list_runs_at(&home, 20)
                        .into_iter()
                        .find(|r| r.status == "running")
                        .map(|r| r.id)
                });
            let Some(run_id) = run_id else {
                ui::err("no active bench run");
                return 1;
            };
            match crate::bench::run::run_dir_at(&home, &run_id) {
                Ok(dir) => {
                    if let Err(e) = fs::write(dir.join("stop"), b"stop\n") {
                        ui::err(&format!("request stop: {e}"));
                        return 1;
                    }
                    if json_out {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(
                                &json!({"ok": true, "run_id": run_id, "status": "stopping"})
                            )
                            .unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        ui::ok(&format!("Stop requested for bench run `{run_id}`"));
                    }
                    0
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        other => {
            ui::err(&format!("unknown bench subcommand `{other}`"));
            2
        }
    }
}

fn format_seconds_ago(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

fn scout_last_run_line(paths: &HarnessPaths) -> String {
    match scout::last_run(paths) {
        Some(run) => {
            let ended = crate::mind::parse_iso_secs(&run.ended_at).unwrap_or(0);
            let now = crate::mind::parse_iso_secs(&crate::util::utc_now_iso()).unwrap_or(0);
            let ago = format_seconds_ago(now.saturating_sub(ended));
            format!(
                "last run {} · +{} candidates ({} eligible)",
                ago, run.candidates_added, run.build_eligible
            )
        }
        None => "last run never · +0 candidates (0 eligible)".to_string(),
    }
}

fn attractor_status_line(
    paths: &HarnessPaths,
    enabled: bool,
) -> (String, usize, Option<String>, f64) {
    let dir = harness_home().join("mind");
    let mut proposed = 0usize;
    let mut top: Option<(String, f64)> = None;
    if let Ok(m) = mind::Mind::load_at(&dir) {
        for n in m.all_nodes() {
            if n.kind != mind::NodeKind::Candidate {
                continue;
            }
            if n.status == mind::NodeStatus::Proposed {
                proposed += 1;
            }
            if matches!(
                n.status,
                mind::NodeStatus::Active | mind::NodeStatus::Proposed
            ) && top.as_ref().map(|t| n.pull > t.1).unwrap_or(true)
            {
                top = Some((n.title.clone(), n.pull));
            }
        }
    }
    let _ = paths;
    let line = format!(
        "attractor: {} · {} proposed · top pull {}",
        if enabled { "on" } else { "off" },
        proposed,
        top.as_ref()
            .map(|t| format!("{} ≈{:.1}", t.0, t.1))
            .unwrap_or_else(|| "(none) ≈0.0".to_string())
    );
    (
        line,
        proposed,
        top.as_ref().map(|t| t.0.clone()),
        top.as_ref().map(|t| t.1).unwrap_or(0.0),
    )
}

fn cmd_scout(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[
            ("--help", "-h"),
            ("--dry-run", ""),
            ("--explore-only", ""),
            ("--no-explore", ""),
            ("--json", ""),
            ("--print", ""),
        ],
        &[
            ("--workspace", "-C"),
            ("--gap", ""),
            ("--targets", ""),
            ("--hour", ""),
        ],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE:\n  uh scout [--dry-run] [--gap ID] [--explore-only] [--no-explore] [--targets N] [--json] [--workspace PATH]\n  uh scout status [--json] [--workspace PATH]\n  uh scout schedule --print [--hour H]\n\nResearch the mind's top Gaps into Candidates + Sheets. Live runs require mind.scout.enabled=true in trusted workspace config; --dry-run fetches/researches and logs the run without writing mind nodes or cooldowns. Network is HTTPS GET only against allowlisted hosts with bounded size/redirects/delay; no code execution, cloning, or downloads. --explore-only skips targeted gap research; --no-explore skips the ~explore_ratio exploration share; --targets N overrides max_targets; --gap filters to one Gap id/key. `schedule --print` prints a launchd plist (macOS) or crontab line (Linux) for daily `uh scout --json` at --hour (default 4) without installing anything."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let sub = p.positionals.first().map(|s| s.as_str());
    match sub {
        Some("status") => {
            let paths = HarnessPaths::new(&root);
            let snap = scout::status_snapshot(&paths);
            if p.flag("--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&snap).unwrap_or_else(|_| "{}".into())
                );
            } else {
                ui::header(&format!("Scout status — {}", root.display()));
                ui::key_value(
                    "enabled",
                    if snap["enabled"].as_bool().unwrap_or(false) {
                        "yes"
                    } else {
                        "no (live runs disabled; --dry-run still works)"
                    },
                );
                let route = &snap["model_route"];
                ui::key_value(
                    "model route",
                    &if route.is_null() {
                        "unavailable (fallback keyword mode)".to_string()
                    } else {
                        format!(
                            "{} ({})",
                            route["label"].as_str().unwrap_or("?"),
                            if route["local"].as_bool().unwrap_or(false) {
                                "local"
                            } else {
                                "hosted"
                            }
                        )
                    },
                );
                let sources: Vec<String> = snap["sources"]["enabled"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                ui::key_value(
                    "sources",
                    &format!(
                        "{} · github token {} · searxng {}",
                        sources.join(", "),
                        if snap["sources"]["github_token_present"]
                            .as_bool()
                            .unwrap_or(false)
                        {
                            "present"
                        } else {
                            "absent"
                        },
                        if snap["sources"]["searxng_configured"]
                            .as_bool()
                            .unwrap_or(false)
                        {
                            "configured"
                        } else {
                            "not configured"
                        }
                    ),
                );
                let runs = snap["runs"].as_array().cloned().unwrap_or_default();
                if runs.is_empty() {
                    ui::key_value("runs", "(none)");
                } else {
                    ui::key_value("runs", "");
                    for r in &runs {
                        println!(
                            "    - {} [{}] +{} candidate(s), {} sheet(s), {} eligible, {}s{}{}",
                            r["run_id"].as_str().unwrap_or("?"),
                            if r["dry_run"].as_bool().unwrap_or(false) {
                                "dry-run"
                            } else {
                                "live"
                            },
                            r["candidates_added"].as_u64().unwrap_or(0),
                            r["sheets_written"].as_u64().unwrap_or(0),
                            r["build_eligible"].as_u64().unwrap_or(0),
                            r["duration_ms"].as_u64().unwrap_or(0) / 1000,
                            r["budget_ended"]
                                .as_str()
                                .map(|b| format!(" · budget={b}"))
                                .unwrap_or_default(),
                            if r["fallback_mode"].as_bool().unwrap_or(false) {
                                " · fallback"
                            } else {
                                ""
                            }
                        );
                    }
                }
                let gaps = snap["next_gaps"].as_array().cloned().unwrap_or_default();
                if gaps.is_empty() {
                    ui::key_value("next gaps", "(none)");
                } else {
                    ui::key_value("next gaps", "");
                    for g in &gaps {
                        println!(
                            "    - {} [{}] effective demand {:.2} · {}{}",
                            g["title"].as_str().unwrap_or("?"),
                            g["key"].as_str().unwrap_or("-"),
                            g["effective_demand"].as_f64().unwrap_or(0.0),
                            if g["eligible"].as_bool().unwrap_or(false) {
                                "eligible"
                            } else {
                                "cooldown"
                            },
                            g["last_scouted_at"]
                                .as_str()
                                .map(|a| format!(" · last {}", a))
                                .unwrap_or_default()
                        );
                    }
                }
            }
            0
        }
        Some("schedule") => {
            let hour = match p.value("--hour") {
                Some(raw) => match raw.trim().parse::<u32>() {
                    Ok(h) if h <= 23 => h,
                    _ => {
                        ui::err(&format!("invalid --hour `{raw}` (expected 0-23)"));
                        return 2;
                    }
                },
                None => 4,
            };
            let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("uh"));
            let log = harness_home().join("mind").join("scout").join("scout.log");
            println!("{}", scout::schedule_text(&exe, hour, &log));
            0
        }
        Some(other) => {
            ui::err(&format!("unknown scout subcommand `{other}`"));
            eprintln!("Run `uh scout --help` for usage.");
            2
        }
        None => {
            let targets = match p.value("--targets") {
                Some(raw) => match raw.trim().parse::<usize>() {
                    Ok(n) => Some(n),
                    Err(_) => {
                        ui::err(&format!("invalid --targets `{raw}`"));
                        return 2;
                    }
                },
                None => None,
            };
            let opts = scout::ScoutOptions {
                root: root.clone(),
                dry_run: p.flag("--dry-run"),
                gap: p
                    .value("--gap")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
                explore_only: p.flag("--explore-only"),
                no_explore: p.flag("--no-explore"),
                targets,
            };
            match scout::run(opts) {
                Ok(report) => {
                    if p.flag("--json") {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        ui::header(&format!(
                            "Scout {} {}",
                            report.run_id,
                            if report.dry_run {
                                "(dry run — no mind writes)"
                            } else {
                                ""
                            }
                        ));
                        ui::key_value("targets researched", &report.targets_researched.to_string());
                        if report.targets_skipped_cooldown > 0 {
                            ui::key_value(
                                "skipped (cooldown)",
                                &report.targets_skipped_cooldown.to_string(),
                            );
                        }
                        ui::key_value(
                            "candidates",
                            &format!(
                                "+{} added, {} updated",
                                report.candidates_added, report.candidates_updated
                            ),
                        );
                        ui::key_value("sheets written", &report.sheets_written.to_string());
                        ui::key_value(
                            "license",
                            &format!(
                                "{} verified · {} build-eligible",
                                report.license_verified, report.build_eligible
                            ),
                        );
                        if !report.sources_exhausted.is_empty() {
                            ui::key_value(
                                "sources exhausted",
                                &report.sources_exhausted.join(", "),
                            );
                        }
                        ui::key_value(
                            "budget",
                            report.budget_ended.as_deref().unwrap_or("not exhausted"),
                        );
                        ui::key_value(
                            "mode",
                            &format!(
                                "{} · route {} · {}ms",
                                if report.fallback_mode {
                                    "fallback keyword mode"
                                } else {
                                    "model"
                                },
                                report.model_route.as_deref().unwrap_or("(fallback)"),
                                report.duration_ms
                            ),
                        );
                        ui::key_value("queries_generated", &report.queries_generated.to_string());
                        ui::key_value("hits_seen", &report.hits_seen.to_string());
                        ui::key_value(
                            "filtered_low_relevance",
                            &report.filtered_low_relevance.to_string(),
                        );
                        ui::key_value(
                            "filtered_quality_floor",
                            &report.filtered_quality_floor.to_string(),
                        );
                        ui::key_value("filtered_duplicate", &report.filtered_duplicate.to_string());
                        ui::key_value("parse_errors", &report.parse_errors.to_string());
                        ui::key_value("model_errors", &report.model_errors.to_string());
                        ui::key_value("fetches_used", &report.fetches_used.to_string());
                        ui::key_value("model_calls_used", &report.model_calls_used.to_string());
                        if let Some(reason) = scout::zero_candidate_reason(&report) {
                            println!("{reason}");
                        }
                        ui::key_value("candidates", "");
                        for c in &report.candidates {
                            println!(
                                "    - [{}] {} · {} · {} · relevance {:.2}{}{}",
                                c.source,
                                c.name,
                                c.url,
                                if c.build_eligible {
                                    "build-eligible"
                                } else if c.license_verified {
                                    "license ✓ / not eligible"
                                } else {
                                    "license-blocked"
                                },
                                c.relevance,
                                if c.has_sheet {
                                    " · sheet"
                                } else {
                                    " · no-sheet"
                                },
                                if c.explore { " · explore" } else { "" }
                            );
                        }
                    }
                    0
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
    }
}

fn cmd_tasks(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", "")],
        &[("--workspace", "-C"), ("--role", ""), ("--note", "")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh tasks [list|show <id>|add <title...>|set <id> <status>|merge <id>] [--json] [--workspace PATH]\n\nDurable project campaign/task board in .harness/tasks.jsonl. `add` supports --role; `set` supports --note. `merge <id>` is the parent review/merge gate for completed delegated worktree tasks: requires a clean parent outside .harness, merges the task branch, cleans worktree/branch on success, and aborts on conflict leaving the parent intact.\n\nStatuses: pending, in_progress, done, blocked, failed, merged."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let paths = HarnessPaths::new(&root);
    let sub = p.positionals.first().map(|s| s.as_str()).unwrap_or("list");
    match sub {
        "list" | "ls" => {
            let tasks = tasks::load_tasks(&paths);
            if p.flag("--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"tasks": tasks}))
                        .unwrap_or_else(|_| "{}".into())
                );
            } else if tasks.is_empty() {
                println!("No tasks yet. Add one with `uh tasks add \"...\" [--role edit]`.");
            } else {
                ui::header("Task board");
                for t in tasks {
                    println!(
                        "- {} [{}] {}{}{}",
                        t.id,
                        t.status,
                        t.title,
                        if t.role.is_empty() {
                            String::new()
                        } else {
                            format!(" · role={}", t.role)
                        },
                        if t.note.is_empty() {
                            String::new()
                        } else {
                            format!("\n    note: {}", t.note)
                        }
                    );
                    if !t.worktree.is_empty() {
                        println!(
                            "    worktree: {} (branch {}) session {}",
                            t.worktree, t.branch, t.session
                        );
                    }
                }
            }
            0
        }
        "add" => {
            let title = if p.positionals.len() > 1 {
                p.positionals[1..].join(" ")
            } else {
                String::new()
            };
            if title.trim().is_empty() {
                ui::err("usage: uh tasks add <title...> [--role ROLE]");
                return 2;
            }
            match tasks::add_task(&paths, &title, p.value("--role").unwrap_or(""), "") {
                Ok(t) => {
                    if p.flag("--json") {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&t).unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        println!("Added task {}: {}", t.id, t.title);
                    }
                    0
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        "show" => {
            let Some(id) = p.positionals.get(1) else {
                ui::err("usage: uh tasks show <id>");
                return 2;
            };
            match tasks::find_task(&paths, id) {
                Some(t) => {
                    if p.flag("--json") {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&t).unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&t).unwrap_or_else(|_| "{}".into())
                        );
                    }
                    0
                }
                None => {
                    ui::err(&format!("task not found: {id}"));
                    1
                }
            }
        }
        "set" => {
            let Some(id) = p.positionals.get(1) else {
                ui::err(
                    "usage: uh tasks set <id> <pending|in_progress|done|blocked|failed> [--note TEXT]",
                );
                return 2;
            };
            let Some(status) = p.positionals.get(2) else {
                ui::err(
                    "usage: uh tasks set <id> <pending|in_progress|done|blocked|failed> [--note TEXT]",
                );
                return 2;
            };
            match tasks::update_task(
                &paths,
                id,
                Some(status),
                p.value("--role"),
                p.value("--note"),
                None,
                None,
                None,
                None,
            ) {
                Ok(t) => {
                    if p.flag("--json") {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&t).unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        println!("Task {} [{}]: {}", t.id, t.status, t.title);
                    }
                    0
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        "merge" => {
            let Some(id) = p.positionals.get(1) else {
                ui::err("usage: uh tasks merge <id>");
                return 2;
            };
            match tasks::merge_task(&paths.root, &paths, id) {
                Ok(out) => {
                    if p.flag("--json") {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        ui::ok(&format!(
                            "Merged task {} (branch {}) into the parent workspace; worktree cleanup {}.",
                            out.task.id,
                            out.merged_branch,
                            if out.cleaned_worktree {
                                "ok"
                            } else {
                                "needs manual cleanup"
                            }
                        ));
                    }
                    0
                }
                Err(e) => {
                    if p.flag("--json") {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({"ok": false, "error": e}))
                                .unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        ui::err(&e);
                    }
                    1
                }
            }
        }
        other => {
            ui::err(&format!(
                "unknown tasks subcommand `{other}` (use list, show, add, set, merge)"
            ));
            2
        }
    }
}

fn cmd_skill(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", ""), ("--yes", "-y")],
        &[
            ("--workspace", "-C"),
            ("--description", ""),
            ("--when", ""),
            ("--step", ""),
            ("--never", ""),
            ("--proof", ""),
            ("--body", ""),
        ],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh skill list | show <name> [--json] | add <name> --description TEXT --when TEXT --step TEXT [--step TEXT ...] [--never TEXT] [--proof TEXT] [--body TEXT] [--json] | remove <name> [--yes] [--json] [--workspace PATH]\n\nSkills are procedural instructions: built-ins (plan, debug, verify, redteam, review, refactor, ship, onboard) plus project skills in .harness/skills/*.md. `add` writes structured when/steps/never/proof metadata (project cap 100, secrets refused, overlapping descriptions warned); `remove` deletes only project skills."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let (paths, _) = match ensure_harness(&root) {
        Ok(v) => v,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let sub = p.positionals.first().map(|s| s.as_str()).unwrap_or("list");
    match sub {
        "list" | "ls" => {
            let skills = skills::list_skills(&paths);
            if p.flag("--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"count": skills.len(), "skills": skills}))
                        .unwrap_or_else(|_| "{}".into())
                );
            } else {
                println!("{}", skills::render_index(&skills));
            }
            0
        }
        "show" => {
            let Some(name) = p.positionals.get(1) else {
                ui::err("usage: uh skill show <name>");
                return 2;
            };
            match skills::load_skill(&paths, name) {
                Some(s) => {
                    if p.flag("--json") {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&s).unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        println!("{}", skills::render_skill(&s));
                    }
                    0
                }
                None => {
                    ui::err(&format!("unknown skill `{name}`; run `uh skill list`"));
                    1
                }
            }
        }
        "add" => {
            let Some(name) = p.positionals.get(1) else {
                ui::err(
                    "usage: uh skill add <name> --description TEXT --when TEXT --step TEXT [--step TEXT ...] [--never TEXT] [--proof TEXT] [--body TEXT]",
                );
                return 2;
            };
            let steps: Vec<String> = p
                .values("--step")
                .into_iter()
                .flat_map(|s| s.lines().map(str::to_string).collect::<Vec<_>>())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let input = skills::SaveSkillInput {
                name: name.to_string(),
                description: p.value("--description").unwrap_or("").to_string(),
                when: p.value("--when").unwrap_or("").to_string(),
                steps,
                never: p.value("--never").unwrap_or("").to_string(),
                proof: p.value("--proof").unwrap_or("").to_string(),
                body: p.value("--body").unwrap_or("").to_string(),
            };
            match skills::save_skill(&paths, &input) {
                Ok(out) => {
                    if p.flag("--json") {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        ui::ok(&format!(
                            "{} skill `{}` → {}",
                            if out.overwritten { "Updated" } else { "Saved" },
                            out.skill.name,
                            out.path
                        ));
                        ui::info(&format!(
                            "when: {} · steps: {} · proof: {}",
                            out.skill.when,
                            out.skill.steps.len(),
                            if out.skill.proof.is_empty() {
                                "(none)"
                            } else {
                                out.skill.proof.as_str()
                            }
                        ));
                        if !out.overlapping.is_empty() {
                            ui::warn(&format!(
                                "overlaps with {} — consider merging or removing one",
                                out.overlapping.join(", ")
                            ));
                        }
                    }
                    0
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        "remove" | "rm" => {
            let Some(name) = p.positionals.get(1) else {
                ui::err("usage: uh skill remove <name> [--yes]");
                return 2;
            };
            if !p.flag("--yes") && !ui::confirm(&format!("Remove project skill `{name}`?")) {
                ui::err("not removed");
                return 1;
            }
            match skills::remove_skill(&paths, name) {
                Ok(removed) => {
                    if p.flag("--json") {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({"removed": removed}))
                                .unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        ui::ok(&format!("Removed project skill `{}`", removed.name));
                    }
                    0
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        other => {
            ui::err(&format!(
                "unknown skill subcommand `{other}` (use list, show, add, or remove)"
            ));
            2
        }
    }
}

fn cmd_hooks(args: &[String]) -> i32 {
    let p = match parse_args(args, &[("--help", "-h")], &[("--workspace", "-C")]) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh hooks list | test <event> [--workspace PATH]\n\n\
Hooks are configured in .harness/hooks.json as {{\"hooks\":[{{\"event\":\"post_edit\",\"command\":\"...\",\"enabled\":true,\"timeout_secs\":30}}]}}.\n\
Events: {}.\n\
Commands run via `sh -c` with event JSON on stdin and HARNESS_EVENT / HARNESS_WORKSPACE env vars. Project hooks are skipped until the workspace is trusted with `uh trust`; `hooks test` runs explicitly for debugging.",
            hooks::ALL_EVENTS.join(", ")
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let (paths, _) = match ensure_harness(&root) {
        Ok(v) => v,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let sub = p.positionals.first().map(|s| s.as_str()).unwrap_or("list");
    match sub {
        "list" | "ls" => match hooks::load_hooks(&paths) {
            Ok(file) => {
                if file.hooks.is_empty() {
                    println!(
                        "No hooks configured. Add entries to .harness/hooks.json. Events: {}",
                        hooks::ALL_EVENTS.join(", ")
                    );
                } else {
                    let trusted = config::is_trusted(&paths.root);
                    if !trusted {
                        ui::warn(
                            "Workspace is not trusted: these hooks are skipped during runs until `uh trust`.",
                        );
                    }
                    for h in file.hooks {
                        println!(
                            "- {} `{}` [{} , timeout {}s]",
                            if h.enabled { "enabled" } else { "disabled" },
                            h.event,
                            h.command,
                            h.timeout_secs
                        );
                    }
                }
                0
            }
            Err(e) => {
                ui::err(&e);
                1
            }
        },
        "test" => {
            let Some(event) = p.positionals.get(1) else {
                ui::err("usage: uh hooks test <event>");
                return 2;
            };
            if !hooks::ALL_EVENTS.contains(&event.as_str()) {
                ui::err(&format!(
                    "unknown hook event `{event}`. Events: {}",
                    hooks::ALL_EVENTS.join(", ")
                ));
                return 2;
            }
            let trusted = config::is_trusted(&paths.root);
            let (effective_cfg, _) = paths.load_config().effective_for_trust(trusted);
            let sandbox =
                match ResolvedSandbox::resolve(&effective_cfg.sandbox, None, None, &paths.root) {
                    Ok(s) => s,
                    Err(e) => {
                        ui::err(&e);
                        return 1;
                    }
                };
            let out = hooks::run_event_in(&paths, event, &json!({"manual": true}), true, &sandbox);
            if let Some(err) = out.error {
                ui::err(&err);
                return 1;
            }
            if out.results.is_empty() {
                println!("No hooks registered for event `{event}`.");
            } else {
                if !trusted {
                    ui::warn(
                        "This test ran explicitly even though the workspace is untrusted; normal harness runs skip hooks until `uh trust`.",
                    );
                }
                for r in &out.results {
                    println!(
                        "{} {}",
                        ui::badge(r.ok, if r.ok { "pass" } else { "fail" }),
                        r.command
                    );
                    if !r.stdout.trim().is_empty() {
                        println!("  stdout: {}", r.stdout.trim());
                    }
                    if !r.stderr.trim().is_empty() {
                        println!("  stderr: {}", r.stderr.trim());
                    }
                }
                if out.blocked() {
                    return 1;
                }
            }
            0
        }
        other => {
            ui::err(&format!(
                "unknown hooks subcommand `{other}` (use list or test)"
            ));
            2
        }
    }
}

fn cmd_profile(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", "")],
        &[("--workspace", "-C")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh profile [plan|developer|locked] [--json] [--workspace PATH]\n\nShow or set the per-workspace autonomy profile (stored per-user in ~/.ultimate-harness/trust.json, never in the repo):\n  plan       read-only/plan: inspect, search, memory search; denies writes/commands/builds\n  developer  trusted one-boundary default: project config/hooks/plays/tools/roles + auto-approved workspace edits/builds/tests/custom tools inside the sandbox (trusted builds may use network; run_command network still denied)\n  locked     untrusted: project config ignored, hooks skipped, ask before mutating tools\nProfiles can be overridden per run with --read-only/--yes."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    if let Some(arg) = p.positionals.first() {
        let profile = match AutonomyProfile::parse(arg) {
            Ok(pr) => pr,
            Err(e) => {
                ui::err(&e);
                return 2;
            }
        };
        if let Err(e) = config::set_workspace_profile(&root, profile) {
            ui::err(&e);
            return 1;
        }
        if !p.flag("--json") {
            ui::ok(&format!(
                "Workspace {} → profile={} (trusted={})",
                root.display(),
                profile.label(),
                profile != AutonomyProfile::Locked
            ));
        }
    }
    let profile = config::workspace_profile(&root);
    let trusted = config::is_trusted(&root);
    let cfg = HarnessPaths::new(&root).load_config();
    let (effective_cfg, _) = cfg.effective_for_trust(trusted);
    let approval = effective_mode(&effective_cfg, trusted, profile, false, false);
    let sandbox_backend = ResolvedSandbox::resolve(&effective_cfg.sandbox, None, None, &root)
        .map(|s| s.backend)
        .unwrap_or(SandboxMode::None);
    let (effective_approval, _) =
        tools::guard_unsandboxed_auto(approval, effective_cfg.sandbox.mode, sandbox_backend, false);
    let auto_edits = effective_approval == ApprovalMode::Auto;
    let auto_edits_reason = if approval == ApprovalMode::Auto && !auto_edits {
        Some("no sandbox")
    } else {
        None
    };
    if p.flag("--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "workspace": root,
                "profile": profile.label(),
                "trusted": trusted,
                "effective_approval": effective_approval.label(),
                "auto_edits": auto_edits,
                "auto_edits_reason": auto_edits_reason,
                "capabilities": {
                    "project_config": trusted,
                    "hooks": trusted,
                    "custom_plays": trusted,
                    "custom_tools": trusted,
                    "role_routing": trusted,
                    "workspace_edits": effective_approval != ApprovalMode::ReadOnly,
                    "build_test_lint": effective_approval != ApprovalMode::ReadOnly,
                    "trusted_build_network": trusted && effective_cfg.sandbox.build_network,
                    "run_command_network": effective_cfg.sandbox.network
                }
            }))
            .unwrap_or_else(|_| "{}".into())
        );
    } else {
        ui::header(&format!("Profile — {}", root.display()));
        ui::key_value("profile", profile.label());
        ui::key_value("trusted", if trusted { "yes" } else { "no" });
        ui::key_value(
            "effective",
            &format!(
                "approval={} · auto-edits={}",
                effective_approval.label(),
                if auto_edits {
                    "on".to_string()
                } else if approval == ApprovalMode::Auto {
                    "off (no sandbox)".to_string()
                } else {
                    "off".to_string()
                }
            ),
        );
        ui::key_value(
            "unlocked",
            &format!(
                "config={} hooks={} plays={} custom-tools={} roles={}",
                trusted, trusted, trusted, trusted, trusted
            ),
        );
        ui::key_value(
            "sandbox",
            &format!(
                "trusted build/test network={} · run_command network={}",
                trusted && effective_cfg.sandbox.build_network,
                effective_cfg.sandbox.network
            ),
        );
    }
    0
}

fn cmd_trust(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--revoke", ""), ("--list", "")],
        &[("--workspace", "-C")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh trust [--revoke] [--list] [--workspace PATH]\n\nOne consent boundary: `uh trust` stores the workspace per-user in ~/.ultimate-harness/trust.json and sets profile=developer. That unlocks trusted project config (provider/model/roles/loop/sandbox), hooks, plays, custom tools, and auto-approved workspace edits/builds/tests/custom tools inside the sandbox (trusted builds may fetch dependencies via sandbox.build_network). It never bypasses --read-only/plan mode, destructive-command blocks, workspace escape checks, or run_command network policy. Use `uh profile plan|developer|locked` to switch; `uh trust --revoke` locks."
        );
        return 0;
    }
    if p.flag("--list") {
        let list = config::list_trusted();
        if list.is_empty() {
            println!("No trusted workspaces.");
        } else {
            for path in list {
                println!("{path}");
            }
        }
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let revoke = p.flag("--revoke");
    match config::set_trusted(&root, !revoke) {
        Ok(_) => {
            if revoke {
                ui::ok(&format!(
                    "Locked {} (trust revoked, profile=locked). Project config, hooks, plays, tools, roles, and auto edits are disabled.",
                    root.display()
                ));
            } else {
                ui::ok(&format!(
                    "Trusted {} — profile=developer: project config/hooks/plays/tools/roles enabled; workspace edits, builds, tests, and project custom tools auto-approved inside the sandbox. Use `uh profile plan` for read-only or `uh profile locked` to undo.",
                    root.display()
                ));
            }
            0
        }
        Err(e) => {
            ui::err(&e);
            1
        }
    }
}

// ---------------------------------------------------------------------------
// mcp / status / doctor / update / trace
// ---------------------------------------------------------------------------

fn cmd_mcp(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[
            ("--help", "-h"),
            ("--allow-write", ""),
            ("--allow-exec", ""),
            ("--print-config", ""),
        ],
        &[("--workspace", "-C"), ("--sandbox", "")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh mcp [--workspace PATH] [--allow-write] [--allow-exec] [--sandbox MODE] [--print-config]\n\nServe Ultimate Harness tools over MCP stdio (newline-delimited JSON-RPC 2.0). Default is read-only tools (project_map, list_files, read_file, search_files, git_status, git_diff, recall, load_skill, mind_query). --allow-write adds write_file, edit_file, remember, report_gap. --allow-exec adds run_command, run_build, run_test, run_lint and fails closed when auto resolves to no sandbox; pass --sandbox none to opt out explicitly. Use --print-config to emit a .mcp.json snippet (includes --sandbox when given). stdout is reserved for protocol messages; logs never go there."
        );
        return 0;
    }
    let sandbox_mode = match p.value("--sandbox") {
        Some(raw) => match SandboxMode::parse(raw) {
            Ok(m) => Some(m),
            Err(e) => {
                ui::err(&e);
                return 2;
            }
        },
        None => None,
    };
    if p.flag("--print-config") {
        println!("{}", mcp::mcp_config_json(sandbox_mode.map(|m| m.label())));
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    mcp::run_stdio(
        &root,
        p.flag("--allow-write"),
        p.flag("--allow-exec"),
        sandbox_mode,
    )
}

fn resolve_target_for(
    cfg: &Config,
    provider_override: Option<&str>,
    model_override: Option<&str>,
    base_url_override: Option<&str>,
    selection: &UserSelection,
) -> Result<provider::ResolvedTarget, String> {
    let get = |key: &str| crate::credentials::env_or_stored(key);
    provider::resolve_target(
        &TargetRequest {
            provider_override,
            model_override,
            base_url_override,
            config: cfg,
            selection,
        },
        &get,
    )
}

fn cmd_ladder(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", "")],
        &[("--workspace", "-C")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh ladder [--json] [--workspace PATH]\n       uh ladder promote <play>\n       uh ladder reset <play>\n\nThe trust ladder tracks consecutive clean runs per play in .harness/state/trust_ladder.json (watch → correct → save → let go). After 3 clean runs a play is flagged as ready in `uh audit`; `promote` marks it accepted (let go), `reset` clears tracking. Failures reset the streak. Nothing schedules automatically."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let paths = HarnessPaths::new(&root);
    let sub = p.positionals.first().map(|s| s.as_str()).unwrap_or("list");
    match sub {
        "list" | "ls" | "status" => {
            let state = crate::trust_ladder::load(&paths);
            if p.flag("--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&state).unwrap_or_else(|_| "{}".into())
                );
            } else {
                println!("{}", crate::trust_ladder::render(&state));
            }
            0
        }
        "promote" => {
            let Some(name) = p.positionals.get(1) else {
                ui::err("usage: uh ladder promote <play>");
                return 2;
            };
            match crate::trust_ladder::promote(&paths, name) {
                Ok(rec) => {
                    if p.flag("--json") {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&rec).unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        ui::ok(&format!(
                            "Play `{name}` marked let-go — remember to actually schedule or run it via your chosen mechanism."
                        ));
                    }
                    0
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        "reset" => {
            let Some(name) = p.positionals.get(1) else {
                ui::err("usage: uh ladder reset <play>");
                return 2;
            };
            match crate::trust_ladder::reset(&paths, name) {
                Ok(removed) => {
                    if p.flag("--json") {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(
                                &json!({"play": name, "removed": removed})
                            )
                            .unwrap_or_else(|_| "{}".into())
                        );
                    } else if removed {
                        ui::ok(&format!("Cleared trust-ladder tracking for `{name}`"));
                    } else {
                        ui::info(&format!("No tracked ladder entry for `{name}`"));
                    }
                    0
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        other => {
            ui::err(&format!(
                "unknown ladder subcommand `{other}` (use list, promote, or reset)"
            ));
            2
        }
    }
}

fn cmd_audit(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", "")],
        &[("--workspace", "-C")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh audit [--json] [--workspace PATH]\n\nRead-only Monday report from local harness artifacts: repeated corrections (Broke), recorded fixes (Fixed), noisy schedules / learned-skill bloat (Noisy), overlapping skills (Merge), and decisions for you (Ask). Also summarizes sessions and tokens from the last 7 days. Suggestions only — never changes files or schedules."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let paths = HarnessPaths::new(&root);
    let report = audit::run_audit(&paths);
    if p.flag("--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
        );
    } else {
        println!("{}", audit::render_report(&report));
    }
    0
}

fn cmd_status(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", "")],
        &[("--workspace", "-C")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh status [--json] [--workspace PATH]\n\nShow harness version, configuration, provider/model/endpoint provenance, sandbox policy, trust and approval mode, latest session, memory/skills counts, hooks, and detected stack."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let paths = HarnessPaths::new(&root);
    let initialized = paths.is_initialized();
    let trusted = config::is_trusted(&paths.root);
    let (cfg, cfg_warnings) = paths.load_config().effective_for_trust(trusted);
    let info = detect::load_project_state(&paths).or_else(|| detect::scan_project(&root).ok());
    let profile = config::workspace_profile(&paths.root);
    let approval = effective_mode(&cfg, trusted, profile, false, false);
    let selection = provider::load_selection();
    let target = resolve_target_for(&cfg, None, None, None, &selection);
    let model_setting = target
        .as_ref()
        .ok()
        .and_then(|t| t.explicit_model.clone())
        .unwrap_or_default();
    let base_url = target
        .as_ref()
        .map(|t| t.base_url.clone())
        .unwrap_or_else(|_| agent::normalize_base_url(&cfg.base_url));
    let provider_id = target
        .as_ref()
        .map(|t| t.provider_id.clone())
        .unwrap_or_else(|_| "?".into());
    let provider_name = target
        .as_ref()
        .map(|t| t.provider_name.clone())
        .unwrap_or_else(|_| "?".into());
    let provider_source = target
        .as_ref()
        .map(|t| t.provider_source.clone())
        .unwrap_or_default();
    let base_url_source = target
        .as_ref()
        .map(|t| t.base_url_source.clone())
        .unwrap_or_default();
    let model_source = target
        .as_ref()
        .map(|t| t.model_source.clone())
        .unwrap_or_default();
    let context_tokens = target
        .as_ref()
        .map(|t| {
            if cfg.context_tokens > 0 {
                cfg.context_tokens
            } else {
                t.context_tokens
            }
        })
        .unwrap_or(0);
    let sandbox_resolved = ResolvedSandbox::resolve(&cfg.sandbox, None, None, &root);
    let sandbox_backend = sandbox_resolved
        .as_ref()
        .map(|s| s.backend)
        .unwrap_or(SandboxMode::None);
    let sandbox_label = sandbox_resolved
        .map(|s| s.label())
        .unwrap_or_else(|e| format!("error: {e}"));
    let (effective_approval, _) =
        tools::guard_unsandboxed_auto(approval, cfg.sandbox.mode, sandbox_backend, false);
    let auto_edits = effective_approval == ApprovalMode::Auto;
    let auto_edits_reason = if approval == ApprovalMode::Auto && !auto_edits {
        Some("no sandbox")
    } else {
        None
    };
    let sessions = memory::list_sessions(&paths);
    let latest = sessions.first().map(|s| s.id.clone());
    let facts = memory::load_facts(&paths).len();
    let skill_count = skills::list_skills(&paths).len();
    let custom_plays = plays::load_custom_plays(&paths)
        .map(|p| p.len())
        .unwrap_or(0);
    let hook_count = hooks::load_hooks(&paths)
        .map(|h| h.hooks.len())
        .unwrap_or(0);
    let primary = info.as_ref().and_then(|i| i.primary()).map(|s| {
        json!({
            "kind": s.kind, "name": s.name, "manifest": s.manifest,
            "build": s.build, "test": s.test, "lint": s.lint,
        })
    });
    let mind_info = mind_stats_info(&cfg);
    let scout_line = scout_last_run_line(&paths);
    let scout_run = scout::last_run(&paths);
    let (attractor_line, attractor_proposed, attractor_top, attractor_top_pull) =
        attractor_status_line(&paths, cfg.mind.attractor.enabled);
    if p.flag("--json") {
        let v = json!({
            "version": VERSION,
            "workspace": root,
            "initialized": initialized,
            "config": paths.config,
            "rules": paths.rules,
            "trusted": trusted,
            "profile": profile.label(),
            "approval_mode": effective_approval.label(),
            "auto_edits": auto_edits,
            "auto_edits_reason": auto_edits_reason,
            "provider": provider_id,
            "provider_name": provider_name,
            "provider_source": provider_source,
            "model": if model_setting.is_empty() { Value::Null } else { Value::String(model_setting) },
            "model_source": model_source,
            "base_url": base_url,
            "base_url_source": base_url_source,
            "context_tokens": context_tokens,
            "sandbox": sandbox_label,
            "stream": cfg.stream,
            "max_retries": cfg.max_retries,
            "config_warnings": cfg_warnings,
            "primary_stack": primary,
            "facts": facts,
            "skills": skill_count,
            "custom_plays": custom_plays,
            "hooks": hook_count,
            "sessions": sessions.len(),
            "latest_session": latest,
            "project_state_at": info.as_ref().map(|i| i.generated_at.clone()),
            "mind": mind_info,
            "scout": {
                "summary": scout_line,
                "last_run": scout_run,
            },
            "attractor": {
                "summary": attractor_line,
                "enabled": cfg.mind.attractor.enabled,
                "proposed": attractor_proposed,
                "top_candidate": attractor_top,
                "top_pull": attractor_top_pull,
            },
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".into())
        );
        return 0;
    }
    ui::header(&format!("Ultimate Harness v{VERSION} — status"));
    for warning in &cfg_warnings {
        ui::warn(warning);
    }
    ui::key_value("workspace", &root.display().to_string());
    ui::key_value(
        "initialized",
        if initialized {
            "yes"
        } else {
            "no (auto-inits on launch/build/understand)"
        },
    );
    ui::key_value("config", &rel_display(&root, &paths.config));
    ui::key_value("rules", &rel_display(&root, &paths.rules));
    ui::key_value(
        "trust",
        if trusted {
            "trusted (hooks enabled)"
        } else {
            "untrusted (hooks skipped; run `uh trust`)"
        },
    );
    ui::key_value(
        "profile",
        &format!("{} (trusted={})", profile.label(), trusted),
    );
    ui::key_value(
        "approval",
        &format!(
            "{} (effective default; auto-edits={})",
            effective_approval.label(),
            if auto_edits {
                "on".to_string()
            } else if approval == ApprovalMode::Auto {
                "off (no sandbox)".to_string()
            } else {
                "off".to_string()
            }
        ),
    );
    if let Ok(t) = target.as_ref() {
        ui::key_value(
            "provider",
            &format!(
                "{} ({}) · {} [{}]",
                t.provider_name,
                t.provider_id,
                t.provider_source,
                t.api.label()
            ),
        );
    } else if let Err(e) = &target {
        ui::warn(e);
    }
    ui::key_value(
        "model",
        &if model_setting.is_empty() {
            "(auto-detect at launch)".to_string()
        } else {
            format!("{model_setting} ({model_source})")
        },
    );
    ui::key_value("endpoint", &format!("{base_url} ({base_url_source})"));
    ui::key_value(
        "context",
        &format!(
            "{context_tokens} tokens window · stream={} · retries={}",
            cfg.stream, cfg.max_retries
        ),
    );
    ui::key_value("sandbox", &sandbox_label);
    if let Some(s) = primary.as_ref() {
        ui::key_value(
            "stack",
            &format!(
                "{} ({}); build={} test={} lint={}",
                s["kind"].as_str().unwrap_or("?"),
                s["manifest"].as_str().unwrap_or("?"),
                s["build"].as_str().unwrap_or("none"),
                s["test"].as_str().unwrap_or("none"),
                s["lint"].as_str().unwrap_or("none")
            ),
        );
    }
    ui::key_value(
        "memory",
        &format!(
            "{facts} fact(s) · {skill_count} skill(s) · {hook_count} hook(s) · {custom_plays} custom play(s)"
        ),
    );
    ui::key_value("mind", &mind_info_line(&mind_info));
    println!("scout: {scout_line}");
    println!("{attractor_line}");
    ui::key_value(
        "sessions",
        &format!(
            "{} total{}",
            sessions.len(),
            latest
                .as_ref()
                .map(|s| format!(" · latest {s}"))
                .unwrap_or_default()
        ),
    );
    if let Some(at) = info.as_ref().map(|i| i.generated_at.clone()) {
        ui::key_value(
            "project map",
            &format!("generated {at} (refresh with `uh understand`)"),
        );
    }
    0
}

fn cmd_providers(args: &[String]) -> i32 {
    let p = match parse_args(args, &[("--help", "-h"), ("--json", "")], &[]) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh providers [--json]\n\nList built-in model provider profiles (id, API adapter, default base URL, context window, API key env var, local/hosted). Select one with `uh model [name] --provider ID` or `--provider` / HARNESS_PROVIDER."
        );
        return 0;
    }
    let selection = provider::load_selection();
    let profiles: Vec<serde_json::Value> = provider::builtin_profiles()
        .into_iter()
        .map(|pr| {
            let key_source = if pr.env_key.is_empty() {
                "none"
            } else {
                crate::credentials::source(pr.env_key)
            };
            let key_set = key_source != "none";
            json!({
                "id": pr.id,
                "name": pr.name,
                "api": pr.api.label(),
                "base_url": pr.base_url,
                "env_key": pr.env_key,
                "env_key_set": key_set,
                "key_source": key_source,
                "local": pr.local,
                "context_tokens": pr.context_tokens,
                "default_model": pr.default_model,
                "note": pr.note,
            })
        })
        .collect();
    if p.flag("--json") {
        let v = json!({
            "providers": profiles,
            "api_adapters": ["openai_compatible", "anthropic"],
            "selection": selection,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".into())
        );
        return 0;
    }
    ui::header(&format!("Ultimate Harness v{VERSION} — provider profiles"));
    println!(
        "  {:<11} {:<9} {:<28} {:<10} {:<18} KEY",
        "ID", "API", "BASE URL", "CONTEXT", "ENV KEY"
    );
    for pr in provider::builtin_profiles() {
        let key_mark = if pr.env_key.is_empty() {
            "-".to_string()
        } else {
            match crate::credentials::source(pr.env_key) {
                "env" => format!("{} (env)", pr.env_key),
                "stored" => format!("{} (stored)", pr.env_key),
                _ => format!("{} (unset)", pr.env_key),
            }
        };
        println!(
            "  {:<11} {:<9} {:<28} {:<10} {:<18} {}",
            pr.id,
            if pr.api == ApiKind::Anthropic {
                "anthropic"
            } else {
                "openai"
            },
            pr.base_url,
            format!("{}k", pr.context_tokens / 1000),
            if pr.env_key.is_empty() {
                "-"
            } else {
                pr.env_key
            },
            key_mark
        );
    }
    if !selection.provider.is_empty()
        || !selection.model.is_empty()
        || !selection.base_url.is_empty()
    {
        ui::key_value(
            "selection",
            &format!(
                "{} · model={} · base_url={}",
                if selection.provider.is_empty() {
                    "(inferred)"
                } else {
                    &selection.provider
                },
                if selection.model.is_empty() {
                    "(auto)"
                } else {
                    &selection.model
                },
                if selection.base_url.is_empty() {
                    "(profile)"
                } else {
                    &selection.base_url
                }
            ),
        );
    } else {
        ui::key_value("selection", "(none — using env/config/default)");
    }
    ui::info(
        "Select with: uh model <name> --provider <id>   (saved in ~/.ultimate-harness/model.json)",
    );
    0
}

fn read_secret_line(prompt: &str) -> Result<String, String> {
    use std::io::{IsTerminal, Read, Write};
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        eprint!("{prompt}");
        let _ = std::io::stderr().flush();
        let _ = Command::new("stty").arg("-echo").status();
        let mut line = String::new();
        let res = stdin.read_line(&mut line);
        let _ = Command::new("stty").arg("echo").status();
        eprintln!();
        res.map_err(|e| format!("read API key: {e}"))?;
        let out = line.trim().to_string();
        if out.is_empty() {
            return Err("no API key entered".to_string());
        }
        Ok(out)
    } else {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("read API key from stdin: {e}"))?;
        let out = buf.trim().to_string();
        if out.is_empty() {
            return Err("no API key provided on stdin".to_string());
        }
        Ok(out)
    }
}

fn cmd_models(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", "")],
        &[
            ("--provider", ""),
            ("--base-url", ""),
            ("--workspace", "-C"),
        ],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh models [--provider ID] [--base-url URL] [--json] [--workspace PATH]\n\nTest the provider connection and list available models (uses env vars or the per-user secret store from `uh keys set <provider>`). Works for hosted providers (grok/xai, claude/anthropic, chatgpt/openai, gemini, ...) and local Ollama/LM Studio/llama.cpp when running. Select one with `uh model <model> --provider <id>`, or configure a director/worker hierarchy with `uh hierarchy set`."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let paths = HarnessPaths::new(&root);
    let selection = provider::load_selection();
    let (provider_id, provider_name, api, base_url, key, key_source, local) = if let Some(
        raw_provider,
    ) =
        p.value("--provider")
    {
        let canon = provider::canonical_provider_id(raw_provider);
        let profile = if canon == "custom" {
            provider::custom_profile()
        } else {
            match provider::provider_by_id(&canon) {
                Some(pr) => pr,
                None => {
                    ui::err(&format!(
                        "unknown provider `{raw_provider}`. Run `uh providers` to list built-in ids."
                    ));
                    return 2;
                }
            }
        };
        let sel_url = selection.base_url.trim().trim_end_matches('/').to_string();
        let base_url = p
            .value("--base-url")
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                if provider::canonical_provider_id(&selection.provider)
                    == profile.id.to_ascii_lowercase()
                    && !sel_url.is_empty()
                {
                    Some(sel_url)
                } else {
                    None
                }
            })
            .unwrap_or_else(|| profile.base_url.trim_end_matches('/').to_string());
        if base_url.is_empty() {
            ui::err("custom provider requires --base-url URL");
            return 2;
        }
        let key = if profile.env_key.is_empty() {
            crate::credentials::env_or_stored("HARNESS_API_KEY")
        } else {
            crate::credentials::env_or_stored(profile.env_key)
                .or_else(|| crate::credentials::env_or_stored("HARNESS_API_KEY"))
        };
        let key_source = if profile.env_key.is_empty() {
            if key.is_some() {
                crate::credentials::source("HARNESS_API_KEY").to_string()
            } else {
                "none".to_string()
            }
        } else {
            crate::credentials::source(profile.env_key).to_string()
        };
        if !profile.local && !profile.env_key.is_empty() && key.is_none() {
            ui::err(&format!(
                "Provider `{}` requires an API key. Run `uh keys set {}` (or set {} in the environment).",
                profile.id, profile.id, profile.env_key
            ));
            return 1;
        }
        (
            profile.id.to_string(),
            profile.name.to_string(),
            profile.api,
            base_url,
            key,
            key_source,
            profile.local,
        )
    } else {
        let trusted = config::is_trusted(&paths.root);
        let (cfg, _) = paths.load_config().effective_for_trust(trusted);
        let target = match resolve_target_for(&cfg, None, None, p.value("--base-url"), &selection) {
            Ok(t) => t,
            Err(e) => {
                ui::err(&e);
                return 1;
            }
        };
        let get = |key: &str| crate::credentials::env_or_stored(key);
        let key = match provider::resolve_api_key_for_target(None, &target, &get) {
            Ok(k) => k,
            Err(e) => {
                ui::err(&e);
                return 1;
            }
        };
        let key_source = if target.env_key.is_empty() {
            "none".to_string()
        } else {
            crate::credentials::source(&target.env_key).to_string()
        };
        (
            target.provider_id.clone(),
            target.provider_name.clone(),
            target.api,
            target.base_url.clone(),
            key,
            key_source,
            target.local,
        )
    };
    match provider::list_models(api, &base_url, key.as_deref(), 6) {
        Ok(models) => {
            if p.flag("--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "connected": true,
                        "provider": provider_id,
                        "name": provider_name,
                        "api": api.label(),
                        "base_url": base_url,
                        "local": local,
                        "key_source": key_source,
                        "models": models,
                        "count": models.len(),
                    }))
                    .unwrap_or_else(|_| "{}".into())
                );
            } else {
                ui::header(&format!(
                    "{} — connected · {} model(s)",
                    provider_name,
                    models.len()
                ));
                ui::key_value("provider", &provider_id);
                ui::key_value("endpoint", &base_url);
                ui::key_value("key", &key_source);
                for m in &models {
                    println!("  {m}");
                }
                ui::info(&format!(
                    "Select one: uh model <model> --provider {provider_id}"
                ));
            }
            0
        }
        Err(e) => {
            ui::err(&format!(
                "Could not list models for {provider_name} at {base_url}: {e}"
            ));
            1
        }
    }
}

const SITE_HELP: &str = "USAGE: uh site <action> ...\n\nConnect UH to hosted MCP servers (Suno, GitHub, Notion, Replit, Figma, Meta Ads, TikTok, or any MCP URL). Sign in once with OAuth; tokens are kept in the macOS Keychain (or the 0600 secrets file) and refreshed automatically. Every tool the site offers becomes callable by UH agents and Constructor workers, and by your own scripts through `uh site call`.\n\nActions:\n  list [--json]                      sites, sign-in status, tool counts\n  presets                            one-click sites\n  add <preset>                       e.g. uh site add suno\n  add <name> <mcp-url> [--auth oauth|token|none] [--token-env NAME]\n  login <name>                       open the browser, approve, done\n  tools <name> [--refresh] [--json]  list the site's tools\n  call <name> <tool> [JSON-args]     call a tool, print the result (args may also come on stdin)\n  access <name> off|ask|auto         what agents may do (ask: unattended runs get read-only tools only)\n  client-id <name> <id>              for sites without dynamic client registration\n  logout <name>                      forget the tokens\n  remove <name>                      remove the site and its tokens";

fn cmd_site(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[
            ("--help", "-h"),
            ("--json", ""),
            ("--refresh", ""),
            ("--no-browser", ""),
        ],
        &[("--auth", ""), ("--token-env", "")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!("{SITE_HELP}");
        return 0;
    }
    let home = crate::util::harness_home();
    let pos: Vec<&str> = p.positionals.iter().map(|s| s.as_str()).collect();
    let action = pos.first().copied().unwrap_or("list");
    let need = |i: usize, what: &str| -> Result<&str, i32> {
        pos.get(i).copied().ok_or_else(|| {
            ui::err(&format!("missing {what}; see `uh site --help`"));
            2
        })
    };
    let done = |r: Result<String, String>| -> i32 {
        match r {
            Ok(m) => {
                println!("{m}");
                0
            }
            Err(e) => {
                ui::err(&e);
                1
            }
        }
    };
    match action {
        "list" | "ls" | "status" => {
            let sites = crate::sites::load_sites_at(&home);
            if p.flag("--json") {
                let rows: Vec<_> = sites
                    .iter()
                    .map(|s| {
                        json!({"name": s.name, "url": s.url, "auth": s.auth, "access": s.access,
                        "status": crate::sites::auth_status(s), "tools": s.tools.len()})
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rows).unwrap_or_default()
                );
                return 0;
            }
            if sites.is_empty() {
                println!(
                    "No sites yet. Try: uh site presets, then uh site add suno && uh site login suno"
                );
                return 0;
            }
            for s in &sites {
                println!(
                    "{:<12} {:<45} access={:<4} {} · {} tool(s)",
                    s.name,
                    s.url,
                    s.access,
                    crate::sites::auth_status(s),
                    s.tools.len()
                );
            }
            0
        }
        "presets" => {
            for pr in crate::sites::PRESETS {
                println!("{:<10} {:<34} {}", pr.id, pr.name, pr.url);
            }
            0
        }
        "add" => {
            let Ok(first) = need(1, "preset or site name") else {
                return 2;
            };
            let r = if let Some(url) = pos.get(2) {
                crate::sites::add_site(
                    &home,
                    first,
                    url,
                    p.value("--auth").unwrap_or("oauth"),
                    None,
                )
                .and_then(|s| match p.value("--token-env") {
                    Some(t) => crate::sites::set_token_env(&home, &s.name, t),
                    None => Ok(s),
                })
            } else {
                crate::sites::add_preset(&home, first)
            };
            done(r.map(|s| {
                if s.auth == "oauth" {
                    format!("Added `{}`. Next: uh site login {}", s.name, s.name)
                } else {
                    format!(
                        "Added `{}`. Next: uh site tools {} --refresh",
                        s.name, s.name
                    )
                }
            }))
        }
        "login" | "signin" | "sign-in" => {
            let Ok(name) = need(1, "site name") else {
                return 2;
            };
            match crate::sites::begin_login(&home, name) {
                Ok((url, handle)) => {
                    println!(
                        "Open this to approve (opening your browser):\n{url}\n\nWaiting up to 5 minutes…"
                    );
                    if !p.flag("--no-browser") {
                        crate::sites::open_browser(&url);
                    }
                    match handle.join() {
                        Ok(r) => done(r),
                        Err(_) => done(Err("sign-in thread crashed".into())),
                    }
                }
                Err(e) => done(Err(e)),
            }
        }
        "tools" => {
            let Ok(name) = need(1, "site name") else {
                return 2;
            };
            let site = match crate::sites::get_site(&home, name) {
                Ok(s) => s,
                Err(e) => return done(Err(e)),
            };
            if p.flag("--refresh") || site.tools.is_empty() {
                if let Err(e) = crate::sites::refresh_tools(&home, name) {
                    return done(Err(e));
                }
            }
            let site = crate::sites::get_site(&home, name).unwrap_or(site);
            if p.flag("--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&site.tools).unwrap_or_default()
                );
                return 0;
            }
            for t in &site.tools {
                println!(
                    "{}{}  {}",
                    t.name,
                    if t.read_only { " (read-only)" } else { "" },
                    crate::util::truncate_chars(t.description.lines().next().unwrap_or(""), 110)
                );
            }
            println!("{} tool(s) on {}", site.tools.len(), site.name);
            0
        }
        "call" => {
            let Ok(name) = need(1, "site name") else {
                return 2;
            };
            let Ok(tool) = need(2, "tool name") else {
                return 2;
            };
            let raw = match pos.get(3) {
                Some(a) => a.to_string(),
                None if !std::io::IsTerminal::is_terminal(&std::io::stdin()) => {
                    let mut buf = String::new();
                    let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf);
                    buf
                }
                None => "{}".to_string(),
            };
            let raw = if raw.trim().is_empty() {
                "{}".to_string()
            } else {
                raw
            };
            let args: Value = match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => return done(Err(format!("arguments must be a JSON object: {e}"))),
            };
            done(crate::sites::call_site_tool(&home, name, tool, &args))
        }
        "access" => {
            let Ok(name) = need(1, "site name") else {
                return 2;
            };
            let Ok(level) = need(2, "off|ask|auto") else {
                return 2;
            };
            done(
                crate::sites::set_access(&home, name, level)
                    .map(|s| format!("{}: access={}", s.name, s.access)),
            )
        }
        "client-id" => {
            let Ok(name) = need(1, "site name") else {
                return 2;
            };
            let Ok(id) = need(2, "client id") else {
                return 2;
            };
            done(
                crate::sites::set_client_id(&home, name, id)
                    .map(|s| format!("{}: client id set", s.name)),
            )
        }
        "logout" | "signout" | "sign-out" => {
            let Ok(name) = need(1, "site name") else {
                return 2;
            };
            done(crate::sites::sign_out(name).map(|had| {
                if had {
                    format!("Signed out of {name}.")
                } else {
                    format!("{name} had no stored sign-in.")
                }
            }))
        }
        "remove" | "rm" => {
            let Ok(name) = need(1, "site name") else {
                return 2;
            };
            done(crate::sites::remove_site(&home, name).map(|_| format!("Removed {name}.")))
        }
        other => {
            ui::err(&format!(
                "unknown site action `{other}`; see `uh site --help`"
            ));
            2
        }
    }
}

const SELF_HELP: &str = "USAGE: uh self <action>\n\nUH researches harnesses and AI tools daily, records gaps and candidates in its Mind (linked by the Attractor), proposes improvements, and builds them on a copy of its own source (~/uh-constructs/uh-self). Installs only after tests + clippy + a release build pass; Roll back restores the previous build.\n\nActions:\n  status [--json]   self copy, verification, install and research state\n  init              create the self copy from the UH repo in the current directory\n  research [--json] one research pass now (what the daily schedule runs)\n  sync              merge the live repo into the self copy\n  verify            tests + clippy + release build on the self copy (background)\n  install           install the verified candidate (then restart UH)\n  rollback          restore the previous build\n  push              push the self copy to GitHub as uh-self/<date>-<sha>\n  unschedule        turn the daily research off (set it on the Self-improve tab)";

fn cmd_self(args: &[String]) -> i32 {
    let p = match parse_args(args, &[("--help", "-h"), ("--json", "")], &[]) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!("{SELF_HELP}");
        return 0;
    }
    let action = p
        .positionals
        .first()
        .map(|s| s.as_str())
        .unwrap_or("status");
    let done = |r: Result<String, String>| -> i32 {
        match r {
            Ok(m) => {
                println!("{m}");
                0
            }
            Err(e) => {
                ui::err(&e);
                1
            }
        }
    };
    use crate::self_improve as si;
    match action {
        "status" => {
            let v = si::status_view();
            if p.flag("--json") {
                println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            } else if v["exists"] != true {
                println!(
                    "No self copy yet. Run `uh self init` inside the ultimate-harness repo (or use the Self-improve tab)."
                );
            } else {
                let st = &v["state"];
                println!(
                    "Self copy: {} (HEAD {}, {} change(s) ahead of the live repo)",
                    st["self_dir"].as_str().unwrap_or(""),
                    st["head"].as_str().unwrap_or(""),
                    st["ahead"]
                );
                println!(
                    "Verify: {}",
                    st["verify"]["status"].as_str().unwrap_or("not run")
                );
                println!(
                    "Daily research: {}",
                    v["schedule"]["when"].as_str().unwrap_or("off")
                );
                println!(
                    "Last research: {}",
                    st["last_research"].as_str().unwrap_or("never")
                );
            }
            0
        }
        "init" => {
            let cwd = std::env::current_dir().unwrap_or_default();
            let Some(home) = std::env::var_os("HOME") else {
                return done(Err("HOME is not set".into()));
            };
            let self_dir = std::path::PathBuf::from(home)
                .join("uh-constructs")
                .join(si::SELF_NAME);
            done(
                si::init(&cwd, &cwd, &self_dir)
                    .map(|s| format!("Self copy ready at {}", s.self_dir)),
            )
        }
        "research" => match si::research() {
            Ok(r) => {
                if p.flag("--json") {
                    println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
                } else {
                    println!(
                        "Research {}: {} finding(s), {} hosted MCP server(s), {} gap(s), {} proposal(s); mind +{} candidate(s), +{} link(s){}",
                        r.run_id,
                        r.findings.len(),
                        r.hosted_mcp.len(),
                        r.gaps.len(),
                        r.proposals.len(),
                        r.candidates_added,
                        r.edges_added,
                        if r.errors.is_empty() {
                            String::new()
                        } else {
                            format!("; {} error(s): {}", r.errors.len(), r.errors.join(" | "))
                        }
                    );
                    for (i, pr) in r.proposals.iter().enumerate() {
                        println!(
                            "  {}. {} [{} value, {} effort]",
                            i + 1,
                            pr.title,
                            pr.value,
                            pr.effort
                        );
                    }
                }
                0
            }
            Err(e) => done(Err(e)),
        },
        "sync" => done(si::sync()),
        "verify" => match si::verify() {
            Ok(id) => {
                // This CLI process owns the background monitor thread, so wait
                // here for the verification run to finish (dashboard calls
                // si::verify directly and polls instead).
                let dir = si::load_state()
                    .map(|s| std::path::PathBuf::from(s.self_dir))
                    .unwrap_or_default();
                let status =
                    crate::builds::wait_run(&dir, &id, std::time::Duration::from_secs(1500));
                if status == "ok" {
                    println!(
                        "Verification passed ({id}); run `uh self install` to install it (or use the Self-improve tab)."
                    );
                    0
                } else {
                    ui::err(&format!(
                        "Verification did not pass: status={status} (run {id}); see {}/.harness/runs/{id}.log",
                        dir.display()
                    ));
                    1
                }
            }
            Err(e) => done(Err(e)),
        },
        "install" => done(si::install()),
        "rollback" => done(si::rollback()),
        "push" => done(si::push_to_github()),
        "unschedule" => done(si::unschedule()),
        other => done(Err(format!(
            "unknown self action `{other}`; see `uh self --help`"
        ))),
    }
}

fn cmd_keys(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", "")],
        &[("--from-env", ""), ("--workspace", "-C")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh keys [list] [--json] | uh keys set <provider> [--from-env VAR] | uh keys remove <provider>\n\nManage provider API keys/secrets outside project files and Git history: macOS uses the login Keychain (OS-encrypted at rest); other platforms / HARNESS_SECRETS_BACKEND=file use ~/.ultimate-harness/secrets.json (mode 0600). Keys are resolved only at runtime, never returned by status/dashboard/list, and env vars take precedence.\n\nProviders accept friendly aliases: grok → xai (XAI_API_KEY), claude → anthropic (ANTHROPIC_API_KEY), chatgpt → openai (OPENAI_API_KEY), gemini (GEMINI_API_KEY), groq (GROQ_API_KEY), deepseek, openrouter, mistral, together, fireworks, custom (HARNESS_API_KEY). Local providers (ollama/lmstudio/llamacpp) need no key. A raw NAME_API_KEY (e.g. MODEL_API_KEY) stores a key for a roster role's api_key_env.\n\nExamples:\n  uh keys set grok                  # hidden prompt (or pipe key on stdin)\n  XAI_API_KEY=... uh keys set xai --from-env XAI_API_KEY\n  uh keys set MODEL_API_KEY         # key for a roster role (api_key_env)\n  uh keys list\n  uh models --provider grok         # test connection + list available models\n  uh keys remove grok\n  uh model grok-4 --provider grok   # save non-secret provider/model selection\n  uh hierarchy set --director grok:grok-4 --worker ollama:qwen3-coder:30b"
        );
        return 0;
    }
    let action = p
        .positionals
        .first()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "list".to_string());
    match action.as_str() {
        "list" | "ls" | "status" => {
            let mut rows = Vec::new();
            for profile in provider::builtin_profiles() {
                if profile.env_key.is_empty() {
                    continue;
                }
                let src = crate::credentials::source(profile.env_key);
                rows.push(json!({
                    "provider": profile.id,
                    "name": profile.name,
                    "env_key": profile.env_key,
                    "source": src,
                    "set": src != "none",
                    "local": profile.local,
                }));
            }
            let custom_src = crate::credentials::source("HARNESS_API_KEY");
            rows.push(json!({
                "provider": "custom",
                "name": "Custom / any provider",
                "env_key": "HARNESS_API_KEY",
                "source": custom_src,
                "set": custom_src != "none",
                "local": false,
            }));
            let backend = crate::credentials::backend();
            let store_desc = match backend {
                crate::credentials::Backend::Keychain => "macOS Keychain".to_string(),
                crate::credentials::Backend::File => crate::credentials::secrets_path()
                    .to_string_lossy()
                    .to_string(),
            };
            let env_only = crate::credentials::stored_env_keys()
                .into_iter()
                .filter(|k| !rows.iter().any(|r| r["env_key"] == k.as_str()))
                .collect::<Vec<_>>();
            if p.flag("--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "backend": backend.label(),
                        "store": store_desc,
                        "keys": rows,
                        "other_stored_names": env_only,
                    }))
                    .unwrap_or_else(|_| "{}".into())
                );
            } else {
                ui::header("Provider API keys / secrets");
                ui::key_value("store", &store_desc);
                ui::key_value("backend", backend.label());
                ui::key_value(
                    "precedence",
                    "environment variables override stored secrets",
                );
                for row in &rows {
                    let provider_id = row["provider"].as_str().unwrap_or("");
                    let env_key = row["env_key"].as_str().unwrap_or("");
                    let source = row["source"].as_str().unwrap_or("none");
                    let mark = match source {
                        "env" => "set (env)",
                        "stored" => "set (stored)",
                        _ => "not set",
                    };
                    println!("  {provider_id:12} {env_key:20} {mark}");
                }
                ui::info(
                    "Add a key: `uh keys set grok` (or in the dashboard Controls tab). Aliases: grok, claude, chatgpt, gemini.",
                );
            }
            0
        }
        "set" | "add" => {
            let Some(target) = p.positionals.get(1) else {
                ui::err("usage: uh keys set <provider> [--from-env VAR]");
                return 2;
            };
            let info = match provider::key_env_for_provider(target) {
                Ok(v) => v,
                Err(e) => {
                    ui::err(&e);
                    return 2;
                }
            };
            let (canon, name, env_key) = (info.provider, info.name, info.env_key);
            let key = if let Some(var) = p.value("--from-env") {
                match std::env::var(var) {
                    Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
                    _ => {
                        ui::err(&format!("environment variable `{var}` is unset or empty"));
                        return 1;
                    }
                }
            } else if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                match read_secret_line(&format!("Enter API key for {name} ({env_key}), hidden: ")) {
                    Ok(v) => v,
                    Err(e) => {
                        ui::err(&e);
                        return 1;
                    }
                }
            } else {
                match read_secret_line("") {
                    Ok(v) => v,
                    Err(e) => {
                        ui::err(&e);
                        return 1;
                    }
                }
            };
            if let Err(e) = crate::credentials::set_stored_key(&env_key, &key) {
                ui::err(&e);
                return 1;
            }
            let env_override = std::env::var(&env_key)
                .map(|v| !v.trim().is_empty())
                .unwrap_or(false);
            if p.flag("--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "provider": canon,
                        "env_key": env_key,
                        "stored": true,
                        "backend": crate::credentials::backend().label(),
                        "store": match crate::credentials::backend() {
                            crate::credentials::Backend::Keychain => "macOS Keychain".to_string(),
                            crate::credentials::Backend::File => crate::credentials::secrets_path().to_string_lossy().to_string(),
                        },
                        "env_override_active": env_override,
                    }))
                    .unwrap_or_else(|_| "{}".into())
                );
            } else {
                let where_now = match crate::credentials::backend() {
                    crate::credentials::Backend::Keychain => {
                        "the macOS Keychain (OS-encrypted at rest; outside project/Git)".to_string()
                    }
                    crate::credentials::Backend::File => format!(
                        "{} (mode 0600; outside project/Git)",
                        crate::credentials::secrets_path().display()
                    ),
                };
                ui::ok(&format!("Saved {env_key} for `{canon}` in {where_now}."));
                if env_override {
                    ui::info(&format!(
                        "Note: environment variable {env_key} is also set and takes precedence for this shell."
                    ));
                }
                if canon == env_key {
                    ui::info(&format!(
                        "Use it from a roster role: set its API key env to {env_key} (Controls → Model roster)."
                    ));
                } else {
                    ui::info(&format!(
                        "Select a model with `uh model <model> --provider {canon}`, then run `uh doctor`."
                    ));
                }
            }
            0
        }
        "remove" | "rm" | "delete" | "forget" => {
            let Some(target) = p.positionals.get(1) else {
                ui::err("usage: uh keys remove <provider>");
                return 2;
            };
            let info = match provider::key_env_for_provider(target) {
                Ok(v) => v,
                Err(e) => {
                    ui::err(&e);
                    return 2;
                }
            };
            let (canon, env_key) = (info.provider, info.env_key);
            match crate::credentials::remove_stored_key(&env_key) {
                Ok(removed) => {
                    let env_set = std::env::var(&env_key)
                        .map(|v| !v.trim().is_empty())
                        .unwrap_or(false);
                    if p.flag("--json") {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "ok": true,
                                "provider": canon,
                                "env_key": env_key,
                                "removed": removed,
                                "env_still_set": env_set,
                            }))
                            .unwrap_or_else(|_| "{}".into())
                        );
                    } else if removed {
                        ui::ok(&format!("Removed stored {env_key} for `{canon}`."));
                        if env_set {
                            ui::info(&format!(
                                "Environment variable {env_key} is still set in this shell."
                            ));
                        }
                    } else {
                        ui::info(&format!("No stored key for `{canon}` ({env_key})."));
                    }
                    0
                }
                Err(e) => {
                    ui::err(&e);
                    1
                }
            }
        }
        other => {
            ui::err(&format!(
                "unknown keys action `{other}` (use list|set|remove)"
            ));
            2
        }
    }
}

fn parse_hierarchy_spec(raw: &str) -> Result<config::RoleConfig, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err("role spec cannot be empty (use PROVIDER[:MODEL], e.g. grok:grok-4 or ollama:qwen3-coder:30b)".to_string());
    }
    let (prov_raw, model) = match text.split_once(':') {
        Some((p, m)) => (p, m.trim().to_string()),
        None => (text, String::new()),
    };
    let prov = provider::canonical_provider_id(prov_raw);
    if prov.is_empty() {
        return Err("provider name cannot be empty".to_string());
    }
    if prov != "custom" && provider::provider_by_id(&prov).is_none() {
        return Err(format!(
            "unknown provider `{prov_raw}` (use a built-in provider id/alias like grok, claude, chatgpt, gemini, ollama, or `custom`)"
        ));
    }
    Ok(config::RoleConfig {
        provider: prov,
        model,
        base_url: String::new(),
        max_steps: None,
        api_key_env: String::new(),
    })
}

fn cmd_hierarchy(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", "")],
        &[("--director", ""), ("--worker", ""), ("--workspace", "-C")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh hierarchy [--json] [--workspace PATH]\n       uh hierarchy set [--director PROVIDER[:MODEL]] [--worker PROVIDER[:MODEL]] [--json]\n       uh hierarchy clear [--json]\n\nSimple two-level model hierarchy stored in trusted project config (.harness/config.json):\n  director  top-level model used by `uh launch` when no explicit --provider/--model/--role is given (e.g. grok:grok-4, claude:claude-sonnet-4-5, gemini:gemini-2.5-pro, chatgpt:gpt-4.1)\n  worker    child model used by `delegate` and `uh campaign` by default (typically a local Ollama model, e.g. ollama:qwen3-coder:30b)\n\nThe director plans/reviews and can call `delegate` to run isolated worktree worker agents; the parent workspace stays untouched until `uh tasks merge <id>`. Untrusted/locked workspaces ignore hierarchy config until `uh trust`. Enter API keys with `uh keys set <provider>` first."
        );
        return 0;
    }
    let action = p
        .positionals
        .first()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "show".to_string());
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let paths = HarnessPaths::new(&root);
    let trusted = config::is_trusted(&paths.root);
    let mut cfg = paths.load_config();
    let mut changed = false;
    match action.as_str() {
        "show" | "list" | "status" => {}
        "set" => {
            let dir_arg = p.value("--director");
            let worker_arg = p.value("--worker");
            if dir_arg.is_none() && worker_arg.is_none() {
                ui::err(
                    "usage: uh hierarchy set --director PROVIDER[:MODEL] [--worker PROVIDER[:MODEL]]",
                );
                return 2;
            }
            if let Some(raw) = dir_arg {
                match parse_hierarchy_spec(raw) {
                    Ok(rc) => cfg.hierarchy.director = rc,
                    Err(e) => {
                        ui::err(&format!("--director: {e}"));
                        return 2;
                    }
                }
            }
            if let Some(raw) = worker_arg {
                match parse_hierarchy_spec(raw) {
                    Ok(rc) => cfg.hierarchy.worker = rc,
                    Err(e) => {
                        ui::err(&format!("--worker: {e}"));
                        return 2;
                    }
                }
            }
            changed = true;
        }
        "clear" | "reset" | "unset" => {
            cfg.hierarchy = config::HierarchyConfig::default();
            changed = true;
        }
        other => {
            ui::err(&format!(
                "unknown hierarchy action `{other}` (use show|set|clear)"
            ));
            return 2;
        }
    }
    if changed {
        if let Err(e) = paths.save_config(&cfg) {
            ui::err(&e);
            return 1;
        }
    }
    let (eff, _) = cfg.clone().effective_for_trust(trusted);
    let out = json!({
        "ok": true,
        "changed": changed,
        "trusted": trusted,
        "effective": trusted,
        "file": paths.config,
        "director": {
            "provider": eff.hierarchy.director.provider,
            "model": eff.hierarchy.director.model,
            "base_url": eff.hierarchy.director.base_url,
            "label": eff.hierarchy.director.label(),
        },
        "worker": {
            "provider": eff.hierarchy.worker.provider,
            "model": eff.hierarchy.worker.model,
            "base_url": eff.hierarchy.worker.base_url,
            "label": eff.hierarchy.worker.label(),
        },
    });
    if p.flag("--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".into())
        );
    } else {
        ui::header("Model hierarchy");
        ui::key_value(
            "director (top-level)",
            out["director"]["label"].as_str().unwrap_or("(inherit)"),
        );
        ui::key_value(
            "worker (delegate/campaign default)",
            out["worker"]["label"].as_str().unwrap_or("(inherit)"),
        );
        ui::key_value(
            "workspace trusted",
            if trusted {
                "yes"
            } else {
                "no — run `uh trust` to enable project config"
            },
        );
        if changed && !trusted {
            ui::warn(
                "Saved to project config, but locked/untrusted workspaces ignore hierarchy until `uh trust`.",
            );
        }
        if !changed {
            ui::info(
                "Set with: uh hierarchy set --director grok:grok-4 --worker ollama:qwen3-coder:30b",
            );
        }
    }
    0
}

fn cmd_model(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", ""), ("--reset", "")],
        &[
            ("--provider", ""),
            ("--base-url", ""),
            ("--workspace", "-C"),
        ],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh model [name] [--provider ID] [--base-url URL] [--reset] [--json] [--workspace PATH]\n\nWith no arguments, show the active provider/model/endpoint resolution for the workspace. With arguments, persist a user-level selection in ~/.ultimate-harness/model.json (HARNESS_HOME overrides the directory):\n  uh model gpt-4.1-mini --provider openai   # hosted profile (export OPENAI_API_KEY first)\n  uh model claude-sonnet-4-5 --provider anthropic\n  uh model deepseek-chat --provider deepseek\n  uh model qwen3-coder:30b --provider ollama\n  uh model --reset                         # clear saved selection\nPrecedence: CLI flags > HARNESS_* env vars > trusted project config > user selection > provider profile / auto-detect."
        );
        return 0;
    }
    let changing = p.flag("--reset")
        || p.value("--provider").is_some()
        || p.value("--base-url").is_some()
        || !p.positionals.is_empty();
    let mut selection = provider::load_selection();
    if changing {
        if p.flag("--reset") {
            selection = UserSelection::default();
        } else {
            let old_provider = selection.provider.clone();
            if let Some(prov_raw) = p.value("--provider") {
                let prov = provider::canonical_provider_id(prov_raw);
                if prov.is_empty()
                    || (prov != "custom" && provider::provider_by_id(&prov).is_none())
                {
                    ui::err(&format!(
                        "unknown provider `{prov_raw}`. Run `uh providers` to list built-in ids."
                    ));
                    return 2;
                }
                if old_provider.to_ascii_lowercase() != prov {
                    selection.provider = prov.clone();
                    if p.value("--base-url").is_none() {
                        selection.base_url.clear();
                    }
                    if p.positionals.is_empty() {
                        selection.model.clear();
                    }
                }
            }
            if let Some(url) = p.value("--base-url") {
                selection.base_url = agent::normalize_base_url(url);
            }
            if let Some(name) = p.positionals.first() {
                if !name.trim().is_empty() {
                    selection.model = name.trim().to_string();
                }
            }
        }
        if let Err(e) = provider::save_selection(&selection) {
            ui::err(&e);
            return 1;
        }
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let paths = HarnessPaths::new(&root);
    let trusted = config::is_trusted(&paths.root);
    let (cfg, cfg_warnings) = paths.load_config().effective_for_trust(trusted);
    let target = resolve_target_for(&cfg, None, None, None, &selection);
    if p.flag("--json") {
        let v = match &target {
            Ok(t) => json!({
                "ok": true,
                "saved": changing,
                "selection": selection,
                "provider": t.provider_id,
                "provider_name": t.provider_name,
                "provider_source": t.provider_source,
                "api": t.api.label(),
                "model": t.explicit_model,
                "model_source": t.model_source,
                "base_url": t.base_url,
                "base_url_source": t.base_url_source,
                "context_tokens": if cfg.context_tokens > 0 { cfg.context_tokens } else { t.context_tokens },
                "config_warnings": cfg_warnings,
            }),
            Err(e) => {
                json!({"ok": false, "saved": changing, "selection": selection, "error": e, "config_warnings": cfg_warnings})
            }
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".into())
        );
        return if target.is_ok() { 0 } else { 1 };
    }
    if changing {
        ui::ok(&format!(
            "Saved user model selection to {}.",
            crate::util::harness_home().join("model.json").display()
        ));
    }
    for warning in &cfg_warnings {
        ui::warn(warning);
    }
    match target {
        Ok(t) => {
            ui::key_value(
                "provider",
                &format!(
                    "{} ({}) · {} [{}]",
                    t.provider_name,
                    t.provider_id,
                    t.provider_source,
                    t.api.label()
                ),
            );
            ui::key_value(
                "model",
                &format!(
                    "{} ({})",
                    t.explicit_model
                        .as_deref()
                        .unwrap_or("(auto-detect at launch)"),
                    t.model_source
                ),
            );
            ui::key_value(
                "endpoint",
                &format!("{} ({})", t.base_url, t.base_url_source),
            );
            ui::key_value(
                "context",
                &format!(
                    "{} tokens window",
                    if cfg.context_tokens > 0 {
                        cfg.context_tokens
                    } else {
                        t.context_tokens
                    }
                ),
            );
            0
        }
        Err(e) => {
            ui::err(&e);
            1
        }
    }
}

fn check_value(name: &str, status: &str, detail: &str) -> serde_json::Value {
    json!({"name": name, "status": status, "detail": detail})
}

fn cmd_doctor(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", "")],
        &[("--workspace", "-C")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh doctor [--json] [--workspace PATH]\n\nAudit workspace/config validity, git/curl availability, project detection, model endpoint reachability and model choice, trust state, and memory/session health. Exit code is 1 only when a FAIL check is present."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let paths = HarnessPaths::new(&root);
    let mut checks: Vec<serde_json::Value> = Vec::new();
    checks.push(check_value(
        "workspace",
        "pass",
        &root.display().to_string(),
    ));

    let initialized = paths.is_initialized();
    if initialized {
        checks.push(check_value(
            "harness",
            "pass",
            &format!(".harness initialized at {}", paths.dir.display()),
        ));
    } else {
        checks.push(check_value(
            "harness",
            "warn",
            "not initialized yet; it auto-initializes on launch/build/understand",
        ));
    }

    let trusted = config::is_trusted(&paths.root);
    let cfg = if paths.config.is_file() {
        match fs::read_to_string(&paths.config)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_json::from_str::<Config>(&t).map_err(|e| e.to_string()))
        {
            Ok(c) => {
                let normalized = c.clone().normalized();
                checks.push(check_value(
                    "config",
                    "pass",
                    &format!("valid JSON at {}", paths.config.display()),
                ));
                normalized
            }
            Err(e) => {
                checks.push(check_value(
                    "config",
                    "fail",
                    &format!("invalid {}: {e}", paths.config.display()),
                ));
                Config::default()
            }
        }
    } else {
        checks.push(check_value(
            "config",
            "warn",
            "config.json not found; defaults will be used",
        ));
        Config::default()
    };
    let (cfg, cfg_warnings) = cfg.effective_for_trust(trusted);
    for warning in &cfg_warnings {
        checks.push(check_value("config_policy", "warn", warning));
    }
    for key in cfg.mind.reserved_enabled() {
        if key == "promotion.auto_promote" {
            checks.push(check_value(
                "auto_promote",
                "info",
                "promotion.auto_promote is active for low-risk adopted tools (auto-adopts only when manifest.needs.network is false; network tools always require a click; Construction is never auto-started)",
            ));
        } else {
            checks.push(check_value(
                "mind",
                "warn",
                &format!("mind.{key} is reserved for a future release and has no effect"),
            ));
        }
    }
    let adopted_entries =
        crate::adopted::load_registry_at(&crate::util::harness_home()).unwrap_or_default();
    let adopted_probation = adopted_entries
        .iter()
        .filter(|e| e.status == "probation")
        .count();
    let adopted_adopted = adopted_entries
        .iter()
        .filter(|e| e.status == "adopted")
        .count();
    let adopted_retired = adopted_entries
        .iter()
        .filter(|e| e.status == "retired")
        .count();
    let retired_dir = crate::util::harness_home().join("adopted/_retired");
    let retired_pending = std::fs::read_dir(&retired_dir)
        .map(|rd| rd.count())
        .unwrap_or(0);
    let sandbox_available = crate::sandbox::backend_available(crate::sandbox::SandboxMode::Auto);
    let tamper_n = crate::adopted::tamper_events_in_workspace(&paths);
    let adopted_status = if sandbox_available || adopted_probation + adopted_adopted == 0 {
        "pass"
    } else {
        "warn"
    };
    checks.push(check_value(
        "adopted",
        adopted_status,
        &format!(
            "adopted: {} probation, {} adopted, {} retired; retired snapshots awaiting purge: {}; sandbox available for adopted tools: {} (fail-closed: no sandbox -> tools refuse to start unless user-level adopted.allow_unsandboxed=true); tamper events: {}",
            adopted_probation, adopted_adopted, adopted_retired, retired_pending, sandbox_available, tamper_n
        ),
    ));

    let git_ok = Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    checks.push(if git_ok {
        check_value("git", "pass", "git available (status/diff tools enabled)")
    } else {
        check_value(
            "git",
            "warn",
            "git not found; git_status/git_diff tools will report unavailable",
        )
    });
    let curl_ok = Command::new("curl")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    checks.push(if curl_ok {
        check_value(
            "curl",
            "pass",
            "curl available (HTTPS endpoints + self-update)",
        )
    } else {
        check_value(
            "curl",
            "warn",
            "curl not found; only plain-HTTP localhost endpoints + plain HTTP updates work",
        )
    });

    let project = detect::scan_project(&root).ok();
    match project.as_ref().and_then(|i| i.primary().map(|s| (i, s))) {
        Some((info, s)) => {
            checks.push(check_value(
                "project",
                "pass",
                &format!(
                    "{} ({}) — build: {}, test: {}, lint: {}; {} test file(s){}",
                    s.kind,
                    s.manifest,
                    s.build.as_deref().unwrap_or("none"),
                    s.test.as_deref().unwrap_or("none"),
                    s.lint.as_deref().unwrap_or("none"),
                    info.test_files,
                    if info.tests_detected { "" } else { " (no test files found by path)" }
                ),
            ));
        }
        None => checks.push(check_value(
            "project",
            "warn",
            "no recognized build manifest; deterministic build/test plays unavailable until a manifest exists or a custom play is added",
        )),
    }

    let cm = crate::codemap::status_at(&crate::util::harness_home(), &root);
    let cm_status = if cm["enabled"] == false {
        "info"
    } else if cm["indexed"] == true {
        "pass"
    } else {
        "info"
    };
    let cm_msg = if cm["enabled"] == false {
        "code map disabled for this workspace (codemap.enabled=false)".to_string()
    } else if cm["indexed"] == true {
        format!(
            "Code Map: {} file(s), {} symbol(s), {} ref(s), {:.0}% verified edges; indexers {:?}; stale={}",
            cm["files"],
            cm["symbols"],
            cm["refs"],
            cm["verified_share"].as_f64().unwrap_or(0.0) * 100.0,
            cm["indexers"],
            cm["stale"]
        )
    } else {
        "Code Map not indexed yet (auto-indexes on first Code Map query/tool use)".to_string()
    };
    checks.push(check_value("codemap", cm_status, &cm_msg));

    let selection = provider::load_selection();
    let target_res = resolve_target_for(&cfg, None, None, None, &selection);
    match target_res {
        Err(e) => {
            checks.push(check_value("provider", "fail", &e));
            checks.push(check_value(
                "endpoint",
                "warn",
                "skipped endpoint check because provider resolution failed",
            ));
            checks.push(check_value(
                "model",
                "warn",
                "skipped model check because provider resolution failed",
            ));
        }
        Ok(target) => {
            checks.push(check_value(
                "provider",
                "pass",
                &format!(
                    "{} ({}) from {} · API {}",
                    target.provider_id,
                    target.provider_name,
                    target.provider_source,
                    target.api.label()
                ),
            ));
            let get = |key: &str| crate::credentials::env_or_stored(key);
            let api_key = match provider::resolve_api_key_for_target(None, &target, &get) {
                Ok(k) => k,
                Err(e) => {
                    checks.push(check_value("auth", "fail", &e));
                    None
                }
            };
            let configured_model = target.explicit_model.clone();
            match provider::list_models(target.api, &target.base_url, api_key.as_deref(), 6) {
                Ok(models) => {
                    checks.push(check_value(
                        "endpoint",
                        "pass",
                        &format!(
                            "{} reachable — {} model(s) listed [{}; api {}]",
                            target.base_url,
                            models.len(),
                            target.base_url_source,
                            target.api.label()
                        ),
                    ));
                    if let Some(model) = configured_model {
                        let listed = models
                            .iter()
                            .any(|m| m == &model || m.starts_with(&format!("{model}:")));
                        checks.push(check_value(
                            "model",
                            if listed { "pass" } else { "warn" },
                            &format!(
                                "configured model `{model}`{} (provider {}; source {})",
                                if listed {
                                    " is available"
                                } else {
                                    " is not listed at the endpoint (it may still be pullable or remote)"
                                },
                                target.provider_id,
                                target.model_source
                            ),
                        ));
                    } else {
                        match agent::pick_model(&models) {
                            Some(m) => checks.push(check_value(
                                "model",
                                "pass",
                                &format!(
                                    "auto-selected `{m}` (provider {}; override with `uh model`, HARNESS_MODEL or --model)",
                                    target.provider_id
                                ),
                            )),
                            None => checks.push(check_value(
                                "model",
                                "warn",
                                "no chat model found at the endpoint; run `uh model <name> --provider ...` or set HARNESS_MODEL",
                            )),
                        }
                    }
                }
                Err(e) => {
                    checks.push(check_value(
                        "endpoint",
                        "fail",
                        &format!("{} unreachable: {e}", target.base_url),
                    ));
                    checks.push(check_value(
                        "model",
                        "warn",
                        "skipped model check because the endpoint is unreachable",
                    ));
                }
            }
        }
    }

    match ResolvedSandbox::resolve(&cfg.sandbox, None, None, &root) {
        Ok(sb) => {
            let availability = sandbox::backend_status_line();
            if sb.backend == SandboxMode::None {
                if cfg.sandbox.mode == SandboxMode::Auto {
                    checks.push(check_value(
                        "sandbox",
                        "warn",
                        &format!(
                            "auto: no native backend usable; commands run unsandboxed ({availability})"
                        ),
                    ));
                } else {
                    checks.push(check_value(
                        "sandbox",
                        "pass",
                        &format!(
                            "active=none (explicit); commands run unsandboxed ({availability})"
                        ),
                    ));
                }
            } else {
                checks.push(check_value(
                    "sandbox",
                    "pass",
                    &format!(
                        "active={} [mode {}; {} writable path(s); trusted build network={}]; {}",
                        sb.label(),
                        cfg.sandbox.mode.label(),
                        sb.writable.len(),
                        trusted && sb.build_network,
                        availability
                    ),
                ));
            }
        }
        Err(e) => checks.push(check_value("sandbox", "fail", &e)),
    }

    let doc_profile = config::workspace_profile(&paths.root);
    checks.push(if trusted {
        check_value(
            "trust",
            "pass",
            &format!(
                "profile={} — project config/hooks/plays/tools/roles enabled{}",
                doc_profile.label(),
                if doc_profile == AutonomyProfile::Developer {
                    "; auto-approved workspace work inside sandbox"
                } else {
                    " (plan: read-only)"
                }
            ),
        )
    } else {
        check_value(
            "trust",
            "warn",
            "profile=locked (untrusted) — run `uh trust` for one-step developer profile (auto edits/hooks/plays/tools inside sandbox) or `uh profile developer`",
        )
    });
    let facts = memory::load_facts(&paths).len();
    let sessions = memory::list_sessions(&paths).len();
    checks.push(check_value(
        "memory",
        "pass",
        &format!("{facts} fact(s), {sessions} session(s) on disk"),
    ));
    let mind_dir = harness_home().join("mind");
    let mind_writable = nearest_existing_writable(&mind_dir);
    let mind_writable_label = if mind_writable {
        "writable"
    } else {
        "not writable"
    };
    match mind::Mind::load_at(&mind_dir) {
        Ok(m) => {
            let st = m.stats();
            let gaps = st.by_kind.get("gap").copied().unwrap_or(0);
            let status = if mind_writable { "pass" } else { "warn" };
            if cfg.mind.enabled {
                checks.push(check_value(
                    "mind",
                    status,
                    &format!(
                        "enabled: {} node(s), {} gap(s), {} edge(s), {} skipped line(s); dir {} ({}); inject={} (max {} chars); gap_capture={}; last sync={}",
                        st.nodes,
                        gaps,
                        st.edges,
                        st.skipped_lines,
                        mind_dir.display(),
                        mind_writable_label,
                        cfg.mind.inject,
                        cfg.mind.inject_max_chars,
                        cfg.mind.gap_capture,
                        if st.last_capability_sync.is_empty() {
                            "(never)"
                        } else {
                            &st.last_capability_sync
                        }
                    ),
                ));
            } else {
                checks.push(check_value(
                    "mind",
                    status,
                    &format!(
                        "disabled (mind.enabled=false); {} node(s), {} skipped line(s) on disk; dir {} ({})",
                        st.nodes,
                        st.skipped_lines,
                        mind_dir.display(),
                        mind_writable_label
                    ),
                ));
            }
        }
        Err(e) => checks.push(check_value("mind", "warn", &format!("unavailable: {e}"))),
    }
    let scout_cfg = &cfg.mind.scout;
    let scout_route = match crate::orchestrator::preview_route(
        &paths.root,
        Some("scout"),
        &["worker", "director"],
    ) {
        Ok(r) => format!("{} ({})", r.label, if r.local { "local" } else { "hosted" }),
        Err(e) => format!("unavailable ({e})"),
    };
    let github_token_present = crate::credentials::env_or_stored("GITHUB_TOKEN")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    let last_run_desc = match scout::last_run(&paths) {
        Some(r) => format!(
            "{} at {} result: {} ({}, +{} candidate(s), {} eligible, {}s{})",
            r.run_id,
            if r.ended_at.is_empty() {
                r.started_at.as_str()
            } else {
                r.ended_at.as_str()
            },
            if r.budget_ended.is_some() {
                "budget-ended"
            } else {
                "completed"
            },
            if r.dry_run { "dry-run" } else { "live" },
            r.candidates_added,
            r.build_eligible,
            r.duration_ms / 1000,
            r.budget_ended
                .as_deref()
                .map(|b| format!(", budget={b}"))
                .unwrap_or_default(),
        ),
        None => "never".to_string(),
    };
    checks.push(check_value(
        "scout",
        "pass",
        &format!(
            "{}; model route for scout: {}; sources: [{}]; github token: {}; last run: {}",
            if scout_cfg.enabled {
                "enabled"
            } else {
                "disabled"
            },
            scout_route,
            scout_cfg.sources.join(", "),
            if github_token_present {
                "present"
            } else {
                "absent"
            },
            last_run_desc
        ),
    ));
    let mind_dir_doc = harness_home().join("mind");
    let mut backlog = 0usize;
    let mut proposed_n = 0usize;
    if let Ok(m) = mind::Mind::load_at(&mind_dir_doc) {
        backlog = m
            .all_edges()
            .into_iter()
            .filter(|e| e.status == mind::EdgeStatus::Candidate)
            .count();
        proposed_n = m
            .all_nodes()
            .into_iter()
            .filter(|n| {
                n.kind == mind::NodeKind::Candidate && n.status == mind::NodeStatus::Proposed
            })
            .count();
    }
    let mut last_attract = "never".to_string();
    let mut sessions: Vec<_> = memory::list_sessions(&paths)
        .into_iter()
        .filter(|s| s.id.starts_with("attract-"))
        .collect();
    sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    if let Some(sess) = sessions.first() {
        let events = memory::read_session_events(&paths, &sess.id);
        if let Some(end) = events.iter().rev().find(|e| {
            e.get("type").and_then(|t| t.as_str()) == Some(mind::events::ATTRACT_RUN)
                && e.get("phase").and_then(|p| p.as_str()) == Some("end")
        }) {
            last_attract = format!(
                "{} at {} (proposed {}, decayed {}, newly proposed {}, demoted {}, model calls {})",
                sess.id,
                end.get("ts")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&end["ts"].to_string()),
                end.pointer("/report/edges_proposed")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                end.pointer("/report/edges_decayed")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                end.pointer("/report/newly_proposed")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                end.pointer("/report/demoted")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                end.pointer("/report/model_calls_used")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
            );
        } else {
            last_attract = format!("{} at {}", sess.id, sess.updated_at);
        }
    }
    checks.push(check_value(
        "attractor",
        "pass",
        &format!(
            "{}; threshold={:.2}; half_life_days={:.1}; proposal backlog={} ({} proposed candidates); last pass: {}",
            if cfg.mind.attractor.enabled { "enabled" } else { "disabled" },
            cfg.mind.attractor.threshold,
            cfg.mind.attractor.half_life_days,
            backlog,
            proposed_n,
            last_attract
        ),
    ));
    let custom = plays::load_custom_plays(&paths);
    checks.push(match custom {
        Ok(p) => check_value(
            "plays",
            "pass",
            &format!(
                "{} custom play(s), {} skill(s)",
                p.len(),
                skills::list_skills(&paths).len()
            ),
        ),
        Err(e) => check_value("plays", "fail", &e),
    });
    if paths.hooks.is_file() {
        checks.push(match hooks::load_hooks(&paths) {
            Ok(h) => check_value(
                "hooks",
                "pass",
                &format!("{} hook(s) configured", h.hooks.len()),
            ),
            Err(e) => check_value("hooks", "fail", &e),
        });
    }

    let ok = checks.iter().all(|c| c["status"].as_str() != Some("fail"));
    if p.flag("--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &json!({"version": VERSION, "workspace": root, "ok": ok, "checks": checks})
            )
            .unwrap_or_else(|_| "{}".into())
        );
    } else {
        ui::header(&format!("Ultimate Harness v{VERSION} — doctor"));
        for c in &checks {
            let status = c["status"].as_str().unwrap_or("warn");
            let name = c["name"].as_str().unwrap_or("?");
            let detail = c["detail"].as_str().unwrap_or("");
            let icon = match status {
                "pass" => ui::green("✓"),
                "fail" => ui::red("✗"),
                _ => ui::yellow("!"),
            };
            println!("  {icon} {:<10} {}", name, detail);
        }
        ui::line();
        if ok {
            ui::ok("No failing checks.");
        } else {
            ui::err("One or more checks failed; see details above.");
        }
    }
    if ok { 0 } else { 1 }
}

fn cmd_update(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[
            ("--help", "-h"),
            ("--check", ""),
            ("--apply", ""),
            ("--force", ""),
            ("--json", ""),
        ],
        &[],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh update [--check] [--apply] [--force] [--json]\n\nCheck GitHub releases for the repo in HARNESS_UPDATE_REPO (default AiGigsme/ultimate-harness). --apply downloads the asset matching this OS/arch, verifies SHA-256 against the release checksum asset, and atomically replaces the current executable (--force allows installing without a checksum or reinstalling the same version).\n\nProject harness files upgrade separately and safely: `uh init` is idempotent and preserves HARNESS.md, skills, memory, and hooks; `uh understand` refreshes the managed snapshot."
        );
        return 0;
    }
    let repo = update::update_repo();
    if p.flag("--apply") {
        let exe = match std::env::current_exe() {
            Ok(e) => e,
            Err(e) => {
                ui::err(&format!("cannot locate current executable: {e}"));
                return 1;
            }
        };
        match update::apply_update(&repo, VERSION, &exe, p.flag("--force")) {
            Ok(msg) => {
                if p.flag("--json") {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(
                            &json!({"ok": true, "current": VERSION, "message": msg})
                        )
                        .unwrap()
                    );
                } else {
                    ui::ok(&msg);
                }
                0
            }
            Err(e) => {
                if p.flag("--json") {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(
                            &json!({"ok": false, "current": VERSION, "error": e})
                        )
                        .unwrap()
                    );
                } else {
                    ui::err(&e);
                }
                1
            }
        }
    } else {
        match update::check_latest(VERSION, &repo) {
            Ok(info) => {
                if p.flag("--json") {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "ok": true,
                            "current": VERSION,
                            "latest": info.version,
                            "tag": info.tag,
                            "update_available": info.update_available,
                            "release_url": info.html_url,
                            "assets": info.assets,
                            "notes": crate::util::truncate_chars(&info.notes, 4000),
                        }))
                        .unwrap()
                    );
                } else {
                    ui::header("Update check");
                    ui::key_value("repository", &repo);
                    ui::key_value("current", &format!("v{VERSION}"));
                    ui::key_value("latest", &info.tag);
                    if info.update_available {
                        ui::info(&format!("Update available: v{VERSION} → {}", info.tag));
                        if !info.html_url.is_empty() {
                            ui::key_value("release", &info.html_url);
                        }
                        match update::select_asset(
                            &info.assets,
                            std::env::consts::OS,
                            std::env::consts::ARCH,
                        ) {
                            Some(a) => ui::ok(&format!(
                                "Matching asset: {} — run `uh update --apply` to install (SHA-256 verified)",
                                a.name
                            )),
                            None => ui::warn(
                                "No release asset matches this OS/arch; build from source or publish matching assets.",
                            ),
                        }
                    } else {
                        ui::ok("Already up to date.");
                    }
                }
                0
            }
            Err(e) => {
                if p.flag("--json") {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(
                            &json!({"ok": false, "current": VERSION, "error": e})
                        )
                        .unwrap()
                    );
                } else {
                    ui::err(&e);
                    println!(
                        "{}",
                        ui::dim(
                            "  Project harness files upgrade separately: `uh init` is idempotent and preserves your rules, skills, memory, and hooks; `uh understand` refreshes the managed snapshot."
                        )
                    );
                }
                1
            }
        }
    }
}

fn format_trace_event(e: &serde_json::Value) -> String {
    let ts = e
        .get("ts")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .get(11..19)
        .unwrap_or("");
    let ty = e.get("type").and_then(|t| t.as_str()).unwrap_or("?");
    let clip = |s: &str, n: usize| crate::util::truncate_chars(&s.replace('\n', " ⏎ "), n);
    match ty {
        "message" => {
            let role = e.get("role").and_then(|r| r.as_str()).unwrap_or("?");
            let content = e.get("content").and_then(|c| c.as_str()).unwrap_or("");
            let calls: Vec<String> = e
                .get("tool_calls")
                .and_then(|c| c.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| {
                            let name = c.pointer("/function/name")?.as_str()?;
                            let args = c
                                .pointer("/function/arguments")
                                .and_then(|a| a.as_str())
                                .unwrap_or("");
                            Some(format!(
                                "{name}({})",
                                crate::util::truncate_chars(&args.replace('\n', " "), 80)
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
            match role {
                "user" => format!("[{ts}] user: {}", clip(content, 400)),
                "assistant" => {
                    let mut s = format!("[{ts}] assistant: {}", clip(content, 400));
                    if !calls.is_empty() {
                        s.push_str(&format!(" → tools: {}", calls.join(", ")));
                    }
                    s
                }
                "tool" => format!(
                    "[{ts}] tool result ({}): {}",
                    e.get("tool_call_id")
                        .and_then(|i| i.as_str())
                        .unwrap_or("?"),
                    clip(content, 300)
                ),
                other => format!("[{ts}] {other}: {}", clip(content, 300)),
            }
        }
        "session_start" => format!(
            "[{ts}] session_start model={} workspace={}",
            e.get("model").and_then(|m| m.as_str()).unwrap_or("?"),
            e.get("workspace").and_then(|w| w.as_str()).unwrap_or("?")
        ),
        "session_resume" => format!(
            "[{ts}] session_resume model={}",
            e.get("model").and_then(|m| m.as_str()).unwrap_or("?")
        ),
        "session_end" => format!(
            "[{ts}] session_end reason={}",
            e.get("reason").and_then(|r| r.as_str()).unwrap_or("?")
        ),
        "todo" => format!(
            "[{ts}] todo updated ({} item(s))",
            e.get("items")
                .and_then(|i| i.as_array())
                .map(|a| a.len())
                .unwrap_or(0)
        ),
        "compaction" => format!(
            "[{ts}] compaction dropped={} remaining={} reason={}",
            e.get("dropped_messages")
                .and_then(|d| d.as_u64())
                .unwrap_or(0),
            e.get("remaining_messages")
                .and_then(|d| d.as_u64())
                .unwrap_or(0),
            e.get("reason").and_then(|d| d.as_str()).unwrap_or("")
        ),
        "turn_end" => format!(
            "[{ts}] turn_end steps={} tool_calls={}{}",
            e.get("steps").and_then(|d| d.as_u64()).unwrap_or(0),
            e.get("tool_calls").and_then(|d| d.as_u64()).unwrap_or(0),
            if e.get("budget_exhausted")
                .and_then(|b| b.as_bool())
                .unwrap_or(false)
            {
                " (budget exhausted)"
            } else {
                ""
            }
        ),
        "hook" => format!(
            "[{ts}] hook {} ran ({} result(s))",
            e.get("event").and_then(|d| d.as_str()).unwrap_or("?"),
            e.get("results")
                .and_then(|d| d.as_array())
                .map(|a| a.len())
                .unwrap_or(0)
        ),
        "hook_error" => format!(
            "[{ts}] hook_error {}: {}",
            e.get("event").and_then(|d| d.as_str()).unwrap_or("?"),
            e.get("error").and_then(|d| d.as_str()).unwrap_or("")
        ),
        "hooks_skipped" => format!(
            "[{ts}] hooks_skipped: {}",
            e.get("note").and_then(|d| d.as_str()).unwrap_or("")
        ),
        "file_mutated" => format!(
            "[{ts}] file_mutated via {}",
            e.get("tool").and_then(|d| d.as_str()).unwrap_or("?")
        ),
        "error" => format!(
            "[{ts}] error: {}",
            e.get("error").and_then(|d| d.as_str()).unwrap_or("")
        ),
        "model_call" => format!(
            "[{ts}] model_call {}/{} in={} out={} total={}{}{} retries={} finish={} {}ms{}",
            e.get("provider").and_then(|d| d.as_str()).unwrap_or("?"),
            e.get("model").and_then(|d| d.as_str()).unwrap_or("?"),
            e.get("prompt_tokens").and_then(|d| d.as_u64()).unwrap_or(0),
            e.get("completion_tokens")
                .and_then(|d| d.as_u64())
                .unwrap_or(0),
            e.get("total_tokens").and_then(|d| d.as_u64()).unwrap_or(0),
            e.get("cost_usd")
                .and_then(|d| d.as_f64())
                .map(|c| format!(" cost=${c:.6}"))
                .unwrap_or_default(),
            if e.get("retries").and_then(|d| d.as_u64()).unwrap_or(0) > 0 {
                format!(
                    " (retried {})",
                    e.get("retries").and_then(|d| d.as_u64()).unwrap_or(0)
                )
            } else {
                String::new()
            },
            e.get("retries").and_then(|d| d.as_u64()).unwrap_or(0),
            e.get("finish_reason")
                .and_then(|d| d.as_str())
                .unwrap_or(""),
            e.get("duration_ms").and_then(|d| d.as_u64()).unwrap_or(0),
            if e.get("stream").and_then(|d| d.as_bool()).unwrap_or(false) {
                " stream"
            } else {
                ""
            },
        ),
        "retry" => format!(
            "[{ts}] retry attempt={}/{} {} delay={}ms{}",
            e.get("attempt").and_then(|d| d.as_u64()).unwrap_or(0),
            e.get("max_attempts").and_then(|d| d.as_u64()).unwrap_or(0),
            match e.get("status").and_then(|d| d.as_u64()) {
                Some(st) => format!("status={st}"),
                None => format!(
                    "transport_error={}",
                    e.get("transport_error")
                        .and_then(|d| d.as_str())
                        .unwrap_or("")
                ),
            },
            e.get("delay_ms").and_then(|d| d.as_u64()).unwrap_or(0),
            e.get("reason")
                .and_then(|d| d.as_str())
                .map(|r| format!(" reason={}", clip(r, 120)))
                .unwrap_or_default(),
        ),
        "overflow_recovery" => format!(
            "[{ts}] overflow_recovery messages {}→{} budget={} chars: {}",
            e.get("messages_before")
                .and_then(|d| d.as_u64())
                .unwrap_or(0),
            e.get("messages_after")
                .and_then(|d| d.as_u64())
                .unwrap_or(0),
            e.get("context_budget_chars")
                .and_then(|d| d.as_u64())
                .unwrap_or(0),
            clip(e.get("error").and_then(|d| d.as_str()).unwrap_or(""), 160),
        ),
        "runtime_config" => format!(
            "[{ts}] runtime provider={} (src {}) model={} (src {}) endpoint={} (src {}) stream={} retries={} context={} chars/{} tok sandbox={}",
            e.get("provider").and_then(|d| d.as_str()).unwrap_or("?"),
            e.get("provider_source")
                .and_then(|d| d.as_str())
                .unwrap_or("?"),
            e.get("model").and_then(|d| d.as_str()).unwrap_or("?"),
            e.get("model_source")
                .and_then(|d| d.as_str())
                .unwrap_or("?"),
            e.get("base_url").and_then(|d| d.as_str()).unwrap_or("?"),
            e.get("base_url_source")
                .and_then(|d| d.as_str())
                .unwrap_or("?"),
            e.get("stream").and_then(|d| d.as_bool()).unwrap_or(false),
            e.get("max_retries").and_then(|d| d.as_u64()).unwrap_or(0),
            e.get("context_budget_chars")
                .and_then(|d| d.as_u64())
                .unwrap_or(0),
            e.get("context_tokens")
                .and_then(|d| d.as_u64())
                .unwrap_or(0),
            e.get("sandbox").and_then(|d| d.as_str()).unwrap_or("?"),
        ),
        "config_warning" => format!(
            "[{ts}] config_warning {}",
            e.get("warnings")
                .and_then(|d| d.as_array())
                .map(|a| a.len())
                .unwrap_or(0)
        ),
        other => format!("[{ts}] {other}"),
    }
}

fn cmd_trace(args: &[String]) -> i32 {
    let p = match parse_args(
        args,
        &[("--help", "-h"), ("--json", "")],
        &[("--workspace", "-C"), ("--limit", "")],
    ) {
        Ok(p) => p,
        Err(e) => {
            ui::err(&e);
            return 2;
        }
    };
    if p.flag("--help") {
        println!(
            "USAGE: uh trace [session-id|latest] [--limit N] [--json] [--workspace PATH]\n\nWith no session, list sessions. With a session id (or `latest`), show its event trace: messages, tool results, hooks, todos, compactions, turn summaries. The full JSONL log lives in .harness/sessions/<id>.jsonl."
        );
        return 0;
    }
    let root = match workspace_root(p.workspace()) {
        Ok(r) => r,
        Err(e) => {
            ui::err(&e);
            return 1;
        }
    };
    let paths = HarnessPaths::new(&root);
    let limit = p
        .value("--limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(40)
        .clamp(1, 1000);
    let target = p.positionals.first().map(|s| s.as_str());
    if target.is_none() || target == Some("sessions") || target == Some("list") {
        let sessions = memory::list_sessions(&paths);
        let sessions: Vec<_> = sessions.into_iter().take(limit).collect();
        if p.flag("--json") {
            println!(
                "{}",
                serde_json::to_string_pretty(&sessions).unwrap_or_else(|_| "[]".into())
            );
        } else if sessions.is_empty() {
            println!("No sessions yet. Run `uh launch` to start one.");
        } else {
            ui::header("Sessions");
            println!("{}", memory::format_session_summaries(&sessions));
        }
        return 0;
    }
    let id = if target == Some("latest") {
        match memory::latest_session_id(&paths) {
            Some(id) => id,
            None => {
                ui::err("No sessions yet.");
                return 1;
            }
        }
    } else {
        target.unwrap_or_default().to_string()
    };
    if !memory::session_exists(&paths, &id) {
        ui::err(&format!(
            "session not found: {id} (run `uh trace` to list sessions)"
        ));
        return 1;
    }
    let events = memory::read_session_events(&paths, &id);
    let total = events.len();
    let start = total.saturating_sub(limit);
    if p.flag("--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &json!({"session": id, "total_events": total, "events": &events[start..]})
            )
            .unwrap_or_else(|_| "{}".into())
        );
        return 0;
    }
    ui::header(&format!("Trace — {id}"));
    println!(
        "{}",
        ui::dim(&format!(
            "showing last {} of {total} event(s) · log: {}",
            total - start,
            rel_display(&root, &paths.sessions.join(format!("{id}.jsonl")))
        ))
    );
    for e in &events[start..] {
        println!("{}", format_trace_event(e));
    }
    0
}

// ---------------------------------------------------------------------------
// entry point
// ---------------------------------------------------------------------------

const KNOWN_SUBCOMMANDS: &[&str] = &[
    "init",
    "launch",
    "run",
    "chat",
    "understand",
    "scan",
    "build",
    "test",
    "verify",
    "play",
    "plays",
    "providers",
    "provider",
    "profile",
    "profiles",
    "model",
    "keys",
    "key",
    "models",
    "auth",
    "secrets",
    "secret",
    "hierarchy",
    "team",
    "eval",
    "memory",
    "remember",
    "recall",
    "correct",
    "corrections",
    "gap",
    "mind",
    "scout",
    "attract",
    "bench",
    "adopted",
    "constructor",
    "skill",
    "skills",
    "hooks",
    "hook",
    "trust",
    "mcp",
    "status",
    "audit",
    "ladder",
    "doctor",
    "update",
    "trace",
    "sessions",
    "gc",
    "restore",
    "tasks",
    "task",
    "learn",
    "campaign",
    "campaigns",
    "dashboard",
    "dash",
    "capabilities",
    "capability",
    "completions",
];
const GLOBAL_VALUE_FLAGS: &[&str] = &[
    "--workspace",
    "-C",
    "--provider",
    "--model",
    "--base-url",
    "--role",
    "--sandbox",
    "--max-steps",
    "--max-retries",
    "--session",
    "--days",
    "--tags",
    "--limit",
    "--note",
    "--suite",
    "--session",
    "--gap",
    "--hour",
    "--targets",
];
const GLOBAL_BOOL_FLAGS: &[&str] = &[
    "--yes",
    "-y",
    "--read-only",
    "--quiet",
    "--stream",
    "--sandbox-network",
    "--resume",
    "--new",
    "--json",
    "--dry-run",
    "--save",
    "--list",
    "--reset",
    "--fix",
    "--build",
    "--allow-write",
    "--allow-exec",
    "--print-config",
    "--revoke",
    "--force",
    "--check",
    "--apply",
    "--no-init",
    "--allow-home",
    "--explore-only",
    "--no-explore",
    "--eligible",
];

/// Split `uh --workspace X understand --json` into `uh understand --workspace X --json`.
fn reorder_global_flags(args: &[String]) -> Option<Vec<String>> {
    let first = args.first()?.as_str();
    if !first.starts_with('-') || first == "--" {
        return None;
    }
    let mut leading: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if let Some((k, _)) = a.split_once('=') {
            if GLOBAL_VALUE_FLAGS.contains(&k) || GLOBAL_BOOL_FLAGS.contains(&k) {
                leading.push(args[i].clone());
                i += 1;
                continue;
            }
        }
        if GLOBAL_VALUE_FLAGS.contains(&a) {
            if i + 1 >= args.len() {
                return None;
            }
            leading.push(a.to_string());
            leading.push(args[i + 1].clone());
            i += 2;
            continue;
        }
        if a.starts_with('-') {
            if GLOBAL_BOOL_FLAGS.contains(&a) {
                leading.push(a.to_string());
                i += 1;
                continue;
            }
            return None;
        }
        if KNOWN_SUBCOMMANDS.contains(&a) {
            let mut out = vec![a.to_string()];
            out.extend(leading);
            out.extend(args[i + 1..].iter().cloned());
            return Some(out);
        }
        return None;
    }
    let _ = &mut leading;
    None
}

fn is_protected_location(root: &Path) -> bool {
    if root == Path::new("/") {
        return true;
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    home.and_then(|h| std::fs::canonicalize(h).ok())
        .map(|h| h == root)
        .unwrap_or(false)
}

pub fn run(args: Vec<String>) -> i32 {
    if args.is_empty() {
        return cmd_launch(&[]);
    }
    let first = args[0].as_str();
    if first != "--help" && first != "-h" && first != "--version" && first != "-V" {
        if let Some(reordered) = reorder_global_flags(&args) {
            return run(reordered);
        }
    }
    let rest = &args[1..];
    match first {
        "--help" | "-h" | "help" => {
            println!("{}", help_text());
            return 0;
        }
        "--version" | "-V" | "version" => {
            println!("ultimate-harness {VERSION} (binary: uh)");
            return 0;
        }
        _ => {}
    }
    if first.starts_with('-') {
        return cmd_launch(&args);
    }
    match first {
        "init" => cmd_init(rest),
        "launch" | "run" | "chat" => cmd_launch(rest),
        "understand" | "scan" => cmd_understand(rest),
        "build" => cmd_build_like("build", rest),
        "test" => cmd_build_like("test", rest),
        "verify" => cmd_verify(rest),
        "play" | "plays" => cmd_play(rest),
        "providers" | "provider" => cmd_providers(rest),
        "model" => cmd_model(rest),
        "models" => cmd_models(rest),
        "keys" | "key" | "auth" | "secrets" | "secret" => cmd_keys(rest),
        "site" | "sites" | "connect" => cmd_site(rest),
        "self" | "self-improve" => cmd_self(rest),
        "hierarchy" | "team" => cmd_hierarchy(rest),
        "company" | "companies" => crate::company::run_cli(rest),
        "eval" => crate::eval::run_cli(rest),
        "memory" => cmd_memory(rest),
        "gc" => cmd_gc(rest),
        "restore" => cmd_restore(rest),
        "tasks" | "task" => cmd_tasks(rest),
        "learn" => cmd_learn(rest),
        "campaign" | "campaigns" => cmd_campaign(rest),
        "dashboard" | "dash" => dashboard::run_cli(rest),
        "capabilities" | "capability" => cmd_capabilities(rest),
        "completions" => cmd_completions(rest),
        "gap" => cmd_gap(rest),
        "codemap" | "code-map" => cmd_codemap(rest),
        "mind" => cmd_mind(rest),
        "scout" => cmd_scout(rest),
        "attract" => cmd_attract(rest),
        "bench" => cmd_bench(rest),
        "constructor" => cmd_constructor(rest),
        "adopted" => crate::adopted::cli_dispatch(rest),
        "remember" => {
            let mut a = vec!["add".to_string()];
            a.extend_from_slice(rest);
            cmd_memory(&a)
        }
        "correct" => cmd_correct(rest),
        "corrections" => cmd_corrections(rest),
        "recall" => {
            let mut a = vec!["search".to_string()];
            a.extend_from_slice(rest);
            cmd_memory(&a)
        }
        "skill" | "skills" => cmd_skill(rest),
        "hooks" | "hook" => cmd_hooks(rest),
        "trust" => cmd_trust(rest),
        "profile" | "profiles" => cmd_profile(rest),
        "mcp" => cmd_mcp(rest),
        "status" => cmd_status(rest),
        "audit" => cmd_audit(rest),
        "ladder" => cmd_ladder(rest),
        "doctor" => cmd_doctor(rest),
        "update" => cmd_update(rest),
        "trace" | "sessions" => cmd_trace(rest),
        other => {
            ui::err(&format!("unknown command `{other}`"));
            eprintln!(
                "Run `uh --help` for the command list, or `uh launch \"task\"` for a one-shot agent run."
            );
            2
        }
    }
}
