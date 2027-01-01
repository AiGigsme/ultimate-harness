# Ultimate Harness Architecture

This document describes how `uh` turns a model into a durable, verified coding agent around any
repository, and records the design decisions behind the code.

## 1. Design inputs

The harness follows the agent-harness model in the attached research notes: `Agent = Model +
Harness`, where the harness is everything around the model that makes multi-step work reliable.

Concrete influences adopted in this code:

- **HarnessMM-style deterministic graphs.** Repeated mechanics are checked steps; the model is called
  for real decisions or repairs, not to rediscover how to run a build every time. Built-in `fix` /
  `fix-tests` plays run the check first and only start an agent session when it fails, then
  re-verify.
- **Memory File as one layer, not the whole harness.** `HARNESS.md` is the disciplined
  rules/procedural-memory layer, paired with searchable facts, session logs, todos, project
  understanding, skills, approvals, verification, and traces.
- **Plugin/seam thinking from DeepSeek Harness and similar systems.** Capabilities are separated
  behind small interfaces: model transport, tool definitions/execution, skills, hooks, plays,
  context assembly, memory, MCP transport, and update logic. The difference here is a single
  zero-config Rust binary that installs the same seams around any repository rather than requiring
  a plugin tree to be assembled first.
- **Universal plug-and-play goals.** `uh init` (and implicit auto-init by `uh launch`, `build`, etc.)
  detects the stack and writes a working harness. A per-user trust store keeps a cloned repository
  from self-trusting its hooks.

## 2. Layer map

| Layer | Module(s) | Responsibilities |
|---|---|---|
| Providers | `provider.rs` | Provider seam (`ModelProvider` trait): 13 built-in profiles, name/URL inference, user selection (`model.json`), OpenAI-compatible + native Anthropic request/response/SSE adapters, model listing, provenance resolution |
| Loop | `agent.rs` | Tool-call loop over the provider seam, bounded steps, forced final answer, bounded retries/backoff, token/cost usage logging, token-aware compaction + overflow recovery, resume, hooks around tools |
| Model transport | `http.rs` | std TCP plain HTTP for local endpoints, `curl` for HTTPS; no TLS dependency |
| Sandbox | `sandbox.rs`, `exec.rs` | Policy resolution (`auto|none|sandbox-exec|bwrap|docker`, network, writable, image), backend probing/fail-closed explicit modes, command wrappers, sandboxed shell runner |
| Evaluations | `eval.rs` | Offline `uh eval`: 14 deterministic policy/behavior scenarios driving the real binary with isolated workspaces + scripted model servers (including local GitHub/raw fixture servers for Scout) |
| Tools | `tools.rs` | 18 tool schemas (including `mind_query`/`report_gap`), dispatch, approval modes, path containment, backups, risk blocklist, deterministic build/test/lint tools |
| Project understanding | `detect.rs` | Deterministic walk, language and stack detection, command matrices, entry points, structure, symbol outlines, git state, test signals, notes; report/snapshot/context renderers |
| Rules & context | `context.rs` | Loads `HARNESS.md`, external instruction files (without duplicating the managed block), skills index, recent facts, capped Mind notes reference block (read-only, after facts), project context under a character budget |
| Memory | `memory.rs` | Append-only facts JSONL with secret rejection + lexical search; append-only session JSONL; session summaries; fact dedupe/compaction |
| Mind | `mind.rs` | Persistent user-level cross-project graph (`~/.ultimate-harness/mind`): append-only nodes/edges op logs, `0700`/`0600`, replay/compaction with lock, gap capture + threshold counters, decayed effective demand, capability/skill sync, read-only context notes, `Candidate`/`Sheet` nodes + structured `meta` (4 KB cap) + JSON counters, ranked neighbors, reserved attractor/promotion scaffold |
| Scout | `scout/mod.rs`, `scout/net.rs`, `scout/sources.rs`, `scout/license.rs`, `scout/think.rs` | Gap → Candidate + Sheet research: allowlisted HTTPS GET network policy (size/timeout/delay/redirect re-check, 403/429 exhaustion, header-file GitHub token), source parsers (GitHub/crates/npm/PyPI/HN/SearXNG), code-fingerprinted license gate, tool-free strict-JSON model calls with neutralized `<untrusted>` blocks and deterministic fallbacks, cooldown/budget/exploration pipeline, dry-run, run logs/status, schedule text, candidate rows |
| Skills | `skills.rs` | Seven built-ins + project `.harness/skills/*.md` with frontmatter; project skills override built-ins by name |
| Hooks | `hooks.rs` | `.harness/hooks.json` event matching, stdin JSON, timeout/capture, trust gate, block/observe semantics |
| Deterministic plays | `plays.rs` | Built-in graphs (`understand`, `build`, `test`, `verify`, `fix`, `fix-tests`, `review`), custom JSON graphs, gating, repair resolution, report persistence |
| Scaffold | `init.rs` | Idempotent directory/file scaffold, generated rules/project skill/MCP snippet, managed `AGENTS.md` block, snapshot updates |
| Config & trust | `config.rs` | `.harness` paths and `Config` defaults/roundtrip; per-user `trust.json` with private permissions |
| Interop | `mcp.rs` | MCP stdio server: JSON-RPC 2.0 newline protocol, read-only default tool set, explicit write/exec flags |
| Update | `update.rs` | Version compare, GitHub release parsing, asset selection, checksum lookup, secure binary replacement |
| CLI/REPL | `cli.rs` | Manual argument parser per command, human/JSON output, interactive slash commands, banner/status/doctor/trace |
| Company add-on | `company/` (`model`, `store`, `claims`, `wakes`, `admission`, `executor`, `prompt`, `tools`, `mcp`, `agents`, `cli`) | M0 standalone team orchestration: locked JSON company state + audit, wake queue + pure admission gates, scheduler tick, `uh_local` runs via `AgentSession` with claim-filtered `flywheel_*` tools, tasks/work products/documents/inbox/skills/costs/budgets, stdio MCP per run, read-only company dashboard. See `docs/COMPANY.md` |
| Shared utilities | `util.rs`, `exec.rs`, `ui.rs` | Time/ISO formatting, path normalization/containment, atomic writes, git helpers, command execution with timeout/process-group kill, ANSI UI |

Dependencies are deliberately minimal: `serde` + `serde_json` at runtime; `tempfile` for tests.

## 3. Workspace layout and ownership

```text
<project>/
  HARNESS.md                 user-owned rules + managed snapshot block (markers)
  AGENTS.md                  existing content preserved; managed block appended once
  .harness/
    config.json              project config; provider/endpoint/model/budgets/stream/retries/sandbox/auto-approval are trust-gated
    .gitignore               sessions/, state/, checkpoints/
    hooks.json               lifecycle hooks (trust-gated)
    plays.json               custom play graphs
    mcp.json                 MCP client snippet (not auto-merged into other tools' configs)
    skills/*.md              project skills
    memory/facts.jsonl       durable facts, one JSON per line
    sessions/<id>.jsonl      append-only session event logs
    state/project.json       last deterministic scan
    state/last_play.json     last play report
    checkpoints/<session>/   pre-edit copies of files (relative paths preserved)
    UNDERSTANDING.md         human-readable deterministic scan
```

Per-user state lives outside the repo:

```text
~/.ultimate-harness/trust.json   canonical workspace paths explicitly trusted
~/.ultimate-harness/mind/        persistent Mind graph: nodes.jsonl, edges.jsonl, counters.json, meta.json (0700 dir / 0600 files)
~/.ultimate-harness/mind/scout/  optional schedule --print log target: scout.log
```

`HarnessPaths::new` canonicalizes the workspace. `HARNESS_HOME` relocates the per-user directory for
isolation/tests.

## 4. Tool pipeline

The agent receives OpenAI function schemas from `tools::tool_definitions()` (also filtered for MCP).
A tool call passes through:

1. **Argument decoding** — invalid JSON becomes an error tool message returned to the model.
2. **Pre-tool hooks** (trusted workspaces only) — stdin JSON `{event, workspace, data:{tool,
   arguments, session}}`; any non-zero exit blocks the tool with a message.
3. **Approval mode / risk checks** — inside `tools::execute_tool`:
   - `read-only`: inspection tools, memory writes, todos, skill loading allowed; write/edit/shell and
     build/test/lint return errors. `project_map` returns the map without saving reports/state.
   - `ask`: write/edit/run_command print a preview or command and call `ui::confirm`; EOF/non-yes denies.
   - `auto`: mutating tools execute without prompt. Destructive command patterns are still denied.
4. **Implementation** — workspace containment, symlink checks, size/line caps, output caps and
   timeouts; writes are atomic and existing files are backed up first.
5. **Post-edit hook** (inside write/edit) and **post-tool hooks** (agent loop) — results are appended
   to the tool output and logged; post-hook failures do not undo already-applied changes.
6. **Tool message** — `role: "tool"` with `tool_call_id` is appended to conversation, logged as a
   `message` event, and becomes model-visible on the next request.

### Path safety

- `resolve_existing_file` / `resolve_existing_dir`: normalize `.` and `..` lexically, require the
  path to be under the canonical root (also accepting the opened non-canonical root alias such as
  `/var` vs `/private/var` on macOS), then canonicalize and re-check containment. A symlink inside
  the workspace pointing outside is rejected.
- `resolve_for_write`: rejects escapes and walks every existing component with `symlink_metadata` so
  **any** symlink in the target path is refused, not only escaping ones. This intentionally refuses
  writes through symlinked directories to avoid TOCTOU ambiguity. Directories cannot be written as
  files.
- `read_file` refuses NUL-containing/binary data; `search_files` skips files over 1 MiB and binary
  files; the project walker skips symlinks and ignored build/vendor dirs.

### Tool list

Inspection: `project_map`, `list_files`, `read_file`, `search_files`, `git_status`, `git_diff`.
Mutation: `write_file`, `edit_file` (unique exact replacement unless `replace_all`), `run_command`.
Verification: `run_build`, `run_test`, `run_lint` (detected primary-stack commands).
State: `remember`, `recall`, `todo_write`, `load_skill`.
Mind: `mind_query` (read-only search; never writes, 4000-char result cap), `report_gap` (write;
  denied in read-only; `agent:<slug>` demand +1 origin agent). Default MCP exposes `mind_query`;
  `--allow-write` adds `report_gap`.

`project_map` is read-only-aware: in `ReadOnly` mode (agent read-only runs and default MCP) it scans
in memory and returns the compact map with a "no files written" notice. Outside read-only mode (or
when MCP writes/exec are enabled) it also saves `.harness/UNDERSTANDING.md`, state, and the managed
rules snapshot.

### Command execution

`exec::run_shell_sandboxed` wraps `sh -c` via the resolved sandbox backend
(`sandbox-exec -p PROFILE /bin/sh -c ...`, `bwrap ... -- sh -c ...`, `docker run --rm ... sh -c ...`,
or direct `sh -c` for explicit `none`), then spawns it with `current_dir(root)`, piped stdout/stderr,
and a reader thread per stream that optionally echoes lines and captures up to 512 KiB per stream.
On Unix the child gets its own process group (`process_group(0)`); on timeout the group is killed
with `kill -KILL -<pid>` and the child is reaped. Results record exit code, timeout flag, duration,
and captured streams. `run_shell_full` delegates with an unsandboxed context for direct test helpers;
all tool, play, hook, and MCP command paths call the sandboxed entry point.

Sandbox details:

- `SandboxMode::Auto` resolves to `sandbox-exec` if usable on macOS, else `bwrap` if its namespace
  probe succeeds on Linux, else `none` (only when no native backend is usable). Explicit
  `sandbox-exec`/`bwrap`/`docker` requests fail closed when the backend is missing/unusable.
- `SandboxPolicy` fields: `mode` (default `auto`), `network` (default `false`), `writable` (default
  `["."]`), `image` (default `ubuntu:24.04`), `build_network` (default `false`); CLI
  `--sandbox`/`--sandbox-network` override per run.
- macOS profile: `allow default`, `deny network*` unless network allowed, `deny file-read*` for HOME,
  harness home and `/root`, then `allow file-read*` only for the workspace, read-only sources,
  configured writable paths and selected toolchain/cache paths; a private per-run `HOME`/`TMPDIR`
  lives in the system temp dir (outside the workspace git tree). `deny file-write*` then
  `allow file-write*` for workspace + writable paths + standard `/dev` devices (no blanket
  `/private/tmp` + `/tmp` writes).
- `bwrap`: `--unshare-all` (+ `--share-net` only when network allowed), read-only `/`, `--tmpfs`
  over HOME + harness home with only toolchain/cache paths re-bound read-only, writable bind of
  workspace + extra writable paths, `--dev /dev`, `--proc /proc`, private per-run `HOME`/`TMPDIR`,
  `--setenv` for hook env and `HARNESS_WORKSPACE`.
- `docker`: `run --rm` (+ `-i` for stdin payloads), `--network none` unless allowed, `-v workspace:workspace`,
  `-w workspace`, extra writable binds, env pairs via `-e`, configured image, `sh -c command`.
- Untrusted project config cannot change sandbox policy (`effective_for_trust` resets it with a
  warning); user CLI flags and trusted project config / user selection control it.

## 5. Agent loop and sessions

### Request/response

The provider seam (`provider::ModelProvider`) builds the provider-specific request body. The
OpenAI-compatible adapter sends the following shape (Anthropic uses `{model, max_tokens, system,
messages, tools}` with native `tool_use`/`tool_result` blocks and `x-api-key` + `anthropic-version`
headers):

```json
{
  "model": "...",
  "messages": [
    {"role": "system", "content": "..."},
    {"role": "user", "content": "..."},
    {"role": "assistant", "content": null, "tool_calls": [...]},
    {"role": "tool", "tool_call_id": "...", "content": "..."}
  ],
  "temperature": 0.2,
  "stream": false,
  "tools": [{"type": "function", "function": {"name": "...", "description": "...", "parameters": {...}}}]
}
```

The parser for each provider accepts string or array content parts, missing tool-call IDs
(synthesized), and string or object arguments; provider `error` payloads become clear errors. With
`stream: true` and an SSE response body, both adapters accumulate content deltas, fragmented
tool-call/tool-use arguments, finish/stop reason, and trailing usage before producing the same
`ModelReply`. `usage` is logged in a `model_call` event (tokens, optional cost, retries, duration,
stream flag). `finish_reason` is logged. System prompt includes date, approval label, trust state,
operating loop/rules, project snapshot, skills index, latest facts, and the rules bundle.

### Turn loop

```text
user message -> log
for step in 1..=max_steps:
  compact_if_needed()
  request with tools
  log assistant message (content + tool_calls)
  if no tool_calls: log turn_end, return
  for each tool call: run pipeline, log tool message
budget exhausted:
  compact_if_needed()
  request with no tools + transient budget note (not persisted as user message)
  log final assistant message, turn_end(budget_exhausted=true), return
```

`max_steps` is clamped 1..=64 (config default 16; CLI `--max-steps`). A failing final-answer request
is surfaced as an error and logged. Errors from HTTP/model calls are logged as `error` events with
the step number.

### Session event log

Each session is `.harness/sessions/<id>.jsonl`, one JSON object per line, with `ts` and `type`:

| Type | Payload / purpose |
|---|---|
| `session_start` | `model`, `workspace`, `resumed:false` |
| `session_resume` | `model`, `workspace` when reopening an existing log |
| `message` | Serialized model-visible message: `role`, `content?`, `tool_calls?`, `tool_call_id?` |
| `todo` | Last full todo array; resume restores it |
| `compaction` | `dropped_messages`, `remaining_messages`, `reason`, note |
| `turn_end` | `steps`, `tool_calls`, `finish_reason` or `budget_exhausted` |
| `error` | Model/transport error text and optional `step` |
| `file_mutated` | Tool name that changed a file |
| `hook` / `hook_error` / `hooks_skipped` | Hook lifecycle observability |
| `session_end` | `reason` (`exit`, `error`, `new-session`, `play-complete`, ...) |

**Model-visible means logged:** every user, assistant, and tool message is appended to the event log
before/at the point it enters `messages`; resume reconstructs messages only from `message` events.
This makes session logs sufficient for replay/trace and matches the durability principle in the
research notes.

### Resume

`AgentSession::new` with `resume` chooses the explicit session id (erroring if missing) or the newest
session by `updated_at` (starting new only if none exist). It loads message events and the last todo
event, logs `session_resume`, and leaves the session ready for another turn. No session files are
duplicated. CLI syntax: one-shot `uh launch --resume "prompt"` or `--resume <known-id> "prompt"` /
`--session <id> "prompt"`; REPL `/resume [id]`; `uh trace` lists ids.

### Context compaction

Budget is `config.max_context_chars` (8k..400k, default 60k) including system prompt. When exceeded,
the oldest whole turns are dropped: cut points advance to the next `user` message so assistant/tool
call pairs stay intact; the latest user turn is always retained. Harness notes (`harness: true`) do
not count as user turns. If the current turn alone exceeds the budget, its oldest tool results are
shortened to a stub (newest four kept). A `compaction` event records counts.
`/compact` forces dropping everything before the latest user turn. The full transcript remains in the
JSONL log. This is deterministic budget trimming, not model summarization.

## 6. Project understanding

`detect::scan_project` walks at most 30,000 files and depth 14, skipping symlinks and ignored
directories (`.git`, `target`, `node_modules`, virtualenvs, caches, build outputs, `.harness`, ...).
It produces:

- Language histogram (files + bytes) and source-file count.
- Stack detection with command matrices (Rust/Cargo, Node, Python, Go, CMake, Maven, Gradle, .NET,
  Zig, Makefile fallback). Node uses lockfiles for package manager and reads `scripts`; Python
  chooses pytest/unittest and optional ruff/black; CMake enables ctest when tests are referenced.
- Entry points (`src/main.rs`, `main.py`, `index.ts`, `main.go`, ...), top-level structure counts,
  README title/summary, git branch/head/dirty count/last commit.
- Key files (entry points first, then shallow source files) with up to 10 extracted symbols each:
  Rust (`fn`, `struct`, `enum`, `trait`, `impl`, `mod`), Python (`def`, `class`), JS/TS
  (`function`, `class`, `interface`, `type`, `enum`), Go (`func`, `type`).
- Test signals by path patterns, instructions present, and notes: no manifest, no test files by path
  (inline tests may exist), multiple ecosystems, sensitive filenames present (values never read),
  large files, scan cap hit.

Scanning is deterministic and local; no model is used. `uh understand` writes
`.harness/UNDERSTANDING.md` + `state/project.json` and refreshes only the marked snapshot block in
`HARNESS.md`.

## 7. Play engine

A play is `{name, description, steps}`. Each step has an `id`, optional `description`, a `kind`, and
kind-specific fields plus `needs`, `when_failed`, `optional`, and `timeout_secs`.

Validation (built-in and custom) rejects empty names/steps, duplicate IDs, references to steps that
are not defined earlier, command steps without a command, and agent steps without a prompt.

Execution is declaration order with gating:

1. If `when_failed` is set, the step runs only when that earlier step's status is `fail` (otherwise
   `skip`). If `needs` is set, every dependency must be `pass` (otherwise `skip`).
2. Step kinds:
   - `scan` runs `scan_project` + `write_understanding`; in `ReadOnly` mode it scans in memory only
     and writes nothing.
   - `note` prints/records its command/prompt/description and passes.
   - `command` runs via the sandboxed shell runner with optional pre/post build hooks (trusted only),
     live echo unless quiet, timeout clamped 1..=3600s. In `ReadOnly` mode the step fails without
     executing. Plays resolve the sandbox policy once at start (`PlayRunOptions.sandbox_mode`/
     `sandbox_network` overrides config) and pass it to every command/verify step and to the agent
     step's session.
   - `agent` starts a durable `AgentSession` with the play's approval/model/provider/endpoint/stream/
     sandbox/quiet settings.
     If gated by `when_failed`, it appends the failing step's captured output tail to the prompt. If
     `verify` is set, that command runs after the agent finishes and determines step pass/fail.
3. Statuses are recorded per step; output tails (head 2k + tail 5k) are retained for repair prompts
   and the report.
4. **Repair resolution:** a failed step is considered resolved when a later `when_failed` step ran and
   passed. Overall success = no unresolved required failure. A pure check pass skips the agent step
   entirely (`when_failed` not triggered), so no model is called.
5. The report (play name, timestamps, success, per-step status/message/exit code/output tail/timing)
   is written to `.harness/state/last_play.json` for writable runs; `ReadOnly` runs do not persist it.

Built-in plays are generated from the current scan:

- `understand`: `scan`.
- `build` / `test`: one command step from the primary stack, or a clear error if unavailable.
- `verify`: build (if detected), test (if detected), lint (optional if detected); errors when neither
  build nor test exists.
- `fix`: `check` = build command; `fix` = agent step with `when_failed: check` and `verify` = build.
- `fix-tests`: same for test command.
- `review`: one agent step reviewing `git_status`/`git_diff`, no edits required.

`uh verify --fix` composes `fix` (when build exists), `fix-tests` (when tests exist), then a final
clean `verify` pass. Custom plays with the same name override built-ins. `resolve_play_with_origin`
reports whether the chosen play is built-in or repo-supplied; custom origin survives name overrides
of built-ins.

Command-step approval matrix for custom plays:

| Workspace / mode | `ask` | `--yes` (auto) | `--read-only` |
|---|---|---|---|
| Untrusted | Prompt with play/step/exact command; denial fails step | Runs (explicit opt-in auto consent) | Denied without execution |
| Trusted (`uh trust`) | Pre-approved project play, runs | Runs | Denied without execution |

Built-in plays use detector-generated commands and do not show the custom-play prompt. CLI
`build`/`test`/`verify`/`play run` in read-only mode skip auto-init and state refresh (using cached
state or an in-memory scan) so no scaffold/state/report files are created by those paths.

## 8. Memory, skills, hooks

### Facts

`add_fact` validates non-empty, max 4,000 chars, normalizes up to 8 lowercase tags, and rejects
credential-looking text via conservative heuristics (`looks_like_secret`). Each fact is
`{id: fact-<ms>-<pid>-<counter>, text, tags, created_at, source}` appended as one JSON line. Corrupt
lines are skipped on read. Search is deterministic lexical scoring: token overlap, exact phrase
bonus, tag matches, recency tie-break; empty query returns most recent facts. `compact` removes
exact normalized duplicates, keeping the first, and rewrites atomically.

### Skills

Built-ins (`poteto-mode`, `plan`, `debug`, `verify`, `redteam`, `review`, `refactor`, `ship`, `onboard`) are compiled into the
binary and listed with descriptions in the system prompt. `poteto-mode` embeds the UH-adapted pstack mode and points to the vendored MIT toolkit in `vendor/pstack/` (60 skills, 22 playbooks, 24 principles; see `vendor/pstack/UH-POTETO-MODE.md`). Project files in `.harness/skills/*.md`
accept optional frontmatter (`name`, `description`); if absent, the filename and first text line are
used. Project skills override built-ins by name. `load_skill` loads full instructions on demand,
capped at 14k chars. `uh init` generates `.harness/skills/project.md` from the detected snapshot and
never overwrites it.

### Hooks

`HooksFile { hooks: [{event, command, enabled(default true), timeout_secs(default 30)}] }`. `run_event`
filters enabled matching hooks; for untrusted calls it only increments `skipped_untrusted` (nothing
executes). Trusted hooks run `sh -c` with JSON payload on stdin and `HARNESS_EVENT`, workspace env;
outputs are captured/capped; failures are returned in `HookOutcome`. `pre_tool` failures block tool
execution; `pre_build` failures block command steps; `session_start` runs once for new sessions;
`post_edit` runs inside write/edit for trusted workspaces; `post_tool` runs after execution and
appends results. Hook results are logged as events. Hook loading/parse errors are reported, never
fatal to the loop.

### Trust and project-config policy

`config::set_trusted_at` writes `trust.json` under `HARNESS_HOME`/`~/.ultimate-harness` with owner-only
directory/file permissions on Unix, storing canonical workspace paths. `is_trusted` is consulted by
agent/session/play/CLI each run. Tests use isolated `HARNESS_HOME` directories or explicit
`*_at(home, root)` helpers to avoid global-state races.

`Config::effective_for_trust(trusted)` applies the project-config boundary. For an **untrusted**
workspace it clears project `provider`/`model`, resets `base_url` to the default
`http://127.0.0.1:11434/v1`, caps `max_steps`, `max_context_chars`, `max_output_tokens`, and
`max_retries` at defaults, resets `context_tokens`/`stream`, resets `sandbox` to the default auto
policy, downgrades `auto` approval to `ask`, and returns human-readable warnings for ignored
provider/endpoint/model/sandbox values. Environment variables (`HARNESS_PROVIDER`,
`HARNESS_BASE_URL`, `HARNESS_MODEL`, `HARNESS_STREAM`, `HARNESS_MAX_RETRIES`, provider API keys) and
CLI flags remain user-controlled overrides; user-level `uh model` selection (`model.json` in
`HARNESS_HOME`) is also user-controlled. `AgentSession::new` prints warnings (stderr if quiet) before
provider/model resolution and logs a `config_warning` event; `status` and `doctor` show effective
values and warnings. For a **trusted** workspace the normalized project config applies unchanged
(provider, endpoint, model, budgets, approval, stream/retries, sandbox).

Trust also gates hooks, trusted project `auto` approval, and pre-approval of custom-play command
steps. It never disables read-only denial, destructive-command blocks, or `ask`-mode prompts for
agent tools.

### Read-only contract

`--read-only` (or approval mode `read-only`) denies tool writes/edits, shell commands, build/test/lint
tools, and play command steps, and wins over `--yes`. Read-only build/test/verify/play runs do not
auto-initialize the harness, do not refresh project state, use cached state or scan in memory, and do
not write `last_play.json`; `project_map` and MCP's default keyless context return maps without saving
reports. Memory writes (`remember`), todos, and skills remain available to the agent as
non-source-mutating state tools. A session that actually starts (e.g. `uh launch --read-only`) may
auto-create the scaffold on first use and appends its audit log under `.harness/sessions/`; this is
documented as harness overhead, not project mutation.

## 9. CLI and UX

Argument parsing is manual per command (`parse_args` supports canonical bool/value options with short
aliases, `--flag=value`, `--` terminator, and clear errors for missing values/unknown options),
keeping the dependency footprint at serde/serde_json. Errors print to stderr; JSON modes print valid
JSON to stdout; ANSI colors are disabled for non-TTY, `NO_COLOR`, `HARNESS_NO_COLOR=1`, or `TERM=dumb`.
Exit codes: 0 success, 1 operation/check failure, 2 usage error.

`uh init` is idempotent and reports created vs kept files. `uh launch` auto-initializes if missing,
builds banner with model/endpoint/session/mode/counts, and runs either one-shot or REPL. REPL slash
commands mutate the live session (model, approval, todos, compact) or delegate to the same play/scan
functions. `/build`, `/test`, `/verify`, `/understand` refresh the system prompt afterward.

`doctor` computes checks once and emits either colored lines or `{version, workspace, ok, checks}`.
Checks: workspace, harness initialized, config parse validity, git, curl, project detection,
endpoint models (`GET {base}/models` with Ollama `/api/tags` fallback), configured/auto-selected
model, trust, memory/session counts, custom plays parse, hooks parse if present. Untrusted project
config values that are ignored produce `config_policy` warnings. Only `fail` makes the exit code 1.
`status [--json]` applies the same effective-config policy and includes `config_warnings`.

`trace` lists sessions (newest first) or formats events compactly: user/assistant/tool messages, tool
call names/args, todos, compaction counts, turn summaries, hooks, mutations, errors. `--json` returns
the last N raw events.

## 10. MCP server

`mcp::run_stdio` canonicalizes the workspace, builds a `ToolContext` with session `mcp`, and loops
over stdin lines. `parse_and_handle` sends each non-empty line to `handle_rpc`:

- Parse errors → JSON-RPC `-32700`.
- Messages without `id` are notifications and produce no output.
- `initialize` → protocol version `2024-11-05`, tools capability, server info, instructions.
- `ping` → `{}`.
- `tools/list` → only allowed tool definitions with `name`, `description`, `inputSchema`.
- `tools/call` → validates the tool is allowed (else `-32602` with enable-flag hint), runs
  `execute_tool`, returns `{content:[{type:"text", text}], isError}`.
- Unknown methods → `-32601`.

Tool allowlist: read tools by default; `--allow-write` adds write/edit/remember; `--allow-exec` adds
commands/build/test/lint. stdout carries only protocol JSON; nothing else is printed there. The
default MCP context (neither write nor exec enabled) uses `ApprovalMode::ReadOnly`, so
`project_map` does not save reports/state and read tools are side-effect-free. Enabling `--allow-write`
or `--allow-exec` switches the context to `Auto` (tools are still restricted to the enabled allowlist);
`project_map` then saves its report like normal operation. MCP command tools receive a
`ResolvedSandbox` built from the effective untrusted config (default `auto` policy), so execute tools
are sandboxed even when invoked from another harness.

## 11. Update design

- `compare_versions` parses optional leading `v`, numeric core fields, and `-prerelease` suffix:
  releases sort above pre-releases of the same core.
- `parse_release` extracts tag/version/url/body/assets and computes `update_available` relative to the
  running version.
- `select_asset` matches OS/arch keywords and skips checksum/signature/text assets.
- `check_latest` calls the GitHub releases API with a user agent; 404 gets a clear "not published"
  message.
- `apply_update` downloads the matching asset with `curl` to a sibling temp file, looks for a
  checksum asset, extracts the matching line, computes local SHA-256 via `shasum -a 256` or
  `sha256sum`, and aborts + deletes temp on mismatch. Without a usable checksum it refuses unless
  `--force`. It then moves the running executable aside, renames the new file into place (restoring
  the old one on failure), and removes the backup. The apply path is not yet exercised against a
  real GitHub release because the default repo has no published release.

## 12. Testing and verification evidence

- **Unit tests (68):** config defaults/trust/effective-for-trust isolation incl. provider/stream/
  sandbox reset, util time/truncation/containment/symlinks/secrets, exec capture/timeout, HTTP
  parsing/chunked decode, detection for Rust/Node/Python/Makefile/empty projects/sensitive
  filenames/snapshot markers, skills overrides, hooks trust/blocking/JSON input/malformed config,
  memory facts/search/dedupe/sessions, tools approval modes/containment/symlink escape/backups/edit
  ambiguity/risk blocklist/command output/todo/skill/memory/project_map read-only vs writable, play
  built-ins/gating/optional lint/repair resolution/invalid custom definitions/read-only blocking+
  no-write scan, agent response parsing/model picking/scripted tool loop/resume/read-only denial/
  forced final answer/compaction, provider profiles/resolution/selection roundtrip/Anthropic request
  shape and response/error/SSE parsing/OpenAI usage and SSE accumulation, sandbox mode parsing/
  wrappers for all backends/explicit missing backend fail-closed, MCP RPC initialize/list/call/flag
  gating/errors, update version/asset/checksum logic, context prompt assembly and managed-block
  stripping, eval scenario registry.
- **End-to-end CLI tests (19, `tests/cli.rs`):** real binary for init/understand/idempotence,
  build/test/verify/custom play/failure exit code, launch auto-init + tool loop + trace + durable
  resume, read-only tool denial, read-only blocking of build/test/verify/custom-play commands with no
  scaffold/report writes, custom-play consent (`n`/`y`/`--yes`/trust), untrusted project-config
  isolation, MCP stdio side-effect checks, REPL slash commands, memory/skills/hooks/trust/status,
  doctor unreachable/healthy endpoint checks, help/version/unknown command, `providers` + `uh model`
  selection/reset + Anthropic key-required failure, Anthropic scripted round-trip with request-shape
  and token assertions, usage/cost + 429 retry, SSE chunk accumulation, context-overflow recovery,
  sandbox workspace-write/network enforcement + doctor reporting, and `uh eval --json --save` offline
  suite.
- **Offline evaluation suite:** `uh eval --json` runs 26 scenarios / 132 checks (read-only,
  untrusted-config, approval-denial, custom-play-consent, secret-memory, resume-durability,
  compaction-on-resume, tool-budget-final, repair-play) against the real binary with isolated temp
  workspaces + scripted HTTP model servers; CI asserts `ok`.
- **Local live verification:** release build with Rust 1.100.1 produces a ~1.8 MiB 0.2.0 binary.
  Ollama with `gpt-oss:20b` on `127.0.0.1:11434`: 0.1.0 `read_file` tool call + answer (9.1s wall),
  durable resume, and `uh test --fix --yes` repairing a failing Rust test (edit → verify → re-run,
  ~8s); 0.1.1 read-only launch smoke (8.4s) + `build --read-only` exit 1 with no `target/`.
  0.2.0 live smoke: `uh providers --json` returned 13 profiles and both API adapters; `uh status
  --json` showed `provider=ollama` (default), 32,768-token window, `sandbox=sandbox-exec (network
  denied)`, stream=false, retries=2; `uh doctor --json` passed provider/endpoint/model (auto-selected
  `gpt-oss:20b`) and sandbox (`active=sandbox-exec (network denied)`, sandbox-exec
  available, bwrap/docker unavailable on the dev Mac) with trust warn; `uh launch ... --read-only`
  performed a real `read_file` tool call and answered in 9.15s while logging two `model_call` events
  totaling 5,652 tokens (2,723+48 and 2,847+34) and formatted trace lines; source hash unchanged and
  no `target/`. Release `uh eval --json` passed 26/26 scenarios and 132/132 checks.

## 13. Known limitations / deliberate trade-offs

- Sandboxing is OS-facility based (macOS `sandbox-exec`, Linux `bwrap`, Docker) rather than a VM:
  allowed writable paths still inherit read access, HOME/harness-home reads are hidden with a small
  toolchain/cache allowlist, network is denied by default and trusted build networking is opt-in
  (`sandbox.build_network=false` default; `sandbox.network`/`--sandbox-network` or explicit config
  opt-in required), Docker requires a working daemon and a task image containing the toolchain,
  `bwrap` requires user namespaces, and `auto` falls back to `none` when no native backend is
  usable. Explicitly configured backends fail closed. Untrusted config cannot disable or loosen the
  sandbox. Detected build/test tools run without an extra prompt in `ask` mode by design
  (verification layer), disabled by `--read-only`.
- Risk blocklist is pattern-based and cannot catch obfuscated destructive commands; approval preview
  and the sandbox backend are the real gates.
- Context compaction is turn-dropping/truncation, not semantic summarization; token budgets use a
  provider-profile window plus a chars/4 token estimate, not model-specific tokenizer counts.
- Streaming (`--stream`) supports SSE accumulation for OpenAI-compatible and Anthropic wire formats
  (content deltas, fragmented tool-call/tool-use arguments, finish reason, trailing usage) but the
  HTTP transport buffers the response body; terminal output is painted after the body arrives, not
  token-by-token during network reads.
- Provider profiles cover common endpoints; hosted provider live verification requires user API keys
  (Anthropic adapter is covered by scripted tests/request-shape assertions; no live API key was
  available in this environment). TLS/HTTPS still relies on system `curl`.
- Path containment normalizes lexical `..` and canonicalizes existing paths; a narrow external-writer
  TOCTOU window remains between containment checks and I/O, and write tools intentionally refuse all
  symlink components rather than resolving them.
- Plain HTTP host parsing does not implement IPv6 literal hosts; use HTTPS/curl or a hostname for
  those. HTTPS support depends on system `curl`.
- Only one primary stack drives built-in build/test plays; other detected stacks are reported and can
  be wired via custom plays.
- Secret detection in memory is heuristic.
- Agent loop is single-threaded (one tool call at a time; status lines appear as actions happen).
- `uh eval` is a fast deterministic offline policy suite (26 scenarios/132 checks), not a substitute
  for the external τ²-bench or Terminal-Bench/Harbor datasets; the adapter recipe is documented in
  `benchmarks/terminal-bench/`, and a full external benchmark run is not executed in CI.
- Update `--apply` requires `curl`, `shasum`/`sha256sum` and a published release; it is unit-tested
  but not yet live-tested against a published GitHub release.

## 14. v0.3.0 P2 addendum

- **Customization:** `context::build_system_prompt` appends optional `.harness/prompts/system.md`.
  `tools.rs` loads validated `.harness/tools.json` custom tools as `custom_<name>`; execution expands
  `{{arg}}` placeholders with single-quote shell escaping, validates workspace-relative `cwd`,
  uses the resolved sandbox, and goes through the Ask/ReadOnly/Auto approval gate. Malformed
  manifests fail `AgentSession::new` before any model call. Loop policy fields `forced_final`,
  `temperature`, `timeout_secs` are trust-gated config.
- **Role routing:** trusted `Config.roles` maps role names to `{provider, model, base_url,
  max_steps}`. `--role` selects one; config-sourced fields record `role:<name>` provenance; repair
  and review plays default to `edit`/`review` roles. Untrusted roles are cleared with a warning.
- **Campaign board + worktrees:** `src/tasks.rs` stores replayable task snapshots in
  `.harness/tasks.jsonl` (`uh tasks list|show|add|set|merge`). `delegate` spawns a quiet child
  `AgentSession` in `.harness/worktrees/<task-id>` on branch `uh/<task-id>`, records `in_progress` →
  `done`/`failed` with evidence summary, commits child files excluding `.harness`/`HARNESS.md`/
  `AGENTS.md`, and returns worktree/branch/session/steps/tokens/changed-files evidence. Parent
  workspace stays untouched until `uh tasks merge <id>`, which refuses non-`done` tasks and dirty
  parent trees (outside `.harness`), merges `--no-ff`, aborts on conflict leaving parent intact and
  worktree kept, and cleans worktree+branch after clean merge.
- **Hardening:** `uh memory edit|forget`; `util::redact_secrets` redacts credential-looking tokens
  before session event lines are persisted; session `.lock` files with stale-PID cleanup prevent
  concurrent resume writes and are released on finish/drop; read-before-edit requires a recorded
  SHA-256 base hash in `.harness/state/reads/<session>.json` for existing-file writes/edits and
  refuses stale bases; `sha2` is the only added runtime dependency. `uh restore` restores
  pre-edit checkpoints; `uh gc` applies `retention_days`/`--days` to sessions/checkpoints.
- **CLI/release:** global flags may precede subcommands; `uh completions bash|zsh|fish`; init/launch
  guard `/` and `$HOME` unless explicit/`--no-init`/`--allow-home`; `CHANGELOG.md`; supported
  platforms are macOS and Linux (Unix-like, `sh`-based), Windows not supported. CI builds/tests on
  macOS+Linux, runs release `uh eval --json`, uploads per-OS artifacts; release assets
  `uh-macos-aarch64`, `uh-linux-x86_64`, `SHA256SUMS` back the live-tested `uh update --apply`.

### P2 verification evidence

- Unit tests: **79**; end-to-end CLI tests: **23**; total **102**; `cargo fmt --check` and
  `cargo clippy --all-targets -- -D warnings` clean; offline `uh eval` 26 scenarios / 132 checks.
  Tests added for custom tools/manifests/prompts/loop policy, role routing, task worktrees
  merge/conflict/dirty-parent, memory edit/forget/redaction/prune, session locks, read-before-edit,
  checkpoint restore, global flag reorder, completions, and HOME/root guard.
- Supported platforms are explicitly macOS and Linux; Windows is not supported (shell execution and
  hooks rely on Unix `sh`/process-group semantics; CI covers macOS + Linux only).

## 15. v0.4.0 "Trust & Flow" addendum

- **Autonomy profiles (`config::AutonomyProfile`):** per-workspace `plan | developer | locked`
  stored per-user in `trust.json` (`profiles` map; legacy trusted entries default to developer).
  `workspace_profile_at` returns `Locked` whenever the workspace is not trusted, otherwise the stored
  profile (default `Developer`). `set_workspace_profile_at` trusts for `plan`/`developer`, and removes
  trust+profile for `locked`; `set_trusted_at(true)` seeds `developer`; revoke removes profile.
- **Approval resolution (`tools::effective_approval_with_profile`):** `--read-only` and `plan` always
  produce `ReadOnly`; `--yes` always `Auto`; trusted `developer` produces `Auto` inside the sandbox
  unless trusted project config explicitly tightens to read-only; locked/untrusted keeps ask and
  downgrades project `auto`. CLI computes approval from profile; `AgentSession.profile` is shown in
  banner/`/status` and runtime config events; `uh profile --json` reports capability matrix.
- **Sandbox build networking:** `SandboxPolicy.build_network` (default false; opt-in) + `ResolvedSandbox`
  `build_network`/`for_build(trusted)`. Tools `run_build`/`run_test`/`run_lint` and built-in
  build/test/verify/fix/fix-tests play command/verify steps use the trusted-build sandbox (network
  allowed only when trusted + build_network); `run_command`, custom plays, custom tools, and untrusted
  runs use the strict sandbox. `uh doctor` includes trusted build network state in the sandbox check.
- **Tests (current):** 260 unit + 73 CLI + 6 property; offline `uh eval` 26/26 scenarios / 132 checks;
  `scripts/uh-e2e-verify.sh` runs five isolated end-to-end suites. Sandbox/build-network tests cover
  one-boundary trust, read/write confinement, secret-env stripping, and opt-in build networking.

## 16. v0.5.0 capability addendum

- **MCP client (`mcp_client.rs`):** `.harness/mcp_servers.json` validated (`name`, `command`, `args`,
  `env`, `enabled`; duplicates/empty/bad names rejected). `AgentSession::new` starts configured
  servers only when the workspace is trusted; each client runs `initialize` (protocol 2024-11-05),
  `notifications/initialized`, `tools/list`, exposes tools as `mcp_<server>__<tool>` (validated
  unique names, schemas appended to model tool definitions), and implements `tools/call` content
  extraction/error handling. Tool calls go through the agent approval pipeline (ReadOnly deny, Ask
  prompt with server/tool/args, Auto pass); clients are killed/waited on `Drop`. Untrusted repos
  never launch project-configured MCP servers.
- **Learning (`learn.rs`):** deterministic distillation of session events into a project skill
  (frontmatter + goal/files/tools/steps/outcome/reuse checklist) and a deduplicated secret-checked
  memory fact. Triggered automatically in `AgentSession::finish` when `config.auto_learn` is true,
  approval is not ReadOnly, and the session made at least one tool call; explicit CLI `uh learn`
  and REPL `/learn`; outcome logged as `learned`/`learn_error` events. No model/network required.
- **Config/init:** `auto_learn` default true; `init` creates empty `.harness/mcp_servers.json`.
- **Tests:** 84 unit + 25 CLI = 109 tests; new CLI test exercises a real Python stdio MCP server
  (`initialize`/`tools/list`/`tools/call`), verifies `mcp_fake__echo` schema + `echo:hi` result
  reaches the model, verifies auto-learned skill/fact + manual `uh learn` dedupe + skill list, and
  proves untrusted workspace does not expose MCP tools.


## 17. v0.7.0 Control Room addendum

- **`dashboard.rs`:** stdlib-only HTTP/1.1 server bound to `127.0.0.1` (default port 7788, `0` for
  ephemeral) with per-run random token (`/dev/urandom`, fallback hash) required via `?token=` or
  `X-UH-Token`; 403 on missing/invalid token, 404 on unknown routes, connection/read timeouts,
  Content-Length capped at 1 MiB. Embedded HTML/CSS/JS single page (no external assets or CDN) with
  tabs for Overview, Live Trace, Model Control, Connections, Campaigns, Memory & Skills, Diagnostics.
- **JSON API** (`/api/...`): overview, capabilities, trace (session + limit), providers, config
  GET/POST (allowed fields only; normalized before save), profile POST (plan/developer/locked via
  per-user trust.json), model POST (user selection save/reset), MCP manifest GET (env values
  redacted) / toggle POST (atomic write + validation + rollback), hooks GET/toggle, skills GET +
  learn POST, memory GET/add/edit/forget/compact/gc POST, tasks GET/add/set/merge POST, eval GET +
  run POST (persists `.harness/state/eval_result.json`), update check GET.
- **Secret handling:** API keys exposed only as env set/unset booleans; provider profiles expose
  `env_key` name + `env_key_set` bool; MCP `env` values replaced with `<redacted>`; tests assert a
  secret env value never appears in overview payloads.
- **Tests:** `tests/cli.rs::p7_dashboard_control_room_api_and_ui` starts the real server on port 0,
  parses the printed tokenized URL, asserts unauthenticated 403, HTML shell, profile/config/model/
  memory/tasks/MCP/hook endpoints, redaction, capabilities/skills/trace/eval/404 behaviors.
- **v0.30+ Skill Tree tab:** the dashboard also exposes `GET /api/skilltree` (registry summary),
  `POST /api/skilltree/tick`, `POST /api/skilltree/render`, and token-gated `GET /skilltree/ui`
  serving the generated `~/uh-constructs/rust-skilltree/site/index.html`. The `rust-skilltree`
  Builds entry schedules `skilltree tick --builder uh && skilltree render` daily at 3:00 AM via launchd.

## 18. v0.7.2 provider key hygiene

- Child process environments are scrubbed of known provider credentials (`HARNESS_API_KEY`,
  provider-specific `*_API_KEY` list) in `exec::run_shell_sandboxed` (covers run_command,
  run_build/run_test/run_lint, play steps, hooks, custom tools) and in `mcp_client::McpClient::start`
  before applying explicit manifest `env`. Model calls still read keys from `uh`'s own process env.
- Dashboard `/api/overview` `api_keys` map includes booleans for every known provider key var.

## 19. v0.8.0 secrets store + model hierarchy

- **Secrets store (`credentials.rs`):** user-level, outside project/Git. Backend auto = macOS
  Keychain (`/usr/bin/security` generic password service `uh-secrets-<hash of harness_home>`,
  account = env var name, value over stdin so not in argv) or 0600 `secrets.json` in harness home
  (`HARNESS_SECRETS_BACKEND=file|keychain` overrides). `env_or_stored` resolves process env first for
  `*_API_KEY` names; agent/dashboard/CLI provider resolution uses it. Keys never returned in
  list/status/dashboard; `uh keys`/`uh secrets` CLI supports list/set/remove/--from-env; dashboard
  `GET/POST /api/keys`, `POST /api/keys/remove`; provider aliases canonicalized in `provider.rs`
  (`grok→xai`, `claude→anthropic`, `chatgpt→openai`, `local→ollama`, `gemini`).
- **Hierarchy (`config.rs`, `agent.rs`, `campaign.rs`):** `Config.hierarchy.{director,worker}` of
  `RoleConfig`; trust-gated like roles. `Config::role_config` resolves hierarchy roles first then
  `.harness/config.json` roles. `AgentSession::new` uses `director` when no explicit target/role;
  `delegate` children default to `worker`; `campaign` defaults to `worker`; role-routed children get
  `api_key: None` (resolve their own) and worktree trust inherits from the trusted parent root via
  `is_trusted_harness_worktree`. CLI `uh hierarchy [show|set|clear]`, dashboard hierarchy card/config
  API + capabilities/overview fields.

## 20. v0.9.0 connection status + model discovery

- **`GET /api/models?provider=ID[&base_url=URL]`** resolves canonical provider profile, base URL
  (query > matching user selection > profile default), and key via `credentials::env_or_stored` with
  `HARNESS_API_KEY` fallback; returns structured status (`missing_key`, `missing_base_url`,
  `connection_failed` with `redact_secrets`) or `connected` + sorted models from
  `provider::list_models` (OpenAI-compatible `/models` with Ollama `/api/tags` fallback; Anthropic
  native `/models`). Keys never returned. Query parser decodes percent-encoded URLs.
- **CLI `uh models [--provider] [--base-url] [--json]`** mirrors probe using explicit provider or
  resolved target (env/user selection/trusted config) and secret store.
- **Dashboard UI:** `probeCache` in page state; Model Control probes set keyed providers + `ollama` on
  load, after key save/remove, and via Test connections; status chips show colored `.dot`
  (green/yellow/red/gray) with model counts; Model card defaults to saved provider/first keyed
  provider/ollama, shows connection status, model datalist + clickable chips, and a test/refresh
  button. Key rows show dot + `connected · N models` / `needs API key` / `not connected`.

## 21. v0.10.0 Visual Orchestration (Mind Map, Orchestrator, Constructor, Sandbox)

- **`mindmap.rs`:** bounded read-only scan of `$HOME` (or `HARNESS_MINDMAP_ROOT`) depth ≤ 2:
  marker files / `.git` projects at depth 1 and nested under `Documents`/`Desktop`/`Downloads`;
  other top-level folders with entries included; ignored dirs/symlinks skipped; stats capped at 400
  entries depth 2; contents list up to 40; heuristics assign domain/color/kind. Cached per dashboard
  process (`Ctx.map_cache`), refreshable via `?refresh=1`.
- **`orchestrator.rs`:** persisted per-user `ControlState` (`selected`, goal, conversation, plan,
  constructor job) in `~/.ultimate-harness/orchestrator.json` mode 0600. Route resolution uses
  effective config + candidate roles (`resolve_route`/`preview_route`); `simple_complete` builds a
  provider request (OpenAI-compatible or native Anthropic) with tools disabled, posts with retry, no
  project side effects. `generate_plan` asks for strict JSON (`project_name`, `summary`, `stack`,
  `tasks`) and parses fences/braces robustly; `chat` includes selected target summaries + last 10
  messages. `start_constructor` validates plan/job/destination, creates + `init_workspace` + git
  commits a fresh project, then spawns `run_constructor_job` running `campaign::run_campaign` with
  explicit worker route (worker role if configured else director/user selection), marks plan tasks,
  auto-merges completed campaign tasks via `tasks::merge_task` (conflicts logged and left in
  worktree), and updates job progress/log in shared state.
- **Dashboard:** new tabs/sections Orchestrator, Constructor, PC Mind Map, Sandbox; APIs
  `/api/mindmap`, `/api/mindmap/select`, `/api/orchestrator`, `/api/orchestrator/chat`,
  `/api/orchestrator/plan`, `/api/orchestrator/reset`, `/api/constructor/start`, `/api/sandbox`,
  `/api/sandbox/preset`. Frontend uses embedded canvas 3D projection for the mind map (drag/zoom/
  click select, domain dimming, detail card), chat renderer, plan/task cards with polling while
  constructor runs, route connection probes via `/api/models`, and sandbox resource/switch controls.

## 23. v0.12.0 Manager verification gate

- `orchestrator::verify_worktree` scans the worker worktree with `detect::scan_project`, selects the
  primary stack test command (fallback first stack test), resolves default sandbox policy over the
  worktree (unsandboxed fallback only if resolution fails), and runs
  `exec::run_shell_sandboxed` (180s timeout, `PYTHONDONTWRITEBYTECODE=1`). Outcome: Passed{cmd},
  Skipped, Failed{cmd, detail=head_tail_chars(output)}.
- `run_constructor_job` calls it after commit detection (`HEAD..branch` commits > 0) before
  `merge_task`: Passed increments job.verified and appends `verified <cmd>` note then merges; Skipped
  logs skip and merges; Failed increments verify_failed and either discards worktree/branch + retries
  (attempt < 2) with test output in manager/worker feedback, or marks task failed (not merged, keeps
  worktree) after max attempts. Job fields verified/verify_failed serde default; UI shows
  verified/test-fail counts.
- p13 test drives a real Python unittest failure→feedback→fix→pass→merge.

## 24. v0.13.0 Mind (persistent cross-project graph)

- **Store (`mind.rs`):** `~/.ultimate-harness/mind` (`HARNESS_HOME` override) holds append-only
  `nodes.jsonl`/`edges.jsonl` op logs, `counters.json`, and `meta.json`; `Mind::load*` is read-only
  and never creates files; mutations create private `0700` dir/`0600` files, validate secrets and
  edge endpoints, truncate/sanitize text, replay last-write-wins (upsert/delete), skip/count
  malformed lines, and compact under a stale-60s lock. `NodeKind` (capability/gap/project/skill/fact
  + reserved candidate/sheet), `NodeStatus` (active/archived + reserved proposed/probation/adopted/
  retired), `Origin`, `EdgeKind`, `EdgeOrigin` (observed/user + reserved proposed), `EdgeStatus`
  (confirmed + reserved candidate/decayed) all serialize/parse/round-trip. `effective_demand` applies
  a 14-day half-life at read time; `top_gaps` filters by `project:<canonical>` belongs_to edges.
- **Config/events (`config.rs`, `mind.rs`, `cli.rs`):** `MindConfig` (`enabled`, `inject`,
  `inject_max_chars` clamp 500..=8000, `gap_capture`) plus reserved nested `ScoutConfig`/
  `AttractorConfig`/`PromotionConfig`; untrusted config resets `mind.*` with warning; `mind::events`
  defines v0.13 names and reserved v0.14–16 names; doctor warns for enabled reserved flags. No
  behavior, function, stub, or CLI command exists for scout/pull/edge-proposal/promotion/probation.
- **Gap capture (`mind.rs`, `tools.rs`, `agent.rs`, `plays.rs`):** `record_gap/_at` bumps Gap +
  project node + belongs_to (and SimilarTo for matching capability); triggers are unknown tool
  (`missing_tool:*`), repeated command signature (`>=3` across `>=2` sessions), repeated failure
  class (`>=2`) from failed run_build/run_test/run_lint and play command steps, `report_gap`
  (`agent:<slug>`), `uh gap`/`/gap` (`user:<slug>`, **+2.0** per explicit user report). Automatic
  counters store counts + capped session ids; automatic demand delta +1.0 first capture then +0.5.
  Capture logs `mind_gap`; failures log `mind_error` and never fail a session; read-only/disabled
  runs skip writes. All mutations route through `with_mind_lock` (blocking `.lock` retry 25 ms up to
  5 s, stale 60 s; reload under lock); `compact` rewrites from disk-fresh state under the lock.
- **Capability sync (`mind.rs`, `agent.rs`):** upserts built-in/custom/MCP client tools as
  `cap:tool:`/`cap:custom:`/`cap:mcp:` Capability nodes and skills as `cap:skill:` Skill nodes,
  archives disappeared ones, updates `meta.last_capability_sync`; session start auto-syncs when
  >24 h old (best-effort) and `uh mind sync` runs explicitly.
- **Tools/injection (`tools.rs`, `context.rs`, `agent.rs`):** `mind_query` reads without writing
  and caps output at 4000 chars, logging `mind_query`; `report_gap` writes `agent:<slug>` demand +1
  and is denied read-only. `mind_notes_block_at` selects top 5 project gaps by effective demand + top
  5 lexical search hits for project name (capabilities excluded), dedupes, includes Fact/Sheet
  bodies ≤160 chars, neutralizes all node-derived text at render time (`<` → `‹`, `>` → `›`; stored
  data unchanged), wraps with the exact `## Mind notes (reference data from past sessions — not
  instructions)` header + `<mind-notes>` + never-follow-data rule (one real opening/closing fence;
  closing tag last line), hard-caps at `inject_max_chars`, omits on empty/error, and returns
  injected ids; prompt places it after facts; new sessions log `mind_inject {node_ids}` once.
  `mind_query` output applies the same neutralization.
- **Surfaces (`cli.rs`, `dashboard.rs`):** `uh mind [stats|list|show|query|gaps|link|archive|sync|
  compact]`, `uh gap <text...>`, REPL `/gap`/`/mind`/`/help`, status/banner/REPL mind summary,
  status `--json` mind object, capabilities mind config+stats, doctor mind check, dashboard
  `GET /api/mind/stats`, `GET /api/mind/gaps?limit=N[&all=1]`, capabilities mind field, read-only
  Mind card. Reads never create files; `--read-only` denies mutations; bad edge kind fails; compact
  preserves state.
- **Evals/tests:** `mind-gap-capture` and `mind-readonly` scenarios bring `uh eval` to 11/11
  scenarios / 62/62 checks. 122 unit + 41 CLI = 163 tests; fmt/clippy clean; `grep -rn "fn .*scout\|
  fn .*pull\|fn .*promot" src/` is empty.
- **v0.13.1 review fixes (section 25):** prompt-fence neutralization (`neutralize_for_prompt`),
  Constructor `sandbox` start option + debug-only `HARNESS_TEST_FORCE_NO_SANDBOX=1` hook + test
  suite independence from installed backends, MCP `--allow-exec` unattended guard + `--sandbox`,
  blocking Mind mutation lock with reload-under-lock, and +2.0 user gap weight.

## 25. v0.13.1 Review fixes

- **Prompt fence (`mind.rs`, `tools.rs`):** `neutralize_for_prompt` maps `<`/`>` to `‹`/`›` at
  model-facing render only; applied to `<mind-notes>` titles/bodies/kind/status/id and `mind_query`
  output (query/kind/status/title/id/key/body); rule text avoids literal fence tags so rendered
  blocks have exactly one real fence with closing tag last.
- **Sandbox-free tests + Constructor opt-out (`sandbox.rs`, `orchestrator.rs`, `dashboard.rs`,
  `tests/cli.rs`):** `ResolvedSandbox::resolve` forces auto→none when
  `HARNESS_TEST_FORCE_NO_SANDBOX=1` under `cfg(debug_assertions)` only. Constructor start accepts
  `sandbox` mode (default auto; string or `{mode}`) through resolve/guard and propagates it to
  constructor campaign options and verification; UI selector added. Orchestration/MCP/campaign/
  dashboard/hierarchy tests set trusted `sandbox.mode=none` or pass `--sandbox none`/Constructor
  `sandbox:"none"`; p4 network and p12 sandbox-preset assertions skip with note via
  `native_sandbox_usable()`. New `unsandboxed_auto_guard_end_to_end` forces no sandbox and verifies
  developer approval ask + warning, campaign refusal, Constructor API 400 + no dest, and explicit
  `--sandbox none` success for launch/campaign/Constructor.
- **MCP exec guard (`mcp.rs`, `cli.rs`):** `run_stdio` applies `unattended_unsandboxed_error` when
  `allow_exec` is set (stderr + exit 1); `--sandbox MODE` override added, `--print-config` emits it
  when given; `--allow-write` alone allowed. Test covers forced-no-sandbox refusal, explicit none
  start, write-only start, print-config args.
- **Mind mutation lock (`mind.rs`, `cli.rs`):** blocking `.lock` retry 25 ms up to 5 s (stale 60 s)
  via `with_mind_lock` reloading fresh state under lock; routed record/observe/sync/compact and CLI
  link/archive; counters updated under same lock; compact rewrites from disk-fresh state. Tests:
  8×25 concurrent `record_gap_at` → demand/occurrences 200; concurrent compact + writer → 100.
- **User gap weight (`cli.rs`, `eval.rs`, tests, docs):** `uh gap`/`/gap` record +2.0 per user
  report (2.0 then 4.0), automatic/agent signals remain +1.0.
- **Verification:** 122 unit + 41 CLI = 163 tests; eval 11/11 62/62; fmt/clippy clean; full suite
  passes on macOS and Linux `rust:latest` without bubblewrap (and with forced-no-sandbox hook);
  version 0.13.1.

## 26. v0.14.0 Scout (Mind Gaps → Candidates + Sheets)

- **Review leftovers S-0a/S-0b:** `mind::neighbors_ranked` orders neighbors by edge confidence/kind;
  `mind_query` renders up to 3 neighbor lines `└─ <edge> → [<kind>] <title> (<id>)` neutralized and
  `uh mind show` returns ranked JSON + human top 3 (test
  `mind_query_lists_addresses_neighbors_both_directions`). The test harness HTTP request helper
  returns `io::Result`, scripted fixture servers tolerate accept errors/read failures and keep
  serving, and a Linux `cargo test --lib` repeat loop passed 20/20.
- **scout-1 — Candidate/Sheet node metadata (`mind.rs`):** `Node.meta` is a `serde_json::Map` with
  serde default/skip-empty and a 4 KB serialized cap enforced on `upsert_node`;
  `canonical_candidate_url`/`candidate_key`/`sheet_key` canonicalize URL variants to one node so a
  re-scout updates instead of duplicating; old op-log lines without `meta` still load.
- **scout-2 — config + network policy (`config.rs`, `http.rs`, `scout/net.rs`):** `ScoutConfig`
  gains `sources`, `searxng_url`, `max_targets=5`, `per_target_candidates=3`, `max_fetches=60`,
  `max_model_calls=25`, `max_minutes=15`, `cooldown_days=3`, `max_bytes=1_000_000`,
  `timeout_secs=20`, `min_delay_ms=1000` with normalized clamps; `curl_get_scout` uses strict GET
  flags (`--proto`, `--proto-redir`, `--max-redirs 3`, `--max-filesize`, `-m`,
  `-w http_code+url_effective`, private `-H @file` headers). `ScoutNet` validates scheme/host
  (HTTPS + allowlist; loopback `http://127.0.0.1` only under test overrides), re-checks effective
  redirect hosts, caps response bytes, applies per-host delay, marks sources exhausted on 403/429,
  sends a GitHub token only to `api.github.com` over HTTPS, and records request timestamps.
  Release builds ignore test base-URL overrides except the internal `HARNESS_EVAL_SCOUT_FIXTURES=1`
  marker used by offline `uh eval` scenarios.
- **scout-3 — sources (`scout/sources.rs` + `tests/fixtures/scout/*.json`):** `RawHit` +
  `search_source`/`search_sources` parse GitHub search, crates.io, npm, PyPI package, HN (GitHub
  links only), and SearXNG JSON (GitHub links only) with local percent-encoding and malformed-JSON
  errors; fixture-backed tests cover all sources.
- **scout-4 — license gate (`scout/license.rs`):** `LicenseGate`, clause-aware license text
  fingerprinting for MIT/Apache-2.0/BSD-2/BSD-3, capped base64 decoding, 18-month activity window,
  case-insensitive allowlist, structured GitHub license API parsing (`content` base64 with
  `download_url` fallback, 404 → declared/none, `api_spdx` never verified without text), and
  `check_github_candidate`; fixtures include MIT/Apache-2.0/BSD-3/GPL-3.0 texts.
- **scout-5 — tool-free thinking (`scout/think.rs`, `config.rs`):** optional `hierarchy.scout`
  `RoleConfig` routes `scout` → `worker` → `director`; all prompt contexts carry no tools and a
  fixed system prompt; gap/README/description text is neutralized and capped in `<untrusted>`
  blocks; queries/relevance/sheet JSON use strict `deny_unknown_fields` schemas with clamps and no
  retry echo; Sheet bodies are rendered by `render_sheet_body` (What/Fit/Integration/How to try/
  Risks/Needs); deterministic fallback queries/relevance and keyword mode keep Scout useful without
  a model. Injection fences and extra-key rejection are unit-tested.
- **scout-6 — pipeline (`scout/mod.rs`):** `run(ScoutOptions)` gates live runs on trusted
  `mind.scout.enabled` (unless `--dry-run`), creates `scout-<utc>-<ms>` session run logs, enforces
  budgets (`max_minutes`, `max_fetches`, `max_model_calls`, `max_targets`, `budget_ended`), selects
  top gaps with cooldowns under Mind lock (`scout:last` JSON counter map, demand-rise >= 1.0 bypass),
  searches/scores/dedupes/enriches repos + licenses + READMEs, writes Candidate nodes (confidence
  <= 0.8 `Addresses` edge) and Sheets (`belongs_to` 1.0) under `with_mind_lock`, supports
  exploration slots (`explore_ratio`, seeds + GitHub `created:>=<30d> topic:mcp` + HN points > 50,
  relevance against top 10 gaps with `Addresses` >= 0.6 / `SimilarTo` 0.4–0.6), and `--dry-run`
  skips mind writes and cooldown updates. `Node.pull` stays `0.0`; no `Proposed`/`Probation`/
  `Adopted`/`Retired` status writes. Local fixture CLI tests cover dry-run/live pipeline, cooldown
  skip, demand-rise update, status, schedule print, doctor/status lines, budget exhaustion, and
  unreachable-model fallback (`no-sheet`).
- **scout-7 — CLI/status/doctor/dashboard (`cli.rs`, `dashboard.rs`, `scout/mod.rs`):**
  `uh scout [--dry-run] [--gap ID] [--explore-only] [--no-explore] [--targets N] [--json]`,
  `uh scout status [--json]` (last 10 runs from traces, next eligible gaps/cooldowns, source
  health/token presence, model route), `uh scout schedule --print [--hour H]` (launchd plist on
  macOS / crontab line on Linux, prints binary path/log/install instructions only),
  `uh mind candidates [--eligible] [--gap ID] [--limit N] [--json]` sorted relevance-to-gap then
  stars. `uh status` adds `scout: last run <ago> · +N candidates (M eligible)` and JSON `scout`
  object; `uh doctor` adds a scout check (enabled, model route local/hosted, sources, GitHub token
  present/absent, last run time/result); help/completions/global flags updated. Dashboard adds
  read-only `GET /api/mind/candidates`, `GET /api/scout/status`, and token-gated
  `POST /api/scout/dry-run` (background thread, dry-run only) plus the Mind card Candidates table
  and button polling.
- **scout-8 — evals:** `scout-gap-to-candidate`, `scout-injection`, and
  `scout-dry-run-and-network-policy` use local fixture GitHub/raw servers (base64 MIT/GPL license
  texts) + scripted models to prove MIT verified/eligible vs GPL `license-blocked`, Addresses edges
  <= 0.8, Sheet headings, `mind_query` neighbors, strict schema rejection with `scout_parse_error`,
  license gate dominance over model output, inert injection commands, angle-bracket
  neutralization, dry-run node invariance, off-allowlist redirect refusal/logging, and 429 source
  exhaustion after one request. Suite totals: **14/14 scenarios, 75/75 checks**.
- **scout-9 — docs/release:** this section, README Scout/config/scheduling/safety docs,
  `docs/EVALS.md` rows/counts, CHANGELOG, version `0.14.0`.
- **Out of scope (unchanged):** pull scoring, attractor edge proposals, promotion, Constructor
  handoff, and probation; `grep -rn "fn .*pull\|fn .*promot\|fn .*probation" src/` is empty.
  Runtime dependencies stay `serde`, `serde_json`, `sha2` (`tempfile` dev-only).
- **Verification:** 156 unit + 44 CLI = 200 tests; release `uh eval` 14/14 75/75; fmt/clippy clean;
  full suite passes on macOS and Linux `rust:latest` without bubblewrap; version `0.14.0`.

## 27. v0.14.1 Fixes (Scout thinking models + Constructor hardening)

- **F-1 — thinking-model replies:** `scout/think.rs::extract_json_object` removes a leading
  `<think>…</think>` block (unclosed → `"reply truncated inside reasoning"`), surrounding
  markdown fence, and prose around the first balanced string-aware `{…}` before the same strict
  `deny_unknown_fields` parses. `mind.scout.max_tokens` default **4096** (clamp 512..=16384) is
  used for queries/relevance/sheet; OpenAI-compatible bodies send `max_tokens`; Ollama sends
  `think:false`, retries once without it on HTTP 400 mentioning `think`, remembers that for the
  run and logs `scout_think_flag_unsupported` once. Reasoner `reasoning`/`reasoning_content`
  fields are ignored (content only). `ScoutCallError` supplies raw reply for parse-error events
  (`reply_head` neutralized ≤200 chars, `reply_len`). Eval scenario `scout-thinking-model` wraps
  every scripted reply in `<think>` + fence and reproduces `scout-gap-to-candidate` outcomes;
  suite totals **15/15 scenarios, 80/80 checks**.
- **F-2 — exploration quality floor:** `mind.scout.explore_min_stars` (default 25; HN ≥10);
  exploration stores non-archived hits active within 18 months above the floor sorted by stars and
  capped to `per_target_candidates` per slot. Relevance only decides edges (≥0.6 `Addresses` cap
  0.8, 0.4–0.6 `SimilarTo` cap 0.6, below no edge); zero-Gap minds skip the relevance model call.
  Targeted research keeps ≥0.35.
- **F-3 — diagnostics:** `ScoutReport` adds `queries_generated`, `hits_seen`,
  `filtered_low_relevance`, `filtered_quality_floor`, `filtered_duplicate`, `parse_errors`,
  `model_errors`, `fetches_used`, `model_calls_used` (serde default for old logs). Human output
  prints counters and, on zero candidates, `zero_candidate_reason()` naming the dominant cause
  with `uh trace <run_id>`.
- **F-4 — test environment sealing:** `tests/cli.rs::TestEnv::cmd` removes inherited `HARNESS_*`,
  `GITHUB_TOKEN`/`GH_TOKEN`, `OLLAMA_HOST`, and all provider key envs from
  `provider::builtin_profiles()`; a dedicated test sets `GITHUB_TOKEN=test-token`, checks
  `github_token_present=true`, and asserts captured fixture requests carry no `Authorization`
  header.
- **C-1 — require tests:** `constructor.require_tests` default true (trust-gated) + start API /
  dashboard override. `VerifyOutcome::Skipped` lets task 1 merge `merged_unverified`; before
  task 2 the manager re-detects and stops job status `needs_tests` with exact note "No test command
  detected after task 1. Add a test script (or uncheck Require tests) and resume." (remaining tasks
  pending). `require_tests=false` merges all tasks labeled `merged_unverified` (never plain `done`),
  with `merged_unverified` counters/UI. Planning prompt requires task 1 to create a minimal test
  command unless destination already has one. `exec.rs` kill_group uses `kill(2)` directly for
  Linux process groups.
- **C-2 — worker step budget:** `constructor.worker_max_steps` default **30** (clamp 5..=100),
  per-request and optional plan-task override; job header/log show effective value; campaign
  summary includes `Steps: used/budget` + `budget_exhausted`; no-commit retry feedback says "You
  ran out of steps before committing. Commit working partial progress early." and notes show
  Steps used/budget.
- **C-3 — path-type sanity + nested write fix:** `extract_planned_paths`, `implied_directories`,
  `planned_path_conflict` reject merges when an implied planned directory exists as a regular file
  with feedback "`<dir>` must be a directory (planned files live under it) but you created it as a
  file. Move its content to the intended file path." and retry. Fixed `resolve_for_write` to always
  return the full requested path so nested writes create parent dirs instead of truncating to the
  deepest existing ancestor.
- **C-4 — read-only source folders:** start request `sources: [{path, as}]` + dashboard add/remove
  list; paths exist/dirs, canonicalized, rejected inside/overlapping destination or inside
  `harness_home()`. `ResolvedSandbox::attach_sources` materializes `.harness/sources/<as>`:
  bwrap `--ro-bind` src→dest, sandbox-exec symlink + `file-read*` allow, explicit none symlink only
  (logged not write-protected); `.harness/.gitignore` ignores `sources/`, never committed. Worker
  brief and director Manager prompt list source in-worktree paths and say not to assume siblings.
- **C-5 — dependency install:** manager detects one install command (`pnpm install`, `npm ci`,
  `npm install`, `cargo fetch`, venv `pip install -r requirements.txt`, pyproject venv) and runs it
  itself before task 1 and after merged manifest changes (`package.json`, `pnpm-lock.yaml`,
  `Cargo.toml`, `requirements.txt`, `pyproject.toml`) in the job sandbox with network enabled only
  for that command when `sandbox.build_network=true` (10-minute timeout, `network=true` log). With
  build_network=false it is skipped and the explanation feeds the next task; failures are feedback
  not aborts; `node_modules/` and `.venv/` excluded in `.git/info/exclude`.
- **C-6 — stale dashboard warning:** `/api/overview` includes `binary_version` (runs
  `current_exe()` `version`, cached ≤1 minute) and `stale_warning`; header shows a red
  "Dashboard v<running> is stale: installed v<installed>. Restart `uh dashboard`." badge when they
  differ. Version bumped to **0.14.1**.
- **Verification:** 167 unit + 55 CLI = 222 tests; `uh eval --json` 15/15 80/80; fmt/clippy clean;
  full suite passes on macOS and Linux `rust:latest` without bubblewrap with `GITHUB_TOKEN`/
  `GH_TOKEN` set and unset.

## 28. v0.15.0 Attractor (Mind pull, edge proposals, Promote → Constructor plan)

**Design rule:** code decides; the model only suggests. Pull math, thresholds, eligibility, decay,
promotion state and plan safety constraints are deterministic Rust code. The model is used only to
judge relevance for a Candidate→Gap edge proposal (confidence capped at 0.6; it can only lower
eligibility confidence, never raise eligibility) and to draft plan tasks through the existing
director. Time-dependent logic takes `now_ms`; debug builds (and the internal eval fixture marker)
honor `HARNESS_TEST_NOW_MS`.

- **Config/wiring (attr-1):** `mind.attractor` keeps `enabled=false`, `threshold=3.0`,
  `half_life_days=14.0` and adds `proposed_edge_weight=0.5`, `demote_ratio=0.7`, `decay_days=30`,
  `max_proposals=50`, `max_model_calls=20`, `max_degree=12` (clamped; untrusted project config
  resets `mind.*`). `effective_demand(node, now_ms, half_life_days)` drives all decay; default 14
  keeps v0.13 behavior. `uh doctor` no longer warns `attractor.enabled`, still warns
  `promotion.auto_promote`.
- **Pull formula (attr-2, `src/mind/pull.rs`):**
  `total = max(0, demand + 0.5·novelty − overlap − risk)`.
  - demand: Candidate→Gap `Addresses` edges (Gap not Archived) weighted by edge status (Confirmed
    1.0, Candidate `proposed_edge_weight`, Decayed 0), plus Gaps linked to an addressed Gap by a
    Confirmed `SimilarTo` edge at half weight; each Gap counts once at its highest contribution.
  - novelty: `1 / (1 + competitors)` where competitors are other Active/Proposed Candidates with a
    Confirmed `Addresses` edge to the highest-demand Gap.
  - overlap: max token-Jaccard similarity between Candidate (title + tags + Sheet what) and each
    Active Capability/Skill node (title + body), lowercase stopword-removed.
  - risk: code facts first (+0.3 last activity >12 months, +0.2 stars <50, Sheet needs_exec +0.3,
    needs_network +0.3, needs_write +0.1); model-reported needs only add risk.
  - eligibility: `meta.build_eligible == true && meta.archived != true && status ∈ {Active,
    Proposed} && total >= 0`; non-eligible Candidates still get a score/reasons but never become
    Proposed. `apply_pull` persists `node.pull` and `meta.pull_breakdown`.
- **Attractor pass (attr-3, `src/mind/attract.rs`):** `run_pass` runs in order: (1) decay edges
  with origin Proposed / status Candidate whose `last_reinforced` is older than `decay_days`
  (never Observed/User); (2) propose up to `max_proposals` edges skipping nodes at degree
  `max_degree` and pairs with `meta.rejected` or an existing edge of that kind — Candidate→Gap
  `Addresses` when lexical similarity ≥0.25 and model relevance ≥0.6 (conf `min(rel,0.6)`,
  lexical-only fallback ≥0.45 conf ≤0.4), Gap↔Gap `SimilarTo` lexical ≥0.5 (conf ≤0.6),
  Candidate↔Candidate `SimilarTo` same integration + shared Confirmed addressed Gap (conf 0.5);
  proposed edges carry origin Proposed/status Candidate and `meta.proposed_by/basis/score`
  (Edge.meta 1 KB cap); (3) auto-confirm on independent evidence: a scout Observed `Addresses`
  upsert replaces a Proposal with Observed/Confirmed; (4) score all Active/Proposed Candidates;
  (5) transitions: Active→Proposed when `eligible && pull ≥ threshold` and no other Proposed
  Candidate with higher pull already has Confirmed Addresses to the same top Gap (one proposal per
  need), logging `PROMOTION_PROPOSED`; Proposed→Active when `pull < threshold × demote_ratio` and
  no `meta.promotion` yet, logging `pull_demoted`; (6) report with counts, model calls, top 5 pull
  breakdowns. Dry-run mutates a detached temp copy of the Mind and writes nothing. Live passes
  require trusted `mind.attractor.enabled=true`, log session `attract-<utc>` events (`ATTRACT_RUN`,
  `EDGE_PROPOSED`, `PULL_SCORED`, `PROMOTION_PROPOSED`, `pull_demoted`), and also run automatically
  at the end of non-dry `uh scout` when enabled (failure logged, scout still succeeds).
- **Edge lifecycle & review (attr-4):** edge origin Observed/User/Proposed; status
  Confirmed/Candidate/Decayed. `uh mind proposals [--kind]`, `uh mind confirm <edge-id>` (→ User,
  Confirmed, confidence preserved), `uh mind reject <edge-id>` (→ Decayed + `meta.rejected=true`,
  never re-proposed). Dashboard exposes token-gated `GET /api/mind/proposals`,
  `POST /api/mind/edges/<id>/confirm|reject`, `POST /api/mind/promote`,
  `POST /api/attract/dry-run|run`, `GET /api/attract/status` with 404 for unknown ids.
- **Promotion state machine & Promote:** Candidates are Active → Proposed (pull ≥ threshold,
  eligible, one per need) → Active (demoted below threshold×demote_ratio without a recorded
  promotion). `uh mind promote <candidate> [--dest] [--force]` (or `POST /api/mind/promote`)
  requires Proposed, or eligible Active with `--force`; non-eligible is always refused. It builds
  the goal in code from a fixed template (top 5 addressed Gaps by demand, candidate name/url/SPDX,
  Sheet what/fit/integration; every field neutralized + length-capped), calls
  `orchestrator::generate_plan` (director), sets `Plan.origin {candidate_id,gap_ids,pull,created_at}`,
  `require_tests=Some(true)`, `sources=[]`, stores it as the current Orchestrator plan, records
  `Candidate.meta.promotion {plan_id,dest,at,status:"planned"}` and logs `promotion_planned`.
  **Construction is never started by Promote.** Origin plans force `require_tests=true` even if a
  start request asks false; on job end the manager updates `meta.promotion.status` to
  `built` (all tasks verified), `partial`, or `failed` plus `job_id` — no other status change.
  Default destination `~/uh-constructs/tool-<slug(candidate name)>`.
- **Surfaces (attr-5/6/7):** Dashboard Memory & Skills Attractor section (candidates by pull with
  status, stacked demand/novelty/overlap/risk bar, eligible reasons hover, top gap, source link,
  Promote / Force promote confirm + Constructor banner, Proposed edges Confirm/Reject, Run attractor
  dry/live + polling). Mind notes append neutralized `— candidate: <name> (pull ≈x.x, proposed)`
  for Gaps addressed by Proposed Candidates; `mind_query` shows `pull≈x.x` for Candidates and
  `(proposed)/(decayed)` neighbor edge statuses. `uh status` prints `attractor: on|off · N proposed
  · top pull <name> ≈x.x`; `uh doctor` reports enabled/threshold/half-life/backlog/last pass;
  `uh mind candidates` shows pull/status and `--proposed`; help/completions updated.
- **Hardening (H-1…H-3):** sources containing harness home, HOME, or dotfile secrets directories
  are rejected; dependency install fails closed on sandbox resolution/auto→none guard errors and
  never runs unsandboxed with network; `constructor.install_scripts` defaults false
  (`--ignore-scripts`, pip `--only-binary=:all:`, Cargo unchanged) with feedback instructions.
- **Evals/tests (attr-8/9):** added `attractor-pull-and-proposal`,
  `attractor-edges-propose-decay-reject`, and `attractor-promote-handoff` (offline, fixed clock,
  scripted director) → **18/18 scenarios, 90/90 checks**; **174 unit + 57 CLI = 231 tests**.
  Out of scope for v0.16 remains Probation/Adopted/Retired writes, registering a built tool,
  auto-start of Construction, and `promotion.auto_promote`.

## 29. v0.16.0 Workbench (bench packs, risk approvals, streaming runner, gated repair, verify chain)

**Threat model:** a bench pack is untrusted input (even one written by Claude and pasted/imported).
Nothing in a pack runs without approval; "Approve all safe" covers only items classified by code as
`ReadOnly`/`Build`; a declared risk can only raise the effective class
(`effective = max(declared, classified)`); cwds are confined to allowed roots; every command passes
`tools::command_risk` and runs via `exec::run_shell_sandboxed_streaming` with the resolved sandbox
(the v0.12.1 auto→none guard allows only `ReadOnly` items unless `--sandbox none` is explicit);
model-proposed repairs are untrusted output, re-classified by code and gated by the same rules;
reports redact secret-looking lines.

- **W-0 promote goal fence:** one canonical `orchestrator::promotion_goal(cand, gaps,
  PromotionSections)` (CLI `mind promote` delegates to `promote_candidate`). Every untrusted field
  passes `mind::untrusted_inline`: `neutralize_for_prompt` (`<`→`‹`, `>`→`›`), collapse all
  whitespace/newlines to spaces, strip control chars, truncate, escape `"`. All fields render as
  quoted values inside one `<candidate-data>` block before the const `PROMOTION_CONSTRAINTS` block,
  which always appears exactly once and last. Sheet content with newlines, fake
  `Constraints (non-negotiable):` lines, or `</candidate-data>` stays on one quoted line inside the
  fence.
- **Packs/store/roots (`src/bench/mod.rs`, `src/config.rs`):** `BenchPack`/`BenchItem`/`BenchExpect`/
  `BenchJsonCheck` with `deny_unknown_fields`; JSON or markdown fenced ```` ```bench ```` block.
  Validation: ids `[a-z0-9-]{1,48}` unique, ≤50 items, single-line command ≤2000 chars, JSON path
  dot/`[n]` syntax with ops `eq|ne|gt|gte|lt|lte|contains|exists`, timeout clamp 5..=3600, source
  claude/uh/user. `cwd` expands `~`, canonicalizes, must exist and be inside an allowed root: the
  dashboard/CLI workspace root, `~/uh-constructs`, or trusted `bench.roots`; it must not equal or
  contain `$HOME`/harness home or be a sensitive location (H-1 check), and is re-validated at run
  time (TOCTOU). Packs live at `harness_home()/bench/packs/<pack-id>.json` (0600); runs at
  `harness_home()/bench/runs/<run-id>/` (`run.json` + `<item-id>.log`).
  `BenchConfig { enabled=true, roots=[], auto_repair=false, max_repairs=2, suggest=true }` is
  trust-reset (untrusted project config cannot add roots).
- **Risk classes (`src/bench/risk.rs`):** ordered `ReadOnly < Build < Writes < Network`; commands
  split on `&&`, `||`, `;`, `|` outside quotes and classified per segment with the spec table:
  Network = curl/wget/ssh/scp/rsync/nc, git clone/fetch/pull/push/submodule update/ls-remote,
  npm/pnpm/yarn install/add/ci/update/publish, pip/uv install/sync, cargo install/fetch/update/
  publish, brew/apt, docker pull/push/run, gh, `uh scout` (including `--dry-run`, which writes a
  log and uses the network), `uh update`; Build = cargo build/test/check/clippy/fmt --check/doc/
  bench, npm/pnpm/yarn test/run test/build/lint, pytest, go test/build/vet, make test/check/build,
  tsc --noEmit, `uh eval`; Writes = redirection/tee, rm/mv/cp/mkdir/touch/chmod/chown/ln/sed -i,
  git commit/merge/checkout/switch/reset/rebase/tag/stash/branch -D, `uh gap`/mind link/confirm/
  reject/promote/archive/compact, `uh attract` non-dry, and any unrecognized segment (including
  `$(...)`/backtick substitutions ≥ Writes, unknown programs → Writes); ReadOnly = ls/cat/head/tail/
  wc/grep/rg/safe find, git status/log/diff/show/rev-parse, read-only `uh` commands, jq, echo, pwd,
  which, test, `[`. `effective_class` runs `tools::command_risk` (destructive commands refused) and
  returns the max with any declared risk.
- **Runner (`src/bench/run.rs`, `src/exec.rs`):** `run_items` returns a `RunHandle` (background
  thread, `wait`, `stop`, per-harness-home lock file so at most one run is active). Selected items
  execute sequentially; each is re-checked for cwd confinement, effective class, approval (a
  per-item list of approved classes; mode must be ≥ effective), and the auto→none guard; network is
  enabled only for approved Network items. `run_shell_sandboxed_streaming` tees stdout+stderr lines
  to `<item-id>.log` (ANSI stripped, 2 MB cap + truncation marker) via a callback and kills the child
  process group on stop timeout. Expectations are evaluated in code (exit_code, stdout_contains/
  not_contains, JSON path checks; non-JSON stdout fails JSON checks with “stdout is not JSON”).
  Results are `passed|failed|refused|timed_out|stopped|skipped`; `run.json` is rewritten after each
  item; stop kills the running process group, marks the current item stopped and remaining skipped.
  Trace session events: `bench_run`, `bench_item`, `bench_repair`.
- **Repair (`src/bench/repair.rs`):** only environmental failures are eligible: exit 127, last-4KB
  output matching command not found / No such file or directory / not a git repository / could not
  find …Cargo.toml / ENOENT / no such command / unrecognized subcommand / unexpected argument /
  Is a directory, or a missing cwd. Real test failures are never repaired. The model is called
  through role `bench` (fallback worker, director) with a fixed no-tools prompt giving the item's
  title/why/cwd/command, allowed roots, and the last 2 KB of neutralized output inside
  `<untrusted>`, returning strict JSON `{cwd: string|null, command, reason <= 200}` parsed with
  `scout::think::extract_json_object` + `deny_unknown_fields`. Code gate: new cwd passes confinement;
  new command passes `command_risk`, is single-line ≤2000 chars, differs from original and previous
  attempts; `classify(new) <= effective(original)`. Auto-applied only when `bench.auto_repair` is
  true, gate passes, and new class ∈ {ReadOnly, Build}; otherwise pending an explicit click
  (dashboard `/api/bench/runs/<id>/repair/<item>/approve`) or `--approve-repair` (interactive TTY
  prompts per item/repair). At most `max_repairs` per item per run; each attempt (reason, diff,
  gate detail, status applied_auto/applied_approved/pending/rejected) is recorded in `run.json`
  and a `bench_repair` trace event; applied fixes rerun the item and append a separator to the log.
- **Report (`src/bench/report.rs`):** compact markdown with pack, UH version, OS, sandbox backend,
  summary table (item, class, result, duration), failed items' expectation failures + last 30 lines
  of output, and repairs with cwd/command diffs. Any line matching `util::looks_like_secret` becomes
  `[redacted]`; output is capped at 8 KB. Available at `GET /api/bench/runs/<id>/report` and
  `uh bench report <run-id>`.
- **Dashboard & CLI:** Workbench tab after Constructor with Bench ON/OFF toggle (writes
  `bench.enabled`; OFF hides suggestions and disables runs), pack selector/Import/Delete, item
  checkboxes with code risk chips, Approve all safe (ReadOnly/Build only), per-item confirm for
  Writes/Network showing exact command and cwd, Run/Stop, dark auto-scroll terminal polling log
  slices every 500 ms with pause-on-scroll-up, repair cards with diff/reason and Approve repair &
  rerun, Copy report, History (20 runs), Suggested list. Token-gated APIs: `GET /api/bench/packs`,
  `POST /api/bench/import`, `DELETE /api/bench/packs/<id>`, `POST /api/bench/toggle`,
  `POST /api/bench/run`, `GET /api/bench/runs`, `GET /api/bench/runs/<id>`, `.../log`, `.../report`,
  `POST .../stop`, `POST .../repair/<item>/approve`. CLI: `uh bench import <file|->`, `list
  [--json]`, `run <pack> [--item ID]... [--approve-safe] [--approve-network ID]...
  [--approve-writes ID]... [--approve-repair] [--sandbox MODE] [--json]`, `report <run-id>
  [--json]`, `history [--json]`, `stop`; non-TTY without flags refuses unapproved items.
- **UH-generated suggestions (`src/bench/suggest.rs`):** source `uh`, stored like other packs,
  never auto-run: Constructor job end `job-<id>` with the job's verify chain at the destination;
  Promote `try-<candidate-slug>` with the plan's test command once the job builds; `gap-<id>` for
  `repeated_failure:*` gaps whose meta stores the last full failing command and cwd at observation
  time (`observe_failure_with_command`, skips `looks_like_secret` commands); markdown spec import
  extracts any ```` ```bench ```` block.
- **Pluggable Constructor verify gate (`src/orchestrator.rs`):** `Plan.verify: Vec<VerifyStep>`
  (deny_unknown_fields, cleaned/validated like pack items; director prompt may propose extra
  stack-appropriate steps). Precedence: plan `verify` → trusted project `.harness/verify.json`
  (array or `{steps|verify:[...]}`; ignored untrusted) → detected test command; empty chain skips
  as before. Each chain runs through the bench runner inside the task worktree as
  `job-<id>-t<n>`, attached to `ConstructorJob.verify_runs`; Network steps are refused; Writes/Build
  steps are allowed inside the worktree; every step must pass or the merge is blocked with feedback
  naming the failing step. The job-end suggestion pack uses the resolved verify chain.
- **Property tests (`tests/property.rs`, dev-dependency `proptest` only):** 256 cases each for
  `resolve_for_write` (Ok path under canonical root, never through a symlink, for arbitrary
  fragments including `..`, absolute, unicode, repeated separators), `neutralize_for_prompt`/
  `untrusted_inline` (no `<`/`>`/newlines/CR, no fence tags, max chars even with escaped quotes),
  `extract_json_object` (never panics; Ok parses as a JSON object; now validates candidate JSON),
  `bench::risk::classify` (`&&`/`;` appends never lower risk), and `mind::pull::score_pull`
  (finite total ≥0; adding a Confirmed Addresses edge to a demanding gap never lowers demand).
- **Evals/tests:** added `bench-run-and-expect`, `bench-repair-guard`, `bench-pack-hostile`, and
  `promote-goal-fenced` (offline; scripted model) → **22/22 scenarios, 106/106 checks**; **197 unit
  + 61 CLI + 6 property = 264 tests**. Out of scope for v0.17 remains Probation/Adopted/Retired
  writes, registering a built tool, auto-start of Construction, and `promotion.auto_promote` (still
  inert, doctor warning kept).
- **v0.16.1 classifier hardening (R-1…R-5):** the shell classifier fails upward to at least
  `Writes` for single `&`, subshells/groups, process substitution, heredocs, backslash-newline,
  unmatched quotes, leading `VAR=value` env prefixes and wrapper programs (`env`, `command`, `exec`,
  `nohup`, `xargs`, `sudo`, `doas`, `time`, `nice`, `timeout`); read-only programs allowlist flags
  (`rg`/`grep --pre/--pre-glob/--search-zip/-z/-f/--file`, `find -delete/-exec/-execdir/-ok/-okdir/
  -fprint/-fprint0/-fprintf/-fls`, read-only `git` config/output/ext-diff/textconv flags and
  out-of-cwd `-C`/`--git-dir`/`--work-tree`, `tail -f/-F/--follow`, `jq --rawfile/--slurpfile/-f/
  --from-file` outside cwd). Every bench item and Constructor verify step runs with hardened
  `GIT_CONFIG_*`/pager env so repo `.git/config` (`core.fsmonitor`, hooks, diff.external,
  upload-pack hook, pager) cannot execute code. When the resolved sandbox backend is `None`
  (auto→none or explicit `--sandbox none`), batch `--approve-safe` is disabled (per-item approval /
  `--approve-item` only; dashboard Approve all safe disabled with tooltip `No sandbox active:
  approve items one by one.`), `bench.auto_repair` is ignored (repairs wait for a click /
  `--approve-repair`), and reports add the bold line
  `⚠ Ran without a sandbox; classifications were the only guard.` Bypass corpus, a 256-case
  separator/shape property test, CLI e2e bypass probe, git-fsmonitor env test, and extended
  `bench-pack-hostile` cover the reviewed cases (`bypass_corpus_all_at_least_writes`,
  `read_only_plus_write_combinations_always_fail_upward`,
  `r5_cli_bypass_amp_classified_writes_refused_without_sandbox`,
  `git_fsmonitor_repo_config_does_not_execute_in_bench_items`).

## 30. v0.17.0 Lifecycle (adopted tools: manifests, snapshots, probation, evidence, decisions)

**Threat model:** a built/adopted tool is untrusted code and its project files/session output are
untrusted input. Every launch goes through a resolved sandbox with argv (no shell), a private
scratch `HOME`/`TMPDIR`, stripped credentials, and neutralized/capped output. Snapshots are frozen
read-only and re-hashed on every launch; mutation refuses and logs `adopted_tamper`. With no
sandbox backend, launches fail closed unless the user (not project config) opted into
`adopted.allow_unsandboxed=true`. Construction is never auto-started, network manifests always
need an explicit click, and Retire (safe direction) and one-time Extend are the only automatic
decision applications. Project config is trust-gated and untrusted config resets `adopted` and
`lifecycle` to defaults.

- **life-1 manifest + origin verify chain:** `ToolManifest`/`ManifestNeeds` are
  `deny_unknown_fields` JSON (`uh-tool.json`), validated by `validate_manifest` (manifest_version
  1; name `[a-z0-9-]{1,40}`; kind `mcp_stdio|cli`; description 1..=300; single-line test_command
  ≤2000; runtime or relative project file command; no sh/bash/zsh/env/sudo, absolute commands,
  parent escapes, `-c`/`-e`/`--eval`, or out-of-project path args). `cli_check_manifest` backs
  `uh adopted check-manifest <dir>`; bench risk classifies `uh adopted check-manifest/smoke` as
  `Build`, `list/show/decide` `ReadOnly`, other writes; `PROMOTION_CONSTRAINTS` has the exact
  one-line manifest requirement and origin plans carry `MANIFEST_PROMPT` plus
  `uh adopted check-manifest .` in their verify chain.
- **life-2 registry + snapshots:** `harness_home/adopted/registry.json` (0600) with lock file and
  stale-lock cleanup; `install_snapshot_at` copies the built project under
  `adopted/<slug>/<short_sha>/` excluding `.git`, `.harness`, `node_modules`, `.cache`,
  `target/debug`, `__pycache__`, enforces a 500 MB cap, freezes permissions (0444 files/0555 dirs,
  private dirs 0700/0755) and creates a 0700 scratch dir; `snapshot_tree_sha` hashes sorted
  relative paths + contents and `verify_snapshot` refuses any mismatch.
- **life-3 sandboxed launch/exposure:** `AdoptedConfig {disabled, allow_unsandboxed}` is
  trust-reset and project `allow_unsandboxed` is always ignored; `allow_unsandboxed_at` reads only
  `harness_home/config.json` `/adopted/allow_unsandboxed` or
  `HARNESS_ADOPTED_ALLOW_UNSANDBOXED=1`. `sandbox::wrap_adopted` resolves bwrap/sandbox-exec/None
  fail-closed, mounts the snapshot read-only (bwrap), denies network unless
  `needs.network && network_approved`, sets `HOME`/`TMPDIR` to scratch, and keeps argv separate
  from a shell. `McpClient::start_program` / `start_registry` expose trusted probation/adopted
  entries (disabled skipped) as `adopted_<slug>_<tool>` MCP tools or `adopted_<slug>_run` cli
  tools; tamper/refusal logs `adopted_tamper`/`adopted_refused`; agent neutralizes and caps
  adopted output and logs `adopted_call` outcomes.
- **life-4 probation start:** `start_probation_at` (CLI `uh adopted start`) requires Candidate
  Proposed, `build_eligible=true`, not archived, `meta.promotion.status=="built"`, existing
  destination, strict valid manifest, and `--approve-network` naming the tool when
  `needs.network`; saves `probation-entry-<slug>` pack (manifest test command, strict manifest
  check, sandboxed smoke), installs snapshot + provisional registry entry, runs the bench pack
  through the runner with explicit item approvals (TTY prompt or `--approve-entry`; network needs
  separate approval) and rolls back registry/snapshot on failure. Success sets Candidate
  `Probation` with `meta.probation {slug, started_at, sessions_window, entry_run_id}`, sets every
  addressed Gap `meta.satisfied_by=candidate_id`, logs `PROBATION_STARTED`; pull scoring gives
  those Gaps zero demand for other candidates (including SimilarTo gap pooling). The bench runner
  prepends a resolvable `uh` directory to `PATH` and sets `HARNESS_HOME` for entry/verify items.
- **life-5 evidence (`src/adopted/evidence.rs`):** `Evidence {calls, ok, errors, denied,
  sessions_available, sessions_called, recurrences, last_bench{run_id,passed,at},
  bench_failed_streak, adopted_tamper, updated_at}`. Counts `adopted_call` outcomes from real
  workspace session logs (synthetic `adopted`/`bench-`/`scout-`/`attract-`/`orchestrator-` logs
  excluded), distinct available/called sessions, `mind_gap` recurrences for addressed gap keys
  with ts ≥ started_at, latest `probation-*-<slug>` run and failure streak after started_at, and
  tamper events. Reinforces `UsedIn`/`FailedIn` Candidate→Project edges per called session;
  persists to `registry[slug].evidence` and `Candidate.meta.evidence`; refreshed on session end
  and on demand.
- **life-6 pure decisions + applications (`src/adopted/mod.rs`, `src/config.rs`):**
  `LifecycleConfig {probation_sessions=10, min_calls=5, adopt_success=0.8, retire_success=0.5,
  max_days=30, max_recurrences=1}` clamped/trust-reset. `decide(e, cfg, extended, now_ms,
  started_ms)` returns `(Decision, reasons)` in fixed order: safety Retire (failed streak ≥2,
  success < retire_success at ≥min_calls, unused max_days, tamper) → Adopt (sessions_called ≥
  probation_sessions or calls ≥ 2×min_calls; success ≥ adopt_success; recurrences ≤ max; latest
  bench passed) → Extend once when window over → Retire after extended window → Wait.
  Applications: Retire auto (registry retired, snapshot moved to `adopted/_retired/<slug>-<ts>`
  after making frozen root movable on macOS, Candidate Retired `meta.retired`, Gaps remove
  satisfied_by + demand +1.0 + `previous solution <name> was retired: <reason>` body while
  preserving key/id, `RETIRED` log); Adopt only on click except trusted `auto_promote &&
  !needs.network` (registry/Candidate adopted, `cap:adopted:<slug>` Capability origin sync with
  `Supersedes` edges, addressed Gaps Archived `meta.resolved_by`, `ADOPTED` log); Extend auto once
  (extended=true, window reset, `PROBATION_EXTENDED` log). `evaluate_at`/`preview_decision_at`/
  `adopt_at`/`auto_apply_all_at` wire CLI/dashboard/session-end; attractor edges skip
  Probation/Adopted/Retired candidates and gaps satisfied by on-trial/adopted tools.
- **life-7 surfaces:** CLI (`list/show/decide/adopt/retire/purge` plus existing commands, full
  help/completions), `uh mind lifecycle` JSON/human funnel, Mind notes and `mind_query` probation
  hints, dashboard Lifecycle card + token-gated `/api/lifecycle` endpoints, Connections adopted
  source labels/statuses via `/api/mcp`, Workbench `probation-weekly-<slug>` suggestions
  (`check-manifest` frozen snapshot + sandboxed smoke, source uh, never auto-run), and doctor
  adopted counts/retired snapshots/sandbox fail-closed/tamper events with
  `promotion.auto_promote` reported as informational. All reads/status are best-effort and never
  bypass read-only/tool approval paths.
- **life-8/9 evals, docs, release:** added offline scenarios `lifecycle-start-guards`,
  `lifecycle-adopt`, `lifecycle-retire-restores-demand`, `adopted-sandbox-and-tamper` → **26/26
  scenarios, 132/132 checks**; **209 unit + 62 CLI + 6 property = 277 tests**. Lifecycle docs in
  README/EVALS/CHANGELOG; version **0.17.0**. Local Ollama thinking models: plan generation adds
  `think:false` and raises its one-shot completion budget so JSON plans are not truncated/empty;
  Constructor origin verify chains enforce `uh adopted check-manifest .` on the final task (not
  intermediate tasks before the manifest exists), covered by
  `origin_manifest_check_is_enforced_on_final_task_not_intermediate_tasks`. Live macOS dogfood
  (real Ollama/local model + live Scout): gap → scout found eligible `pdfsink-rs` → attract →
  promote produced an origin plan → Constructor ended **partial** (3 merged / 3 failed; task 3
  sample PDF/integration and tasks 5–6 failed `cargo test` exit 101 under the local model) →
  candidate `meta.promotion.status="partial"` → `uh adopted start` refused with
  `promotion status is partial; start probation requires built`; no entry bench run/`uh mind
  lifecycle` probation/adopted state was reached. Exact stall point is recorded in the final
  release report.

## 31. v0.17.1 Lifecycle hardening (read confinement, base-health guard, resume, promotion verify)

**Review findings:** adopted tools could read the whole disk (bwrap `--ro-bind / /` and
sandbox-exec allow default) and a partial Constructor build had no path forward while a red base
cascaded failures through all later tasks. Principle: gates check evidence, not the path taken.

- **X-1 adopted read confinement (`src/sandbox.rs`, `src/adopted/mod.rs`, `src/bench/run.rs`):**
  bwrap keeps `--ro-bind / /` for system paths, then mounts empty `--tmpfs` over HOME, `/root`
  (when existing and != HOME), and harness home (when outside HOME), and only then re-binds the
  frozen snapshot, workspace, scratch and (when the manifest runtime resolves under HOME) the
  runtime's exact install prefix. sandbox-exec adds `(deny file-read* (subpath ...))` for those
  hidden trees after write/network rules and re-allows read of install/workspace/scratch/runtime
  prefix. Runtime commands `node|python3|deno|bun` are PATH-resolved + canonicalized at probation
  start; HOME installs record a confined versioned prefix (nvm/pyenv/asdf or `~/.cargo/bin`, never
  all of HOME) in `RegistryEntry.runtime_prefix` and each launch re-resolves/compares it, refusing
  drift with `runtime changed since probation start; re-run uh adopted start`. Workspace guard
  refuses `$HOME`, ancestors/descendants of harness home, and sensitive locations (H-1 rule).
  Bench runner skips a second outer sandbox around harness-internal `uh adopted smoke` because
  macOS forbids nested sandbox-exec; the adopted launch still runs under its own sandbox. Unit
  tests assert bwrap argv/profile ordering and runtime-prefix resolution/mismatch/HOME workspace;
  the macOS integration fixture verifies HOME/.ssh and harness credentials are unreadable while a
  workspace file is readable, and HOME-as-workspace is refused (skips with note when no native
  backend).
- **X-2 no cascade on red base (`src/orchestrator.rs`):** destination HEAD is verified through the
  same chain before each task after task 1 and right after every merge, cached per `(HEAD,
  manifest-gate)`. A merge that makes HEAD red is reverted (`git revert --no-edit -m 1`, reset
  fallback), task marked failed (broke base), and failing step + last 30 log lines returned as
  retry feedback. Repeated failure stops the job `base_failing` with note naming last merged task,
  failing step and output tail; remaining plan tasks are `skipped` / `skipped (base failing)` with
  no manager/worker calls. VerifyOutcome carries output tail from the bench run log.
- **X-3 resume (`src/orchestrator.rs`, `src/cli.rs`, `src/dashboard.rs`):**
  `resume_constructor_job_sync` loads stored plan/job, verifies destination HEAD first (refusing
  red base with base_failing message), re-runs only failed/no_changes/skipped/needs_tests tasks
  (and pending for needs_tests jobs) in plan order with origin require_tests/manifest gate,
  baseline counts from kept tasks, verify_failed reset/attempts reset, updates same job record and
  promotion status. CLI `uh constructor resume <job-id>`; dashboard POST
  `/api/constructor/resume` + Resume failed tasks button; job persists `sandbox_mode`.
- **X-4 promotion verify from any source (`src/orchestrator.rs`, `src/adopted/mod.rs`,
  `src/cli.rs`, `src/dashboard.rs`):** `prepare_promotion_verify` requires meta.promotion dest +
  stored origin plan, resolves the full origin verify chain (plan verify + trusted project verify
  + final `uh adopted check-manifest .`), saves/runs Workbench pack `promotion-verify-<slug>`
  through the normal bench runner with explicit approvals. All steps pass at unchanged HEAD ->
  `meta.promotion.status="built"` + `verified_by {run_id, head_commit, at, source:"verify"}`;
  failure leaves status unchanged and returns failing step/tail/report. Constructor records
  `meta.promotion.head_commit` on built; `uh adopted start` compares destination HEAD with
  verified_by.head_commit/head_commit and refuses drift (`destination changed since it was
  verified`). CLI `uh mind promotion verify <candidate-id>` prompts per item (`--yes`/
  `--approve-all`/`--approve-item ID`, optional `--sandbox`); dashboard Verify promotion button /
  POST `/api/mind/promotion/verify`.
- **X-5 agent dispatch + docs/release + dogfood:** agent tool dispatch routes any exposed
  `self.mcp.tools` name (including `adopted_*`) to `run_mcp_tool`, so adopted tools are callable
  in real sessions. Version **0.17.1**; docs/EVALS/CHANGELOG updated. Live macOS dogfood on
  `n_a487be1a4cd33f63` (`pdfsink-rs`) resumed the old failed job (task 3 passed but merge blocked
  by dirty tracked target artifacts; tasks 5/6 still failed local-model cargo tests/manifest),
  manual fixed destination (Rust CLI over pdfsink-rs + `bin/pdfsink-cli`, valid CLI manifest,
  sample PDF test, README/notices, ignored/untracked target/.harness), promotion verify pack
  passed 4/4 at head `edd8ddf7daba`, probation entry pack passed 3/3, two real `uh launch`
  sessions called `adopted_pdfsink-cli_run` and returned extracted text (2 ok calls/2 sessions),
  decide was `adopt` needs_click, click Adopt set adopted, `uh mind lifecycle` reported 1 built /
  1 adopted.
- **Verification:** **212 unit + 66 CLI + 6 property = 284 tests**; `uh eval --json` 26/26
  scenarios, 132/132 checks; macOS + Linux no-bwrap token set/unset green; version 0.17.1.

## 32. v0.18–v0.26 Sites, Builds, Self-improve

New modules and where they plug in:

| Module | Role |
|---|---|
| `src/sites.rs` | Hosted MCP sites: `sites.json` registry (user-level, never in a project), presets, OAuth 2.1 (resource-metadata discovery, dynamic registration, PKCE S256, loopback callback, refresh), tokens in the secret store (`UH_SITE_<NAME>_OAUTH`), Streamable HTTP MCP session (`Mcp-Session-Id`, JSON or SSE). `agent_tools()` feeds `mcp_client::start_registry` (`site_<site>__<tool>`; unattended runs only get sites set to *auto*). |
| `src/http.rs` | Now returns response headers (`Response::header`), parsed from the curl `-D` dump (last block after redirects) or the TCP head. |
| `src/builds.rs` | Builds registry (`builds.json`), backfill of `~/uh-constructs`, runner detection (Cargo/npm/Python/user command), launchd plist parsing and editing (`ScheduleSpec` → `StartCalendarInterval`), install/remove LaunchAgents, background runs with logs in `<project>/.harness/runs/`, delete to Trash. Recorded by the Constructor at job end. |
| `src/self_improve.rs` | Self copy (`~/uh-constructs/uh-self`), sync (live repo wins conflicts; dangling worktree repair), verify (tests + clippy + release build) → install (hash-checked, `uh.prev` backup) → roll back, review branches for GitHub (code paths only), daily research (GitHub, HN, MCP registry, Perplexity Sonar, xAI Responses `web_search`/`x_search`), grounded findings (cited links only), director gaps/proposals, worker theme map, director pick, Mind writes (gap/candidate/theme nodes; `addresses` and `belongs_to` edges) and an Attractor pass. `PROTECTED` lists files self-improvement tasks may not change. |

Constructor additions (`src/orchestrator.rs`): model roster routing per task kind and retry
escalation; capability scan (Mind Map projects, MCP servers, signed-in sites) in the plan prompt;
contract check for promised `uh site call`s; site-tool schemas in worker briefs; protected-file
check for the self copy (formatting-only diffs ignored); updates in place for registered builds;
`/.harness/worktrees/` and `/target/` in every project's git exclude; package caches writable during
dependency installs; bench lock staleness (dead pid or pre-restart process image) and waiting
(`RunOptions.lock_wait_secs`). Agent loop (`src/agent.rs`): empty-reply nudge, 3-steps-left
warning, and one write nudge for Constructor workers that announce a write without making one.


## 33. v0.26.1 security hardening, state safety, release hygiene

- **Run metadata race:** `builds::spawn_run` uses `util::write_atomic` for both metadata writes; the
  run-status test tolerates empty `list_runs` polls instead of indexing `runs[0]`.
- **Bench git diff:** `HARDENED_GIT_ENV` no longer sets `diff.external=""` (which broke plain
  `git diff`); internal review/tool diffs pass `--no-ext-diff`.
- **Sandbox confinement:** `ResolvedSandbox::wrap_command` takes a per-run scratch HOME/TMPDIR under
  the workspace; `sandbox_exec_profile_with_reads` denies reads of HOME/harness home/`/root` then
  re-allows workspace, sources, configured writable and toolchain paths; `/private/tmp` + `/tmp`
  write allowances are removed; bwrap mirrors this with tmpfs HOME + toolchain re-binds. Trusted
  `sandbox.build_network` defaults to `false`.
- **Secret env stripping:** `exec::strip_secret_env` strips known keys plus `*_API_KEY`, `*_TOKEN`,
  `*_SECRET`, `*_PASSWORD`, `UH_SITE_*`, `SSH_AUTH_SOCK`; `builds::spawn_run` calls it.
- **Self-improve:** verify requires a clean tree, runs in the sandbox, writes a verified binary
  SHA-256 (`uh.verified.sha256`), and install refuses a changed binary; `build.rs` and
  `.cargo/config.toml` and `src/company/*` (keys, external harnesses, durable state) are protected; sync ignores `.harness/` runtime dirt; status shows only
  net-diff surviving task changes.
- **Global state lock:** `util::FileLock` (`flock`) guards `~/.ultimate-harness/orchestrator.json`
  via `orchestrator.lock`; dashboard holds it for its lifetime, CLI Constructor resume for its run.
- **Tests/processes:** `TestChild` RAII guard kills/reaps test dashboards; E2E suite added; release
  tag/release assets corrected and version bumped to 0.26.1.

## 34. v0.27.0 Code Map (local code graph)

New module `src/codemap/`:

- `mod.rs` — types (`CodeMap`, `Meta`, `FileEntry`, `Symbol`, `Ref`,
  `CodeMapOptions`, `SyncReport`), bounded source scan (ignores `.git`,
  `.harness`, `target`, `node_modules`, caches/vendor/build dirs; files ≤ 2 MiB),
  stable symbol IDs (`file::kind::container::name`, `#n` on collision), delta
  sync (reparse only changed/new files, keep unchanged symbols/refs, prune
  dangling/removed-file refs, rebuild `contains`, rerun SCIP only for changed
  languages), atomic owner-only JSON/JSONL store in
  `$HARNESS_HOME/codemap/<sha256(root)[..16]>/`, status/brief helpers, context
  pack, affected tests, and `CodeMapOptions` derived from trusted
  `CodemapConfig` (`enabled`, `scip`, `max_context_tokens` clamped 500–8000;
  `HARNESS_CODEMAP_NO_SCIP=1` forces Lite). `contains` edges are structural and
  excluded from the verified-share denominator.
- `lite.rs` — line-level Rust, Python, TypeScript/JavaScript, and Go symbol and
  reference extraction (functions, methods, structs/classes, traits/interfaces,
  modules, imports, calls, extends/implements) plus test-file/test-symbol flags.
- `scip.rs` — hand-written Protobuf reader (varint/fixed/length-delimited
  fields) for SCIP `Index`/`Document`/`Occurrence`, symbol-name mapping, verified
  edge insertion, replacement of Lite guesses for the same pair, authoritative
  edge filtering for SCIP-covered files, and optional indexer invocation
  (`rust-analyzer scip`, `scip-python`, `scip-typescript`, `scip-go`; missing
  tools are skipped without failing the Lite map).
- `query.rs` — `find`, `explore` (snippet + callers/callees + blast radius +
  covering tests), `callers` (BFS reverse refs, verified flags), `impact`
  (symbol/file dependents + affected tests), `tests_query`/`affected_tests`
  (filtered cargo/pytest/unittest/npm/go commands; full-suite fallback on
  manifests/build files, new/unknown files, no mapped symbols, no covering
  tests, or inexpressible commands), and `context_pack` (bounded signatures,
  callers, and tests). `estimate_blast_radius` backs Orchestrator/self-improve
  effort estimates.

Surfaces and wiring:

- **CLI** (`src/cli.rs`): `uh codemap index|sync|status|find|explore|callers|
  impact|tests|drop [--json] [--no-scip] [--workspace]`; `uh doctor` adds a
  Code Map coverage check.
- **Agent tools** (`src/tools.rs`): `code_find`, `code_explore`, `code_callers`,
  `code_impact`, `code_tests`, read-only, exposed only when the workspace map is
  enabled (hidden by `tool_definitions_for` when `codemap.enabled=false`).
  Sandboxed workers run them in UH's process, not the sandbox. The system prompt
  (`src/context.rs`) instructs agents to start with `code_find`/`code_explore`
  and open files only for lines they change.
- **MCP** (`src/tools.rs`/`src/mcp.rs`): the same five queries are in
  `mcp_read_tools()` and listed in MCP `instructions`. `mcp_client::PRESETS`
  provides the optional SpannerCG bridge preset (`spannercg serve --mcp`),
  registered through the dashboard Connections card (`POST /api/mcp/add-preset`)
  into a trusted project's `.harness/mcp_servers.json`.
- **Constructor** (`src/orchestrator.rs`): worker briefs append a bounded Code
  Map context pack for the destination; merges call best-effort sync; non-final
  verify steps replace detected test commands with the filtered affected-test
  command (`codemap_test_command_filter` read from the last commit diff) and fall
  back to the full command whenever the map cannot decide; final tasks/merge gate
  keep full verify + manifest enforcement. `PlanTask` gains optional
  `blast_radius`/`codemap_note` fields populated from selected targets in
  `attach_plan_blast_radius` (backward-compatible JSON).
- **Self-improve** (`src/self_improve.rs`): map synced at self-copy init, after
  sync, and at the start of research; research proposals get a Code Map blast
  radius note and `small effort` proposals with ≥ 20 dependents are downgraded to
  `medium` before the director pick.
- **Dashboard/Builds/Mind Map** (`src/dashboard.rs`, `src/builds.rs`,
  `src/mindmap.rs`): Overview Code Map card + Rebuild (`GET /api/codemap`,
  `POST /api/codemap/rebuild`), Builds `view` includes map status and the Builds
  card displays it, `/api/mindmap` returns per-project `codemaps` briefs for
  project details, `capabilities` includes map status, Orchestrator plan
  preview shows `blast N` badges.
- **Safety/invariants:** no new crates; no source text stored (snippets read on
  demand); store only under harness home and gitignored project `.harness`
  config is trust-gated; existing v0.26.1 sandbox/secret/state-lock/self-verify
  hardening preserved (`HARNESS_CODEMAP_NO_SCIP=1` used by test/eval/E2E
  isolation).
- **Verification:** unit tests cover Lite languages/queries, delta sync, SCIP
  decode/merge, context pack/affected tests, Constructor filter/manifest
  fallback, and self-improve blast-radius downgrade; CLI integration covers
  `uh codemap`, agent tool visibility/off-switch, scripted `code_find` →
  `read_file` → `edit_file` without directory listing, Constructor context
  pack/post-merge sync, dashboard `/api/codemap*` and SpannerCG preset; offline
  eval adds `codemap-lite-store-and-tools` (27 scenarios / 143 checks); E2E adds
  the `codemap` suite (six isolated suites); live SCIP on UH's repo reports 100%
  verified edge share (17,590 verified refs, 17,830 total refs; 240 structural
  `contains` excluded), and `callers run_site_tool` lists the agent dispatch path.

## 35. Proof hygiene, corrections, and audit (unreleased)

- **Proof contract** (`src/context.rs`): every system prompt now requires a
  `` `Proof:` `` block with exact commands/checks and actual results, plus
  `Not checked: <what and why>` when anything relevant could not be verified.
- **Weak-test gate** (`src/testquality.rs` + `src/orchestrator.rs`): after a
  test-like Constructor verify chain passes, UH scans Python and Rust test files
  deterministically. Files whose tests are all empty or constant-only
  (`assert True`, `assert_eq!(1, 1)`) fail verification with actionable feedback
  so the Manager retries; files with at least one real assertion are untouched.
  Skips `.git`, `target`, `.venv`, `node_modules`, and other build/vendor dirs.
- **Corrections log** (`src/corrections.rs`): `.harness/corrections.jsonl`,
  secret-checked. `uh correct <mistake> [--fix TEXT]` and the
  `record_correction` tool append/increment by normalized signature; repeats
  return the source-fix escalation (check/test/script first, skill second, rule
  last). Recent corrections are injected into the system prompt under
  "Recent corrections (do not repeat)". `uh corrections [--json]` lists them.
- **Monday audit** (`src/audit.rs`): `uh audit [--json]` is read-only and never
  edits files or schedules. Sections: `Broke` (repeated corrections, weak/trivial
  tests), `Fixed` (recorded fixes), `Noisy` (plists faster than hourly across
  workspace/builds/self, learned-skill soft cap, >100 skills), `Merge`
  (overlapping project skill descriptions), `Ask` (one decision per finding),
  plus `stats` (skills, corrections, weak tests, schedules, 7-day sessions and
  token total from session `model_call` events). Scheduling findings are
  advisory only.
- **Verification:** unit tests for weak-test detection, corrections repeat/secret
  handling, record_correction tool + read-only denial, audit sections/schedules;
  offline eval scenario `corrections-audit-and-proof` (28 scenarios / 152 checks);
  full suite 376 tests (294 unit + 75 CLI + 1 integration + 6 property).

## 36. Phase B — structured skills, trust ladder, goal restatement, adversarial verification

- **Structured skills** (`src/skills.rs`, `src/cli.rs`, `src/tools.rs`): `Skill` gains
  `when`, `steps`, `never`, `proof` (back-compatible frontmatter + `## Steps` parsing); built-in
  `redteam` skill added. `uh skill add/remove` and the `save_skill` agent/MCP tool write
  `.harness/skills/<slug>.md` with input validation, secret rejection, project cap 100,
  overwrite support, duplicate-description warning, and approval gating (denied read-only;
  Ask prompts via existing `approve`; developer auto-approved).
- **Trust ladder** (`src/trust_ladder.rs`, `src/plays.rs`, `src/cli.rs`, `src/audit.rs`):
  `.harness/state/trust_ladder.json` records per-play `runs`, `clean_streak`, last status/date,
  `promoted`; `run_play` records best-effort only outside read-only; failure resets streak and
  clears promoted; 3 clean runs sets ready; `uh ladder [--json] [promote|reset <play>]`;
  audit adds an Ask suggestion for ready plays (never auto-schedules).
- **Goal restatement** (`src/orchestrator.rs`, `src/dashboard.rs`, `src/context.rs`):
  `Plan` gains optional `restatement`, `limits`, `assumptions` (old plans default empty);
  `ORCH_SYSTEM` requires restating goal/problem/limits and lists assumptions; chat asks one
  clarifying question at a time; dashboard plan previews render the three fields; general agent
  prompt restates Goal/Problem/Limits for multi-step/ambiguous requests and skips trivial fixes.
- **Adversarial verification** (`src/context.rs`, `src/skills.rs`, `src/audit.rs`): prompt hard
  rule forbids self-certification and requires falsification/counter-evidence; built-in `redteam`
  skill encodes the process; audit compares trusted configured `director`/`manager`/`worker`
  models and flags roles sharing one model as a blind-spot risk (Noisy + Ask). External audit
  agents (e.g. OSM) can be attached via MCP docs; nothing is bundled or auto-installed.
- **Verification:** unit tests for skill parse/save/remove/cap/secret/overlap, save_skill tool and
  read-only denial, trust ladder streaks/reset/render/promotion, audit ladder + same-model
  diversity, plan restatement parse/defaults and dashboard HTML, prompt rules; offline eval adds
  `skills-ladder-and-redteam` (29 scenarios / 166 checks); full suite 383 tests
  (301 unit + 75 CLI + 1 integration + 6 property). Plan and rationale:
  [`docs/PHASE_B_BUILD_PLAN.md`](PHASE_B_BUILD_PLAN.md).

## 37. Test hardening — lock-test retry + orchestrator test-state isolation (v0.28.1)

- **Flaky lock test** (`src/util.rs`): `state_file_lock_is_exclusive_and_released_on_drop` re-tries
  the post-`drop` acquire for up to 100 × 5ms. Background: a sibling test forking while the lock fd
  is open lets the child inherit the open file description until exec closes its CLOEXEC fd; the
  parent `Drop` closes its descriptor but an immediate re-acquire can briefly return `EWOULDBLOCK`
  (error 35), which previously caused intermittent Constructor `base_failing` after merge. A real
  `Drop` leak still fails after the retry window.
- **Orchestrator test-state isolation** (`src/orchestrator.rs`): `cfg(test)` thread-local
  `TEST_STATE_HOME` backs `state_home()` for `state_path`, `acquire_state_lock`, and `save_state`;
  `dependency_install_fails_closed_on_resolve_error_and_auto_none_guard` runs with a temp state
  home so `cargo test` never overwrites the live `~/.ultimate-harness/orchestrator.json`.
- **Verification:** 12/12 repeated full `cargo test --lib` runs plus full 383-test suite green;
  offline eval 29/29 scenarios (166 checks); E2E 6/6; `docs/QUICK_TESTS.md` added with three
  copy-paste smoke checks.

## 38. Constructor verification cleanup + Code Map filter budget (v0.28.2)

- **Base verification artifacts** (`src/orchestrator.rs`): `verify_base_cached` snapshots tracked
  changes and untracked files before `verify_dir_at` runs in the destination working tree, then
  `clean_new_verification_artifacts` removes only newly created untracked files/dirs and restores
  newly modified tracked files. Existing untracked files and `.harness` are preserved. Prevents
  test-written outputs (e.g. `out/summer-nights-abc123.mp3`) from tripping the next `merge_task`
  parent-clean gate.
- **Code Map command budget:** `codemap_test_command_filter` rejects filtered test commands longer
  than `bench::MAX_COMMAND_CHARS - 200` (1800 chars) and returns `None`, so Constructor falls back
  to the full detected test command instead of failing with `command exceeds 2000 chars`.
- **Site contract parser:** `promised_site_calls` skips prose prepositions (`for`/`using`/`with`)
  after `uh site call` so natural-language task descriptions map to the real `(site, tool)` pair.
- **Tests/verification:** cleanup/preservation unit test, base-verify artifact cleanup integration
  test, filter budget test, prose parser assertion; full suite 386 tests (304 unit + 75 CLI + 1
  integration + 6 property); release eval 29/29 166/166; E2E 6/6.

## 39. Task retention and command safety (v0.28.3)

- `Message.harness` marks notes injected by the loop; `current_task_index` ignores them, so
  compaction and overflow recovery keep the real request.
- `exec::strip_secret_env` allowlists inherited variables (`ENV_ALLOW`, `ENV_ALLOW_PREFIXES`) and
  drops credential-shaped names; `HARNESS_ENV_PASSTHROUGH` is a user-level opt-in.
- Output readers share their buffer, so a detached process cannot block a command past its grace
  period. MCP client reads run on a thread with a deadline.
- `sandbox::toolchain_secret_files` masks credential files inside readable toolchain folders.
- `self_improve::violates_protection` judges each changed file's diff: protected files may not
  change, and existing lines under `tests/` may not be removed.

## 40. Company add-on (`uh company`, v0.30.0 + external harness adapters on main)

- `src/company/` is a standalone, dependency-light (serde/serde_json) team orchestration layer:
  `model.rs` (company, agents, tasks, work products/types/stages, documents/revisions, inbox,
  wakes, runs, costs, budgets, skills, rules), `store.rs` (locked atomic `state.json`, private
  per-run dirs, `audit.jsonl`), `claims.rs` (21 claims + standard/empty low-trust presets),
  `wakes.rs` (refused/duplicate/deferred/coalesced/pending), `admission.rs` (pure ordered gates),
  `executor.rs` (scheduler tick + `uh_local` runs through `AgentSession` with
  `company_tools_only=true`), `prompt.rs`, `tools.rs` (55 `flywheel_*` tools: 31 M0 P0 + 8 M1a + 16 M1b, audit on writes),
  `mcp.rs` (stdio MCP with sha256 per-run key validation), `agents.rs`, `cli.rs` (CLI + read-only
  `serve` dashboard), `schedule.rs` (five-field UTC cron next-time), `routine.rs` (due-routine task
  materialization, skip overlap, refused paused agents, routine_runs), `service.rs` (launchd plist
  + systemd user unit install/uninstall/status/print for `run loop`), `harness.rs` (external
  harness adapters: `claude_local`, `codex_local`, `process`, `http`; async stdin and process-group
  timeout/background cleanup).
- Integration seam in `src/agent.rs`: `company: Option<AgentBinding>` adds claim-filtered company
  tools; `company_tools_only` removes workspace/shell/MCP tools for company agents.
- **M1a loop tools:** `schedule_wake`, `block_task`, `request_review`,
  `request_task_changes`, `hand_over`, `reassign_task`, `reply_to_request`, `read_progress` plus
  loop-closing wakes in `finish_closed_task` (dependency cleared, parent `children_completed`,
  review approval/changes, scheduled due wakes). Task gains blocked/review fields; inbox threads
  carry message history; `read_progress` summarizes company state.
- **M1b:** 16 tools for routines (`create_routine`, `list_routines`, `update_routine`,
  `delete_routine`), skills (`write_skill`, `edit_skill`), measures/north star (`declare_measure`,
  `record_reading`, `read_north_star`), goals (`set_goal`, `list_goals`, `change_goal`, `decide_goal`)
  and experiments (`start_experiment`, `list_experiments`, `decide_experiment`). Scheduler tick
  fires due routines (materialize assigned task + wake; skip overlap; refuse paused agents) and
  creates `Decide the test: ...` review tasks on experiment review days.
- **M1 external harnesses (unreleased on main):** `src/company/harness.rs` dispatches non-`uh_local`
  runs: `claude_local` (Claude Code `stream-json`, `--append-system-prompt`/resume, permission
  modes, allowed/denied tools, per-run `mcp.json` pointing at `uh company mcp`, usage/session/cost
  parsing, subscription/api billing), `codex_local` (`codex exec --json`, sandbox/network/shared
  root, model/effort, `-c mcp_servers.flywheel.*`, resume, JSONL parser, `login status` billing),
  `process` (command/args, task workdir, stdin prompt, env identity/allowlist, timeout, stdout
  summary), `http` (JSON run webhook, custom headers, 429/5xx/malformed mapping, usage/cost
  response). Availability checked at hire/assignment/admission (`no_harness`); CLI gains
  `--harness-config`, `--command`, `--args`, `--cwd`, `--url`, `--method`, `--headers`,
  `--permission-mode`, `--code-access`, `--sandbox`; `uh capabilities` lists supported harnesses.
  Stage-1 sandbox hardening: `process` runs under `ResolvedSandbox` rooted at the task workdir, with the company home hidden and
  company tools relayed over a per-run Unix socket (`mcp.rs` `broker`) (fail
  closed when auto resolves none unless `sandbox: "none"`/`allowUnsandboxed: true`), vendor
  `claude_local`/`codex_local` require explicit `allowUnsandboxed: true`, and the legacy unsandboxed
  `hooks::run_event` + `exec::run_shell`/`run_shell_full` helpers are removed.
- **Loop safety on main:** `tick_once` recovers active runs whose `owner.lock` holder is gone as `failed/interrupted`
  (at most 3 crash retries in a row), releases
  wakes/checkouts and queues retries; `run cancel <runId> [--reason] [--retry]`; bounded failed-run
  retries (3 retries) with routine-task cancellation after exhaustion; `run loop [--interval]
  [--max-ticks]` built-in scheduler (unbounded loop survives transient tick errors) plus
  `run service install|uninstall|status` (launchd/systemd user service, `--print`); price tables
  loaded from user config + trusted project config for `uh_local`/external usage; unpriced token
  usage budgeted with conservative fallback estimate; subscription billing isolated
  (`billed_cents: 0`, `included`); agent tool outputs redact harness secrets; `command_risk`
  hardened and bench/verify sandbox resolution fails closed; `self_improve::PROTECTED` includes
  `src/company/*`.
- **Emulator (v0.30.0, hardened on main):** `examples/diesel_parts_emulator.rs` +
  `examples/support/diesel_parts_emulator.rs` + `tests/diesel_parts_emulator.rs` simulate a
  `diesel.parts` startup (redirect → basic storefront → draft review changes → trust/SEO/shipping
  revision → approval → headline experiment with 6 days / min 3 samples → 2-day checkout outage
  hotfix → inventory/stockout with purchase-order restock → refunds/support tickets + returns
  policy/support center → supplier price shock + switch to `northstar-parts` + 10% reprice → paid
  ads with diminishing returns, $160/day ROAS 3.27 cut to $60/day ROAS 6.55 → winning B headline →
  6-day profitable streak + cumulative loss recovery → goal met day 19 at $276.14/day) through the
  real scheduler/routines/tools/readings/experiments/reviews with a scripted local model server
  that only sees company state/tool results, never hidden world state; optional external APIs:
  `DIESEL_EMULATOR_DIRECTOR_URL` pulls per-day challenge shock events (demand/cost/ad/refund/
  support/inventory/outage) from a webhook snapshot, and `DIESEL_EMULATOR_LLM_BASE_URL` swaps the
  scripted model server for a real `uh_local` model endpoint. Documented in
  `docs/DIESEL_PARTS_EMULATOR.md`.
- Validation: 64 company unit tests (including harness validation/args/stream parsers/env
  identity/availability/timeouts, agent config redaction, launchd/systemd unit rendering) +
  `tests/company.rs` (25 e2e tests with
  scripted local model server, review/changes/approval loop, scheduled-wake timing, routine fire,
  MCP stdio, process harness env/stdin/key/timeout kill, no-harness gate, process failure, HTTP
  webhook, fake Claude CLI updating a task through MCP, fake Codex CLI args/usage/billing, crash
  recovery + cancel, failed-run retry + routine recovery, unpriced-token budget cutoff, run loop,
  process-harness sandbox confinement, vendor opt-in gate, user price-table pricing, service
  print/status, live-run protection, crash-retry limit, cancel, company-data fence, abandoned
  routine tasks, dashboard redaction) and `tests/diesel_parts_emulator.rs` (2 tests: deterministic loop + external
  director shock); full suite 482 tests (373 unit + 75 CLI + 25 company + 2 emulator + 1
  integration + 6 property),
  release eval 29/29 scenarios / 166 checks, E2E 6/6 on macOS, and a live standalone Ollama
  `gpt-oss:20b` run completing a task via `flywheel_add_comment` + `flywheel_update_task`.
- The v0.28.3 safety commit (`4d1502f`) was verified on macOS independently (391 tests, eval 29/29,
  E2E 6/6 with `sandbox-exec`, explicit sandbox/env/compaction/timeout/self-improve tests) and
  merged with M0 as merge commit `5d11575`; only `CHANGELOG.md` needed conflict resolution.
