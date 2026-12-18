# Ultimate Harness

**One binary that turns any project into an agent-ready workspace.**

Ultimate Harness (`uh`) is a universal, plug-and-play AI coding harness written in Rust. Drop the
`uh` binary into any repository and it creates the surrounding system that turns a model into a
reliable agent: a durable loop, project understanding, deterministic play graphs, layered memory,
rules, skills, hooks, guarded tools, approvals, verification, and observability.

```text
Agent = Model + Harness
```

`uh` supplies the harness. You bring any OpenAI-compatible model — local Ollama by default, or a
hosted endpoint via environment variables.

## Why it is different

- **Plug and play** — running `uh` in a project with no setup auto-creates `.harness/`, `HARNESS.md`,
  an `AGENTS.md` managed block, a project skill, memory, hooks, plays, and an MCP snippet.
- **Understands** — `uh understand` deterministically detects languages, stacks, build/test/lint/run
  commands, entry points, directory structure, key-file symbols, git state, test signals, and
  sensitive filenames (without reading them). Results feed the prompt, `HARNESS.md` snapshot, and
  `.harness/UNDERSTANDING.md`.
- **Builds and fixes** — `uh build`, `uh test`, `uh verify` execute detected commands. Deterministic
  play graphs mean the model is called **only when a check fails**: `uh test --fix` runs tests, feeds
  the captured failure to an agent session only on failure, lets it edit and verify, then re-runs
  the check.
- **Durable** — every session is an append-only JSONL event log. Resume after an exit/crash with
  `uh launch --resume`, inspect with `uh trace`, and drop older turns from active context via
  compaction without losing the transcript.
- **Power tools for any agent** — `uh mcp` serves the harness's tools over MCP stdio, so Claude Code,
  Codex, Cursor, or another harness can use project understanding, file reads, literal search,
  memory recall, git inspection, and skills. Writes and command execution are explicit opt-ins.
- **Safe by default** — workspace-contained paths, symlink-escape refusal, approval prompts before
  writes/commands, destructive-pattern denial, secret-looking memory rejection, per-user workspace
  trust for hooks, and API keys read from the environment only.
- **Tiny and portable** — single Rust binary with only `serde`/`serde_json` dependencies. Plain HTTP
  uses std TCP for local models; HTTPS uses the system `curl`. No TLS stack, no Node/Python runtime.

## Quick start

Requirements: Rust 1.85+ to build. For local models, an OpenAI-compatible endpoint such as
[Ollama](https://ollama.com/) (default `http://127.0.0.1:11434/v1`). `curl` is needed for HTTPS
endpoints and self-update.

```bash
cd ~/ultimate-harness          # this repository checkout
cargo build --release
install -m 755 target/release/uh ~/.local/bin/uh   # optional, puts `uh` on PATH
```

Then, in **any** project:

```bash
cd /path/to/your/project
uh
```

With no harness present, `uh` auto-initializes the workspace and launches the interactive agent.
With a prompt it runs one turn and exits:

```bash
uh launch "fix the failing tests"
uh run "explain src/main.rs" --read-only
```

Auto-select a model from a local endpoint, or point at a specific model / hosted API:

```bash
# Model id via env (read at request time; never stored)
HARNESS_MODEL=qwen3-coder:30b uh launch "add a CLI flag for --verbose"

# Hosted OpenAI-compatible endpoint
HARNESS_BASE_URL=https://api.openai.com/v1 \
HARNESS_MODEL=gpt-4.1 \
HARNESS_API_KEY="$OPENAI_API_KEY" \
uh launch "review the pending changes"
```

`HARNESS_API_KEY` (or `OPENAI_API_KEY`) is read from the environment and never written to config,
memory, logs, or output.

## Command map

| Command | What it does |
|---|---|
| `uh` | Auto-init if needed, then launch the interactive agent in the current directory |
| `uh init [path] [--build]` | Scaffold or repair `.harness/`, write `HARNESS.md`, add the `AGENTS.md` managed block, refresh the project map. Idempotent; never overwrites user-owned files |
| `uh launch [prompt...]` | Durable agent session. No prompt = REPL; prompt = one-shot. Flags: `--workspace/-C`, `--model`, `--base-url`, `--yes/-y`, `--read-only`, `--resume [SESSION]`, `--session ID`, `--new`, `--max-steps N`, `--quiet` |
| `uh understand [--json]` | Deterministic project scan → `.harness/UNDERSTANDING.md`, `.harness/state/project.json`, managed snapshot in `HARNESS.md` |
| `uh build [--fix]` | Run detected build; `--fix` calls the agent only if the check fails, then re-verifies |
| `uh test [--fix]` | Run detected tests; `--fix` same repair loop |
| `uh verify [--fix]` | Build + tests + optional lint as a checked chain (`--fix` repairs failing build/tests first) |
| `uh play list` / `uh play run <name>` | List/run built-in and custom play graphs (`understand`, `build`, `test`, `verify`, `fix`, `fix-tests`, `review` + `.harness/plays.json`) |
| `uh remember <text> [--tags a,b]` | Save a durable project fact (secret-looking text is refused) |
| `uh recall [query]` | Lexical search over saved facts |
| `uh memory list\|add\|search\|compact\|sessions` | Full memory and session listing commands |
| `uh skill list` / `uh skill show <name>` | Built-in skills (`plan`, `debug`, `verify`, `review`, `refactor`, `ship`, `onboard`) plus `.harness/skills/*.md` with frontmatter |
| `uh mcp [--allow-write] [--allow-exec] [--print-config]` | Serve tools over MCP stdio (read-only by default) |
| `uh hooks list` / `uh hooks test <event>` | Inspect hooks or explicitly test one event |
| `uh trust [--revoke] [--list]` | Per-user workspace trust (stored outside the repo) enabling project hooks |
| `uh status [--json]` | Configuration, model/endpoint precedence, trust, stack, counts, latest session |
| `uh doctor [--json]` | Audit config, git/curl, detection, endpoint reachability, model choice, trust, memory, plays, hooks |
| `uh trace [session\|latest] [--limit N] [--json]` | List sessions or inspect a session event trace |
| `uh update [--check] [--apply] [--force] [--json]` | Check GitHub releases; `--apply` downloads, verifies SHA-256, atomically replaces the binary |
| `uh help` / `uh version` | Help / version |

Common options: `--workspace <path>` / `-C <path>`, `--yes/-y`, `--read-only`, `--quiet`, `--model`,
`--base-url`, `--help/-h`.

### Interactive REPL

```text
/help                 Slash command help
/status               Session, model, approval, trust, memory, todos, stack
/model [name]         Show/change the session model
/approval [mode]      ask | auto | read-only
/understand           Refresh deterministic map + rules snapshot
/build [--fix]        Run build play
/test [--fix]         Run test play
/verify               Build + tests + optional lint
/memory [query]       Search project facts
/remember <text>      Save a fact
/skills /skill <name> List/load skills
/todo                 Show session todos
/compact              Drop earlier turns from active context (log preserved)
/new /resume [id]     Fresh session / resume latest or named session
/exit                 End session and quit
```

## How it works

### Layers around the model

| Layer | Implementation |
|---|---|
| **Loop** | OpenAI-compatible chat completions with tool calls, bounded step budget, forced tool-free final answer at exhaustion, durable JSONL sessions, resume, graceful error events |
| **Memory** | `HARNESS.md` rules + searchable facts (`.harness/memory/facts.jsonl`) + session event logs + todo lists + auto-generated project understanding; secret-looking facts rejected |
| **Rules** | Editable `HARNESS.md`, existing `AGENTS.md`/`CLAUDE.md`/`.cursorrules` preserved and loaded, built-in operating rules, approval gates |
| **Context** | Compact project snapshot, skills index, recent facts, rules bundle, active todo state; budget-based compaction drops oldest whole turns and logs it |
| **Tools & sandbox** | 16 tools: project map, list/read/search, write/edit with backups, shell command, build/test/lint, git status/diff, remember/recall, todo, skill loader. Paths contained; symlinks refused for writes; destructive patterns denied |
| **Skills** | Built-in procedures plus project `.harness/skills/*.md`; model loads only what it needs via `load_skill` |
| **Hooks** | `.harness/hooks.json` for `session_start`, `session_end`, `pre_tool`, `post_tool`, `post_edit`, `pre_build`, `post_build`; stdin JSON + env vars; trusted workspaces only |
| **Deterministic plays** | Step graphs with `command`, `agent`, `scan`, `note`; gating via `needs`, `when_failed`, `optional`; the model is skipped unless a check actually fails |
| **Verification** | Detected build/test/lint commands, optional lint, repair verification re-runs, agent instructed to report exact commands and results |
| **Observability** | JSONL session events, `uh trace`, persisted `.harness/state/last_play.json`, doctor/status audits, tool status lines |
| **Interop** | MCP stdio server + `.harness/mcp.json` snippet for other harnesses |

### What `uh init` creates

```text
.harness/
  config.json          model/base_url/max_steps/approval/max_context_chars
  .gitignore           ignores sessions/, state/, checkpoints/ (local run state)
  hooks.json           {"hooks": []} — add lifecycle hooks; run only when trusted
  plays.json           {"plays": []} — add custom deterministic graphs
  mcp.json             ready-to-merge .mcp.json snippet for `uh mcp`
  skills/project.md    auto-generated project skill (never overwritten)
  memory/facts.jsonl   durable searchable facts
  sessions/            append-only JSONL session logs (local)
  state/               project.json, last_play.json (local)
  checkpoints/         last-write file backups per session (local)
  UNDERSTANDING.md     deterministic project report
HARNESS.md             rules + auto-managed project snapshot block (user-owned)
AGENTS.md              existing file preserved; managed Ultimate Harness block appended once
```

`uh init` and `uh understand` only update content between `<!-- uh:snapshot:start -->` and
`<!-- uh:snapshot:end -->` in `HARNESS.md`. Everything outside that block is yours.

### Detected stacks

| Stack | Build | Test | Lint | Notes |
|---|---|---|---|---|
| Rust (`Cargo.toml`) | `cargo build` | `cargo test` | `cargo clippy --all-targets -- -D warnings` | Workspace-aware; `cargo run` for binaries |
| Node (`package.json`) | script `build` | script `test` | script `lint` | Detects npm/pnpm/yarn/bun from lockfiles and scripts |
| Python (`pyproject`/`requirements`/`setup.py`/`*.py`) | `python3 -m compileall -q .` | pytest or unittest discover | ruff/flake8 when configured | `run` for `main.py`/`app.py` |
| Go (`go.mod`) | `go build ./...` | `go test ./...` | `go vet ./...` | `gofmt -l .` format check |
| CMake | configure + build | ctest when tests detected | — | |
| Maven / Gradle | package / build | test | — | Wrapper detected for Gradle |
| .NET | `dotnet build` | `dotnet test` | — | |
| Zig | `zig build` | `zig build test` | — | `zig fmt --check .` |
| Makefile fallback | `make build` or `make` | `make test` when target exists | `make lint`/`check` | Only when no richer manifest is present |

Multiple ecosystems are reported in `stacks`; the primary stack drives built-in plays. Unrecognized
projects still get the full harness (agent tools, memory, MCP); add a custom play for build/test.

### Custom plays

`.harness/plays.json`:

```json
{
  "plays": [
    {
      "name": "check-docs",
      "description": "Validate docs and let the agent fix broken links",
      "steps": [
        { "id": "links", "kind": "command", "command": "python3 scripts/check_links.py", "description": "Check links" },
        {
          "id": "fix-links",
          "kind": "agent",
          "when_failed": "links",
          "prompt": "Fix the broken documentation links found by the check.",
          "verify": "python3 scripts/check_links.py"
        },
        { "id": "notify", "kind": "note", "description": "Done", "command": "Docs verified" }
      ]
    }
  ]
}
```

Step kinds: `command` (runs `command` via `sh -c`), `agent` (runs a durable agent session with
`prompt`, optional `verify` command), `scan` (refreshes project understanding), `note`. Gating:
`needs: [ids]` requires dependencies to pass; `when_failed: id` runs only if that step failed;
`optional: true` ignores failure for overall success. A failed step that is repaired by a passing
`when_failed` step counts as resolved. Unknown IDs, duplicate IDs, missing commands/prompts, empty
plays, and malformed JSON fail with clear errors.

### Hooks

`.harness/hooks.json`:

```json
{
  "hooks": [
    { "event": "post_edit", "command": "cargo fmt --all", "enabled": true, "timeout_secs": 30 },
    { "event": "pre_tool", "command": "./scripts/guard.sh", "enabled": true, "timeout_secs": 10 }
  ]
}
```

Events: `session_start`, `session_end`, `pre_tool`, `post_tool`, `post_edit`, `pre_build`,
`post_build`. Each command runs through `sh -c` in the workspace root with event JSON on stdin and
`HARNESS_EVENT` / `HARNESS_WORKSPACE` environment variables. A failing `pre_tool` hook blocks the
tool; a failing `pre_build` hook blocks a command step; other failures are surfaced/logged.

**Trust:** hooks are skipped for untrusted workspaces, even if a cloned repo ships `.harness/hooks.json`.
Run `uh trust` to trust the current workspace (stored per-user in `~/.ultimate-harness/trust.json`,
overridable with `HARNESS_HOME`), and `uh trust --revoke` to revoke. `uh hooks test <event>` runs
explicitly for debugging and warns when the workspace is untrusted.

### MCP for other harnesses

`uh mcp` speaks newline-delimited JSON-RPC 2.0 MCP over stdio. `initialize`, `notifications/initialized`,
`ping`, `tools/list`, and `tools/call` are implemented. stdout is reserved for protocol messages.

```bash
uh mcp --print-config
```

```json
{
  "mcpServers": {
    "ultimate-harness": {
      "command": "uh",
      "args": ["mcp", "--workspace", "."]
    }
  }
}
```

Default tools (read-only): `project_map`, `list_files`, `read_file`, `search_files`, `git_status`,
`git_diff`, `recall`, `load_skill`. The default context is side-effect-free: in particular,
`project_map` returns the map without saving `.harness/UNDERSTANDING.md` or state.

- `--allow-write` adds `write_file`, `edit_file`, `remember`.
- `--allow-exec` adds `run_command`, `run_build`, `run_test`, `run_lint`.

`--allow-write` or `--allow-exec` switches the MCP context to writable so `project_map` saves reports
again. MCP tool calls do not prompt interactively; enable write/exec flags deliberately.

### Update

- **Project harness files:** `uh init` is idempotent and repairs missing scaffold files without
  overwriting `HARNESS.md`, skills, memory, hooks, plays, or your `AGENTS.md` content. `uh understand`
  refreshes the managed snapshot.
- **Binary:** `uh update` checks GitHub's latest release for `HARNESS_UPDATE_REPO` (default
  `AiGigsme/ultimate-harness`). `--apply` picks the asset matching the current OS/arch, requires a
  SHA-256 match against the release checksum asset (unless `--force`), and atomically replaces the
  running executable. `uh update` currently reports a clear not-published message until a release
  exists for the repository.

## Security model and honest limits

- Workspace containment: tool paths are normalized against the canonical workspace; existing
  symlinks are rejected for reads and any symlink component is rejected for writes. `..` escapes are
  refused. File writes are atomic (sibling temp + rename) and keep a per-session pre-edit backup in
  `.harness/checkpoints/<session>/`.
- Approvals: default mode `ask`. Writes, edits, and `run_command` prompt for approval; the prompt
  shows a preview/command and denial is returned to the model as a tool error. `--yes/-y` sets
  `auto` for the run. `--read-only` denies write/edit tools, shell commands, `run_build`/`run_test`/
  `run_lint` tools, and every play command step, and wins over `--yes`. Read-only `build`/`test`/
  `verify`/`play run` invocations skip auto-init and state refresh, scan in memory if needed, and do
  not persist play reports, so they execute and create nothing in the project; `project_map` also
  saves nothing in read-only mode. Inspection tools, skills, todos, memory search, and in-memory
  scans stay available. When a session actually starts (for example `uh launch --read-only`), the
  harness scaffold may be auto-created on first use and session/audit logs append under `.harness/`.
- Project config trust: while a workspace is **untrusted**, `.harness/config.json` can only tighten
  limits. Its `base_url`, `model`, `auto` approval, and larger `max_steps`/`max_context_chars` are
  ignored (warnings are printed and logged as a `config_warning` event); the local default endpoint
  plus auto-detection are used unless the user supplies `HARNESS_BASE_URL`, `HARNESS_MODEL`, or CLI
  flags. A cloned repository therefore cannot redirect prompts to its own endpoint. After `uh trust`,
  the project's endpoint/model/budgets/approval config apply. `uh status` and `uh doctor` show the
  effective values and any ignored-config warnings.
- Custom play commands: command steps from `.harness/plays.json` (including custom plays that
  override a built-in name) require explicit consent in `ask` mode on an untrusted workspace — the
  prompt shows the play, step, and exact command — are denied in `--read-only`, run under an explicit
  `--yes`, or are pre-approved after `uh trust`. Built-in plays use detected commands and are not
  affected.
- Command guard: destructive patterns such as `rm -rf /`, `rm -rf ~`, `sudo`, `mkfs`, `diskutil
  erase`, raw `dd`, fork bombs, `shutdown`/`reboot`, and writes to `/dev/sd*` are refused before any
  approval prompt. This is a best-effort blocklist, **not** a sandbox.
- **There is no OS-level sandbox.** Approved shell commands, detected build/test commands, and
  project hooks run with your user's permissions via `sh -c`. Build/test commands execute
  project-defined code (for example Cargo build scripts); run `uh` only on projects you trust to be
  built. `run_build`/`run_test`/`run_lint` are allowed without an extra prompt in `ask` mode as
  first-class verification; `--read-only` disables them.
- Hooks run only after explicit `uh trust`, which is stored outside the repository. Trusting enables
  hook commands, project endpoint/model/budget config, custom-play pre-approval, and trusted project
  `auto` approval config; it does not disable approvals in `ask` mode or command-risk blocks.
- Memory rejects credential-looking text using pattern heuristics (`sk-`, `ghp_`, PEM keys, AWS
  secret markers, long high-entropy tokens) — heuristics are not perfect. Never store secrets.
- Session logs, checkpoints, and state can contain project file contents. `.harness/.gitignore`
  ignores them by default; review before sharing a workspace.
- Context compaction drops oldest whole turns when over `max_context_chars` and logs a `compaction`
  event; the full transcript stays in the session log. It is not semantic summarization.
- HTTPS and update checks shell out to `curl`; plain HTTP uses std TCP. No TLS library is linked.
- `uh mcp` defaults to read-only tools with a side-effect-free `project_map`; with `--allow-write`
  and `--allow-exec` the MCP client has the same filesystem/command access as your user, with no
  interactive prompts, and `project_map` saves its report.

## Configuration

`.harness/config.json` (created with defaults; missing fields fall back to defaults):

```json
{
  "version": 1,
  "model": "",
  "base_url": "http://127.0.0.1:11434/v1",
  "max_steps": 16,
  "approval": "ask",
  "max_context_chars": 60000
}
```

`model: ""` means auto-detect from the endpoint (preferring coding-capable installed models and
skipping embeddings). Precedence: CLI flag > environment variable > config file > auto-detect for
model; CLI flag > `HARNESS_BASE_URL` > config for base URL. **Project config is trust-gated:** an
untrusted workspace's `base_url`/`model` are ignored, budgets are capped at defaults, and `auto`
approval is downgraded to `ask`; `uh trust` opts into the project's endpoint/model/budgets/approval.
API keys are environment-only: `HARNESS_API_KEY` or `OPENAI_API_KEY`; they are never stored.

Environment variables: `HARNESS_BASE_URL`, `HARNESS_MODEL`, `HARNESS_API_KEY` / `OPENAI_API_KEY`,
`HARNESS_TIMEOUT_SECS`, `HARNESS_HOME`, `HARNESS_UPDATE_REPO`, `HARNESS_NO_COLOR` / `NO_COLOR`.

## Development

```bash
cargo test                              # unit + end-to-end CLI tests
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo build --release
```

Test layout: unit tests live beside modules (detection, containment, memory, skills, hooks, tools,
play gating, agent loop against a scripted fake OpenAI-compatible server, MCP RPC, update parsing,
config/trust); `tests/cli.rs` drives the real `uh` binary end-to-end for init/understand/build/test/
verify/custom plays, launch auto-init + real tool loop + resume + trace, read-only denial across
tools/plays/build/verify, custom play consent/trust, untrusted config endpoint isolation, MCP stdio
side-effect checks with and without flags, REPL slash commands, memory/skills/hooks/trust/status, and
doctor health checks.

Architecture details and design decisions are in [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md).
The prioritized action-item blueprint and roadmap are in [`AIB.md`](AIB.md).

## Status

Version `0.1.1` — safety hotfix on top of the first complete 0.1.0 build (see [`AIB.md`](AIB.md) P0).
It enforces `--read-only` across plays/build/test/verify, blocks untrusted project config from
redirecting the model endpoint, makes read-only/MCP `project_map` side-effect-free, and requires
consent or trust for custom-play commands in untrusted workspaces. Verified locally on macOS (arm64)
with Rust 1.100.1: 59 unit tests + 12 end-to-end CLI tests (71 total) passing, Clippy clean with
`-D warnings`, `cargo fmt --check` clean, and live checks against Ollama `gpt-oss:20b` including
tool-calling `read_file`, durable session resume, `uh test --fix --yes` repairing a failing Rust test
(edit → verify → re-run, ~8s), and the 0.1.1 read-only smoke. The GitHub release/self-update apply
path is unit-tested for version/asset/checksum logic but has not been exercised against a published
release yet (no release exists for the default repo).

## License

MIT
