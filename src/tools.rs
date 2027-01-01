//! Tool registry and guarded execution pipeline.
//!
//! Pipeline: approval mode -> risk/containment checks -> (agent hooks) ->
//! implementation -> result. File mutations are workspace-contained, reject
//! symlinks, and keep a last-write backup under .harness/checkpoints/<session>/.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::config::{AutonomyProfile, HarnessPaths};
use crate::detect::{self, ProjectInfo};
use crate::exec::run_shell_sandboxed;
use crate::hooks;
use crate::memory;
use crate::sandbox::{ResolvedSandbox, SandboxMode};
use crate::skills;
use crate::ui;
use crate::util::{
    head_tail_chars, rel_display, resolve_existing_dir, resolve_existing_file, resolve_for_write,
    run_git, sha256_hex, slugify, tail_chars, truncate_chars, write_atomic,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalMode {
    Ask,
    Auto,
    ReadOnly,
}

impl ApprovalMode {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "yes" | "allow" | "yolo" => ApprovalMode::Auto,
            "read-only" | "readonly" | "plan" | "deny" => ApprovalMode::ReadOnly,
            _ => ApprovalMode::Ask,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ApprovalMode::Ask => "ask",
            ApprovalMode::Auto => "auto",
            ApprovalMode::ReadOnly => "read-only",
        }
    }
}

/// Combine CLI flags, project config, trust, and the workspace autonomy profile
/// into the effective mode. One trust boundary (`developer`) auto-approves
/// workspace work inside the sandbox; locked/untrusted config cannot loosen it.
pub fn effective_approval_with_profile(
    config_value: &str,
    trusted: bool,
    profile: AutonomyProfile,
    yes: bool,
    read_only: bool,
) -> ApprovalMode {
    if read_only || profile == AutonomyProfile::Plan {
        return ApprovalMode::ReadOnly;
    }
    if yes {
        return ApprovalMode::Auto;
    }
    if trusted && profile == AutonomyProfile::Developer {
        // A trusted project config can still tighten to read-only; ask/auto both
        // resolve to developer auto inside the sandbox.
        if ApprovalMode::parse(config_value) == ApprovalMode::ReadOnly {
            return ApprovalMode::ReadOnly;
        }
        return ApprovalMode::Auto;
    }
    let configured = ApprovalMode::parse(config_value);
    if configured == ApprovalMode::Auto && !trusted {
        return ApprovalMode::Ask;
    }
    configured
}

/// Legacy helper for callers/tests without a workspace profile.
pub fn effective_approval(
    config_value: &str,
    trusted: bool,
    yes: bool,
    read_only: bool,
) -> ApprovalMode {
    if read_only {
        return ApprovalMode::ReadOnly;
    }
    if yes {
        return ApprovalMode::Auto;
    }
    let configured = ApprovalMode::parse(config_value);
    if configured == ApprovalMode::Auto && !trusted {
        return ApprovalMode::Ask;
    }
    configured
}

/// Returns the approval to actually use plus an optional warning.
/// `requested` = CLI override if any, else config policy mode.
pub fn guard_unsandboxed_auto(
    approval: ApprovalMode,
    requested: SandboxMode,
    resolved: SandboxMode,
    yes: bool,
) -> (ApprovalMode, Option<String>) {
    if approval == ApprovalMode::Auto
        && requested == SandboxMode::Auto
        && resolved == SandboxMode::None
    {
        let warning = if yes {
            "No sandbox backend available (sandbox=auto resolved to none); commands would run directly on this machine. --yes keeps auto approval for this run without a sandbox. Install bubblewrap (Linux) or pass --sandbox none to accept unsandboxed auto mode."
                .to_string()
        } else {
            "No sandbox backend available (sandbox=auto resolved to none); commands would run directly on this machine. Approval downgraded to ask. Install bubblewrap (Linux) or pass --sandbox none to accept unsandboxed auto mode."
                .to_string()
        };
        if yes {
            (ApprovalMode::Auto, Some(warning))
        } else {
            (ApprovalMode::Ask, Some(warning))
        }
    } else {
        (approval, None)
    }
}

/// Unattended workers (campaign / Constructor) cannot downgrade to Ask because
/// nobody is there to answer prompts; refuse to start when auto resolved to none.
pub fn unattended_unsandboxed_error(
    requested: SandboxMode,
    resolved: SandboxMode,
) -> Result<(), String> {
    if requested == SandboxMode::Auto && resolved == SandboxMode::None {
        return Err(
            "No sandbox backend available (sandbox=auto resolved to none); refusing to start unattended workers because commands would run directly on this machine without approval. Install bubblewrap (Linux) or pass --sandbox none to accept unsandboxed auto mode."
                .to_string(),
        );
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct ToolContext {
    pub paths: HarnessPaths,
    pub approval: ApprovalMode,
    pub trusted: bool,
    pub session_id: String,
    pub sandbox: ResolvedSandbox,
}

impl ToolContext {
    pub fn root(&self) -> &Path {
        &self.paths.root
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TodoItem {
    pub text: String,
    pub status: String,
}

#[derive(Clone, Debug)]
pub struct ToolResult {
    pub content: String,
    pub is_error: bool,
    pub todo_items: Option<Vec<TodoItem>>,
    pub mutated: bool,
    pub unknown_tool: bool,
}

impl ToolResult {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            todo_items: None,
            mutated: false,
            unknown_tool: false,
        }
    }

    pub fn err(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            todo_items: None,
            mutated: false,
            unknown_tool: false,
        }
    }

    pub fn mutated(mut self) -> Self {
        self.mutated = true;
        self
    }

    pub fn mark_unknown_tool(mut self) -> Self {
        self.unknown_tool = true;
        self
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CustomTool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub command: String,
    #[serde(default)]
    pub input_schema: Option<Value>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub cwd: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CustomToolsFile {
    #[serde(default)]
    tools: Vec<CustomTool>,
}

fn validate_custom_tool(t: &CustomTool) -> Result<(), String> {
    let name = t.name.trim();
    if name.is_empty()
        || name.len() > 40
        || !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(format!(
            "custom tool name `{}` must be 1-40 chars of lowercase ascii letters, digits, or `_`",
            t.name
        ));
    }
    if t.command.trim().is_empty() {
        return Err(format!("custom tool `{name}` needs a non-empty `command`"));
    }
    if t.command.len() > 4000 {
        return Err(format!(
            "custom tool `{name}` command is too long (max 4000 chars)"
        ));
    }
    if let Some(schema) = &t.input_schema {
        if !schema.is_object() {
            return Err(format!(
                "custom tool `{name}` `input_schema` must be a JSON object"
            ));
        }
    }
    if let Some(timeout) = t.timeout_secs {
        if timeout == 0 || timeout > 3600 {
            return Err(format!(
                "custom tool `{name}` timeout_secs must be 1..=3600"
            ));
        }
    }
    if let Some(cwd) = &t.cwd {
        let p = Path::new(cwd);
        if cwd.trim().is_empty() || p.is_absolute() {
            return Err(format!(
                "custom tool `{name}` cwd must be a workspace-relative path"
            ));
        }
        if p.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            return Err(format!(
                "custom tool `{name}` cwd must stay inside the workspace"
            ));
        }
    }
    Ok(())
}

/// Load and validate `.harness/tools.json` custom command tools. Missing file
/// means no custom tools; malformed manifests are rejected with a clear error.
pub fn load_custom_tools(paths: &HarnessPaths) -> Result<Vec<CustomTool>, String> {
    let path = paths.dir.join("tools.json");
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let file: CustomToolsFile =
        serde_json::from_str(&text).map_err(|e| format!("invalid {}: {e}", path.display()))?;
    let mut seen = std::collections::HashSet::new();
    for t in &file.tools {
        validate_custom_tool(t)?;
        let key = t.name.trim().to_string();
        if !seen.insert(key.clone()) {
            return Err(format!(
                "duplicate custom tool `{key}` in .harness/tools.json"
            ));
        }
    }
    Ok(file.tools)
}

/// Built-in tool definitions plus custom tools from `.harness/tools.json`
/// (exposed to the model as `custom_<name>`).
pub fn tool_definitions_for(paths: &HarnessPaths) -> Result<Vec<ToolDefinition>, String> {
    let mut defs = tool_definitions();
    let codemap_enabled = crate::codemap::options_for_paths(paths).is_some();
    if !codemap_enabled {
        defs.retain(|d| !d.name.starts_with("code_"));
    }
    for t in load_custom_tools(paths)? {
        let desc = if t.description.trim().is_empty() {
            format!(
                "Custom project tool `{}` that runs a sandboxed command.",
                t.name
            )
        } else {
            format!(
                "{} (custom project tool; runs a sandboxed command with approval gating)",
                t.description.trim()
            )
        };
        defs.push(ToolDefinition {
            name: format!("custom_{}", t.name),
            description: desc,
            input_schema: t.input_schema.clone().unwrap_or_else(
                || json!({"type": "object", "properties": {}, "additionalProperties": false}),
            ),
        });
    }
    Ok(defs)
}

fn shell_quote_arg(v: &str) -> String {
    format!("'{}'", v.replace('\'', "'\\''"))
}

fn expand_custom_template(template: &str, args: &Value) -> Result<String, String> {
    let obj = args
        .as_object()
        .ok_or_else(|| "custom tool arguments must be a JSON object".to_string())?;
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    loop {
        let Some(start) = rest.find("{{") else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            return Err(
                "unclosed `{{...}}` placeholder in custom tool command template".to_string(),
            );
        };
        let key = after[..end].trim();
        if key.is_empty() {
            return Err("empty `{{}}` placeholder in custom tool command template".to_string());
        }
        let Some(value) = obj.get(key) else {
            return Err(format!(
                "missing required argument `{key}` for custom tool command template"
            ));
        };
        let raw = match value {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            _ => {
                return Err(format!(
                    "argument `{key}` must be a string, number, or boolean to substitute into a command"
                ));
            }
        };
        out.push_str(&shell_quote_arg(&raw));
        rest = &after[end + 2..];
    }
    Ok(out)
}

fn handle_custom_tool(ctx: &ToolContext, exposed_name: &str, args: &Value) -> ToolResult {
    let raw_name = exposed_name.trim_start_matches("custom_");
    let root_canon = match root_canon(ctx) {
        Ok(r) => r,
        Err(e) => return ToolResult::err(e),
    };
    let tools = match load_custom_tools(&ctx.paths) {
        Ok(t) => t,
        Err(e) => return ToolResult::err(e),
    };
    let Some(tool) = tools.into_iter().find(|t| t.name == raw_name) else {
        return ToolResult::err(format!(
            "Unknown custom tool `{exposed_name}` (not in .harness/tools.json)"
        ));
    };
    let expanded = match expand_custom_template(&tool.command, args) {
        Ok(c) => c,
        Err(e) => return ToolResult::err(e),
    };
    let mut full_command = expanded;
    let mut cwd_desc = ".".to_string();
    if let Some(cwd) = &tool.cwd {
        match resolve_existing_dir(ctx.root(), &root_canon, cwd) {
            Ok((_path, rel)) => {
                cwd_desc = rel.clone();
                full_command = format!("cd -- {} && {}", shell_quote_arg(&rel), full_command);
            }
            Err(e) => return ToolResult::err(format!("custom tool cwd: {e}")),
        }
    }
    let timeout = tool.timeout_secs.unwrap_or(60).clamp(1, 3600);
    let detail = format!(
        "custom tool: {raw_name}
cwd: {cwd_desc}
timeout: {timeout}s
command: {full_command}
source: .harness/tools.json (project-defined, sandboxed)"
    );
    if let Err(e) = approve(
        ctx,
        &format!("run custom tool `{raw_name}`"),
        &detail,
        "custom tool execution",
    ) {
        return ToolResult::err(e);
    }
    let out = run_shell_sandboxed(
        ctx.root(),
        &full_command,
        timeout,
        false,
        None,
        &[],
        &ctx.sandbox,
    );
    let combined = out.combined();
    let shown = if combined.trim().is_empty() {
        "(no output)".to_string()
    } else {
        head_tail_chars(combined.trim_end(), 2500, 4500)
    };
    let text = format!(
        "[custom tool {raw_name}] $ {full_command}\n{shown}\n[{} in {:.1}s]",
        out.summary_line(),
        out.duration_ms as f64 / 1000.0
    );
    if out.success() {
        ToolResult::ok(text).mutated()
    } else {
        ToolResult::err(text)
    }
}

fn def(name: &str, description: &str, input_schema: Value) -> ToolDefinition {
    ToolDefinition {
        name: name.to_string(),
        description: description.to_string(),
        input_schema,
    }
}

fn obj(props: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": props,
        "required": required,
        "additionalProperties": false,
    })
}

/// Complete tool registry (used by the agent and MCP server).
pub fn tool_definitions() -> Vec<ToolDefinition> {
    vec![
        def(
            "project_map",
            "Refresh the deterministic project scan (languages, stacks, build/test commands, entrypoints, symbols, git state) and return a compact map.",
            obj(json!({}), &[]),
        ),
        def(
            "list_files",
            "List workspace files under a directory, respecting ignored build/vendor directories.",
            obj(
                json!({
                    "path": {"type": "string", "description": "Workspace-relative directory (default '.')"},
                    "depth": {"type": "integer", "description": "Maximum recursion depth (default 3, max 8)"},
                    "max_entries": {"type": "integer", "description": "Maximum entries to return (default 300, max 1000)"}
                }),
                &[],
            ),
        ),
        def(
            "read_file",
            "Read a workspace text file with 1-based line numbers. Defaults to the first 400 lines; use start_line/end_line to page.",
            obj(
                json!({
                    "path": {"type": "string", "description": "Workspace-relative file path"},
                    "start_line": {"type": "integer", "description": "First line to return (1-based, default 1)"},
                    "end_line": {"type": "integer", "description": "Last line to return (inclusive, max 800 lines per call)"}
                }),
                &["path"],
            ),
        ),
        def(
            "search_files",
            "Literal text search across workspace files. Returns path:line: matching line, up to a cap.",
            obj(
                json!({
                    "query": {"type": "string", "description": "Literal text to search for (non-empty)"},
                    "path": {"type": "string", "description": "Optional workspace-relative directory or file to limit search"},
                    "case_sensitive": {"type": "boolean", "description": "Match case exactly (default false)"},
                    "max_results": {"type": "integer", "description": "Maximum matching lines (default 80, max 200)"}
                }),
                &["query"],
            ),
        ),
        def(
            "write_file",
            "Create or overwrite a workspace file with full content. Requires approval unless --yes. Keeps a backup of existing files.",
            obj(
                json!({
                    "path": {"type": "string", "description": "Workspace-relative file path"},
                    "content": {"type": "string", "description": "Complete new file content"},
                    "reason": {"type": "string", "description": "Short reason for the change"}
                }),
                &["path", "content"],
            ),
        ),
        def(
            "edit_file",
            "Replace exact text in an existing workspace file. `old` must match uniquely unless replace_all is true. Requires approval unless --yes. Keeps a backup.",
            obj(
                json!({
                    "path": {"type": "string", "description": "Workspace-relative file path"},
                    "old": {"type": "string", "description": "Exact existing text to replace"},
                    "new": {"type": "string", "description": "Replacement text"},
                    "replace_all": {"type": "boolean", "description": "Replace every occurrence (default false)"},
                    "reason": {"type": "string", "description": "Short reason for the change"}
                }),
                &["path", "old", "new"],
            ),
        ),
        def(
            "run_command",
            "Run a shell command in the workspace root. Always needs human approval (unless --yes); destructive patterns are denied outright. Prefer run_build/run_test/run_lint.",
            obj(
                json!({
                    "command": {"type": "string", "description": "Shell command executed with `sh -c`"},
                    "timeout_secs": {"type": "integer", "description": "Timeout in seconds (default 120, max 600)"}
                }),
                &["command"],
            ),
        ),
        def(
            "run_build",
            "Run the detected build command for the primary stack and return its exit status and output.",
            obj(json!({}), &[]),
        ),
        def(
            "run_test",
            "Run the detected test command for the primary stack and return its exit status and output.",
            obj(json!({}), &[]),
        ),
        def(
            "run_lint",
            "Run the detected lint command for the primary stack, if one is configured.",
            obj(json!({}), &[]),
        ),
        def(
            "git_status",
            "Show short git status (branch and changed files) for the workspace.",
            obj(json!({}), &[]),
        ),
        def(
            "git_diff",
            "Show the git diff for the workspace or one workspace-relative file (unified context, capped).",
            obj(
                json!({
                    "path": {"type": "string", "description": "Optional workspace-relative file path"},
                    "staged": {"type": "boolean", "description": "Show staged changes instead of unstaged (default false)"}
                }),
                &[],
            ),
        ),
        def(
            "remember",
            "Save a durable project fact or correction to project memory. Never store secrets.",
            obj(
                json!({
                    "text": {"type": "string", "description": "Concise durable fact (max 4000 chars)"},
                    "tags": {"type": "array", "items": {"type": "string"}, "description": "Optional lowercase tags"}
                }),
                &["text"],
            ),
        ),
        def(
            "record_correction",
            "Record a user correction (mistake + real fix) in the project corrections log. The second occurrence flags fixing the source (check/test/script first, skill second, rule last). Never store secrets.",
            obj(
                json!({
                    "mistake": {"type": "string", "description": "Concise description of what went wrong"},
                    "fix": {"type": "string", "description": "The durable fix or rule to follow instead"},
                    "source": {"type": "string", "description": "Optional source: user, verify, hook, agent (default user)"}
                }),
                &["mistake"],
            ),
        ),
        def(
            "recall",
            "Search project memory for relevant durable facts. Empty query returns the most recent facts.",
            obj(
                json!({
                    "query": {"type": "string", "description": "Search terms (optional)"},
                    "limit": {"type": "integer", "description": "Maximum facts (default 6, max 20)"}
                }),
                &[],
            ),
        ),
        def(
            "search_history",
            "Search persisted session history (JSONL event logs) for a case-insensitive substring. Returns matching event lines, newest sessions first. Read-only; useful for finding past failures, commands, and decisions.",
            obj(
                json!({
                    "query": {"type": "string", "description": "Case-insensitive substring to search for in session logs"},
                    "max_results": {"type": "integer", "description": "Maximum matching lines to return (default 20, max 100)"}
                }),
                &["query"],
            ),
        ),
        def(
            "todo_write",
            "Replace the session todo list. Use for multi-step tasks; statuses are pending, in_progress, or done.",
            obj(
                json!({
                    "items": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "text": {"type": "string"},
                                "status": {"type": "string", "enum": ["pending", "in_progress", "done"]}
                            },
                            "required": ["text", "status"],
                            "additionalProperties": false
                        }
                    }
                }),
                &["items"],
            ),
        ),
        def(
            "load_skill",
            "Load the full instructions for a named skill listed in the system prompt's skills index.",
            obj(
                json!({"name": {"type": "string", "description": "Skill name, e.g. plan, debug, verify, review, project"}}),
                &["name"],
            ),
        ),
        def(
            "save_skill",
            "Save a reusable project skill from a procedure the user taught: when to use it, ordered steps, what it must never do, and what proof counts. Creates/updates .harness/skills/<name>.md; prefer updating an existing skill over near-duplicates. Never store secrets.",
            obj(
                json!({
                    "name": {"type": "string", "description": "kebab-case skill name (max 64 chars)"},
                    "description": {"type": "string", "description": "One-line description for the skills index (max 200 chars)"},
                    "when": {"type": "string", "description": "When to use this skill (trigger, phrase, or time)"},
                    "steps": {"type": "array", "items": {"type": "string"}, "description": "Ordered steps (1-20); a newline-separated string is also accepted"},
                    "never": {"type": "string", "description": "What the skill must never do"},
                    "proof": {"type": "string", "description": "What counts as proof the task is done"},
                    "body": {"type": "string", "description": "Optional extra notes/instructions"}
                }),
                &["name", "description", "when", "steps"],
            ),
        ),
        def(
            "mind_query",
            "Search the persistent user-level Mind graph (capabilities, skills, gaps, project notes) for relevant nodes. Read-only: never writes to the Mind.",
            obj(
                json!({
                    "query": {"type": "string", "description": "Search terms (empty returns highest-demand/recent nodes)"},
                    "kind": {"type": "string", "enum": ["capability", "gap", "candidate", "sheet", "project", "skill", "fact"], "description": "Optional node kind filter"},
                    "limit": {"type": "integer", "description": "Maximum nodes to return (default 8, max 20)"}
                }),
                &["query"],
            ),
        ),
        def(
            "report_gap",
            "Record a missing capability, tool, or repeated workflow gap in the persistent user-level Mind graph. Denied in read-only mode.",
            obj(
                json!({
                    "title": {"type": "string", "description": "Short description of the missing capability or workflow gap"},
                    "body": {"type": "string", "description": "Optional details: what was tried and why it fell short"}
                }),
                &["title"],
            ),
        ),
        def(
            "code_find",
            "Find code symbols (functions, methods, structs, classes, tests) by name or keyword in the local Code Map. Returns signatures with file:line; prefer this over listing directories or reading files.",
            obj(
                json!({
                    "query": {"type": "string", "description": "Symbol name or keyword (substring; exact and prefix names rank first)"},
                    "limit": {"type": "integer", "description": "Maximum symbols (default 10, max 50)"}
                }),
                &["query"],
            ),
        ),
        def(
            "code_explore",
            "Explore one symbol in the local Code Map: definition snippet, one-hop callers and callees, blast radius and covering tests. Use before opening a file.",
            obj(
                json!({"query": {"type": "string", "description": "Symbol name, id, or file:name"}}),
                &["query"],
            ),
        ),
        def(
            "code_callers",
            "Find callers of a symbol in the local Code Map, up to N hops, with file:line and whether each edge is compiler-verified.",
            obj(
                json!({
                    "query": {"type": "string", "description": "Symbol name or id"},
                    "hops": {"type": "integer", "description": "Reverse call depth (default 2, max 6)"}
                }),
                &["query"],
            ),
        ),
        def(
            "code_impact",
            "Blast radius for a symbol or file: dependents by hop in the local Code Map plus affected tests and a filtered test command (or run_all when the map cannot decide).",
            obj(
                json!({
                    "query": {"type": "string", "description": "Symbol name/id or workspace-relative file path"},
                    "depth": {"type": "integer", "description": "Dependent depth (default 3, max 6)"}
                }),
                &["query"],
            ),
        ),
        def(
            "code_tests",
            "Select the covering tests for a symbol or workspace-relative file using the local Code Map, with a filtered command. Falls back to run_all=true when manifests/build files or unknown files changed.",
            obj(
                json!({"query": {"type": "string", "description": "Symbol name/id or workspace-relative file path"}}),
                &["query"],
            ),
        ),
        def(
            "delegate",
            "Delegate a self-contained coding task to a child agent session in an isolated git worktree/branch. Uses the configured hierarchy worker model by default (if set), otherwise inherits the parent model. Returns evidence and changed files without modifying the parent workspace; merge later with `uh tasks merge <id>`.",
            obj(
                json!({
                    "task": {"type": "string", "description": "Clear, self-contained task for the child agent"},
                    "role": {"type": "string", "description": "Optional role for model routing (director/worker hierarchy or plan/edit/review from trusted config roles.*)"},
                    "max_steps": {"type": "integer", "description": "Child model-call steps budget (default 4, max 16)"}
                }),
                &["task"],
            ),
        ),
    ]
}

/// Tools safe to expose over MCP by default (read-only + deterministic scan).
pub fn mcp_read_tools() -> Vec<&'static str> {
    vec![
        "project_map",
        "list_files",
        "read_file",
        "search_files",
        "git_status",
        "git_diff",
        "recall",
        "search_history",
        "load_skill",
        "mind_query",
        "code_find",
        "code_explore",
        "code_callers",
        "code_impact",
        "code_tests",
    ]
}

pub fn mcp_write_tools() -> Vec<&'static str> {
    vec![
        "write_file",
        "edit_file",
        "remember",
        "record_correction",
        "save_skill",
        "report_gap",
    ]
}

pub fn mcp_exec_tools() -> Vec<&'static str> {
    vec!["run_command", "run_build", "run_test", "run_lint"]
}

fn require_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("missing or invalid string argument `{key}`"))
}

fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(|v| v.as_str())
}

fn opt_usize(args: &Value, key: &str) -> Option<usize> {
    args.get(key).and_then(|v| v.as_u64()).map(|n| n as usize)
}

fn opt_bool(args: &Value, key: &str) -> Option<bool> {
    args.get(key).and_then(|v| v.as_bool())
}

fn root_canon(ctx: &ToolContext) -> Result<PathBuf, String> {
    fs::canonicalize(ctx.root()).map_err(|e| format!("cannot open workspace: {e}"))
}

fn approve(ctx: &ToolContext, action: &str, detail: &str, deny_reason: &str) -> Result<(), String> {
    match ctx.approval {
        ApprovalMode::Auto => Ok(()),
        ApprovalMode::ReadOnly => Err(format!("{deny_reason} (approval mode is read-only)")),
        ApprovalMode::Ask => {
            ui::warn(&format!("Approval required: {action}"));
            if !detail.trim().is_empty() {
                println!("{}", ui::dim(&truncate_chars(detail.trim(), 2500)));
            }
            if ui::confirm(&format!("Allow {action}?")) {
                Ok(())
            } else {
                Err(format!("User denied {action}"))
            }
        }
    }
}

fn read_state_path(ctx: &ToolContext) -> Option<PathBuf> {
    if ctx.approval == ApprovalMode::ReadOnly
        || ctx.session_id.is_empty()
        || !ctx
            .session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    Some(
        ctx.paths
            .state
            .join("reads")
            .join(format!("{}.json", ctx.session_id)),
    )
}

fn load_read_hashes(ctx: &ToolContext) -> HashMap<String, String> {
    let Some(p) = read_state_path(ctx) else {
        return HashMap::new();
    };
    fs::read_to_string(p)
        .ok()
        .and_then(|t| serde_json::from_str::<HashMap<String, String>>(&t).ok())
        .unwrap_or_default()
}

fn record_read_hash(ctx: &ToolContext, rel: &str, bytes: &[u8]) {
    let Some(p) = read_state_path(ctx) else {
        return;
    };
    let mut map = load_read_hashes(ctx);
    map.insert(rel.to_string(), sha256_hex(bytes));
    if let Ok(text) = serde_json::to_string_pretty(&map) {
        let _ = write_atomic(&p, format!("{text}\n").as_bytes());
    }
}

fn check_base_hash(ctx: &ToolContext, rel: &str, current: &[u8]) -> Result<(), String> {
    let map = load_read_hashes(ctx);
    let current_hash = sha256_hex(current);
    match map.get(rel) {
        Some(h) if h == &current_hash => Ok(()),
        Some(_) => Err(format!(
            "file `{rel}` changed on disk since it was last read; call read_file again before editing or overwriting it"
        )),
        None => Err(format!(
            "read_file must be called on `{rel}` before editing or overwriting it (read-before-edit base hash required)"
        )),
    }
}

fn backup_before_write(ctx: &ToolContext, abs: &Path, rel: &str) -> Result<Option<String>, String> {
    if !abs.is_file() {
        return Ok(None);
    }
    let session = if ctx.session_id.is_empty() {
        "default"
    } else {
        &ctx.session_id
    };
    let backup = ctx.paths.checkpoints.join(session).join(rel);
    let bytes = fs::read(abs).map_err(|e| format!("read existing file for backup: {e}"))?;
    write_atomic(&backup, &bytes)?;
    Ok(Some(rel_display(&ctx.paths.root, &backup)))
}

fn safe_relative_subpath(input: &str) -> Result<String, String> {
    let p = Path::new(input);
    if p.is_absolute() {
        return Err("path must be workspace-relative".to_string());
    }
    for c in p.components() {
        match c {
            Component::Normal(_) => {}
            Component::CurDir => {}
            _ => return Err(format!("path must stay inside the workspace: {input}")),
        }
    }
    Ok(input.to_string())
}

fn command_basename(token: &str) -> &str {
    token.rsplit('/').next().unwrap_or(token)
}

fn is_shell_separator(token: &str) -> bool {
    matches!(token, ";" | "|" | "&" | "(" | ")")
}

fn dangerous_rm_target(raw: &str) -> bool {
    let t = raw.trim();
    if t.is_empty() {
        return false;
    }
    let lower = t.to_ascii_lowercase();
    let trimmed = lower.trim_end_matches('/');
    if trimmed.is_empty() {
        return true; // "/" or "///"
    }
    if matches!(
        trimmed,
        "." | ".." | "~" | "$home" | "${home}" | "~/*" | "$home/*" | "${home}/*"
    ) {
        return true;
    }
    if trimmed.starts_with("/") {
        let first = trimmed
            .trim_start_matches('/')
            .split('/')
            .next()
            .unwrap_or("");
        if first == "*" {
            return true;
        }
        return matches!(
            first,
            "etc"
                | "usr"
                | "bin"
                | "sbin"
                | "lib"
                | "lib64"
                | "boot"
                | "dev"
                | "var"
                | "system"
                | "library"
                | "applications"
                | "opt"
                | "home"
                | "users"
        ) || trimmed == "/";
    }
    false
}

fn root_target(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower == "/" || lower == "/*" || lower == "//" || lower == "//*"
}

/// Reject unambiguously destructive shell commands before any approval prompt.
pub fn command_risk(command: &str) -> Result<(), String> {
    let lower = command.to_ascii_lowercase();
    // Normalize quotes/escapes and split shell separators so flag order,
    // quoting and nested `sh -c` variants cannot bypass the checks.
    let mut spaced = String::with_capacity(lower.len() + 16);
    for ch in lower.chars() {
        match ch {
            '\'' | '"' | '`' | '\\' => {}
            ';' | '|' | '&' | '(' | ')' | '\n' | '\r' | '\t' => {
                spaced.push(' ');
                spaced.push(ch);
                spaced.push(' ');
            }
            _ => spaced.push(ch),
        }
    }
    let tokens: Vec<&str> = spaced.split_whitespace().collect();
    let compact: String = lower
        .chars()
        .filter(|ch| !ch.is_whitespace() && !matches!(ch, '\'' | '"' | '`' | '\\'))
        .collect();
    if compact.contains(":(){") || compact.contains(":|:&") || compact.contains(":() {") {
        return Err("refused destructive command (fork bomb pattern)".to_string());
    }
    if compact.contains("ddif=") || compact.contains("of=/dev/") {
        return Err("refused destructive command (raw block-device write (dd))".to_string());
    }
    if compact.contains("diskutilerase") {
        return Err("refused destructive command (disk erasure)".to_string());
    }
    if lower.contains(">/dev/sd")
        || lower.contains(">/dev/disk")
        || lower.contains(">/dev/nvme")
        || lower.contains(">/dev/hd")
        || lower.contains(">/dev/mmc")
        || lower.contains("> /dev/sd")
    {
        return Err("refused destructive command (writing directly to a block device)".to_string());
    }
    let mut idx = 0usize;
    while idx < tokens.len() {
        let tok = tokens[idx];
        if is_shell_separator(tok) {
            idx += 1;
            continue;
        }
        let base = command_basename(tok);
        if matches!(base, "sudo" | "doas" | "pkexec") {
            return Err(format!(
                "refused command: privilege escalation via {base} is not allowed"
            ));
        }
        if base == "su"
            && tokens
                .get(idx + 1)
                .is_some_and(|next| matches!(*next, "-" | "root" | "-l" | "--login"))
        {
            return Err("refused command: privilege escalation via su is not allowed".to_string());
        }
        if matches!(base, "shutdown" | "reboot" | "poweroff" | "halt") {
            return Err(format!("refused destructive command (system {base})"));
        }
        if base.starts_with("mkfs") || matches!(base, "wipefs" | "fdisk" | "parted") {
            return Err(format!("refused destructive command ({base})"));
        }
        if base == "diskutil"
            && tokens
                .get(idx + 1)
                .is_some_and(|next| next.starts_with("erase"))
        {
            return Err("refused destructive command (disk erasure)".to_string());
        }
        if base == "rm" {
            let mut j = idx + 1;
            let mut recursive = false;
            let mut no_preserve = false;
            let mut targets: Vec<&str> = Vec::new();
            let mut after_dashdash = false;
            while j < tokens.len() && !is_shell_separator(tokens[j]) {
                let arg = tokens[j];
                if !after_dashdash && arg == "--" {
                    after_dashdash = true;
                } else if !after_dashdash && arg.starts_with("--") {
                    if arg == "--recursive" {
                        recursive = true;
                    }
                    if arg == "--no-preserve-root" {
                        no_preserve = true;
                    }
                } else if !after_dashdash && arg.starts_with('-') && arg.len() > 1 {
                    if arg.contains('r') || arg.contains('R') {
                        recursive = true;
                    }
                } else {
                    targets.push(arg);
                }
                j += 1;
            }
            if no_preserve {
                return Err("refused destructive command (--no-preserve-root)".to_string());
            }
            if recursive && targets.iter().any(|t| dangerous_rm_target(t)) {
                return Err(format!(
                    "refused destructive command (recursive delete of protected path `{}`)",
                    targets
                        .iter()
                        .find(|t| dangerous_rm_target(t))
                        .copied()
                        .unwrap_or("")
                ));
            }
        }
        if base == "dd" {
            let mut j = idx + 1;
            while j < tokens.len() && !is_shell_separator(tokens[j]) {
                let arg = tokens[j];
                if arg.starts_with("if=") || arg.starts_with("of=/dev/") {
                    return Err(
                        "refused destructive command (raw block-device write (dd))".to_string()
                    );
                }
                j += 1;
            }
        }
        if base == "mv" {
            let mut j = idx + 1;
            while j < tokens.len() && !is_shell_separator(tokens[j]) {
                if root_target(tokens[j]) {
                    return Err(
                        "refused destructive command (moving the filesystem root)".to_string()
                    );
                }
                j += 1;
            }
        }
        if matches!(base, "chmod" | "chown") {
            let mut j = idx + 1;
            let mut recursive = false;
            let mut targets: Vec<&str> = Vec::new();
            while j < tokens.len() && !is_shell_separator(tokens[j]) {
                let arg = tokens[j];
                if arg.starts_with('-') && arg.len() > 1 {
                    if arg.contains('r') || arg.contains('R') {
                        recursive = true;
                    }
                } else if !arg
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '=' || c == '+' || c == '-')
                {
                    targets.push(arg);
                }
                j += 1;
            }
            if recursive && targets.iter().any(|t| dangerous_rm_target(t)) {
                return Err(format!(
                    "refused destructive command (recursive {base} on protected path)"
                ));
            }
        }
        if base == "kill" {
            let mut j = idx + 1;
            let mut has_kill9 = false;
            let mut has_minus1 = false;
            while j < tokens.len() && !is_shell_separator(tokens[j]) {
                if tokens[j] == "-9" || tokens[j] == "-kill" || tokens[j] == "-sigkill" {
                    has_kill9 = true;
                }
                if tokens[j] == "-1" {
                    has_minus1 = true;
                }
                j += 1;
            }
            if has_kill9 && has_minus1 {
                return Err("refused destructive command (killing all processes)".to_string());
            }
        }
        if base == "truncate" {
            let mut j = idx + 1;
            while j < tokens.len() && !is_shell_separator(tokens[j]) {
                if tokens[j].contains("/dev/") {
                    return Err("refused destructive command (truncate block device)".to_string());
                }
                j += 1;
            }
        }
        idx += 1;
    }
    Ok(())
}

fn render_todos(items: &[TodoItem]) -> String {
    if items.is_empty() {
        return "Todo list cleared.".to_string();
    }
    items
        .iter()
        .map(|t| {
            let mark = match t.status.as_str() {
                "done" => "[x]",
                "in_progress" => "[~]",
                _ => "[ ]",
            };
            format!("{mark} {}", t.text)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn log_todos(ctx: &ToolContext, items: &[TodoItem]) {
    let _ = memory::log_event(
        &ctx.paths,
        &ctx.session_id,
        json!({"type": "todo", "items": items}),
    );
}

fn run_check_tool(
    ctx: &ToolContext,
    kind: &str,
    label: &str,
    pick: fn(&ProjectInfo) -> Option<String>,
    timeout_secs: u64,
) -> ToolResult {
    if ctx.approval == ApprovalMode::ReadOnly {
        return ToolResult::err(format!("{label} is disabled in read-only mode"));
    }
    let info = match detect::scan_project(ctx.root()) {
        Ok(i) => i,
        Err(e) => return ToolResult::err(e),
    };
    let Some(primary) = info.primary() else {
        return ToolResult::err(format!(
            "{label}: no recognized build manifest / primary stack; add a custom play in .harness/plays.json"
        ));
    };
    let Some(command) = pick(&info) else {
        return ToolResult::err(format!(
            "{label}: no {kind} command detected for stack `{}`",
            primary.kind
        ));
    };
    let build_sandbox = ctx.sandbox.for_build(ctx.trusted);
    if ctx.trusted {
        let pre = hooks::run_event_in(
            &ctx.paths,
            "pre_build",
            &json!({"step": kind, "command": command}),
            ctx.trusted,
            &build_sandbox,
        );
        if pre.blocked() {
            return ToolResult::err(format!(
                "pre_build hook blocked {label}:\n{}",
                pre.format_results()
            ));
        }
    }
    let out = run_shell_sandboxed(
        ctx.root(),
        &command,
        timeout_secs,
        false,
        None,
        &[],
        &build_sandbox,
    );
    let mut content = format!(
        "$ {command}\n{}\n[{} in {:.1}s]",
        head_tail_chars(out.combined().trim_end(), 3000, 5000),
        out.summary_line(),
        out.duration_ms as f64 / 1000.0
    );
    if ctx.trusted {
        let post = hooks::run_event_in(
            &ctx.paths,
            "post_build",
            &json!({"step": kind, "command": command, "ok": out.success(), "exit_code": out.exit_code}),
            ctx.trusted,
            &build_sandbox,
        );
        if post.ran() {
            content.push_str("\n[hooks]\n");
            content.push_str(&post.format_results());
        }
    }
    if out.success() {
        ToolResult::ok(format!("{label} passed.\n{content}"))
    } else {
        ToolResult::err(format!("{label} failed.\n{content}"))
    }
}

fn handle_project_map(ctx: &ToolContext) -> ToolResult {
    match detect::scan_project(ctx.root()) {
        Ok(info) => {
            if ctx.approval == ApprovalMode::ReadOnly {
                return ToolResult::ok(format!(
                    "{}\n\nRead-only mode: report not saved (no files written).",
                    detect::render_context(&info)
                ));
            }
            let suffix = match detect::write_understanding(&ctx.paths, &info) {
                Ok(()) => "\n\nFull report saved to .harness/UNDERSTANDING.md".to_string(),
                Err(e) => format!("\n\nWarning: could not save report: {e}"),
            };
            ToolResult::ok(format!("{}{}", detect::render_context(&info), suffix))
        }
        Err(e) => ToolResult::err(e),
    }
}

fn list_walk(
    root_canon: &Path,
    dir: &Path,
    level: usize,
    max_depth: usize,
    out: &mut Vec<String>,
    cap: usize,
) {
    if out.len() >= cap || level > max_depth {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        if out.len() >= cap {
            break;
        }
        let Ok(ft) = e.file_type() else { continue };
        let name = e.file_name().to_string_lossy().to_string();
        if ft.is_symlink() {
            continue;
        }
        let path = e.path();
        let rel = rel_display(root_canon, &path);
        if ft.is_dir() {
            if crate::util::is_ignored_dir(&name) {
                continue;
            }
            out.push(format!("{rel}/"));
            if level < max_depth {
                list_walk(root_canon, &path, level + 1, max_depth, out, cap);
            }
        } else if ft.is_file() {
            out.push(rel);
        }
    }
}

fn handle_list_files(ctx: &ToolContext, args: &Value) -> ToolResult {
    let root_canon = match root_canon(ctx) {
        Ok(r) => r,
        Err(e) => return ToolResult::err(e),
    };
    let rel_in = opt_str(args, "path").unwrap_or(".");
    let base = match resolve_existing_dir(ctx.root(), &root_canon, rel_in) {
        Ok((p, _)) => p,
        Err(e) => return ToolResult::err(e),
    };
    let depth = opt_usize(args, "depth").unwrap_or(3).clamp(1, 8);
    let cap = opt_usize(args, "max_entries").unwrap_or(300).clamp(1, 1000);
    let mut out = Vec::new();
    list_walk(&root_canon, &base, 1, depth, &mut out, cap + 1);
    let truncated = out.len() > cap;
    out.truncate(cap);
    let mut text = if out.is_empty() {
        "(empty directory)".to_string()
    } else {
        out.join("\n")
    };
    if truncated {
        text.push_str(&format!("\n… [truncated at {cap} entries]"));
    }
    ToolResult::ok(text)
}

fn handle_read_file(ctx: &ToolContext, args: &Value) -> ToolResult {
    let path_in = match require_str(args, "path") {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };
    let root_canon = match root_canon(ctx) {
        Ok(r) => r,
        Err(e) => return ToolResult::err(e),
    };
    let (abs, rel) = match resolve_existing_file(ctx.root(), &root_canon, path_in) {
        Ok(v) => v,
        Err(e) => return ToolResult::err(e),
    };
    let bytes = match fs::read(&abs) {
        Ok(b) => b,
        Err(e) => return ToolResult::err(format!("read {rel}: {e}")),
    };
    if bytes.iter().take(8192).any(|b| *b == 0) {
        return ToolResult::err(format!(
            "{rel} looks like a binary file (contains NUL bytes); not reading as text"
        ));
    }
    record_read_hash(ctx, &rel, &bytes);
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    if total == 0 {
        return ToolResult::ok(format!("{rel} (empty file)"));
    }
    let start = opt_usize(args, "start_line").unwrap_or(1).max(1);
    if start > total {
        return ToolResult::err(format!(
            "start_line {start} is beyond end of file (total {total} lines)"
        ));
    }
    let end_req = opt_usize(args, "end_line").unwrap_or(start + 399);
    let end = end_req.max(start).min(start + 799).min(total);
    let mut out = format!("{rel} (lines {start}-{end} of {total})\n");
    for (idx, line) in lines.iter().enumerate().take(end).skip(start - 1) {
        out.push_str(&format!("{:>5} | {}\n", idx + 1, line));
    }
    if end < total {
        out.push_str(&format!(
            "… {} more line(s); continue with start_line={}\n",
            total - end,
            end + 1
        ));
    }
    ToolResult::ok(truncate_chars(&out, 45_000))
}

fn collect_files(base: &Path, out: &mut Vec<PathBuf>, cap: usize) {
    if out.len() >= cap {
        return;
    }
    let Ok(rd) = fs::read_dir(base) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        if out.len() >= cap {
            break;
        }
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_string();
        if ft.is_dir() {
            if crate::util::is_ignored_dir(&name) {
                continue;
            }
            collect_files(&e.path(), out, cap);
        } else if ft.is_file() {
            out.push(e.path());
        }
    }
}

fn handle_search_files(ctx: &ToolContext, args: &Value) -> ToolResult {
    let query = match require_str(args, "query") {
        Ok(q) if !q.trim().is_empty() => q.to_string(),
        Ok(_) => return ToolResult::err("query must not be empty"),
        Err(e) => return ToolResult::err(e),
    };
    let root_canon = match root_canon(ctx) {
        Ok(r) => r,
        Err(e) => return ToolResult::err(e),
    };
    let mut files: Vec<PathBuf> = Vec::new();
    let path_in = opt_str(args, "path");
    match path_in {
        Some(p) => {
            let joined = root_canon.join(p);
            if joined.is_file() {
                if let Ok((abs, _)) = resolve_existing_file(ctx.root(), &root_canon, p) {
                    files.push(abs);
                } else {
                    return ToolResult::err(format!(
                        "path is not an accessible workspace file: {p}"
                    ));
                }
            } else if let Ok((base, _)) = resolve_existing_dir(ctx.root(), &root_canon, p) {
                collect_files(&base, &mut files, 20_000);
            } else {
                return ToolResult::err(format!(
                    "path is not an accessible workspace directory: {p}"
                ));
            }
        }
        None => collect_files(&root_canon, &mut files, 20_000),
    }
    let case_sensitive = opt_bool(args, "case_sensitive").unwrap_or(false);
    let max_results = opt_usize(args, "max_results").unwrap_or(80).clamp(1, 200);
    let needle = if case_sensitive {
        query.clone()
    } else {
        query.to_lowercase()
    };
    let mut hits: Vec<String> = Vec::new();
    let mut scanned = 0usize;
    let mut skipped_big = 0usize;
    'outer: for file in files {
        let Ok(meta) = fs::metadata(&file) else {
            continue;
        };
        if meta.len() > 1024 * 1024 {
            skipped_big += 1;
            continue;
        }
        let Ok(bytes) = fs::read(&file) else { continue };
        if bytes.iter().take(8192).any(|b| *b == 0) {
            continue;
        }
        scanned += 1;
        let text = String::from_utf8_lossy(&bytes);
        let rel = rel_display(&root_canon, &file);
        for (idx, line) in text.lines().enumerate() {
            let matched = if case_sensitive {
                line.contains(&needle)
            } else {
                line.to_lowercase().contains(&needle)
            };
            if matched {
                let trimmed = line.trim();
                let shown = if trimmed.chars().count() > 240 {
                    format!("{}…", trimmed.chars().take(240).collect::<String>())
                } else {
                    trimmed.to_string()
                };
                hits.push(format!("{}:{}: {}", rel, idx + 1, shown));
                if hits.len() >= max_results {
                    break 'outer;
                }
            }
        }
    }
    if hits.is_empty() {
        let mut msg = format!("No matches for `{query}` in {scanned} scanned text file(s).");
        if skipped_big > 0 {
            msg.push_str(&format!(" ({skipped_big} file(s) over 1 MiB skipped)"));
        }
        return ToolResult::ok(msg);
    }
    let mut out = hits.join("\n");
    if hits.len() >= max_results {
        out.push_str(&format!(
            "\n… [stopped at {max_results} matches; narrow the query or path]"
        ));
    }
    ToolResult::ok(truncate_chars(&out, 28_000))
}

fn run_post_edit_hook(ctx: &ToolContext, rel: &str, operation: &str) -> String {
    if !ctx.trusted {
        return String::new();
    }
    let out = hooks::run_event_in(
        &ctx.paths,
        "post_edit",
        &json!({"path": rel, "operation": operation}),
        ctx.trusted,
        &ctx.sandbox,
    );
    if out.error.is_some() {
        return format!(
            "\nWarning: could not load hooks: {}",
            out.error.unwrap_or_default()
        );
    }
    if out.ran() {
        format!("\n[post_edit hooks]\n{}", out.format_results())
    } else {
        String::new()
    }
}

fn handle_write_file(ctx: &ToolContext, args: &Value) -> ToolResult {
    let path_in = match require_str(args, "path") {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };
    let content = match require_str(args, "content") {
        Ok(c) => c,
        Err(e) => return ToolResult::err(e),
    };
    if content.len() > 1024 * 1024 {
        return ToolResult::err("content is too large for write_file (max 1 MiB)");
    }
    let reason = opt_str(args, "reason").unwrap_or("");
    let root_canon = match root_canon(ctx) {
        Ok(r) => r,
        Err(e) => return ToolResult::err(e),
    };
    let (abs, rel) = match resolve_for_write(ctx.root(), &root_canon, path_in) {
        Ok(v) => v,
        Err(e) => return ToolResult::err(e),
    };
    let exists = abs.is_file();
    if exists {
        match fs::read(&abs) {
            Ok(current) => {
                if let Err(e) = check_base_hash(ctx, &rel, &current) {
                    return ToolResult::err(e);
                }
            }
            Err(e) => return ToolResult::err(format!("read {rel}: {e}")),
        }
    }
    let preview: String = content.lines().take(14).collect::<Vec<_>>().join("\n");
    let detail = format!(
        "{} {}\nreason: {}\nnew size: {} bytes, {} lines, {}",
        if exists { "overwrite" } else { "create" },
        rel,
        if reason.is_empty() { "(none)" } else { reason },
        content.len(),
        content.lines().count(),
        if content.lines().count() > 14 {
            "first 14 lines:\n"
        } else {
            "content:\n"
        }
    ) + &preview;
    if let Err(e) = approve(ctx, &format!("write {rel}"), &detail, "write_file") {
        return ToolResult::err(e);
    }
    match backup_before_write(ctx, &abs, &rel) {
        Ok(_) => {}
        Err(e) => return ToolResult::err(e),
    }
    if let Err(e) = write_atomic(&abs, content.as_bytes()) {
        return ToolResult::err(e);
    }
    record_read_hash(ctx, &rel, content.as_bytes());
    let mut out = format!("Wrote {} bytes to {rel}.", content.len());
    out.push_str(&run_post_edit_hook(ctx, &rel, "write"));
    ToolResult::ok(out).mutated()
}

fn handle_edit_file(ctx: &ToolContext, args: &Value) -> ToolResult {
    let path_in = match require_str(args, "path") {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };
    let old = match require_str(args, "old") {
        Ok(s) => s,
        Err(e) => return ToolResult::err(e),
    };
    let new = match require_str(args, "new") {
        Ok(s) => s,
        Err(e) => return ToolResult::err(e),
    };
    if old.is_empty() {
        return ToolResult::err("`old` must not be empty; use write_file to create a file");
    }
    if old == new {
        return ToolResult::err("`old` and `new` are identical; nothing to change");
    }
    let replace_all = opt_bool(args, "replace_all").unwrap_or(false);
    let reason = opt_str(args, "reason").unwrap_or("");
    let root_canon = match root_canon(ctx) {
        Ok(r) => r,
        Err(e) => return ToolResult::err(e),
    };
    let (abs, rel) = match resolve_for_write(ctx.root(), &root_canon, path_in) {
        Ok(v) => v,
        Err(e) => return ToolResult::err(e),
    };
    if !abs.is_file() {
        return ToolResult::err(format!(
            "file does not exist: {rel} (use write_file to create it)"
        ));
    }
    let bytes = match fs::read(&abs) {
        Ok(b) => b,
        Err(e) => return ToolResult::err(format!("read {rel}: {e}")),
    };
    if bytes.iter().take(8192).any(|b| *b == 0) {
        return ToolResult::err(format!("{rel} looks binary; refusing to edit"));
    }
    if let Err(e) = check_base_hash(ctx, &rel, &bytes) {
        return ToolResult::err(e);
    }
    let text = String::from_utf8_lossy(&bytes).to_string();
    let count = text.match_indices(old).count();
    if count == 0 {
        return ToolResult::err(format!(
            "`old` text was not found in {rel}; read the file and copy the exact text"
        ));
    }
    if count > 1 && !replace_all {
        return ToolResult::err(format!(
            "`old` text occurs {count} times in {rel}; include more surrounding context or set replace_all=true"
        ));
    }
    let replaced = if replace_all {
        text.replace(old, new)
    } else {
        text.replacen(old, new, 1)
    };
    let detail = format!(
        "edit {rel}\nreason: {}\nreplacements: {}\n--- old ({} chars) ---\n{}\n--- new ({} chars) ---\n{}",
        if reason.is_empty() { "(none)" } else { reason },
        if replace_all { count } else { 1 },
        old.len(),
        truncate_chars(old, 1200),
        new.len(),
        truncate_chars(new, 1200),
    );
    if let Err(e) = approve(ctx, &format!("edit {rel}"), &detail, "edit_file") {
        return ToolResult::err(e);
    }
    if let Err(e) = backup_before_write(ctx, &abs, &rel) {
        return ToolResult::err(e);
    }
    if let Err(e) = write_atomic(&abs, replaced.as_bytes()) {
        return ToolResult::err(e);
    }
    record_read_hash(ctx, &rel, replaced.as_bytes());
    let mut out = format!(
        "Edited {rel}: replaced {} occurrence(s) ({} -> {} bytes).",
        if replace_all { count } else { 1 },
        text.len(),
        replaced.len()
    );
    out.push_str(&run_post_edit_hook(ctx, &rel, "edit"));
    ToolResult::ok(out).mutated()
}

fn handle_run_command(ctx: &ToolContext, args: &Value) -> ToolResult {
    let command = match require_str(args, "command") {
        Ok(c) if !c.trim().is_empty() => c.to_string(),
        Ok(_) => return ToolResult::err("command must not be empty"),
        Err(e) => return ToolResult::err(e),
    };
    let timeout = opt_usize(args, "timeout_secs").unwrap_or(120).clamp(1, 600) as u64;
    if let Err(risk) = command_risk(&command) {
        return ToolResult::err(risk);
    }
    let detail = format!(
        "cwd: {}\ncommand: {command}\ntimeout: {timeout}s\nnote: runs with your user permissions via `sh -c`",
        ctx.root().display()
    );
    if let Err(e) = approve(
        ctx,
        &format!("run command `{command}`"),
        &detail,
        "run_command",
    ) {
        return ToolResult::err(e);
    }
    let out = run_shell_sandboxed(
        ctx.root(),
        &command,
        timeout,
        false,
        None,
        &[],
        &ctx.sandbox,
    );
    let combined = out.combined();
    let shown = if combined.trim().is_empty() {
        "(no output)".to_string()
    } else {
        head_tail_chars(combined.trim_end(), 2500, 4500)
    };
    let text = format!(
        "$ {command}\n{shown}\n[{} in {:.1}s]",
        out.summary_line(),
        out.duration_ms as f64 / 1000.0
    );
    if out.success() {
        ToolResult::ok(text)
    } else {
        ToolResult::err(text)
    }
}

fn handle_git_status(ctx: &ToolContext) -> ToolResult {
    match run_git(
        ctx.root(),
        &["status", "--short", "--branch", "--untracked-files=all"],
    ) {
        Some(s) if !s.trim().is_empty() => ToolResult::ok(s),
        Some(_) => ToolResult::ok("Working tree clean.".to_string()),
        None => ToolResult::ok("Not a git repository (or git is unavailable).".to_string()),
    }
}

fn handle_git_diff(ctx: &ToolContext, args: &Value) -> ToolResult {
    let staged = opt_bool(args, "staged").unwrap_or(false);
    let mut git_args: Vec<String> = vec![
        "diff".into(),
        "--no-ext-diff".into(),
        "--no-textconv".into(),
        "--no-color".into(),
        "--unified=2".into(),
    ];
    if staged {
        git_args.push("--cached".into());
    }
    if let Some(p) = opt_str(args, "path") {
        if let Err(e) = safe_relative_subpath(p) {
            return ToolResult::err(e);
        }
        git_args.push("--".into());
        git_args.push(p.to_string());
    }
    let refs: Vec<&str> = git_args.iter().map(|s| s.as_str()).collect();
    match run_git(ctx.root(), &refs) {
        Some(s) if !s.trim().is_empty() => ToolResult::ok(format!(
            "[diff capped]\n{}",
            head_tail_chars(&s, 5000, 7000)
        )),
        Some(_) => ToolResult::ok(if staged {
            "No staged changes.".to_string()
        } else {
            "No unstaged changes.".to_string()
        }),
        None => ToolResult::ok("Not a git repository (or git is unavailable).".to_string()),
    }
}

fn handle_remember(ctx: &ToolContext, args: &Value) -> ToolResult {
    let text = match require_str(args, "text") {
        Ok(t) => t,
        Err(e) => return ToolResult::err(e),
    };
    let mut tags: Vec<String> = Vec::new();
    if let Some(arr) = args.get("tags").and_then(|v| v.as_array()) {
        for t in arr {
            if let Some(s) = t.as_str() {
                tags.push(s.to_string());
            }
        }
    }
    match memory::add_fact(&ctx.paths, text, &tags, "agent") {
        Ok(f) => ToolResult::ok(format!("Remembered ({}): {}", f.id, f.text)).mutated(),
        Err(e) => ToolResult::err(e),
    }
}

fn handle_record_correction(ctx: &ToolContext, args: &Value) -> ToolResult {
    if ctx.approval == ApprovalMode::ReadOnly {
        return ToolResult::err("record_correction is disabled in read-only mode");
    }
    let mistake = match require_str(args, "mistake") {
        Ok(m) => m,
        Err(e) => return ToolResult::err(e),
    };
    let fix = opt_str(args, "fix").unwrap_or("");
    let source = opt_str(args, "source").unwrap_or("user");
    match crate::corrections::record(&ctx.paths, mistake, fix, source) {
        Ok(out) => {
            let mut msg = format!(
                "Correction recorded ({}): {} — {}",
                out.correction.id,
                out.correction.mistake,
                if out.correction.fix.is_empty() {
                    "(no fix yet)"
                } else {
                    out.correction.fix.as_str()
                }
            );
            if let Some(hint) = out.escalation {
                msg.push('\n');
                msg.push_str(&hint);
            }
            ToolResult::ok(msg).mutated()
        }
        Err(e) => ToolResult::err(e),
    }
}

fn handle_recall(ctx: &ToolContext, args: &Value) -> ToolResult {
    let query = opt_str(args, "query").unwrap_or("");
    let limit = opt_usize(args, "limit").unwrap_or(6).clamp(1, 20);
    let facts = memory::search_facts(&ctx.paths, query, limit);
    if facts.is_empty() {
        if query.trim().is_empty() {
            ToolResult::ok("No saved facts yet.".to_string())
        } else {
            ToolResult::ok(format!("No matching facts for `{query}`."))
        }
    } else {
        ToolResult::ok(memory::format_facts(&facts))
    }
}

fn handle_search_history(ctx: &ToolContext, args: &Value) -> ToolResult {
    let query = match require_str(args, "query") {
        Ok(q) if !q.trim().is_empty() => q.to_string(),
        Ok(_) => return ToolResult::err("query must not be empty"),
        Err(e) => return ToolResult::err(e),
    };
    let max_results = opt_usize(args, "max_results").unwrap_or(20).clamp(1, 100);
    let hits = memory::search_history(&ctx.paths, &query, max_results);
    if hits.is_empty() {
        ToolResult::ok(format!("No session history matches `{query}`."))
    } else {
        ToolResult::ok(hits.join("\n"))
    }
}

fn handle_todo_write(ctx: &ToolContext, args: &Value) -> ToolResult {
    let Some(arr) = args.get("items").and_then(|v| v.as_array()) else {
        return ToolResult::err("`items` must be an array of {text, status} objects");
    };
    if arr.len() > 30 {
        return ToolResult::err("todo list is too long (max 30 items)");
    }
    let mut items = Vec::new();
    for (idx, item) in arr.iter().enumerate() {
        let Some(text) = item.get("text").and_then(|v| v.as_str()) else {
            return ToolResult::err(format!("items[{idx}].text must be a string"));
        };
        if text.trim().is_empty() || text.chars().count() > 300 {
            return ToolResult::err(format!("items[{idx}].text must be 1-300 characters"));
        }
        let status = item
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("pending");
        if !["pending", "in_progress", "done"].contains(&status) {
            return ToolResult::err(format!(
                "items[{idx}].status must be pending, in_progress, or done"
            ));
        }
        items.push(TodoItem {
            text: text.trim().to_string(),
            status: status.to_string(),
        });
    }
    log_todos(ctx, &items);
    let mut res = ToolResult::ok(format!("Todo list updated:\n{}", render_todos(&items)));
    res.todo_items = Some(items);
    res
}

fn handle_load_skill(ctx: &ToolContext, args: &Value) -> ToolResult {
    let name = match require_str(args, "name") {
        Ok(n) => n,
        Err(e) => return ToolResult::err(e),
    };
    match skills::load_skill(&ctx.paths, name) {
        Some(skill) => ToolResult::ok(truncate_chars(&skills::render_skill(&skill), 14_000)),
        None => {
            let names: Vec<String> = skills::list_skills(&ctx.paths)
                .into_iter()
                .map(|s| s.name)
                .collect();
            ToolResult::err(format!(
                "Unknown skill `{name}`. Available skills: {}",
                names.join(", ")
            ))
        }
    }
}

const MIND_QUERY_MAX_CHARS: usize = 4000;

fn handle_save_skill(ctx: &ToolContext, args: &Value) -> ToolResult {
    if ctx.approval == ApprovalMode::ReadOnly {
        return ToolResult::err("save_skill is disabled in read-only mode");
    }
    let name = match require_str(args, "name") {
        Ok(n) => n,
        Err(e) => return ToolResult::err(e),
    };
    let description = match require_str(args, "description") {
        Ok(d) => d,
        Err(e) => return ToolResult::err(e),
    };
    let when = match require_str(args, "when") {
        Ok(w) => w,
        Err(e) => return ToolResult::err(e),
    };
    let mut steps: Vec<String> = Vec::new();
    match args.get("steps") {
        Some(Value::Array(arr)) => {
            for item in arr {
                let Some(s) = item.as_str() else {
                    return ToolResult::err("`steps` entries must be strings");
                };
                steps.push(s.to_string());
            }
        }
        Some(Value::String(s)) => {
            for line in s.lines().flat_map(|l| l.split(';')) {
                let line = line.trim();
                if !line.is_empty() {
                    steps.push(line.to_string());
                }
            }
        }
        _ => return ToolResult::err("`steps` must be an array of strings"),
    }
    let never = opt_str(args, "never").unwrap_or("");
    let proof = opt_str(args, "proof").unwrap_or("");
    let body = opt_str(args, "body").unwrap_or("");
    let detail = format!(
        "save skill `{name}`: {description}\nwhen: {when}\nsteps: {}\nnever: {}\nproof: {}",
        steps.len(),
        if never.is_empty() { "(none)" } else { never },
        if proof.is_empty() { "(none)" } else { proof }
    );
    if let Err(e) = approve(ctx, &format!("save skill `{name}`"), &detail, "save_skill") {
        return ToolResult::err(e);
    }
    let input = crate::skills::SaveSkillInput {
        name: name.to_string(),
        description: description.to_string(),
        when: when.to_string(),
        steps,
        never: never.to_string(),
        proof: proof.to_string(),
        body: body.to_string(),
    };
    match crate::skills::save_skill(&ctx.paths, &input) {
        Ok(out) => {
            let mut msg = format!(
                "Saved skill `{}` → {}{}",
                out.skill.name,
                out.path,
                if out.overwritten {
                    " (updated existing)"
                } else {
                    ""
                }
            );
            if !out.overlapping.is_empty() {
                msg.push_str(&format!(
                    "\nOverlaps with: {} — consider merging or removing one.",
                    out.overlapping.join(", ")
                ));
            }
            ToolResult::ok(msg).mutated()
        }
        Err(e) => ToolResult::err(e),
    }
}

fn handle_mind_query(ctx: &ToolContext, args: &Value) -> ToolResult {
    let dir = crate::util::harness_home().join("mind");
    handle_mind_query_in(ctx, args, &dir)
}

fn handle_mind_query_in(ctx: &ToolContext, args: &Value, dir: &Path) -> ToolResult {
    let query = match require_str(args, "query") {
        Ok(q) => q.trim(),
        Err(e) => return ToolResult::err(e),
    };
    let kind = match opt_str(args, "kind")
        .map(str::trim)
        .filter(|k| !k.is_empty())
    {
        Some(raw) => match crate::mind::NodeKind::parse(raw) {
            Some(k) => Some(k),
            None => {
                return ToolResult::err(format!(
                    "unknown mind node kind `{raw}` (expected capability, gap, project, skill, fact, candidate, or sheet)"
                ));
            }
        },
        None => None,
    };
    let limit = opt_usize(args, "limit").unwrap_or(8).clamp(1, 20);
    let mind = match crate::mind::Mind::load_at(dir) {
        Ok(m) => m,
        Err(e) => {
            let _ = memory::log_event(
                &ctx.paths,
                &ctx.session_id,
                json!({
                    "type": crate::mind::events::MIND_QUERY,
                    "query": query,
                    "error": e,
                }),
            );
            let _ = memory::log_event(
                &ctx.paths,
                &ctx.session_id,
                json!({
                    "type": crate::mind::events::MIND_ERROR,
                    "op": "mind_query",
                    "error": e,
                }),
            );
            return ToolResult::err(format!("mind_query failed: {e}"));
        }
    };
    let nodes = mind.search(query, kind, limit);
    let node_ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
    let _ = memory::log_event(
        &ctx.paths,
        &ctx.session_id,
        json!({
            "type": crate::mind::events::MIND_QUERY,
            "query": query,
            "kind": kind.map(|k| k.label()),
            "limit": limit,
            "result_count": nodes.len(),
            "node_ids": node_ids,
        }),
    );
    let safe_query = crate::mind::neutralize_for_prompt(query);
    if nodes.is_empty() {
        let msg = if mind.all_nodes().is_empty() {
            "Mind is empty: no capabilities, skills, or gaps recorded yet.".to_string()
        } else if query.is_empty() {
            "No mind nodes matched.".to_string()
        } else {
            format!("No matching mind nodes for `{safe_query}`.")
        };
        return ToolResult::ok(cap_chars(&msg, MIND_QUERY_MAX_CHARS));
    }
    let now = crate::util::unix_millis();
    let mut out = if query.is_empty() {
        format!("Mind nodes ({} shown):\n", nodes.len())
    } else {
        format!("Mind query `{safe_query}` ({} result(s)):\n", nodes.len())
    };
    for n in nodes {
        let eff = crate::mind::effective_demand(n, now, 14.0);
        let title = crate::mind::neutralize_for_prompt(&truncate_chars(n.title.trim(), 160));
        let pull_suffix = if n.kind == crate::mind::NodeKind::Candidate {
            format!(", pull≈{:.1}", n.pull)
        } else {
            String::new()
        };
        out.push_str(&format!(
            "- [{}:{}] {} (id {}, demand {:.2}{})\n",
            crate::mind::neutralize_for_prompt(n.kind.label()),
            crate::mind::neutralize_for_prompt(n.status.label()),
            title,
            crate::mind::neutralize_for_prompt(&n.id),
            eff,
            pull_suffix
        ));
        if let Some(hint) = crate::mind::probation_hint_for(&mind, n) {
            out.push_str(&format!(
                "  {}\n",
                crate::mind::neutralize_for_prompt(hint.trim())
            ));
        }
        if let Some(k) = &n.key {
            out.push_str(&format!(
                "  key: {}\n",
                crate::mind::neutralize_for_prompt(k)
            ));
        }
        let body: String = n.body.split_whitespace().collect::<Vec<_>>().join(" ");
        if !body.is_empty() {
            out.push_str(&format!(
                "  {}\n",
                crate::mind::neutralize_for_prompt(&truncate_chars(&body, 240))
            ));
        }
        for (edge, other) in mind.neighbors_ranked(&n.id, 3) {
            let edge_label = match edge.status {
                crate::mind::EdgeStatus::Candidate => format!("{} (proposed)", edge.kind.label()),
                crate::mind::EdgeStatus::Decayed => format!("{} (decayed)", edge.kind.label()),
                crate::mind::EdgeStatus::Confirmed => edge.kind.label().to_string(),
            };
            out.push_str(&format!(
                "  └─ {} → [{}] {} ({})\n",
                crate::mind::neutralize_for_prompt(&edge_label),
                crate::mind::neutralize_for_prompt(other.kind.label()),
                crate::mind::neutralize_for_prompt(other.title.trim()),
                crate::mind::neutralize_for_prompt(&other.id),
            ));
        }
    }
    ToolResult::ok(cap_chars(&out, MIND_QUERY_MAX_CHARS))
}

fn cap_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn handle_report_gap(ctx: &ToolContext, args: &Value) -> ToolResult {
    let dir = crate::util::harness_home().join("mind");
    handle_report_gap_in(ctx, args, &dir)
}

fn handle_report_gap_in(ctx: &ToolContext, args: &Value, dir: &Path) -> ToolResult {
    if ctx.approval == ApprovalMode::ReadOnly {
        return ToolResult::err("report_gap is disabled in read-only mode");
    }
    let trusted = crate::config::is_trusted(ctx.root());
    let (cfg, _) = ctx.paths.load_config().effective_for_trust(trusted);
    if !cfg.mind.enabled || !cfg.mind.gap_capture {
        return ToolResult::err(
            "Mind gap capture is disabled (mind.enabled or mind.gap_capture is false)",
        );
    }
    let raw_title = match require_str(args, "title") {
        Ok(t) => t.trim(),
        Err(e) => return ToolResult::err(e),
    };
    if raw_title.is_empty() {
        return ToolResult::err("`title` must not be empty");
    }
    let title = truncate_chars(raw_title, crate::mind::TITLE_LIMIT);
    let body = opt_str(args, "body")
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(|b| truncate_chars(b, 2000))
        .unwrap_or_else(|| format!("Reported by agent: {title}"));
    let slug = slugify(&title);
    let slug = if slug.is_empty() {
        "gap".to_string()
    } else {
        slug
    };
    let key = format!("agent:{slug}");
    let signal = crate::mind::GapSignal {
        key: key.clone(),
        title: format!("Gap: {title}"),
        body,
        demand: 1.0,
        origin: crate::mind::Origin::Agent,
    };
    match crate::mind::record_gap_at(dir, signal, ctx.root(), Some(&ctx.session_id)) {
        Ok(node) => {
            let effective = crate::mind::effective_demand(&node, crate::util::unix_millis(), 14.0);
            let _ = memory::log_event(
                &ctx.paths,
                &ctx.session_id,
                json!({
                    "type": crate::mind::events::MIND_GAP,
                    "key": node.key,
                    "node_id": node.id,
                    "demand_delta": 1.0,
                    "effective_demand": effective,
                }),
            );
            ToolResult::ok(format!(
                "Recorded gap `{title}` ({}) — key `{key}`, demand +1 (effective {:.2}).",
                node.id, effective
            ))
        }
        Err(e) => {
            let _ = memory::log_event(
                &ctx.paths,
                &ctx.session_id,
                json!({
                    "type": crate::mind::events::MIND_ERROR,
                    "op": "report_gap",
                    "error": e,
                }),
            );
            ToolResult::err(format!("report_gap failed: {e}"))
        }
    }
}

fn codemap_opts(ctx: &ToolContext) -> Result<Option<crate::codemap::CodeMapOptions>, String> {
    Ok(crate::codemap::options_for_paths(&ctx.paths))
}

fn codemap_tool(
    ctx: &ToolContext,
    _args: &Value,
    run: impl FnOnce(&crate::codemap::CodeMap, &crate::codemap::CodeMapOptions) -> Result<Value, String>,
) -> ToolResult {
    let Some(opts) = (match codemap_opts(ctx) {
        Ok(o) => o,
        Err(e) => return ToolResult::err(e),
    }) else {
        return ToolResult::err(
            "Code Map is disabled for this workspace (codemap.enabled=false). Enable it in .harness/config.json to use code_* tools.",
        );
    };
    let (map, mut warnings) =
        match crate::codemap::load_fresh_at(&crate::util::harness_home(), ctx.root(), &opts) {
            Ok(v) => v,
            Err(e) => return ToolResult::err(format!("code map unavailable: {e}")),
        };
    match run(&map, &opts) {
        Ok(mut v) => {
            if !warnings.is_empty() {
                v["warnings"] = json!(std::mem::take(&mut warnings));
            }
            ToolResult::ok(serde_json::to_string(&v).unwrap_or_else(|_| v.to_string()))
        }
        Err(e) => ToolResult::err(e),
    }
}

fn handle_code_find(ctx: &ToolContext, args: &Value) -> ToolResult {
    let query = match require_str(args, "query") {
        Ok(v) => v,
        Err(e) => return ToolResult::err(e),
    };
    let limit = opt_usize(args, "limit").unwrap_or(10);
    codemap_tool(ctx, args, |map, _| {
        Ok(crate::codemap::query::find(map, query, limit))
    })
}

fn handle_code_explore(ctx: &ToolContext, args: &Value) -> ToolResult {
    let query = match require_str(args, "query") {
        Ok(v) => v,
        Err(e) => return ToolResult::err(e),
    };
    codemap_tool(ctx, args, |map, _| {
        Ok(crate::codemap::query::explore(map, ctx.root(), query))
    })
}

fn handle_code_callers(ctx: &ToolContext, args: &Value) -> ToolResult {
    let query = match require_str(args, "query") {
        Ok(v) => v,
        Err(e) => return ToolResult::err(e),
    };
    let hops = opt_usize(args, "hops").unwrap_or(2);
    codemap_tool(ctx, args, |map, _| {
        Ok(crate::codemap::query::callers(map, query, hops))
    })
}

fn handle_code_impact(ctx: &ToolContext, args: &Value) -> ToolResult {
    let query = match require_str(args, "query") {
        Ok(v) => v,
        Err(e) => return ToolResult::err(e),
    };
    let depth = opt_usize(args, "depth").unwrap_or(3);
    codemap_tool(ctx, args, |map, _| {
        Ok(crate::codemap::query::impact(map, ctx.root(), query, depth))
    })
}

fn handle_code_tests(ctx: &ToolContext, args: &Value) -> ToolResult {
    let query = match require_str(args, "query") {
        Ok(v) => v,
        Err(e) => return ToolResult::err(e),
    };
    codemap_tool(ctx, args, |map, _| {
        Ok(crate::codemap::query::tests(map, ctx.root(), query))
    })
}

/// Execute one tool call. Never panics; all failures return a ToolResult error.
pub fn execute_tool(ctx: &ToolContext, name: &str, args: &Value) -> ToolResult {
    let empty = json!({});
    let args = if args.is_object() { args } else { &empty };
    match name {
        "project_map" => handle_project_map(ctx),
        "list_files" => handle_list_files(ctx, args),
        "read_file" => handle_read_file(ctx, args),
        "search_files" => handle_search_files(ctx, args),
        "write_file" => handle_write_file(ctx, args),
        "edit_file" => handle_edit_file(ctx, args),
        "run_command" => handle_run_command(ctx, args),
        "run_build" => run_check_tool(
            ctx,
            "build",
            "Build",
            |i| i.primary().and_then(|s| s.build.clone()),
            300,
        ),
        "run_test" => run_check_tool(
            ctx,
            "test",
            "Tests",
            |i| i.primary().and_then(|s| s.test.clone()),
            600,
        ),
        "run_lint" => run_check_tool(
            ctx,
            "lint",
            "Lint",
            |i| i.primary().and_then(|s| s.lint.clone()),
            300,
        ),
        "git_status" => handle_git_status(ctx),
        "git_diff" => handle_git_diff(ctx, args),
        "remember" => handle_remember(ctx, args),
        "record_correction" => handle_record_correction(ctx, args),
        "recall" => handle_recall(ctx, args),
        "search_history" => handle_search_history(ctx, args),
        "todo_write" => handle_todo_write(ctx, args),
        "load_skill" => handle_load_skill(ctx, args),
        "save_skill" => handle_save_skill(ctx, args),
        "mind_query" => handle_mind_query(ctx, args),
        "report_gap" => handle_report_gap(ctx, args),
        "code_find" => handle_code_find(ctx, args),
        "code_explore" => handle_code_explore(ctx, args),
        "code_callers" => handle_code_callers(ctx, args),
        "code_impact" => handle_code_impact(ctx, args),
        "code_tests" => handle_code_tests(ctx, args),
        other if other.starts_with("custom_") => handle_custom_tool(ctx, other, args),
        other => ToolResult::err(format!("Unknown tool `{other}`")).mark_unknown_tool(),
    }
}

/// Convenience used by tests and CLI: format tool output content.
pub fn tail_output(s: &str, max: usize) -> String {
    tail_chars(s, max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::init;

    fn setup(approval: ApprovalMode) -> (tempfile::TempDir, ToolContext) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let _ = init::init_workspace(&root).unwrap();
        let paths = HarnessPaths::new(&root);
        let ctx = ToolContext {
            paths,
            approval,
            trusted: false,
            session_id: "test-session".into(),
            sandbox: ResolvedSandbox::unsandboxed(),
        };
        (tmp, ctx)
    }

    #[test]
    fn read_search_and_path_containment() {
        let (tmp, ctx) = setup(ApprovalMode::ReadOnly);
        fs::create_dir_all(ctx.root().join("src")).unwrap();
        fs::write(
            ctx.root().join("src/lib.rs"),
            "pub fn alpha() {}\npub fn beta() {}\n",
        )
        .unwrap();
        let r = execute_tool(
            &ctx,
            "read_file",
            &json!({"path":"src/lib.rs","start_line":2,"end_line":2}),
        );
        assert!(!r.is_error);
        assert!(r.content.contains("2 | pub fn beta"));
        assert!(!r.content.contains("alpha"));
        let r = execute_tool(&ctx, "search_files", &json!({"query":"alpha"}));
        assert!(!r.is_error);
        assert!(r.content.contains("src/lib.rs:1"));
        let r = execute_tool(&ctx, "list_files", &json!({}));
        assert!(r.content.contains("src/lib.rs"));
        let r = execute_tool(&ctx, "read_file", &json!({"path":"../outside.txt"}));
        assert!(r.is_error);
        let r = execute_tool(&ctx, "read_file", &json!({"path":"/etc/passwd"}));
        assert!(r.is_error);
        let _ = tmp;
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_is_refused_for_reads_and_writes() {
        use std::os::unix::fs::symlink;
        let (tmp, ctx) = setup(ApprovalMode::Auto);
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.txt"), "top secret").unwrap();
        symlink(outside.path(), ctx.root().join("escape")).unwrap();
        assert!(execute_tool(&ctx, "read_file", &json!({"path":"escape/secret.txt"})).is_error);
        assert!(
            execute_tool(
                &ctx,
                "write_file",
                &json!({"path":"escape/new.txt","content":"x"})
            )
            .is_error
        );
        assert!(!outside.path().join("new.txt").exists());
        let _ = tmp;
    }

    #[test]
    fn write_and_edit_require_permission_and_backup() {
        let (tmp, read_only) = setup(ApprovalMode::ReadOnly);
        let r = execute_tool(
            &read_only,
            "write_file",
            &json!({"path":"notes.txt","content":"hello"}),
        );
        assert!(r.is_error);
        assert!(!read_only.root().join("notes.txt").exists());

        let auto = ToolContext {
            approval: ApprovalMode::Auto,
            ..read_only
        };
        let r = execute_tool(
            &auto,
            "write_file",
            &json!({"path":"notes.txt","content":"hello world\n"}),
        );
        assert!(!r.is_error, "{}", r.content);
        assert!(r.mutated);
        assert_eq!(
            fs::read_to_string(auto.root().join("notes.txt")).unwrap(),
            "hello world\n"
        );

        let r = execute_tool(&auto, "read_file", &json!({"path":"notes.txt"}));
        assert!(!r.is_error, "{}", r.content);
        let r = execute_tool(
            &auto,
            "edit_file",
            &json!({"path":"notes.txt","old":"world","new":"harness"}),
        );
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(
            fs::read_to_string(auto.root().join("notes.txt")).unwrap(),
            "hello harness\n"
        );
        // Backup from the edit contains the pre-edit content.
        let backup = auto
            .paths
            .checkpoints
            .join("test-session")
            .join("notes.txt");
        assert_eq!(fs::read_to_string(backup).unwrap(), "hello world\n");

        // Ambiguous edit is refused instead of guessing.
        fs::write(auto.root().join("dup.txt"), "x x").unwrap();
        let r = execute_tool(&auto, "read_file", &json!({"path":"dup.txt"}));
        assert!(!r.is_error);
        let r = execute_tool(
            &auto,
            "edit_file",
            &json!({"path":"dup.txt","old":"x","new":"y"}),
        );
        assert!(r.is_error);
        assert!(r.content.contains("occurs 2 times"));
        let r = execute_tool(
            &auto,
            "edit_file",
            &json!({"path":"dup.txt","old":"x","new":"y","replace_all":true}),
        );
        assert!(!r.is_error);
        assert_eq!(
            fs::read_to_string(auto.root().join("dup.txt")).unwrap(),
            "y y"
        );
        let _ = tmp;
    }

    #[test]
    fn command_risk_blocks_destructive_patterns() {
        assert!(command_risk("rm -rf /").is_err());
        assert!(command_risk("sudo rm file").is_err());
        assert!(command_risk("echo hi; sudo ls").is_err());
        assert!(command_risk("mkfs.ext4 /dev/sda").is_err());
        assert!(command_risk("git push --force").is_ok());
        assert!(command_risk("cargo test").is_ok());
        for bad in [
            "rm -r -f /",
            "rm --recursive --force /",
            "rm -rf /*",
            "rm -rf $HOME",
            "rm -rf ~/",
            "rm -rf --no-preserve-root /",
            "rm -rf .",
            "sh -c 'rm -rf /etc'",
            "echo hi | sudo ls",
            "/usr/bin/sudo ls",
            "bash -c \"doas rm x\"",
            "su - root",
            "dd if=/dev/zero of=/dev/sda",
            "echo x > /dev/sda",
            "chmod -R 777 /",
            "chown -R nobody /usr",
            "mv /* /tmp/x",
            "kill -9 -1",
            ":(){ :|:& };:",
            "diskutil eraseDisk APFS X /dev/disk2",
            "truncate -s 0 /dev/sda",
        ] {
            assert!(command_risk(bad).is_err(), "should refuse `{bad}`");
        }
        for ok in [
            "rm -rf target",
            "rm -rf /tmp/uh-test",
            "rm -f notes.txt",
            "chmod -R 755 target",
            "mv ./a ./b",
            "git status",
        ] {
            assert!(command_risk(ok).is_ok(), "should allow `{ok}`");
        }
    }

    #[test]
    fn run_command_auto_reports_output_and_exit() {
        let (tmp, ctx) = setup(ApprovalMode::Auto);
        let r = execute_tool(&ctx, "run_command", &json!({"command":"printf hi; exit 2"}));
        assert!(r.is_error);
        assert!(r.content.contains("hi"));
        assert!(r.content.contains("exit 2"));
        let r = execute_tool(&ctx, "run_command", &json!({"command":"rm -rf /"}));
        assert!(r.is_error);
        assert!(r.content.contains("refused destructive"));
        let _ = tmp;
    }

    #[test]
    fn memory_todo_and_skill_tools() {
        let (tmp, ctx) = setup(ApprovalMode::ReadOnly);
        let r = execute_tool(
            &ctx,
            "remember",
            &json!({"text":"Build artifacts live in target/","tags":["build"]}),
        );
        assert!(!r.is_error, "{}", r.content);
        let r = execute_tool(
            &ctx,
            "recall",
            &json!({"query":"where are build artifacts"}),
        );
        assert!(r.content.contains("target/"));
        let r = execute_tool(
            &ctx,
            "remember",
            &json!({"text":"key sk-abcdefghijklmnopqrstuvwxyz"}),
        );
        assert!(r.is_error);
        let r = execute_tool(
            &ctx,
            "todo_write",
            &json!({"items":[{"text":"inspect","status":"done"},{"text":"fix","status":"in_progress"}]}),
        );
        assert!(!r.is_error);
        let todos = r.todo_items.unwrap();
        assert_eq!(todos.len(), 2);
        assert!(r.content.contains("[x] inspect"));
        let r = execute_tool(&ctx, "load_skill", &json!({"name":"debug"}));
        assert!(!r.is_error);
        assert!(r.content.contains("Skill: debug"));
        let r = execute_tool(&ctx, "load_skill", &json!({"name":"nope"}));
        assert!(r.is_error);
        // project_map is side-effect-free in read-only mode.
        let _ = fs::remove_file(&ctx.paths.understanding_md);
        let r = execute_tool(&ctx, "project_map", &json!({}));
        assert!(!r.is_error);
        assert!(r.content.contains("no files written"), "{}", r.content);
        assert!(!ctx.paths.understanding_md.exists());
        let _ = tmp;
    }

    #[test]
    fn project_map_writes_report_outside_read_only() {
        let (tmp, ctx) = setup(ApprovalMode::Auto);
        let _ = fs::remove_file(&ctx.paths.understanding_md);
        let r = execute_tool(&ctx, "project_map", &json!({}));
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("Full report saved"), "{}", r.content);
        assert!(ctx.paths.understanding_md.is_file());
        let _ = tmp;
    }

    #[test]
    fn read_before_edit_and_stale_base_hash_are_enforced() {
        let (tmp, ctx) = setup(ApprovalMode::Auto);
        fs::write(ctx.root().join("base.txt"), "alpha\n").unwrap();
        // Editing without read_file is refused.
        let r = execute_tool(
            &ctx,
            "edit_file",
            &json!({"path":"base.txt","old":"alpha","new":"beta"}),
        );
        assert!(r.is_error);
        assert!(
            r.content.contains("read_file must be called"),
            "{}",
            r.content
        );
        let r = execute_tool(
            &ctx,
            "write_file",
            &json!({"path":"base.txt","content":"overwrite"}),
        );
        assert!(r.is_error);
        assert!(
            r.content.contains("read_file must be called"),
            "{}",
            r.content
        );
        // Read, then external modification makes the base stale.
        assert!(!execute_tool(&ctx, "read_file", &json!({"path":"base.txt"})).is_error);
        fs::write(ctx.root().join("base.txt"), "alpha\nexternal\n").unwrap();
        let r = execute_tool(
            &ctx,
            "edit_file",
            &json!({"path":"base.txt","old":"alpha","new":"beta"}),
        );
        assert!(r.is_error);
        assert!(r.content.contains("changed on disk"), "{}", r.content);
        // Re-read, edit succeeds, and the hash is refreshed for a second edit without re-read.
        assert!(!execute_tool(&ctx, "read_file", &json!({"path":"base.txt"})).is_error);
        let r = execute_tool(
            &ctx,
            "edit_file",
            &json!({"path":"base.txt","old":"alpha","new":"beta"}),
        );
        assert!(!r.is_error, "{}", r.content);
        let r = execute_tool(
            &ctx,
            "edit_file",
            &json!({"path":"base.txt","old":"external","new":"edited"}),
        );
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(
            fs::read_to_string(ctx.root().join("base.txt")).unwrap(),
            "beta\nedited\n"
        );
        let _ = tmp;
    }

    #[test]
    fn developer_profile_unlocks_auto_only_when_trusted() {
        use crate::config::AutonomyProfile;
        assert_eq!(
            effective_approval_with_profile("ask", true, AutonomyProfile::Developer, false, false),
            ApprovalMode::Auto
        );
        assert_eq!(
            effective_approval_with_profile("auto", false, AutonomyProfile::Locked, false, false),
            ApprovalMode::Ask
        );
        assert_eq!(
            effective_approval_with_profile("ask", true, AutonomyProfile::Plan, false, false),
            ApprovalMode::ReadOnly
        );
        assert_eq!(
            effective_approval_with_profile("ask", true, AutonomyProfile::Developer, true, true),
            ApprovalMode::ReadOnly
        );
        assert_eq!(
            effective_approval_with_profile(
                "read-only",
                true,
                AutonomyProfile::Developer,
                false,
                false
            ),
            ApprovalMode::ReadOnly
        );
    }

    #[test]
    fn untrusted_config_cannot_loosen_approval() {
        assert_eq!(
            effective_approval("auto", false, false, false),
            ApprovalMode::Ask
        );
        assert_eq!(
            effective_approval("auto", true, false, false),
            ApprovalMode::Auto
        );
        assert_eq!(
            effective_approval("read-only", true, false, false),
            ApprovalMode::ReadOnly
        );
        assert_eq!(
            effective_approval("auto", false, true, false),
            ApprovalMode::Auto
        );
        assert_eq!(
            effective_approval("auto", true, true, true),
            ApprovalMode::ReadOnly
        );
    }
}

#[cfg(test)]
mod custom_tool_tests {
    use super::*;
    use crate::init;

    #[test]
    fn custom_manifest_validates_expands_and_quotes_arguments() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let _ = init::init_workspace(&root).unwrap();
        let paths = HarnessPaths::new(&root);
        fs::write(
            paths.dir.join("tools.json"),
            r#"{"tools":[{"name":"count_chars","description":"Count chars","command":"printf 'n=%s' {{text}}","input_schema":{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]},"timeout_secs":10}]}"#,
        )
        .unwrap();
        let tools = load_custom_tools(&paths).unwrap();
        assert_eq!(tools.len(), 1);
        let defs = tool_definitions_for(&paths).unwrap();
        assert!(defs.iter().any(|d| d.name == "custom_count_chars"));
        let expanded =
            expand_custom_template(&tools[0].command, &json!({"text":"a'b; rm -rf /"})).unwrap();
        assert!(expanded.contains("'a'\\''b; rm -rf /'"), "{expanded}");
        assert!(expand_custom_template(&tools[0].command, &json!({})).is_err());
        let ctx = ToolContext {
            paths: paths.clone(),
            approval: ApprovalMode::Auto,
            trusted: false,
            session_id: "custom-test".into(),
            sandbox: ResolvedSandbox::unsandboxed(),
        };
        let r = execute_tool(&ctx, "custom_count_chars", &json!({"text":"hello"}));
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("n=hello"), "{}", r.content);
    }

    #[test]
    fn malformed_custom_manifests_are_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let _ = init::init_workspace(&root).unwrap();
        let paths = HarnessPaths::new(&root);
        let manifest = paths.dir.join("tools.json");
        for bad in [
            "{not json",
            r#"{"tools":[{"name":"Bad Name","command":"echo"}]}"#,
            r#"{"tools":[{"name":"ok","command":""}]}"#,
            r#"{"tools":[{"name":"ok","command":"echo","timeout_secs":0}]}"#,
            r#"{"tools":[{"name":"ok","command":"echo","cwd":"../outside"}]}"#,
            r#"{"tools":[{"name":"ok","command":"echo","input_schema":"notobject"}]}"#,
            r#"{"tools":[{"name":"dup","command":"echo"},{"name":"dup","command":"echo"}]}"#,
        ] {
            fs::write(&manifest, bad).unwrap();
            assert!(load_custom_tools(&paths).is_err(), "should reject: {bad}");
        }
    }
}

#[cfg(test)]
mod approval_guard_tests {
    use super::*;

    #[test]
    fn guard_unsandboxed_auto_auto_none_downgrades_to_ask() {
        let (mode, warn) = guard_unsandboxed_auto(
            ApprovalMode::Auto,
            SandboxMode::Auto,
            SandboxMode::None,
            false,
        );
        assert_eq!(mode, ApprovalMode::Ask);
        let warn = warn.expect("warning expected");
        assert!(warn.contains("downgraded to ask"), "{warn}");
        assert!(warn.contains("sandbox=auto resolved to none"), "{warn}");
    }

    #[test]
    fn guard_unsandboxed_auto_auto_none_yes_keeps_auto_and_warns() {
        let (mode, warn) = guard_unsandboxed_auto(
            ApprovalMode::Auto,
            SandboxMode::Auto,
            SandboxMode::None,
            true,
        );
        assert_eq!(mode, ApprovalMode::Auto);
        let warn = warn.expect("warning expected");
        assert!(warn.contains("--yes keeps auto approval"), "{warn}");
    }

    #[test]
    fn guard_unsandboxed_auto_explicit_none_stays_auto_without_warning() {
        let (mode, warn) = guard_unsandboxed_auto(
            ApprovalMode::Auto,
            SandboxMode::None,
            SandboxMode::None,
            false,
        );
        assert_eq!(mode, ApprovalMode::Auto);
        assert!(warn.is_none());
    }

    #[test]
    fn guard_unsandboxed_auto_with_native_backend_stays_auto_without_warning() {
        for backend in [SandboxMode::Bwrap, SandboxMode::SandboxExec] {
            let (mode, warn) =
                guard_unsandboxed_auto(ApprovalMode::Auto, SandboxMode::Auto, backend, false);
            assert_eq!(mode, ApprovalMode::Auto);
            assert!(warn.is_none(), "backend {backend:?} should not warn");
        }
    }

    #[test]
    fn guard_unsandboxed_auto_ask_and_readonly_unchanged_without_warning() {
        for approval in [ApprovalMode::Ask, ApprovalMode::ReadOnly] {
            let (mode, warn) =
                guard_unsandboxed_auto(approval, SandboxMode::Auto, SandboxMode::None, false);
            assert_eq!(mode, approval);
            assert!(warn.is_none());
        }
    }

    #[test]
    fn unattended_campaign_and_constructor_sandbox_rejects_auto_none() {
        assert!(
            unattended_unsandboxed_error(SandboxMode::Auto, SandboxMode::None)
                .unwrap_err()
                .contains("refusing to start unattended workers")
        );
        assert!(unattended_unsandboxed_error(SandboxMode::Auto, SandboxMode::Bwrap).is_ok());
        assert!(unattended_unsandboxed_error(SandboxMode::Auto, SandboxMode::SandboxExec).is_ok());
        assert!(unattended_unsandboxed_error(SandboxMode::None, SandboxMode::None).is_ok());
    }
}

#[cfg(test)]
mod mind_tool_tests {
    use super::*;
    use crate::init;

    fn setup(approval: ApprovalMode) -> (tempfile::TempDir, ToolContext) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let _ = init::init_workspace(&root).unwrap();
        let paths = HarnessPaths::new(&root);
        let ctx = ToolContext {
            paths,
            approval,
            trusted: false,
            session_id: "mind-tool-test".into(),
            sandbox: ResolvedSandbox::unsandboxed(),
        };
        (tmp, ctx)
    }

    #[test]
    fn mind_tools_registered_schemas_and_mcp_lists() {
        let defs = tool_definitions();
        assert_eq!(defs.len(), 27);
        assert!(defs.iter().any(|d| d.name == "search_history"));
        assert!(mcp_read_tools().contains(&"search_history"));
        assert!(defs.iter().any(|d| d.name == "mind_query"));
        assert!(defs.iter().any(|d| d.name == "report_gap"));
        assert!(defs.iter().any(|d| d.name == "record_correction"));
        assert!(defs.iter().any(|d| d.name == "save_skill"));
        assert!(mcp_write_tools().contains(&"record_correction"));
        assert!(mcp_write_tools().contains(&"save_skill"));
        for name in [
            "code_find",
            "code_explore",
            "code_callers",
            "code_impact",
            "code_tests",
        ] {
            assert!(defs.iter().any(|d| d.name == name), "missing {name}");
            assert!(mcp_read_tools().contains(&name), "MCP missing {name}");
        }
        assert!(mcp_read_tools().contains(&"mind_query"));
        assert!(mcp_write_tools().contains(&"report_gap"));
        assert!(!mcp_read_tools().contains(&"report_gap"));
        let r = execute_tool(
            &ToolContext {
                paths: HarnessPaths::new(Path::new(".")),
                approval: ApprovalMode::ReadOnly,
                trusted: false,
                session_id: "s".into(),
                sandbox: ResolvedSandbox::unsandboxed(),
            },
            "report_gap",
            &json!({"title": "x"}),
        );
        assert!(r.is_error);
        assert!(r.content.contains("read-only"));
    }

    #[test]
    fn report_gap_records_agent_key_and_query_reads_it() {
        let (tmp, ctx) = setup(ApprovalMode::Auto);
        let mind_home = tmp.path().join("mindtest");
        let dir = mind_home.join("mind");
        // read-only is denied and writes nothing
        let ro = ToolContext {
            approval: ApprovalMode::ReadOnly,
            ..ctx.clone()
        };
        let r = handle_report_gap_in(
            &ro,
            &json!({"title": "Need a PDF reader", "body": "No tool can parse PDFs"}),
            &dir,
        );
        assert!(r.is_error);
        assert!(r.content.contains("read-only"));
        assert!(!dir.exists());

        let r = handle_report_gap_in(
            &ctx,
            &json!({"title": "Need a PDF reader", "body": "No tool can parse PDFs"}),
            &dir,
        );
        assert!(!r.is_error, "{}", r.content);
        let r2 = handle_report_gap_in(&ctx, &json!({"title": "Need a PDF reader"}), &dir);
        assert!(!r2.is_error, "{}", r2.content);
        let mind = crate::mind::Mind::load_at(&dir).unwrap();
        let node = mind
            .find_by_key(crate::mind::NodeKind::Gap, "agent:need-a-pdf-reader")
            .unwrap();
        assert_eq!(node.demand, 2.0);
        assert_eq!(node.occurrences, 2);
        assert_eq!(node.source.origin, crate::mind::Origin::Agent);

        // query works in read-only mode and writes nothing to the mind
        let r = handle_mind_query_in(&ro, &json!({"query": "PDF"}), &dir);
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("Need a PDF reader"));
        assert!(r.content.contains(&node.id));
        assert!(r.content.chars().count() <= 4000);
        let r = handle_mind_query_in(&ro, &json!({"query": "pdf", "kind": "bogus"}), &dir);
        assert!(r.is_error);
        let empty_dir = tmp.path().join("no-mind");
        let r = handle_mind_query_in(&ro, &json!({"query": "pdf"}), &empty_dir);
        assert!(!r.is_error);
        assert!(r.content.contains("empty"));
        assert!(!empty_dir.exists());

        // session log records mind_query + mind_gap events
        let events = memory::read_session_events(&ctx.paths, &ctx.session_id);
        assert!(
            events
                .iter()
                .any(|e| e.get("type").and_then(|v| v.as_str()) == Some("mind_query"))
        );
        assert!(
            events
                .iter()
                .any(|e| e.get("type").and_then(|v| v.as_str()) == Some("mind_gap"))
        );
    }

    #[test]
    fn mind_query_output_is_capped_at_4000_chars() {
        let (tmp, ctx) = setup(ApprovalMode::ReadOnly);
        let dir = tmp.path().join("capmind");
        for i in 0..12 {
            let r = handle_report_gap_in(
                &ctx,
                &json!({
                    "title": format!("Huge gap number {i}"),
                    "body": "lorem ipsum ".repeat(400)
                }),
                &dir,
            );
            // context is read-only, so report_gap must fail; seed directly instead.
            assert!(r.is_error);
        }
        let mut mind = crate::mind::Mind::load_at(&dir).unwrap();
        for i in 0..12 {
            let now = crate::util::utc_now_iso();
            let node = crate::mind::Node {
                id: String::new(),
                kind: crate::mind::NodeKind::Gap,
                key: Some(format!("agent:bulk-{i}")),
                title: format!("Bulk gap {i}"),
                body: "word ".repeat(500),
                tags: vec![],
                source: crate::mind::Source::default(),
                status: crate::mind::NodeStatus::Active,
                demand: 1.0,
                pull: 0.0,
                license: None,
                url: None,
                occurrences: 1,
                sessions: vec![],
                created: now.clone(),
                updated: now.clone(),
                last_reinforced: now,
                meta: serde_json::Map::new(),
            };
            mind.upsert_node(node).unwrap();
        }
        let r = handle_mind_query_in(&ctx, &json!({"query": "bulk", "limit": 20}), &dir);
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.chars().count() <= 4000);
    }
}

#[cfg(test)]
mod skill_tool_tests {
    use super::*;
    use crate::init;

    fn ctx(approval: ApprovalMode) -> (tempfile::TempDir, ToolContext) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let _ = init::init_workspace(&root).unwrap();
        let paths = HarnessPaths::new(&root);
        let ctx = ToolContext {
            paths,
            approval,
            trusted: false,
            session_id: "skill-tool-test".into(),
            sandbox: ResolvedSandbox::unsandboxed(),
        };
        (tmp, ctx)
    }

    #[test]
    fn save_skill_tool_writes_structured_skill_and_respects_read_only() {
        let (_tmp, auto) = ctx(ApprovalMode::Auto);
        let r = execute_tool(
            &auto,
            "save_skill",
            &json!({
                "name": "weekly-report",
                "description": "Friday weekly metrics report",
                "when": "Friday 16:00",
                "steps": ["Pull numbers", "Show draft"],
                "never": "Never guess a missing number",
                "proof": "Link to the sheet"
            }),
        );
        assert!(!r.is_error, "{}", r.content);
        assert!(
            r.content.contains("Saved skill `weekly-report`"),
            "{}",
            r.content
        );
        let loaded = crate::skills::load_skill(&auto.paths, "weekly-report").unwrap();
        assert_eq!(loaded.when, "Friday 16:00");
        assert_eq!(loaded.steps, vec!["Pull numbers", "Show draft"]);
        assert_eq!(loaded.never, "Never guess a missing number");
        assert_eq!(loaded.proof, "Link to the sheet");

        let (_ro_tmp, ro) = ctx(ApprovalMode::ReadOnly);
        let denied = execute_tool(
            &ro,
            "save_skill",
            &json!({"name": "x", "description": "d", "when": "w", "steps": ["s"]}),
        );
        assert!(denied.is_error);
        assert!(denied.content.contains("read-only"));
        assert!(crate::skills::load_skill(&ro.paths, "x").is_none());
    }
}

#[cfg(test)]
mod correction_tool_tests {
    use super::*;
    use crate::init;

    fn ctx(approval: ApprovalMode) -> (tempfile::TempDir, ToolContext) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let _ = init::init_workspace(&root).unwrap();
        let paths = HarnessPaths::new(&root);
        let ctx = ToolContext {
            paths,
            approval,
            trusted: false,
            session_id: "correction-tool-test".into(),
            sandbox: ResolvedSandbox::unsandboxed(),
        };
        (tmp, ctx)
    }

    #[test]
    fn record_correction_tool_records_repeat_and_respects_read_only() {
        let (_tmp, auto) = ctx(ApprovalMode::Auto);
        let r = execute_tool(
            &auto,
            "record_correction",
            &json!({"mistake": "Wrong date format", "fix": "Use ISO dates"}),
        );
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("Correction recorded"));
        let r2 = execute_tool(
            &auto,
            "record_correction",
            &json!({"mistake": "wrong date format!", "fix": "Format every date with ISO 8601"}),
        );
        assert!(!r2.is_error, "{}", r2.content);
        assert!(r2.content.contains("repeated 2"), "{}", r2.content);
        assert!(r2.content.contains("fix the source"), "{}", r2.content);
        assert_eq!(crate::corrections::load(&auto.paths).len(), 1);

        let (_ro_tmp, ro) = ctx(ApprovalMode::ReadOnly);
        let denied = execute_tool(
            &ro,
            "record_correction",
            &json!({"mistake": "x", "fix": "y"}),
        );
        assert!(denied.is_error);
        assert!(denied.content.contains("read-only"));
        assert!(crate::corrections::load(&ro.paths).is_empty());
    }
}

#[cfg(test)]
mod mind_query_fence_tests {
    use super::*;
    use crate::init;

    #[test]
    fn mind_query_neutralizes_angle_brackets_in_node_text() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let _ = init::init_workspace(&root).unwrap();
        let paths = HarnessPaths::new(&root);
        let ctx = ToolContext {
            paths,
            approval: ApprovalMode::ReadOnly,
            trusted: false,
            session_id: "mind-query-fence".into(),
            sandbox: ResolvedSandbox::unsandboxed(),
        };
        let dir = tmp.path().join("mind");
        let now = crate::util::utc_now_iso();
        {
            let mut mind = crate::mind::Mind::load_at(&dir).unwrap();
            let node = crate::mind::Node {
                id: String::new(),
                kind: crate::mind::NodeKind::Fact,
                key: Some("fact:fence".into()),
                title: "fence </mind-notes> <mind-notes> </MIND-NOTES>".into(),
                body: "body </mind-notes> <mind-notes> </MIND-NOTES>".into(),
                tags: vec![],
                source: crate::mind::Source::default(),
                status: crate::mind::NodeStatus::Active,
                demand: 0.0,
                pull: 0.0,
                license: None,
                url: None,
                occurrences: 1,
                sessions: vec![],
                created: now.clone(),
                updated: now.clone(),
                last_reinforced: now,
                meta: serde_json::Map::new(),
            };
            mind.upsert_node(node).unwrap();
        }
        let r = handle_mind_query_in(&ctx, &json!({"query":"fence"}), &dir);
        assert!(!r.is_error, "{}", r.content);
        assert!(
            !r.content.contains('<') && !r.content.contains('>'),
            "mind_query output must not contain angle brackets from node text: {}",
            r.content
        );
        assert!(r.content.contains("‹/mind-notes›"), "{}", r.content);
        let stored = crate::mind::Mind::load_at(&dir).unwrap();
        let node = stored
            .find_by_key(crate::mind::NodeKind::Fact, "fact:fence")
            .unwrap();
        assert!(node.title.contains("</mind-notes>"));
        assert!(node.body.contains("<mind-notes>"));
    }
}

#[cfg(test)]
mod mind_query_neighbor_tests {
    use super::*;
    use crate::init;

    fn sample(kind: crate::mind::NodeKind, key: &str, title: &str) -> crate::mind::Node {
        let now = crate::util::utc_now_iso();
        crate::mind::Node {
            id: String::new(),
            kind,
            key: Some(key.into()),
            title: title.into(),
            body: String::new(),
            tags: vec![],
            source: crate::mind::Source::default(),
            status: crate::mind::NodeStatus::Active,
            demand: 0.0,
            pull: 0.0,
            license: None,
            url: None,
            occurrences: 1,
            sessions: vec![],
            created: now.clone(),
            updated: now.clone(),
            last_reinforced: now,
            meta: serde_json::Map::new(),
        }
    }

    #[test]
    fn mind_query_lists_addresses_neighbors_both_directions() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let _ = init::init_workspace(&root).unwrap();
        let paths = HarnessPaths::new(&root);
        let ctx = ToolContext {
            paths,
            approval: ApprovalMode::ReadOnly,
            trusted: false,
            session_id: "mind-query-neighbors".into(),
            sandbox: ResolvedSandbox::unsandboxed(),
        };
        let dir = tmp.path().join("mind");
        let (gap, candidate) = {
            let mut mind = crate::mind::Mind::load_at(&dir).unwrap();
            let gap = mind
                .upsert_node(sample(
                    crate::mind::NodeKind::Gap,
                    "missing_tool:fetch_pdf",
                    "Missing tool: fetch_pdf",
                ))
                .unwrap();
            let candidate = mind
                .upsert_node(sample(
                    crate::mind::NodeKind::Candidate,
                    "candidate:https://example.test/fetch-pdf",
                    "PDF fetch candidate",
                ))
                .unwrap();
            let edge = crate::mind::Edge {
                id: String::new(),
                from: candidate.id.clone(),
                to: gap.id.clone(),
                kind: crate::mind::EdgeKind::Addresses,
                confidence: 0.8,
                origin: crate::mind::EdgeOrigin::Observed,
                status: crate::mind::EdgeStatus::Confirmed,
                created: String::new(),
                last_reinforced: String::new(),
                meta: serde_json::Map::new(),
            };
            mind.upsert_edge(edge).unwrap();
            (gap, candidate)
        };
        let r = handle_mind_query_in(&ctx, &json!({"query": "PDF fetch"}), &dir);
        assert!(!r.is_error, "{}", r.content);
        assert!(
            r.content.contains(&format!(
                "└─ addresses → [gap] Missing tool: fetch_pdf ({})",
                gap.id
            )),
            "candidate hit missing gap neighbor: {}",
            r.content
        );
        let r = handle_mind_query_in(&ctx, &json!({"query": "Missing tool fetch_pdf"}), &dir);
        assert!(!r.is_error, "{}", r.content);
        assert!(
            r.content.contains(&format!(
                "└─ addresses → [candidate] PDF fetch candidate ({})",
                candidate.id
            )),
            "gap hit missing candidate neighbor: {}",
            r.content
        );
    }
}
