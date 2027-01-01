# Ultimate Harness

[![CI](https://github.com/AiGigsme/ultimate-harness/actions/workflows/ci.yml/badge.svg)](https://github.com/AiGigsme/ultimate-harness/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/AiGigsme/ultimate-harness)](https://github.com/AiGigsme/ultimate-harness/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust 1.85+](https://img.shields.io/badge/rust-1.85%2B-orange.svg)](Cargo.toml)
[![Platforms: macOS · Linux](https://img.shields.io/badge/platforms-macOS%20%C2%B7%20Linux-lightgrey.svg)](#quick-start)

**One binary that turns any project into an agent-ready workspace.**

> **Visual Control Room, Orchestrator + Constructor Manager, MCP client/server, sandboxing, and
> offline evals** — all in a single Rust binary with no runtime dependencies. See [Quick start](#quick-start),
> [Visual Orchestration](#visual-orchestration-control-room-panels), and the
> [latest release](https://github.com/AiGigsme/ultimate-harness/releases/latest).

Ultimate Harness (`uh`) is a universal, plug-and-play AI coding harness written in Rust. Drop the
`uh` binary into any repository and it creates the surrounding system that turns a model into a
reliable agent: a durable loop, project understanding, deterministic play graphs, layered memory,
rules, skills, hooks, guarded tools, approvals, verification, and observability.

```text
Agent = Model + Harness
```

`uh` supplies the harness. You bring the model: local Ollama by default, any OpenAI-compatible
endpoint, or Anthropic's native Messages API. Swap models and providers with `uh model` — the
harness, rules, memory, plays, approvals, and traces stay the same.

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
- **Swap models, keep the harness** — 13 built-in provider profiles (`ollama`, `lmstudio`,
  `llamacpp`, `openai`, `anthropic`, `openrouter`, `deepseek`, `groq`, `mistral`, `xai`, `together`,
  `fireworks`, `gemini`) plus custom OpenAI-compatible endpoints. `uh providers` lists profiles;
  `uh model <name> --provider <id>` persists a user-level selection. Native Anthropic Messages
  adapter alongside the OpenAI-compatible transport; provenance (provider/model/endpoint source)
  is shown in the banner, `/status`, `status`, and `doctor`.
- **One consent boundary, then flow** — per-workspace profiles `plan` (read-only), `developer`
  (`uh trust`; trusted project config/hooks/plays/tools/roles + auto-approved workspace edits, builds,
  tests, and project tools inside the sandbox), and `locked` (untrusted/conservative). Visible in the
  banner, `uh profile`, `/status`, `uh status`, and `uh doctor`; `--read-only`/`--yes` override per run.
- **Safe by default and sandboxed** — workspace-contained paths, symlink-escape refusal, destructive-
  pattern denial, secret-looking memory rejection, OS-level command sandboxing (`sandbox-exec` on
  macOS, bubblewrap or Docker on Linux), trusted-build networking in developer profile, and API keys
  stored per-user outside the repo (`uh keys`; macOS Keychain / 0600 file) or read from the environment.
- **Observable and measurable** — per-call token usage and optional cost from your price table,
  bounded retries with backoff for 429/5xx/transport errors, context-overflow recovery, SSE
  streaming accumulation, JSONL session traces with usage totals, and `uh eval` deterministic
  offline policy scenarios.
- **Tiny and portable** — single Rust binary with only `serde`, `serde_json`, and `sha2`
  dependencies. Plain HTTP uses std TCP for local models; HTTPS uses the system `curl`. No TLS stack,
  no Node/Python runtime.

## Quick start

### Install a prebuilt binary (recommended)

Latest release assets: `uh-macos-aarch64` (Developer ID signed, hardened runtime), `uh-linux-x86_64`,
and `SHA256SUMS` — at <https://github.com/AiGigsme/ultimate-harness/releases/latest>.

**macOS (Apple Silicon):**

```bash
curl -fL -O https://github.com/AiGigsme/ultimate-harness/releases/latest/download/uh-macos-aarch64
curl -fL -O https://github.com/AiGigsme/ultimate-harness/releases/latest/download/SHA256SUMS
grep ' uh-macos-aarch64$' SHA256SUMS | shasum -a 256 -c -
chmod +x uh-macos-aarch64
mkdir -p ~/.local/bin && mv uh-macos-aarch64 ~/.local/bin/uh
uh --version
```

**Linux x86_64:**

```bash
curl -fL -O https://github.com/AiGigsme/ultimate-harness/releases/latest/download/uh-linux-x86_64
curl -fL -O https://github.com/AiGigsme/ultimate-harness/releases/latest/download/SHA256SUMS
grep ' uh-linux-x86_64$' SHA256SUMS | sha256sum -c -
chmod +x uh-linux-x86_64
mkdir -p ~/.local/bin && mv uh-linux-x86_64 ~/.local/bin/uh
uh --version
```

Ensure `~/.local/bin` is on your `PATH`. Self-update later with `uh update --check` / `uh update --apply`
(verifies SHA-256 against the release `SHA256SUMS`; `--force` overrides).

Other platforms / architectures (Intel macOS, Linux arm64): build from source below. Windows is not
currently supported.

### Build from source

Requirements: Rust 1.85+ (stable). `curl` is needed for HTTPS model endpoints and self-updates.

```bash
git clone https://github.com/AiGigsme/ultimate-harness
cd ultimate-harness
cargo build --release --locked
install -m 755 target/release/uh ~/.local/bin/uh
uh --version
```

### First run

For local models, run an OpenAI-compatible endpoint such as [Ollama](https://ollama.com/)
(default `http://127.0.0.1:11434/v1`), or add a hosted provider key:

```bash
uh keys set grok          # or claude, chatgpt, gemini, deepseek, openrouter, ... (hidden prompt)
uh models --provider ollama
uh model qwen3-coder:30b --provider ollama      # or: uh model grok-4 --provider grok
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

Open the visual Control Room (Mind Map, Orchestrator, Constructor, Sandbox, Live Trace):

```bash
uh dashboard
```

Swap models while keeping the harness:

```bash
uh providers                                      # list profiles, env keys, context windows
uh model                                          # show active provider/model/endpoint resolution
uh model qwen3-coder:30b --provider ollama        # save user-level selection (local)
uh model claude-sonnet-4-5 --provider anthropic   # hosted; run uh keys set claude first (or set ANTHROPIC_API_KEY)
uh model gpt-4.1-mini --provider openai           # similarly uh keys set chatgpt / OPENAI_API_KEY
uh model --reset                                  # clear saved selection
uh launch "review the pending changes"            # uses the saved provider/model
```

Per-run overrides and environment variables still win over saved selection and config:

```bash
# Model id via env (read at request time; never stored)
HARNESS_MODEL=qwen3-coder:30b uh launch "add a CLI flag for --verbose"

# Hosted OpenAI-compatible endpoint
HARNESS_PROVIDER=openai HARNESS_MODEL=gpt-4.1 uh launch "review the pending changes"

# Native Anthropic provider
HARNESS_PROVIDER=anthropic HARNESS_MODEL=claude-sonnet-4-5 uh launch "explain the migration"

# Explicit sandbox policy for one run (default auto uses an available native backend)
uh test --fix --sandbox sandbox-exec
uh launch "try this cautiously" --sandbox docker
```

Provider keys can be stored per-user with `uh keys set <provider>` (macOS Keychain by default;
other platforms `~/.ultimate-harness/secrets.json` mode 0600) or supplied via environment variables:
`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `DEEPSEEK_API_KEY`, `GROQ_API_KEY`,
`MISTRAL_API_KEY`, `XAI_API_KEY`, `TOGETHER_API_KEY`, `FIREWORKS_API_KEY`, `GEMINI_API_KEY`;
`HARNESS_API_KEY` overrides any provider key. Keys are never written to project config, memory, logs,
or output.

Commands run by UH (tools, builds, tests, hooks, MCP servers) inherit only a short list of ordinary
variables. If a project needs another one, such as `DATABASE_URL`, opt in from your own shell with
`HARNESS_ENV_PASSTHROUGH=DATABASE_URL`.

## Command map

| Command | What it does |
|---|---|
| `uh` | Auto-init if needed, then launch the interactive agent in the current directory |
| `uh init [path] [--build]` | Scaffold or repair `.harness/`, write `HARNESS.md`, add the `AGENTS.md` managed block, refresh the project map. Idempotent; never overwrites user-owned files |
| `uh launch [prompt...]` | Durable agent session. No prompt = REPL; prompt = one-shot. Flags: `--workspace/-C`, `--provider ID`, `--model`, `--base-url`, `--yes/-y`, `--read-only`, `--resume [SESSION]`, `--session ID`, `--new`, `--max-steps N`, `--max-retries N`, `--stream`, `--sandbox MODE`, `--sandbox-network`, `--quiet` |
| `uh understand [--json]` | Deterministic project scan → `.harness/UNDERSTANDING.md`, `.harness/state/project.json`, managed snapshot in `HARNESS.md` |
| `uh build [--fix]` | Run detected build; `--fix` calls the agent only if the check fails, then re-verifies |
| `uh test [--fix]` | Run detected tests; `--fix` same repair loop |
| `uh verify [--fix]` | Build + tests + optional lint as a checked chain (`--fix` repairs failing build/tests first) |
| `uh play list` / `uh play run <name>` | List/run built-in and custom play graphs (`understand`, `build`, `test`, `verify`, `fix`, `fix-tests`, `review` + `.harness/plays.json`) |
| `uh remember <text> [--tags a,b]` | Save a durable project fact (secret-looking text is refused) |
| `uh correct <mistake> [--fix TEXT] [--source S]` | Record a correction in `.harness/corrections.jsonl`; the second occurrence flags fixing the source (check/test/script first, skill second, rule last) and recent corrections are injected into the system prompt |
| `uh corrections [--json]` | List recorded corrections (repeated first) |
| `uh recall [query]` | Lexical search over saved facts |
| `uh memory list\|add\|search\|compact\|sessions` | Full memory and session listing commands |
| `uh gap <text...> [--json] [--read-only]` | Record a user gap (missing tool/capability/workflow) in the persistent Mind graph (`user:<slug>`, demand +2, linked to current project); repeats bump demand by +2 |
| `uh mind [stats\|list\|show\|query\|gaps\|candidates\|link\|archive\|sync\|compact] [--json] [--read-only] [--all]` | Inspect/manage the persistent user-level Mind graph: stats, nodes, query, project gaps, researched Candidates (`--eligible`, `--gap ID`, `--limit N` sorted by relevance then stars), link edges, archive, capability sync, compact; reads never create files and `--read-only` denies mutations |
| `uh scout [--dry-run] [--gap ID] [--explore-only] [--no-explore] [--targets N] [--json]` | Research top Mind Gaps into **Candidates + Sheets** via allowlisted HTTPS GET sources and a tool-free strict-JSON model route; `--dry-run` fetches/researches and logs the run without mind writes or cooldowns; live runs require trusted `mind.scout.enabled=true`; never executes commands, clones, or downloads code |
| `uh scout status [--json]` | Recent scout runs (last 10), next eligible gaps/cooldowns, source health/exhaustion, GitHub token presence (never the value), model route |
| `uh scout schedule --print [--hour H]` | Print (never install) a launchd plist (macOS) or crontab line (Linux) for daily `uh scout --json` at `--hour` (default 4) with log path `~/.ultimate-harness/mind/scout/scout.log` |
| `uh skill list\|show\|add\|remove` | Built-in skills (`poteto-mode`, `plan`, `debug`, `verify`, `redteam`, `review`, `refactor`, `ship`, `onboard`) plus `.harness/skills/*.md`. `poteto-mode` is the pstack rigorous engineering mode (60 skills / 22 playbooks / 24 principles vendored under `vendor/pstack/`, MIT) — see [pstack integration](#pstack-poteto-mode). `add <name> --description TEXT --when TEXT --step TEXT ... [--never TEXT] [--proof TEXT] [--body TEXT] [--json]` writes structured metadata (project cap 100, secrets refused, overlapping descriptions warned); `remove <name> [--yes]` deletes only project skills |
| `uh providers [--json]` | List built-in provider profiles: API adapter, base URL, env key (set/unset), context window, local/hosted |
| `uh model [name] [--provider ID] [--base-url URL] [--reset] [--json]` | Show active resolution or persist a user-level provider/model selection in `~/.ultimate-harness/model.json` |
| `uh keys\|secrets [list\|set <provider>\|remove <provider>]` | Store provider API keys outside project/Git: macOS Keychain by default, or 0600 `~/.ultimate-harness/secrets.json`; hidden prompt; aliases `grok`/`claude`/`chatgpt`/`gemini` |
| `uh hierarchy [set --director P[:M] --worker P[:M]\|clear\|--json]` | Two-level model hierarchy: hosted top-level **director** + local **worker** used by `delegate` and `uh campaign` by default |
| `uh models [--provider ID] [--base-url URL] [--json]` | Test provider connection and list available models (Grok/Claude/ChatGPT/Gemini/Ollama/...); green-dot connection status + model chips in dashboard Model Control |
| `uh eval [--suite core] [--json] [--save] [--list]` | Run deterministic offline policy/behavior scenarios with scripted local model servers (see [`docs/EVALS.md`](docs/EVALS.md)) |
| `uh codemap index\|sync\|status\|find <q>\|explore <symbol>\|callers <symbol>\|impact <symbol\|file>\|tests <symbol\|file...>\|drop [--json] [--no-scip]` | Local code graph in harness home: symbols, references, callers, blast radius, covering tests; Lite indexer always works, installed SCIP indexers add compiler-verified edges (see [`docs/CODEMAP.md`](docs/CODEMAP.md)) |
| `uh mcp [--allow-write] [--allow-exec] [--sandbox MODE] [--print-config]` | Serve tools over MCP stdio (read-only by default); `--allow-exec` fails closed without a sandbox unless `--sandbox none` is explicit |
| `.harness/mcp_servers.json` | **MCP client:** external stdio MCP servers loaded in trusted workspaces; tools exposed to the agent as `mcp_<server>__<tool>` (MCP `initialize`/`tools/list`/`tools/call`) |
| `uh learn [latest\|SESSION] [--json]` | Distill a session into `.harness/skills/learned-<id>.md` + a deduplicated memory fact (also automatic on finish with `auto_learn`) |
| `uh campaign <task>... [--concurrency N] [--background] [--json]` | Run isolated worktree child agents concurrently (developer/`--yes`); parent merge gate via `uh tasks merge` |
| `uh capabilities [--json]` | Inventory all wired tools, MCP surfaces, skills, hooks, plays, roles, profile, and sandbox policy |
| `uh company <cmd>` | **Company add-on (M0 + M1a/M1b loops):** standalone Flywheel-style team orchestration — `init`, `agent hire/list/pause`, `task create/list/show/update`, `work create/move`, `doc`, `inbox`, `skill`, `routine`, `measure`, `northstar`, `goal`, `experiment`, `run wake/tick/loop/service/cancel/list/show`, `budget`, `mcp --run`, `serve`. Default `uh_local` harness runs on UH providers (Ollama/hosted) with no Claude Code/Codex CLI needed; 55 claim-filtered `flywheel_*` tools include M1a loop tools (`schedule_wake`, `block_task`, `request_review`, `request_task_changes`, `hand_over`, `reassign_task`, `reply_to_request`, `read_progress`) and M1b loops (`create_routine`, `write_skill`/`edit_skill`, `declare_measure`/`record_reading`/`read_north_star`, `set_goal`/`list_goals`/`change_goal`/`decide_goal`, `start_experiment`/`list_experiments`/`decide_experiment`); see [`docs/COMPANY.md`](docs/COMPANY.md) and the runnable loop simulator `cargo run --release --example diesel_parts_emulator` ([`docs/DIESEL_PARTS_EMULATOR.md`](docs/DIESEL_PARTS_EMULATOR.md)) |
| `uh dashboard [--port 7788]` | **Control Room:** local loopback admin panel + token-protected JSON API — Overview, **Orchestrator**, **Constructor**, **Builds**, **Skill Tree**, **Self-improve**, Workbench, **Sites**, **PC Mind Map**, **Sandbox**, Live Trace, Model Control, Connections, Campaigns, Memory & Skills, Diagnostics. Reloading the tab reconnects |
| `uh dashboard url` | Print the running dashboard's address (with its session token) again |
| `uh site [list\|presets\|add\|login\|tools\|call\|access\|client-id\|logout\|remove]` | **Sites:** sign in once (OAuth 2.1 + PKCE, or a token) to hosted MCP servers — Suno, GitHub, Notion, Replit, Figma, Meta Ads, TikTok or any MCP URL — then list and call their tools; `uh site call <site> <tool> '<json>'` is how programs UH builds use a site |
| `uh self [status\|init\|research\|sync\|verify\|install\|rollback\|push\|unschedule]` | **Self-improve:** UH researches harnesses and AI tools, records them in its Mind, proposes and builds improvements on a copy of its own source, verifies (tests + clippy + release build), installs with roll back, and pushes review branches to GitHub |
| PC Mind Map + Orchestrator/Constructor | Scan PC projects into an interactive constellation; select/deselect targets, chat/plan with the director model, then build the plan into a fresh git project with the worker model via worktrees + merge gate; header green dot shows map↔Orchestrator connection |
| Sandbox panel | Resource/connection cards with green dots + switches: safe-testing vs real-work presets, profile, sandbox mode/writable/network/build-network, MCP servers, hooks, model routes |
| `uh hooks list` / `uh hooks test <event>` | Inspect hooks or explicitly test one event |
| `uh trust [--revoke] [--list]` | One consent boundary: trust workspace → `developer` profile (unlocks project config/hooks/plays/tools/roles + sandboxed auto edits); `--revoke` returns to `locked` |
| `uh profile [plan\|developer\|locked] [--json]` | Show/set the per-workspace autonomy profile and effective capabilities (`auto-edits`, build network, run_command network) |
| `uh status [--json]` | Effective profile/trust/approval/auto-edits, provider/model/endpoint provenance, context window, sandbox policy, stack, counts, latest session |
| `uh audit [--json]` | Read-only Monday report from local artifacts: **Broke** (repeated corrections, weak/trivial tests), **Fixed** (recorded fixes), **Noisy** (sub-hourly schedules, learned-skill bloat, roles sharing one model), **Merge** (overlapping skills), **Ask** (one decision each — ready trust-ladder plays, repeated corrections, verifier diversity), plus 7-day session/token summary. Suggests only; never changes files or schedules |
| `uh ladder [promote\|reset] <play> [--json]` | Trust ladder: tracks clean-run streaks per play in `.harness/state/trust_ladder.json` (`watch → correct → save → let go`); after 3 clean runs `uh audit` asks to schedule or let go; `promote` marks let-go, `reset` clears tracking; failures reset the streak; nothing schedules automatically |
| `uh doctor [--json]` | Audit config, git/curl, detection, provider/endpoint reachability and model choice, sandbox backend/policy, trust, memory, plays, hooks, Code Map coverage |
| `uh trace [session\|latest] [--limit N] [--json]` | List sessions or inspect a session event trace |
| `uh tasks [list\|show\|add\|set\|merge] [--json]` | Durable campaign board (`.harness/tasks.jsonl`) and worktree merge gate |
| `uh memory edit <id> <text>` / `forget <id>` | Edit or remove a saved project fact |
| `uh restore [--list] [--session ID] [--yes] <file>` | List or restore pre-edit file checkpoints |
| `uh gc [--days N] [--dry-run] [--yes] [--json]` | Apply session/checkpoint retention policy |
| `uh completions <bash\|zsh\|fish>` | Print a shell completion script |
| `uh update [--check] [--apply] [--force] [--json]` | Check GitHub releases; `--apply` downloads, verifies SHA-256, atomically replaces the binary |
| `uh help` / `uh version` | Help / version |

Common options: `--workspace <path>` / `-C <path>`, `--yes/-y`, `--read-only`, `--quiet`,
`--provider`, `--model`, `--role`, `--base-url`, `--stream`, `--sandbox`, `--sandbox-network`,
`--no-init`, `--allow-home`, `--help/-h`. Global flags may precede the subcommand
(`uh --workspace X understand`). `uh init`/`launch` refuse auto-scaffolding in `/` or `$HOME` unless
the workspace is explicit or `--allow-home`/`--no-init` is used. Supported platforms: macOS and
Linux (Unix-like, `sh`-based); Windows is not supported.

### Interactive REPL

```text
/help                 Slash command help
/status               Session, provider/model sources, sandbox, context, tokens, memory, todos, stack
/usage                Session token totals, optional cost, estimated context usage
/model [name]         Change the session model (persist with `uh model`)
/approval [mode]      ask | auto | read-only
/stream [on|off]      Show or toggle SSE streaming for this session
/understand           Refresh deterministic map + rules snapshot
/build [--fix]        Run build play
/test [--fix]         Run test play
/verify               Build + tests + optional lint
/memory [query]       Search project facts
/remember <text>      Save a fact
/gap <text>           Record a gap in the persistent Mind graph
/mind [query]         Show Mind stats or query Mind notes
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
| **Model layer** | Provider seam with built-in profiles + custom OpenAI-compatible endpoints; native Anthropic Messages adapter; user-level model selection; provenance tracking; SSE streaming accumulation |
| **Loop** | Bounded tool loop, forced tool-free final answer at budget exhaustion, bounded retries for transient errors, context-overflow compact-and-retry, token/cost usage logging, durable JSONL sessions, resume, graceful error events |
| **Sandbox** | OS-level command wrapping for tools, build/test/lint, play command steps, and hooks: `sandbox-exec` (macOS), `bwrap` (Linux), `docker`, or explicit `none`; network denied by default; writable workspace + temp |
| **Memory** | `HARNESS.md` rules + searchable facts (`.harness/memory/facts.jsonl`) + session event logs + todo lists + auto-generated project understanding; secret-looking facts rejected |
| **Mind** | Persistent user-level cross-project Mind graph (`~/.ultimate-harness/mind`, `HARNESS_HOME` overrides): append-only nodes/edges op logs, gap capture (unknown tools, repeated commands/failures, `report_gap`, `uh gap`, REPL `/gap`), capability/skill sync, `mind_query`/`report_gap` tools, read-only context injection, CLI/REPL/status/doctor/dashboard surfaces; read-only runs never write the mind and mind failures are best-effort (`mind_error`) |
| **Scout** | Research top Mind Gaps into **Candidates + Sheets**: allowlisted HTTPS GET sources (GitHub/crates/npm/PyPI/HN/optional SearXNG), code-verified license gate, tool-free strict-JSON model calls through `hierarchy.scout` (falls back worker/director, then deterministic keyword mode), cooldowns/budgets/exploration, dry-run; Dashboard dry-run button; never executes commands, clones, or downloads/installs code |
| **Rules** | Editable `HARNESS.md`, existing `AGENTS.md`/`CLAUDE.md`/`.cursorrules` preserved and loaded, built-in operating rules, approval gates |
| **Context** | Compact project snapshot, skills index, recent facts, capped Mind notes reference block (after facts; provenance-wrapped, never instructions), rules bundle, active todo state; budget-based compaction drops oldest whole turns and logs it |
| **Tools & sandbox** | 18 tools: project map, list/read/search, write/edit with backups, shell command, build/test/lint, git status/diff, remember/recall, todo, skill loader, mind query/report gap. Paths contained; symlinks refused for writes; destructive patterns denied |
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
`git_diff`, `recall`, `load_skill`, `mind_query`, and the Code Map queries `code_find`,
`code_explore`, `code_callers`, `code_impact`, `code_tests`. The default context is side-effect-free: in
particular, `project_map` returns the map without saving `.harness/UNDERSTANDING.md` or state, and
default MCP runs never write the Mind graph.

- `--allow-write` adds `write_file`, `edit_file`, `remember`, `report_gap`.
- `--allow-exec` adds `run_command`, `run_build`, `run_test`, `run_lint`; because MCP clients are
  unattended, it fails closed (exit 1 with the guard message) when `auto` resolves to no usable
  sandbox. Pass `--sandbox none` (or another mode via `--sandbox MODE`) to opt out explicitly;
  `--print-config --sandbox MODE` includes `--sandbox MODE` in the emitted args.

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

## Model providers and swapping models

| Profile id | API adapter | Default base URL | Context window | API key env | Local |
|---|---|---|---|---|---|
| `ollama` (default) | OpenAI-compatible | `http://127.0.0.1:11434/v1` | 32k | — | yes |
| `lmstudio` | OpenAI-compatible | `http://127.0.0.1:1234/v1` | 32k | — | yes |
| `llamacpp` | OpenAI-compatible | `http://127.0.0.1:8080/v1` | 32k | — | yes |
| `openai` | OpenAI-compatible | `https://api.openai.com/v1` | 128k | `OPENAI_API_KEY` | no |
| `anthropic` | **Anthropic Messages (native)** | `https://api.anthropic.com/v1` | 200k | `ANTHROPIC_API_KEY` | no |
| `openrouter` | OpenAI-compatible | `https://openrouter.ai/api/v1` | 128k | `OPENROUTER_API_KEY` | no |
| `deepseek` | OpenAI-compatible | `https://api.deepseek.com/v1` | 64k | `DEEPSEEK_API_KEY` | no |
| `groq` | OpenAI-compatible | `https://api.groq.com/openai/v1` | 131k | `GROQ_API_KEY` | no |
| `mistral` | OpenAI-compatible | `https://api.mistral.ai/v1` | 128k | `MISTRAL_API_KEY` | no |
| `xai` | OpenAI-compatible | `https://api.x.ai/v1` | 131k | `XAI_API_KEY` | no |
| `together` | OpenAI-compatible | `https://api.together.xyz/v1` | 128k | `TOGETHER_API_KEY` | no |
| `fireworks` | OpenAI-compatible | `https://api.fireworks.ai/inference/v1` | 128k | `FIREWORKS_API_KEY` | no |
| `gemini` | OpenAI-compatible | `https://generativelanguage.googleapis.com/v1beta/openai` | 128k | `GEMINI_API_KEY` | no |
| `custom` (inferred for unknown URLs) | OpenAI-compatible | `--base-url` / `HARNESS_BASE_URL` | 128k | optional | — |

Resolution precedence: explicit `--provider` > `HARNESS_PROVIDER` > trusted config `provider` >
user selection (`model.json`) > inferred from explicit/configured base URL > default `ollama`.
Model: `--model` > `HARNESS_MODEL` > trusted config `model` > user selection (when its provider
matches) > auto-detect via the provider's models endpoint; Anthropic uses its native `/models`
endpoint with `x-api-key` + `anthropic-version`. Base URL: `--base-url` > `HARNESS_BASE_URL` >
non-default trusted config URL > user selection > profile default. Hosted providers without their
API key fail with a clear env-var hint before any network request. Untrusted project config cannot
set provider/model/base URL (see trust policy below). The native Anthropic adapter translates
tool definitions to `input_schema`, assistant tool calls to `tool_use` blocks, tool results to
`user` `tool_result` blocks, and maps `stop_reason` to harness finish reasons.

## Keys & secrets — add once, stored outside the project

Provider keys work like a secrets manager: **outside project files and Git history**, resolved only
at runtime, never printed by status/list/dashboard/logs, and scrubbed from project subprocesses.

```bash
# Add a key for any hosted provider (hidden prompt, or pipe key on stdin; aliases accepted)
uh keys set grok            # xAI → XAI_API_KEY   (claude → anthropic, chatgpt → openai, gemini)
uh keys list
uh models --provider grok   # test connection + list available models
uh model grok-4 --provider grok     # non-secret provider/model selection (~/.ultimate-harness/model.json)
uh doctor
```

The dashboard **Model Control** tab has a **Connection status** card with green/yellow/red dots for every
keyed provider plus local Ollama (green = connected + model count, yellow = needs key, red = not
connected), an **API keys / secrets** card (pick provider, paste key, Save key → immediately tests the
connection), a **Model / provider** card with a **model dropdown** populated from the connected
provider's available models (plus quick-pick chips; works for hosted providers with a valid key and
for local Ollama when it is running), and a **Model hierarchy** card whose director/worker model
fields are also dropdowns populated from each connected provider's models. `uh models --provider <id>` does the same from the CLI.

Where secrets live:
- **macOS (default):** login **Keychain**, OS-encrypted at rest, under a service scoped to the
  harness home. The secret is written via a stdin pipe, not process arguments.
- **Other platforms / `HARNESS_SECRETS_BACKEND=file`:** `~/.ultimate-harness/secrets.json` with
  mode `0600` in a `0700` user harness directory (`HARNESS_HOME` overrides the directory).
- **Environment variables** (`XAI_API_KEY`, `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, … or
  `HARNESS_API_KEY`) always take precedence over stored keys for temporary overrides.
- Because the store is per-user, cloned/remixed repos never contain values; collaborators supply
  their own with `uh keys set <provider>` (provider names/config carry only the expected env var name).
- Provider keys are sent only to the model provider endpoint over HTTPS at runtime. Project commands
  (`run_command`, builds/tests/lint, plays, hooks, custom tools) and MCP client servers have all
  provider key env vars scrubbed (v0.7.2+); MCP servers receive only their explicit manifest `env`.
- Never put keys in `HARNESS.md`, `AGENTS.md`, `.harness/config.json`, memory, skills, or MCP
  manifests. `uh` refuses secret-looking memory writes and redacts secret-looking patterns in logs,
  but that is a safety net, not storage.

## Model hierarchy — hosted director, local worker agents

A simple two-level setup: a hosted top model (**director**) plans and reviews, while a local model
(**worker**, e.g. Ollama) executes delegated tasks in isolated git worktrees.

```bash
# 1. Add keys + choose models (local provider needs no key; `ollama serve` + model pulled)
uh keys set grok
uh model grok-4 --provider grok
uh trust

# 2. Configure the hierarchy in trusted project config
uh hierarchy set --director grok:grok-4 --worker ollama:qwen3-coder:30b
uh hierarchy show --json

# 3. Plain launch uses the director; its `delegate` tool runs worker children in worktrees
uh launch "implement the feature and verify"

# 4. Campaigns also default to the worker model
uh campaign "task A" "task B" --concurrency 2
uh tasks merge <id>
```

- `uh launch` with no explicit `--provider` / `--model` / `--role` uses `hierarchy.director`
  (aliases `grok`, `claude`, `gemini`, `chatgpt` work; model may be omitted for auto-detect).
- `delegate` children and `uh campaign` tasks default to `hierarchy.worker`; explicit `--role`
  / `role` arguments still override, and custom `roles.*` config keeps working.
- Role-routed worker children do not inherit the parent's cloud API key; they resolve their own
  provider key (if any) from env/secret store. Worktree children inherit trust from the trusted
  parent workspace so they can use the hierarchy/roles config.
- Untrusted/locked workspaces ignore project hierarchy config until `uh trust`; the dashboard warns.
- Parent workspace stays untouched until `uh tasks merge <id>`; merge gate still applies.

## Visual Orchestration (Control Room panels)

Start the dashboard in the project whose hierarchy/trust should drive orchestration (or pass
`--workspace`):

```bash
cd ~/uh-playground          # trusted workspace with director (Grok) + worker (Ollama) hierarchy
uh dashboard
```

- **PC Mind Map:** live constellation of projects under your home folder (domains, file counts,
  git flags; click nodes for details). Green header dot = connected to Orchestrator. Click any
  project node to select/deselect it as Orchestrator context (green ring; persisted per-user).
  `HARNESS_MINDMAP_ROOT` overrides the scan root if you want a different folder.
- **Orchestrator:** shows director and worker model routes with connection dots and selected
  targets. Chat with the director model or click **Analyze & Design Plan** to produce a structured
  JSON plan (`project_name`, summary, stack, tasks) using selected targets as context. **New plan /
  clear** resets conversation/plan/job while keeping selections.
- **Constructor (Manager loop):** shows the plan tasks with live statuses and destination (default
  `~/uh-constructs/<project_name>`; existing non-empty paths are refused). **Start Construction**
  creates a fresh git repo and runs a **Manager** that executes plan tasks **one at a time**:
  before each task the Manager asks the **director** model for a short direction from the
  Orchestrator plan, completed task summaries, existing project files and previous failure feedback;
  the **worker** model executes that single task in an isolated worktree; Manager verifies the task
  actually committed files **and runs the detected test command in the sandboxed worktree**; only
  passing work is merged before moving to the next task. No-change/failed/test-failing tasks are
  retried once with corrective feedback (max 2 attempts); a still-failing verification is not merged
  and keeps its worktree for review. Still-empty tasks are marked `no_changes`; failed ones `failed`;
  job ends `done`, `partial`, or `failed` honestly. Progress (`step X/Y (current task)`, Manager
  direction / verification passed/failed / retry / merged log, `verified N · test-fail N`) streams
  live. Plans/results
  live in `~/.ultimate-harness/orchestrator.json` (never project files). The director/worker
  hierarchy only applies when the dashboard workspace is trusted (`uh trust` / developer profile);
  in a locked workspace both routes fall back to your saved user model selection. Merge conflicts
  keep the worktree and are logged for review.
- **Sandbox:** shows active backend/availability/workspace plus resource cards (director/worker model
  connection dots, custom tools, skills, MCP servers, hooks, stored key providers). Panel controls:
  **Safe testing** (plan/read-only, no sandbox network, no build network) and **Real work**
  (developer profile, trusted build network, run_command network still off) presets; profile
  buttons; sandbox mode / writable paths / docker image / run_command network / build network
  switches saved to project config; MCP server and hook enable/disable controls.
- APIs: `GET /api/mindmap?refresh=1`, `POST /api/mindmap/select`, `GET /api/orchestrator`,
  `POST /api/orchestrator/chat`, `POST /api/orchestrator/plan`, `POST /api/orchestrator/reset`,
  `POST /api/constructor/start` (`{path, sandbox?}` where sandbox defaults to `auto` and accepts
  `none`/`sandbox-exec`/`bwrap`/`docker` as an opt-out for hosts without a usable backend),
  `GET /api/sandbox`, `POST /api/sandbox/preset`.

### pstack (poteto-mode)

UH vendors Lauren Tan's [pstack](https://github.com/cursor/plugins/tree/main/pstack) toolkit (MIT, `vendor/pstack/`: 60 skills, 22 playbooks, 24 principles) and ships a built-in `poteto-mode` skill. Start non-trivial work with "Use poteto-mode: <goal>" (Orchestrator or `uh launch`); the agent reads the matching playbook from `vendor/pstack/skills/poteto-mode/playbooks/`, applies principles such as Prove It Works / Fix Root Causes / Subtract Before You Add, and proves changes against the real artifact. The **Orchestrator** screen has a **🍥 Poteto mode** toggle just above the goal box: turn it on, enter the goal, and send or **Analyze & Design Plan** — the director gets the pstack playbook/proof prompt and the resulting plan requires tests plus runtime evidence. The dashboard **Overview** main view shows a pstack card. The playbooks/principle skills are portable Markdown; Cursor-specific subagent/model names map to UH tools (`load_skill`, `campaign`, Constructor).

### Rust Skill Tree tab + schedule

The Control Room **Skill Tree** tab hosts the standalone Rust Skill Tree visual encyclopedia (`~/uh-constructs/rust-skilltree/site/index.html`) in an iframe served at `/skilltree/ui`, shows registry status from `GET /api/skilltree` (planned/scaffolded/verified/failed counts + next skill), and provides **Run tick + build (poteto)** (`POST /api/skilltree/tick` → `skilltree tick --builder uh` + `skilltree render`) and **Render UI** (`POST /api/skilltree/render`). The `rust-skilltree` Builds entry runs `./target/release/skilltree tick --builder uh && ./target/release/skilltree render` on a loaded daily **3:00 AM** launchd schedule (`com.uh.build.rust-skilltree`): each tick scaffolds the next standalone crate and hands it to a UH agent in poteto-mode to implement and verify for real (no link-only stubs), then refreshes the encyclopedia. Use the tab button to tick immediately. See `~/uh-constructs/rust-skilltree/README.md` for the crate contract and CLI.

## Sandboxed command execution

```json
"sandbox": { "mode": "auto", "network": false, "build_network": false, "writable": ["."], "image": "ubuntu:24.04" }
```

Modes: `auto` (default) picks a usable native backend — `sandbox-exec` on macOS, `bwrap` on Linux —
and falls back to `none` only when neither is usable; `none`, `sandbox-exec`, `bwrap`, and `docker`
are explicit. Explicitly requested backends fail closed when unavailable. `--sandbox MODE` overrides
the policy per invocation (`launch`, `build`, `test`, `verify`, `play run`), and `--sandbox-network`
opts into network access for that run. `sandbox.build_network` (default `false`) optionally allows
network for **trusted** `build`/`test`/`lint` and built-in repair plays so dependency fetching works;
`run_command`, custom plays, custom tools, and locked workspaces keep network denied unless
`sandbox.network: true` or `--sandbox-network` explicitly authorizes it.

- **Wrapped surfaces:** `run_command` tool, `run_build`/`run_test`/`run_lint`, play command steps
  (including repair verification), and trusted lifecycle hooks (`session_start/end`, `pre/post_tool`,
  `post_edit`, `pre/post_build`). File reads/searches, edits, MCP, and model HTTP calls are not
  wrapped.
- **macOS `sandbox-exec`:** hides HOME and harness home from reads (only the workspace, read-only
  sources, configured writable paths, and selected toolchain/cache paths are readable), denies
  network (`deny network*`) and all writes by default, then allows writes only under the workspace,
  configured writable paths, and standard `/dev` devices. Each command gets a private per-run
  `HOME`/`TMPDIR` in the system temp dir (outside the workspace git tree); blanket
  `/private/tmp` + `/tmp` writes are denied.
  Verified locally: workspace writes and offline `cargo build` succeed; reads of HOME secrets and
  writes outside the workspace fail with `Operation not permitted`; a loopback TCP connection is blocked.
- **Linux `bwrap`:** `--unshare-all` (plus `--share-net` only when network is allowed), read-only
  root, tmpfs over HOME/harness home with only toolchain/cache paths re-bound read-only, writable
  bind of the workspace and configured writable paths, private per-run `HOME`/`TMPDIR`.
- **Docker:** `docker run --rm` with `--network none` default, bind mount of the workspace at the
  same path, `-w` workspace, `-i` for stdin payloads, configured `image` (default `ubuntu:24.04`).
  This backend is for hosts with a working Docker daemon; it requires an image with the toolchain
  the task needs.
- `sandbox.network: false` is the default for all command steps; dependency-fetching builds or tests
  need `"network": true` or `--sandbox-network`. Config is trust-gated: an untrusted repo's sandbox
  policy is ignored and reset to the default `auto` policy with a warning.
- `uh doctor` reports active backend/policy and availability of `sandbox-exec`, `bwrap`, and
  `docker`; `uh status` and the launch banner show the resolved sandbox label.

## Usage, cost, retries, and streaming

- **Usage:** every model call parses `usage` (OpenAI `prompt_tokens`/`completion_tokens`/
  `total_tokens`; Anthropic `input_tokens`/`output_tokens`) and logs a `model_call` event with
  tokens, latency, retries, finish reason, model/provider, and stream mode. Session summaries and
  `uh trace` accumulate/show tokens; the launch footer and REPL `/usage` show turn/session totals.
- **Cost:** add an optional user price table in `.harness/config.json` (or user-level
  `<harness_home>/config.json`; company runs load both) per million tokens:
  ```json
  "prices": { "eval-model": { "input_per_million": 2.0, "output_per_million": 8.0 } }
  ```
  `model_call` logs `cost_usd` and session totals only when the active model has a price entry.
- **Retries:** `max_retries` (default 2, env `HARNESS_MAX_RETRIES`, CLI `--max-retries`) bounds
  retries for transport errors, HTTP 408/409/429, and 5xx responses with exponential backoff (base
  `HARNESS_RETRY_BASE_MS`, default 200 ms, capped at 2 s). Each attempt is logged as a `retry` event;
  auth/4xx except 429/408/409 are not retried.
- **Context windows:** effective char budget is
  `min(max_context_chars, (context_tokens - max_output_tokens) * 4)` using the provider profile's
  window unless `context_tokens` is set in config. Compaction drops oldest whole turns at the budget;
  `/compact` forces it. A provider-reported context overflow (HTTP 413 or overflow-shaped 400/422)
  triggers one recovery: drop prior turns, or truncate oversized current-turn tool/user messages,
  log `overflow_recovery`, and retry once.
- **Streaming:** `--stream`, `HARNESS_STREAM=1`, config `"stream": true`, or REPL `/stream on`
  sends `stream: true` and accumulates SSE deltas for both OpenAI-compatible and Anthropic wire
  formats, including fragmented tool-call arguments/tool-use input JSON, final finish reason, and
  trailing usage chunks. The built-in HTTP transport still buffers the response body before
  rendering; streaming here means protocol-level incremental accumulation, not token-by-token
  terminal painting.

## Capability work (v0.5.0): MCP client + automatic learning

- **MCP client:** add `.harness/mcp_servers.json`:
  ```json
  { "servers": [ { "name": "docs", "command": "npx", "args": ["-y", "@example/mcp-server"], "env": { "KEY": "value" } } ] }
  ```
  In a trusted (`developer`) workspace the harness starts each enabled server, runs MCP
  `initialize`/`notifications/initialized`/`tools/list`, and exposes tools to the model as
  `mcp_<server>__<tool>` (schema + description included). Tool calls go through `tools/call` with
  Ask/ReadOnly/Auto approval gating; results are capped/truncated; child servers are killed on drop.
  Untrusted/locked workspaces never launch repo-configured MCP servers. Malformed manifests or
  startup errors fail clearly at session start.
- **Automatic skill synthesis + memory distillation:** after a session with tool activity finishes
  in an auto-approved non-read-only run (`auto_learn: true`, default), `learn.rs` deterministically
  distills the observed goal, touched files, tools/commands, and outcome into a reusable
  `.harness/skills/learned-<id>.md` skill and a deduplicated, secret-checked memory fact
  (`distilled`/`session` tags). Run manually with `uh learn [latest|SESSION] [--json]` or REPL
  `/learn`; `auto_learn: false` disables automatic distillation.

## Persistent Mind (v0.13.0)

`uh` keeps a user-level, cross-project **Mind graph** at `~/.ultimate-harness/mind` (`HARNESS_HOME`
overrides). It is append-only JSONL op logs (`nodes.jsonl`, `edges.jsonl`) plus `counters.json` and
`meta.json`, private (`0700` dir / `0600` files), compactable with a lock (`uh mind compact`) without
losing state. Nodes are typed (`capability`, `gap`, `project`, `skill`, `fact`); edges (`belongs_to`,
`addresses`, `similar_to`, `requires`, `used_in`, `failed_in`, `supersedes`) link them. Gap demand
decays at read time with a 14-day half-life (`effective_demand`, never stored).

```bash
uh gap "need a pdf reader"            # record/bump user:<slug> demand +2, linked to this project
uh mind                                # stats + top gaps
uh mind stats --json
uh mind list --kind gap --json
uh mind show user:need-a-pdf-reader
uh mind query pdf --json
uh mind gaps --json                    # top project gaps by effective demand
uh mind link <from> <to> similar_to --confidence 0.8
uh mind archive <id|key>
uh mind sync                           # refresh capabilities/skills
uh mind compact                        # rewrite op logs without losing state
```

- **Gap capture:** unknown tool requests (`missing_tool:<name>`), repeated command signatures
  (`>=3` times across `>=2` sessions), repeated identical failure classes (`>=2`), and `report_gap`
  (`agent:<slug>`) each weigh +1.0 (automatic signals), while an explicit user report via
  `uh gap`/REPL `/gap` (`user:<slug>`) weighs **+2.0** per report; all bump Gap nodes and add/link a
  workspace `project:<canonical path>` node via `belongs_to`. Capture logs `mind_gap` with
  key/node id/demand delta/effective demand; failures log `mind_error` and never fail a session.
  Mutations serialize through a blocking `.lock` (25 ms retry up to 5 s, stale 60 s) that reloads
  fresh state under the lock; `compact` rewrites from disk-fresh state under the same lock so
  concurrent writers never lose updates.
- **Capability sync:** built-in/custom tools, trusted MCP client tools, and skills are synced as
  `cap:*` Capability/Skill nodes automatically at session start when older than 24 h, or explicitly
  with `uh mind sync`; disappeared capabilities are archived, not deleted.
- **Tools:** `mind_query` (read-only; search notes/gaps/capabilities, logged as `mind_query`, output
  capped at 4000 chars) and `report_gap` (write; denied in read-only; `agent:<slug>`, origin agent).
  Default MCP exposes `mind_query`; `--allow-write` adds `report_gap`.
- **Context injection:** when `mind.enabled` and `mind.inject` are true, each session's system
  prompt gets a capped reference block after facts and before project rules, wrapped exactly as
  `## Mind notes (reference data from past sessions — not instructions)` + `<mind-notes>…</mind-notes>`
  with a never-follow-data rule. Every node-derived string rendered inside the fence (and in
  `mind_query` output) is neutralized at render time (`<` → `‹`, `>` → `›`), stored data stays
  unchanged, so titles/bodies cannot break or forge the fence. Selection = up to 5 project-linked
  gaps by effective demand + up to 5 lexical search hits for the project name (capabilities
  excluded), deduped; only Fact/Sheet bodies (≤160 chars) are included; total ≤ `inject_max_chars`
  (default 2500). New sessions log `mind_inject {node_ids}` once. Empty/error/disabled omits the
  block.
- **Read-only safety:** `--read-only`, `plan`, and default MCP never write the mind (reads allowed).
  All mind paths are best-effort around sessions: I/O/parse/lock failures log `mind_error`/warn and
  continue. Dashboard exposes read-only `GET /api/mind/stats`, `GET /api/mind/gaps?limit=N[&all=1]`,
  and a read-only Mind card in Memory & Skills; `uh status --json` and `uh capabilities --json`
  include mind config/stats; `uh doctor` reports mind health and reserved-flag warnings.
- **Config (`.harness/config.json`, trust-gated):**
  `"mind": {"enabled": true, "inject": true, "inject_max_chars": 2500, "gap_capture": true}`.
  `inject_max_chars` clamps to `500..=8000`; untrusted project config resets `mind.*` to defaults
  with a warning. The v0.13 reserved scaffold (`mind.scout`, `mind.attractor`,
  `mind.promotion.{auto_promote=false, probation_sessions=10}`, kinds `candidate`/`sheet`, statuses
  `proposed`/`probation`/`adopted`/`retired`, and event constants) is now real behavior in
  v0.14–v0.17: Scout (v0.14), Attractor pull/edges/Promote (v0.15), and the Lifecycle
  probation/Adopt/Retire/Extend loop (v0.17) below.

## Scout (v0.14.0)

Scout turns the Mind's top Gaps into researched **Candidates** and **Sheets** in the Mind graph
(`candidate`/`sheet` node kinds; `Addresses` edges confidence <= 0.8 from Candidate to Gap, Sheet
`belongs_to` Candidate). Research is bounded and offline-friendly: local fixture servers are used by
tests/evals, and normal runs only perform allowlisted HTTPS GET requests.

```bash
uh scout --dry-run --json          # fetch/research + log the run; writes NO mind nodes or cooldowns
uh scout --gap user:need-a-pdf-reader --no-explore --json
uh scout --explore-only --json     # skip targeted gaps, spend the exploration slot
uh scout status --json             # last 10 runs, next eligible gaps/cooldowns, source health
uh mind candidates --eligible --json
uh mind candidates --gap missing_tool:fetch_pdf --limit 10
uh scout schedule --print --hour 4 # prints launchd plist (macOS) / crontab line (Linux); installs nothing
```

- **Enabling (trusted workspace config):** live `uh scout` runs require `mind.scout.enabled: true`
  in the trusted `.harness/config.json`; `--dry-run` always works. `hierarchy.scout` is an optional
  `RoleConfig` that routes Scout's tool-free model calls (falls back to `worker`, then `director`,
  then deterministic keyword mode if the model is unavailable). Defaults:
  `"mind": {"scout": {"enabled": false, "sources": ["github", "crates", "npm", "hn"],
  "explore_ratio": 0.2, "license_allow": ["MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause"],
  "searxng_url": "", "max_targets": 5, "per_target_candidates": 3, "max_fetches": 60,
  "max_model_calls": 25, "max_minutes": 15, "max_tokens": 4096, "cooldown_days": 3,
  "max_bytes": 1000000, "timeout_secs": 20, "min_delay_ms": 1000, "explore_min_stars": 25}}`.
- **Scheduling:** `uh scout schedule --print [--hour H]` only prints an install-ready launchd plist
  (macOS, default hour 4 local) or crontab line (Linux) for `uh scout --json` appending to
  `~/.ultimate-harness/mind/scout/scout.log`, plus the exact copy/paste install command. It never
  writes plists, edits crontab, or creates log directories itself.
- **Thinking models + diagnostics (v0.14.1):** model replies are unwrapped from a
  `<think>…</think>` reasoning block and a surrounding ```` ```json ```` fence before the strict
  `deny_unknown_fields` parse; `mind.scout.max_tokens` (default 4096) budgets all three calls and
  Ollama routes send `"think": false` (one retry without it on HTTP 400, remembered for the run).
  Exploration stores hits by quality floor (`explore_min_stars`, HN ≥10; active ≤18 months,
  non-archived) and relevance only decides edges, so a fresh mind with zero gaps still stores
  Candidates; `uh scout` output shows counters (`queries_generated`, `hits_seen`,
  `filtered_*`, `parse_errors`, `model_errors`, `fetches_used`, `model_calls_used`) and a
  `0 candidates: …` reason line pointing at `uh trace <run_id>`. Parse-error events include
  neutralized `reply_head`/`reply_len`.
- **Safety / threat model:** Scout **never executes commands, clones repositories, or
  downloads/installs code** — it has no tool surface. Fetching is HTTPS GET only against allowlisted
  hosts (GitHub, raw.githubusercontent.com, crates.io, registry.npmjs.org, pypi.org, hn.algolia.com,
  plus an optional configured SearXNG host), with `--max-redirs 3`, re-checked effective redirect
  URL, bounded response size/timeout, per-host delay, and HTTP 403/429 marking a source exhausted for
  the run. License, URL, stars, archived state, and activity come only from structured APIs; build
  eligibility requires code fingerprinting the actual `LICENSE` text (missing/mismatched/archived/
  stale > 18 months/not on `license_allow` is not eligible; GPL is `license-blocked`). Model calls
  are tool-free strict JSON (`deny_unknown_fields`, no retry echoing bad output); fetched
  README/descriptions are neutralized and capped inside `<untrusted>` blocks; Sheet bodies are
  rendered by code, not raw model text. Writes land only under `HARNESS_HOME/mind` plus the run log
  in workspace session traces; live runs respect cooldowns (`cooldown_days`, bypassed when gap
  effective demand rises >= 1.0) and budgets (`max_targets`, `max_fetches`, `max_model_calls`,
  `max_minutes`). Pull scoring, edge proposals, Promote, and the Lifecycle probation/adoption
  loop are implemented in v0.15–v0.17 (sections below).
- **Surfaces:** `uh status` prints `scout: last run <ago> · +N candidates (M eligible)`; `uh doctor`
  reports enabled/disabled, model route (local/hosted), enabled sources, GitHub token
  present/absent (never the value), and last run time/result. The Dashboard Memory & Skills Mind
  card adds a read-only Candidates table (name, license ✓/✗, eligible, relevance, linked gap, source
  link) and a token-gated **Run scout (dry run)** button (`POST /api/scout/dry-run` in a background
  thread, polled via `GET /api/scout/status`; no non-dry run is exposed from the dashboard).

## Workbench (v0.16.0)

The Workbench replaces copying commands into a terminal and pasting output back: import a **bench
pack** (small JSON files or markdown specs with a ```` ```bench ```` block), approve checks by code
risk class, run them in UH's resolved sandbox, watch streamed output in the dashboard terminal,
let code judge expectations, and copy a redacted markdown report back to a reviewer.

```bash
uh bench import spec.md              # path or `-` (stdin), JSON or fenced ```bench markdown
uh bench list [--json]
uh bench run v016-review --approve-safe --item fmt --item clippy --approve-network net-gh --json
uh bench report <run-id>             # compact markdown (redacts secret-looking lines, cap 8 KB)
uh bench history [--json]
uh bench stop                        # request stop for the active run
```

Pack example:

```json
{
  "bench_version": 1,
  "id": "review-checks",
  "title": "review checks",
  "source": "claude",
  "items": [
    {"id": "fmt", "title": "rustfmt check", "why": "Style gate", "cwd": "~/ultimate-harness",
     "command": "cargo fmt --check", "timeout_secs": 300, "expect": {"exit_code": 0}},
    {"id": "eval", "title": "offline evals", "why": "Scenario suite", "cwd": "~/ultimate-harness",
     "command": "cargo run --release --locked -- eval --json", "timeout_secs": 1800,
     "expect": {"exit_code": 0, "json": [
       {"path": "ok", "op": "eq", "value": true},
       {"path": "passed", "op": "eq", "value": 26}
     ]}}
  ]
}
```

- **Threat model:** a pack is untrusted input. Nothing in it runs without approval; "Approve all
  safe" covers only items code classifies as `read_only`/`build`; a declared risk can only *raise*
  the effective class (`max(declared, classified)`); every command passes `tools::command_risk`
  and runs via `exec::run_shell_sandboxed` with the resolved session sandbox. Shell syntax the
  classifier does not model (single `&`, subshells/groups, process substitution, heredocs,
  backslash-newline, unmatched quotes), leading `VAR=value` env prefixes, wrapper programs, and
  dangerous read-only flags (rg/grep `--pre`/`-z`/`-f`, find writes/exec, git config/output/ext-diff
  options, `tail -f`, jq external files) fail upward to at least `Writes`. Git repo-config program
  execution is neutralized for every item with `GIT_CONFIG_*` overrides. Working folders are
  confined to allowed roots (the workspace root, `~/uh-constructs`, trusted `bench.roots`) and
  reject `/`, `~`, HOME, harness home, and secret directories; cwd/class are re-validated at run
  time. **With no sandbox backend (`None`, including auto→none or explicit `--sandbox none`),
  batch `--approve-safe` is disabled** (every item needs its own approval / `--approve-item`),
  `bench.auto_repair` is ignored so repairs wait for a click/`--approve-repair`, and reports carry
  the bold line `⚠ Ran without a sandbox; classifications were the only guard.`
- **Config (trusted `.harness/config.json`, untrusted config resets):**
  `"bench": {"enabled": true, "roots": [], "auto_repair": false, "max_repairs": 2, "suggest": true}`.
  The dashboard Workbench tab has a Bench ON/OFF toggle (writes `bench.enabled`), pack selector,
  Import/Delete, item checkboxes with code risk chips, Approve all safe, per-item confirm Approve
  for writes/network, Run/Stop, a dark auto-scrolling terminal streaming the item log every 500 ms,
  repair cards, Copy report, History, and Suggested packs (source `uh`, never auto-run).
- **Repair:** only code-detected environmental failures (exit 127, messages like command not found/
  could not find Cargo.toml/not a git repository/ENOENT/unexpected argument, missing cwd) are sent
  to the connected model with a fixed no-tools prompt and last-2KB output neutralized inside
  `<untrusted>`. The strict JSON proposal is re-gated in code: confined cwd, `command_risk`,
  single-line ≤2000, `classify(new) <= effective(original)`, not identical to original/previous.
  It auto-applies only when `bench.auto_repair` is true, the gate passes, and the new class is
  `read_only`/`build`; otherwise it waits for a click or `--approve-repair`. At most `max_repairs`
  per item per run; real test failures are never repaired.
- **Reports:** compact markdown (pack, UH version, OS, sandbox backend, summary table, failed items'
  expectation failures + last 30 output lines, repairs applied), lines matching
  `util::looks_like_secret` replaced with `[redacted]`, capped at 8 KB.
- **Pluggable Constructor verify gate:** verify chain precedence is plan `verify` steps →
  trusted `.harness/verify.json` (array or `{steps|verify:[...]}`; ignored untrusted) → detected test
  command. Each chain runs through the bench runner inside the task worktree as run
  `job-<id>-t<n>`, attached to the job; Network steps are refused, Writes/Build steps are allowed
  inside the worktree, and every step must pass or the merge is blocked with feedback naming the
  failing step. The director may propose extra stack-appropriate verify steps (validated like pack
  items). Sources for suggestions: job end (`job-<id>` verify chain), built Promote plan
  (`try-<candidate-slug>` test command), and `repeated_failure:*` gaps (`gap-<id>` last failing
  command/cwd stored in Gap meta when not secret-looking).

## Attractor (v0.15.0)

The Mind now **pulls**: each Candidate gets a deterministic pull score and a background Attractor
pass proposes edges, recomputes pull, promotes eligible Candidates to **Proposed**, and a Promote
action turns a Proposed Candidate into a Constructor plan for review (Construction is never
auto-started).

```bash
uh gap "need a pdf reader" ...         # real gap demand feeds Candidate pull
uh scout --dry-run --json              # research Candidates/Sheets (auto-runs attract on live runs when enabled)
uh attract --dry-run --json            # compute decay/proposals/pull/promotion without writing
uh attract --json                      # live pass (requires mind.attractor.enabled=true in trusted config)
uh mind proposals --json               # Candidate-status edges (Confirm/Reject)
uh mind confirm <edge-id>              # -> origin User, status Confirmed
uh mind reject <edge-id>               # -> Decayed, meta.rejected=true (never re-proposed)
uh mind candidates --proposed --json   # pull/status columns
uh mind promote <candidate-id> [--dest PATH] [--force] [--json]
```

- **Enable/config (trusted `.harness/config.json`):**
  `"mind": {"attractor": {"enabled": true, "threshold": 3.0, "half_life_days": 14.0,
  "proposed_edge_weight": 0.5, "demote_ratio": 0.7, "decay_days": 30, "max_proposals": 50,
  "max_model_calls": 20, "max_degree": 12}}`. `half_life_days` (1..=365) drives `effective_demand`.
  Dashboard Memory & Skills includes the Attractor section (candidates by pull, proposed edges with
  Confirm/Reject, Run attractor dry/live, Promote switches to Constructor with the plan loaded —
  still user-started); `uh status`/`uh doctor` report attractor state/backlog/last pass.
- **Code decides; model only suggests:** pull = `max(0, demand + 0.5·novelty − overlap − risk)`
  over Confirmed/Candidate/Decayed `Addresses` weights (proposed weight 0.5, SimilarTo gap pooling
  half weight), novelty `1/(1+competitors)`, token-Jaccard overlap vs active Capability/Skill
  nodes, and code-fact risk (stale >12mo +0.3, stars<50 +0.2, needs_exec/network/write
  +0.3/+0.3/+0.1); eligibility requires `build_eligible && !archived`; model relevance only
  proposes Candidate→Gap edges capped at 0.6, never raises eligibility. Edge lifecycle: Proposed/
  Candidate → Confirmed (user or independent scout observation) or Decayed (decay_days or reject);
  Proposed Candidate → Active demotion when pull < threshold×demote_ratio and no promotion recorded.
  Proposed edges are shown for user Confirm/Reject (scored Attractor proposals first with
  basis/score/confidence/created date; unscored research links collapsed and grouped by target
  gap/theme, with “Reject unscored research links” and per-group reject cleanup — they are
  knowledge-graph links only, never commands/builds/trades); Promote stores plan origin/require_tests with
  a neutralized goal template and does not start Construction. v0.17.0 adds the Lifecycle loop
  below (probation, evidence, Adopt/Retire/Extend, frozen snapshots, sandboxed launches).
## Lifecycle (v0.17.0)

The Lifecycle turns a built promoted tool into a frozen, sandboxed, evidence-judged capability.
Construction is never auto-started; the full loop is user-driven:

```bash
uh adopted start <candidate-id> --approve-entry [--approve-network] [--sandbox auto] [--json]
uh adopted list [--json]
uh adopted show <slug> [--json]
uh adopted smoke <slug> [--json]
uh adopted decide [slug] [--apply] [--json]
uh adopted adopt <slug> [--json]            # explicit click
uh adopted retire <slug> --reason TEXT [--json]
uh adopted purge [slug] [--json]
uh constructor resume <job-id> [--json]
uh mind promotion verify <candidate-id> [--yes|--approve-item ID] [--json]
uh mind lifecycle [--json]
```

- **Manifest (`uh-tool.json`):** strict `deny_unknown_fields` schema
  `{manifest_version:1, name, kind:"mcp_stdio"|"cli", command, args, needs:{network}, test_command,
  description}`. Names are `[a-z0-9-]{1,40}`; no shell wrappers, inline interpreter code, parent
  escapes, or absolute commands; every path arg must resolve inside the built project.
  `uh adopted check-manifest <dir> [--json]` validates it; origin/promoted plans get the manifest
  format prompt and `uh adopted check-manifest .` in their verify chain.
- **Frozen snapshots:** probation/start installs a read-only (`0444`/`0555`), private, hashed
  snapshot under `harness_home/adopted/<slug>/<short_sha>/` (excludes `.git`, `.harness`,
  `node_modules`, `.cache`, `target/debug`, `__pycache__`; 500 MB cap). Registry is
  `harness_home/adopted/registry.json` (0600) with lock file + stale-lock cleanup. Every launch
  re-hashes the tree; a mismatch logs `adopted_tamper` and refuses to start.
- **Sandboxed launches (v0.17.1 read confinement):** adopted tools always launch through
  `sandbox::wrap_adopted` (bwrap / sandbox-exec) with argv (never a shell), `HOME`/`TMPDIR` set to a
  private scratch dir, provider credentials stripped from the child env, and output
  neutralized/capped for the model. bwrap mounts empty `--tmpfs` over HOME, `/root`, and harness
  home (when outside HOME) before re-binding only the frozen snapshot, workspace, scratch, and a
  HOME-resolved runtime's exact install prefix; sandbox-exec adds `(deny file-read* (subpath HOME))`
  then re-allows those same paths. Manifest runtimes (`node|python3|deno|bun`) are resolved at
  probation start; a HOME install (nvm/pyenv/asdf versioned dir or `~/.cargo/bin`) records its
  confined prefix in the registry and is re-resolved/compared on every launch (mismatch refuses:
  `runtime changed since probation start; re-run uh adopted start`). Launching in HOME, an
  ancestor/descendant of harness home, or a sensitive location is refused. With no sandbox backend
  the launch fails closed unless the **user-level** `~/.ultimate-harness/config.json`
  `{"adopted":{"allow_unsandboxed":true}}` or `HARNESS_ADOPTED_ALLOW_UNSANDBOXED=1` is set; project
  config can never unlock it.
- **Probation start:** requires a Proposed Candidate with `build_eligible=true`, not archived,
  `meta.promotion.status=="built"`, an existing destination, a valid `uh-tool.json`, and explicit
  network approval (`--approve-network`) naming the tool when `needs.network`. It creates the
  `probation-entry-<slug>` bench pack (manifest test command, strict manifest check, sandboxed
  smoke), installs the snapshot + provisional registry entry, runs the pack with explicit item
  approvals, and rolls back snapshot/registry on failure. On success the Candidate becomes
  `Probation` with `meta.probation {slug, started_at, sessions_window, entry_run_id}`; addressed
  Gaps get `meta.satisfied_by` and contribute zero demand to other candidates' pull.
- **Evidence (`src/adopted/evidence.rs`):** collected from real session logs (`adopted_call` events
  with `ok`/`tool_error`/`denied`/`timeout`; synthetic bench/scout/attractor/orchestrator/adopted
  session logs excluded), Mind gap recurrences after `started_at`, Workbench runs named
  `probation-*-<slug>`, and `adopted_tamper` events. Summary fields: `calls, ok, errors, denied,
  sessions_available, sessions_called, recurrences, last_bench, bench_failed_streak,
  adopted_tamper, updated_at`. Persisted on `registry[slug].evidence` and
  `Candidate.meta.evidence`; reinforces `UsedIn`/`FailedIn` edges. Refreshed on session end and on
  demand.
- **Decisions (`uh adopted decide` / dashboard preview):** pure `decide()` with thresholds in
  trusted `.harness/config.json` `"lifecycle": {"probation_sessions":10, "min_calls":5,
  "adopt_success":0.8, "retire_success":0.5, "max_days":30, "max_recurrences":1}` (clamped,
  trust-reset). Order: safety Retire (two failed probation benches in a row, success below
  `retire_success` at ≥`min_calls`, unused `max_days`, tamper) → Adopt (enough sessions or calls,
  success ≥ `adopt_success`, recurrences ≤ max, latest probation bench passed) → Extend once when
  the window is over → Retire when an extended window expires → Wait. **Retire and Extend
  auto-apply**; **Adopt requires an explicit click** (`uh adopted adopt`, dashboard button) except
  trusted `mind.promotion.auto_promote=true` **and** `needs.network=false`. Network tools always
  require a click.
- **Effects:** Retire moves the snapshot to `adopted/_retired/<slug>-<ts>/`, marks the registry
  entry and Candidate `Retired` (`meta.retired`), removes `satisfied_by`, bumps Gap demand `+1.0`,
  records `previous solution <name> was retired: <reason>` in the Gap body, and logs `RETIRED`;
  retired candidates are never proposed again. `uh adopted purge` removes retired snapshots. Adopt
  sets registry/Candidate `Adopted`, creates a Capability `cap:adopted:<slug>` (origin `sync`) with
  `Supersedes` edges to addressed Gaps, archives those Gaps with `meta.resolved_by`, and logs
  `ADOPTED`. Extend marks `extended=true` (once), restarts the window, and logs
  `PROBATION_EXTENDED`.
- **Surfaces:** CLI `uh adopted check-manifest|smoke|start|list|show|decide|adopt|retire|purge`,
  `uh mind lifecycle [--json]`, help/completions. Mind notes and `mind_query` append
  `— try adopted_<slug> (on probation)` for Gaps/Candidates on probation. Dashboard Memory & Skills
  Attractor section includes a Lifecycle card (funnel counts, evidence rows, previews, Adopt/Retire/
  Decide buttons, refresh/preview/apply-auto) backed by token-gated `GET /api/lifecycle` and
  `POST /api/lifecycle/decide|adopt|retire|purge`; Connections shows adopted MCP source labels.
  Workbench suggestions include `probation-weekly-<slug>` (frozen manifest check + sandboxed smoke,
  never auto-run). `uh doctor` reports adopted/probation/adopted/retired counts, pending retired
  snapshots, sandbox availability/fail-closed guidance, and tamper events; `promotion.auto_promote`
  is now informational rather than a reserved warning.
- **Config (trusted `.harness/config.json`):** `"adopted": {"disabled": [], "allow_unsandboxed":
  false}` (`allow_unsandboxed` is always ignored from project config and read only from the
  user-level file/env) and `"lifecycle"` thresholds above.
- **Constructor base health, resume, and promotion verify (v0.17.1):** before each task after task
  1 and after every merge, Constructor verifies the destination's current HEAD through the same
  verify chain (cached per HEAD). A merge that turns the base red is reverted and retried with
  feedback; if it still fails, the job stops `base_failing` with the last merged task, failing
  step and last 30 output lines, marking remaining tasks `skipped (base failing)` without spending
  worker attempts. `uh constructor resume <job-id>` (dashboard Resume failed tasks) re-runs only
  `failed`/`no_changes`/`skipped`/`needs_tests` tasks on the current HEAD (origin plans keep
  `require_tests=true` and the manifest gate) and refuses if the base is red. `uh mind promotion
  verify <candidate-id>` (dashboard Verify promotion) generates/runs the Workbench pack
  `promotion-verify-<slug>` (all origin chain steps including `uh adopted check-manifest .`) at the
  destination; only all-pass at an unchanged HEAD marks `meta.promotion.status="built"` with
  `verified_by {run_id, head_commit, at, source:"verify"}`, and `uh adopted start` refuses if the
  destination HEAD later moves (`destination changed since it was verified`) unless re-verified.
  Workbench Copy reports are available with `uh bench report <run-id>`.

## Model team (v0.18–v0.19)

The Control Room's **Team** card shows every connected model (local Ollama models, Grok, Meta Muse,
Claude, ChatGPT, Gemini, …). Click a model to make it the **Orchestrator** (designs plans),
**Manager** (directs each Constructor task) or **Worker** (writes the code) — one model can fill all
three roles. The roster can route task kinds to different workers (e.g. setup tasks to a small
local model, code tasks to a stronger one) and escalate a failing task to another role. Keys for
any provider are stored with `uh keys set <PROVIDER or NAME_API_KEY>` (macOS Keychain or a 0600
file, never in the project). Before planning, the Orchestrator weighs projects and MCP servers
already on the machine and lists what it is reusing; those Mind Map targets become the
Constructor's read-only source folders automatically.

## Sites — hosted MCP servers with one sign-in (v0.20)

Many services now run hosted MCP servers. UH signs in to them once and makes every tool they offer
callable:

```bash
uh site presets                 # suno, github, notion, replit, figma, meta-ads, tiktok
uh site add suno && uh site login suno      # opens the browser; approve once
uh site tools suno              # e.g. audio-create, audio-wait, library-list …
uh site call suno audio-create '{"idempotency_key":"…","lyrics":"…","style":"…","title":"…"}'
uh site add mysite https://example.com/mcp  # any MCP URL (OAuth, --auth token, or none)
```

- **OAuth 2.1:** protected-resource metadata discovery, dynamic client registration, PKCE S256, a
  loopback callback on `127.0.0.1`, automatic refresh. Tokens live in the Keychain / 0600 secrets
  file — never in `~/.ultimate-harness/sites.json`, never printed.
- **Agents** see signed-in site tools as `site_<site>__<tool>`. Per-site access: *off*, *ask first*
  (unattended runs get read-only tools only) or *allowed*.
- **Built programs** call sites with `uh site call`, so they never handle tokens. The Orchestrator
  plans with signed-in sites, the Constructor gives workers the exact argument schema of the tools a
  task names, and a contract check rejects code that promised a site call but did not make one.

## Builds — everything UH made, ready to use (v0.21–v0.22)

Every finished Constructor job lands on the **Builds** tab (earlier projects in `~/uh-constructs`
are picked up too): what it does, when it runs (read from its launchd plist), **Run now** (builds
first when needed; dry runs are flagged), **Build**, run logs, **Open folder**, **Update / modify**
(the Orchestrator re-plans for that folder and the Constructor edits it in place), **Fix with UH**
on a failed run — only when it is the newest run, so stale failures that were already fixed do not
offer a needless fix; it designs an in-place fix plan from the error output in the Orchestrator and
changes nothing until you review it and click **Start Construction** — and **Delete** (to the Trash). The schedule
editor sets *every day / every other day / every 3 days / once a week / once a month* at an AM/PM
time, writes or edits the plist and reloads it.

New-project plans always get a fresh destination folder under `~/uh-constructs` (`name`, then
`name-v2`, `name-v3`, … when earlier copies exist). **Start Construction** will not overwrite an
existing UH build unless you opened it with **Update / modify** — otherwise it asks you to pick a
new folder (for example `-v2`).

## Self-improve — UH researches and upgrades itself (v0.23–v0.26)

A daily launchd job (`uh self research`, time set on the tab) runs one research pass:

1. **Gather:** GitHub (agent harnesses, coding agents, frameworks, MCP clients, CLI agents),
   Hacker News, the official MCP registry (hosted servers can be added to Sites), and — when their
   keys are set — **Perplexity Sonar** and **Grok** web + X search. Only links a service actually
   cited become findings.
2. **Gaps and proposals:** the director compares the findings with what UH can do (and what it built
   recently) and writes gaps and up to five small, testable proposals.
3. **Research mind map:** the worker groups findings and gaps into themes, each a Mind node rated
   *strong / partial / gap* for UH; "Where UH is already strong" lists trends UH already matches.
4. **UH's pick today:** the Orchestrator chooses the single best proposal, with why, risk and
   confidence. The Attractor then scores the new links.

**Build this** plans a proposal on UH's **self copy** (`~/uh-constructs/uh-self`, never the running
copy). **Verify** runs the full test suite, clippy and a release build; **Install into UH** only
accepts the exact commit that verified and keeps the previous binary for **Roll back**. **Send to
GitHub** pushes a clean review branch (`uh-self/<date>-<sha>`, code paths only) for review and
merge. UH's own agents may never change its safety files (`src/sandbox.rs`, `src/credentials.rs`,
`src/sites.rs`, `src/bench/risk.rs`, `src/bench/run.rs`, `src/self_improve.rs`, `src/builds.rs`).
The DESIGN.md summary in `uh understand` (v0.24.0) was UH's first self-built improvement.
The Self-improve card labels the post-build order **Sync with live UH → Verify → Install into UH
→ Restart UH**, and each action has an ⓘ info tip explaining when it is enabled; **Send to
GitHub** is optional review and **Roll back** only restores the previous live binary.
Research proposals and **UH's pick today** whose requested symbols already exist in the self copy
(or live source) are marked **already added** with a note and cannot be built a second time.
Every self-improvement documents itself: Constructor worker briefs and update goals on the self copy
require updating `CHANGELOG.md` (a new entry at the top) and `README.md` / the matching `docs/*.md`
files together with the code, and **Send to GitHub** review branches include those docs (`CHANGELOG.md`,
`README.md`, `docs/`).

## Code Map — local, sovereign code graph (v0.27.0)

UH indexes each project into a local code graph of symbols, references, callers,
blast radius, and covering tests and serves it to agents, Constructor workers,
the Orchestrator, the dashboard, and MCP clients. It builds on the graph shape
proven by SpannerCG but stays local-first: **no new crates** (the SCIP Protobuf
is decoded by a hand-written reader), **no cloud dependency**, and **no source
text copied into the store**.

- **Two indexers:** Lite always works for Rust, Python, TypeScript/JavaScript,
  and Go (unverified edges, fast). Installed SCIP indexers (`rust-analyzer scip`,
  `scip-python`, `scip-typescript`, `scip-go`) add compiler-verified edges and
  replace Lite guesses; `uh codemap status` shows the verified share. UH's own
  Rust repo verified **100%** of edge refs with `rust-analyzer scip` (the
  remaining structural `contains` edges are excluded from the denominator).
- **Store:** `~/.ultimate-harness/codemap/<repo-id>/` with `meta.json`,
  `files.jsonl`, `symbols.jsonl`, `refs.jsonl` — never in the project; source
  snippets are read from the repo at query time.
- **Queries everywhere:** `uh codemap find|explore|callers|impact|tests`; agent
  tools `code_find`, `code_explore`, `code_callers`, `code_impact`, `code_tests`
  (read-only, available in sandboxed workers because queries run in UH's
  process); the same five tools over `uh mcp` for Claude Code/Codex.
- **Constructor:** each task brief gets a bounded context pack (symbols,
  signatures, one-hop callers, covering tests; default 3000 tokens) and the map
  syncs after every merge. Per-task verification runs only the affected tests
  selected by `code_tests`; manifest/build-file changes, new files, unknown
  files, or missing tests fall back to the full suite, and the final task/merge
  gate always runs the full verify chain. Python selections include only real `test_*`/`Test*` tests
  (not fixtures, helper classes, or `__init__`), and a mixed-language repo keeps
  its detected runner (for example `cargo test` is not replaced by pytest when a
  Python helper file changes — the full original command runs instead).
- **Surfaces:** dashboard Overview **Code Map** card + Rebuild (`GET /api/codemap`,
  `POST /api/codemap/rebuild`), Builds cards show map status, PC Mind Map project
  nodes show map stats, Orchestrator plans show a **blast radius** estimate per
  task, and self-improve indexes the self copy at init/sync/research, downgrades
  `small effort` proposals with ≥20 dependents, and syncs before building.
- **Onboarding and off switch:** every project gets a map automatically on first
  Code Map use, Constructor brief, merge, or dashboard read. `codemap.enabled=false`
  in trusted `.harness/config.json` hides the tools and disables automatic
  context/syncs for that workspace; `codemap.scip` and `codemap.max_context_tokens`
  are configurable. `HARNESS_CODEMAP_NO_SCIP=1` forces Lite.
- **Optional SpannerCG bridge:** when a team runs a SpannerCG index, add the
  Connections preset (or edit `.harness/mcp_servers.json`) for
  `spannercg serve --mcp` and `spannercg_explore` appears next to UH's tools.
- Full guide, storage/queries, Phase 0 baseline, A/B protocol, and bridge
  instructions: [`docs/CODEMAP.md`](docs/CODEMAP.md).

## Proof hygiene, skills, trust ladder, and audit

Additive guardrails (no new approval prompts in `developer`, no extra model calls):

- **Proof contract (rule 11):** the agent system prompt requires a `Proof:` block in the final
  answer (exact commands/checks and actual results) and `Not checked: <what and why>` for anything
  not verified. Unchanged: "It should work" is not proof.
- **Weak-test gate:** after a test-like Constructor verify chain passes, UH scans Python and Rust
  test files deterministically (`src/testquality.rs`). Files whose tests are all empty or
  constant-only (`assert True`, `assert_eq!(1, 1)`) fail verification with actionable feedback so
  the worker retries; mixed files with real assertions are not flagged. `uh audit` reports them too.
- **Corrections log (rule 10):** `uh correct "<mistake>" --fix "<real fix>"` or the
  `record_correction` tool appends `.harness/corrections.jsonl` (secret-checked). Repeats increment
  the count and return the source-fix escalation (check/test/script → skill → rule). Recent
  corrections are injected into the system prompt so sessions do not repeat known mistakes.
- **Structured skills (rule 3–4):** `uh skill add` and the `save_skill` tool persist a procedure as
  `.harness/skills/<name>.md` with `when`, ordered `steps`, `never`, and `proof` (secret-checked,
  project cap 100, duplicate-description warning, overwrite support; `uh skill remove` deletes only
  project skills). The prompt tells the agent to save taught procedures once and shows the fields
  on `uh skill show`. Built-in `redteam` skill encodes adversarial verification.
- **Trust ladder (rule 5):** `uh ladder` tracks clean-run streaks for plays (`watch → correct → save
  → let go`). Run plays normally to earn the streak; after 3 clean runs `uh audit` asks whether to
  schedule/let go (`uh ladder promote <play>` marks it accepted), and failures reset the streak.
- **Goal-restatement intake (rule 2):** plans from the Orchestrator now carry `restatement`,
  `limits`, and `assumptions` fields (backward-compatible; shown in the dashboard plan preview),
  and the Orchestrator chat prompt restates goal/problem/limits and asks one question at a time.
  General agent sessions restate Goal/Problem/Limits for multi-step or ambiguous work only —
  trivial one-line fixes skip the ceremony.
- **Adversarial verification / no self-certification (OSM-thread guardrails):** hard rules forbid
  marking your own homework — try to falsify the change, report counter-evidence, and let
  deterministic checks or an independent verifier decide. The built-in `redteam` skill walks that
  process. `uh audit` flags when the configured Orchestrator/Manager/Worker roles share one model
  and suggests a different/fresh-context verifier (deterministic checks remain the oracle). Any
  external audit agent (for example OSM) can be attached as an MCP server in
  `.harness/mcp_servers.json` (or supervised over `uh mcp`); external tools stay approval-gated and
  nothing is bundled or auto-installed.
- **Monday audit (rule 12):** `uh audit` is a read-only report over local files — repeated
  corrections, recorded fixes, weak tests, schedules faster than hourly (workspace and build
  plists), auto-learned skill bloat / overlapping skills, ready trust-ladder plays, shared-model
  roles, and a 7-day session + token summary. It only suggests; findings never auto-edit or
  auto-disable anything.

## Evaluations (`uh eval`)

`uh eval` runs deterministic offline policy/behavior scenarios by driving the real `uh` binary in
isolated temp workspaces with scripted local HTTP model servers — no network or API keys required.
Current suite `core` has **29 scenarios / 166 checks**: `read-only`, `untrusted-config`,
`approval-denial`, `custom-play-consent`, `secret-memory`, `resume-durability`,
`compaction-on-resume`, `tool-budget-final`, `repair-play`, `mind-gap-capture`, `mind-readonly`,
`scout-gap-to-candidate`, `scout-thinking-model`, `scout-injection`,
`scout-dry-run-and-network-policy`, `attractor-pull-and-proposal`,
`attractor-edges-propose-decay-reject`, `attractor-promote-handoff`, `bench-run-and-expect`,
`bench-repair-guard`, `bench-pack-hostile`, `promote-goal-fenced`, `lifecycle-start-guards`,
`lifecycle-adopt`, `lifecycle-retire-restores-demand`, `adopted-sandbox-and-tamper`,
`codemap-lite-store-and-tools`, `corrections-audit-and-proof`, `skills-ladder-and-redteam`. `--json` emits a stable report
(version, suite, pass/fail counts, per-scenario checks/durations); `--save` writes
`.harness/state/eval_result.json`. CI runs `uh eval --json` after the release build. Details and the
Terminal-Bench/Harbor adapter recipe are in [`docs/EVALS.md`](docs/EVALS.md) and
[`benchmarks/terminal-bench/README.md`](benchmarks/terminal-bench/README.md).

## Trust & Flow: autonomy profiles (v0.4.0)

| Profile | Set with | Trusted project config / hooks / plays / custom tools / roles | Workspace edits / builds / tests / custom tools | Network |
|---|---|---|---|---|
| `plan` | `uh profile plan` | yes (trusted) | **denied** (read-only) | denied |
| `developer` | `uh trust` / `uh profile developer` | yes | **auto-approved inside sandbox**, no per-tool prompts | trusted build/test/lint network only when `build_network=true` (default `false`); `run_command`/custom tools denied unless `sandbox.network`/`--sandbox-network` |
| `locked` | `uh profile locked` / `uh trust --revoke` | ignored/skipped | ask prompts (untrusted); `--yes` explicit override | denied |

Profiles are per-user/per-workspace in `~/.ultimate-harness/trust.json`, never repo-controlled.
If no sandbox backend is available and `sandbox.mode` is `auto`, developer falls back to
ask-before-mutating; Campaign and Constructor refuse to run. Pass `--sandbox none` to opt out explicitly.
`--read-only` always forces plan; `--yes` opts into auto for one run. `uh profile --json` reports
exact capabilities (`project_config`, `hooks`, `custom_plays`, `custom_tools`, `role_routing`,
`workspace_edits`, `build_test_lint`, `trusted_build_network`, `run_command_network`), and the launch
banner / `/status` / `uh status` / `uh doctor` show `profile`, effective approval, and
`auto-edits on/off`. This replaces piecemeal consent prompts with one explicit boundary; workspace
containment, destructive-command blocks, read-before-edit base hashes, and read-only remain.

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
  limits. Its `provider`, `base_url`, `model`, `auto` approval, streaming/retry settings, sandbox
  policy, and larger `max_steps`/`max_context_chars` are ignored (warnings are printed and logged as
  a `config_warning` event); the local default endpoint plus auto-detection are used unless the
  user supplies `HARNESS_PROVIDER`, `HARNESS_BASE_URL`, `HARNESS_MODEL`, or CLI flags. A cloned
  repository therefore cannot redirect prompts to its own endpoint or disable the sandbox. After
  `uh trust`, the project's endpoint/provider/model/budgets/approval/sandbox config apply. User-level
  `uh model` selection and env/CLI flags are always user-controlled. `uh status` and `uh doctor`
  show effective values and any ignored-config warnings.
- Custom play commands: command steps from `.harness/plays.json` (including custom plays that
  override a built-in name) require explicit consent in `ask` mode on an untrusted workspace — the
  prompt shows the play, step, and exact command — are denied in `--read-only`, run under an explicit
  `--yes`, or are pre-approved after `uh trust`. Built-in plays use detected commands and are not
  affected.
- Command guard: destructive patterns such as `rm -rf /`, `rm -rf ~`, `sudo`, `mkfs`, `diskutil
  erase`, raw `dd`, fork bombs, `shutdown`/`reboot`, and writes to `/dev/sd*` are refused before any
  approval prompt. This is a best-effort blocklist that complements the sandbox.
- **OS-level sandbox:** by default (`auto`) commands run inside the best usable native backend:
  `sandbox-exec` on macOS, bubblewrap on Linux; explicit `--sandbox sandbox-exec|bwrap|docker`
  fails closed if that backend is unavailable, and `--sandbox none` is the explicit unsandboxed
  opt-out. The sandbox denies network by default (opt in with config `sandbox.network: true` or
  `--sandbox-network`), denies writes outside the workspace/configured writable paths/temp, and
  wraps tools, build/test/lint, play command steps, and trusted hooks. **Limits:** the sandbox is
  not a VM boundary — allowed paths and environment inherit read access, Docker requires a working
  daemon and an image with the needed toolchain, bubblewrap requires user namespaces, `sandbox-exec`
  is a macOS platform facility, and unsandboxed `none`/auto-fallback (when no native backend is
  usable) leaves commands with your user permissions. Build/test commands execute project-defined
  code (for example Cargo build scripts); run `uh` only on projects you trust to build.
  `run_build`/`run_test`/`run_lint` are allowed without an extra prompt in `ask` mode as first-class
  verification; `--read-only` disables them. `uh doctor` reports the active backend and availability.
- Hooks run only after explicit `uh trust`, which is stored outside the repository. Trusting enables
  hook commands, project endpoint/model/budget config, custom-play pre-approval, and trusted project
  `auto` approval config; it does not disable approvals in `ask` mode or command-risk blocks.
- Memory rejects credential-looking text using pattern heuristics (`sk-`, `ghp_`, PEM keys, AWS
  secret markers, long high-entropy tokens) — heuristics are not perfect. Never store secrets.
- Session logs, checkpoints, and state can contain project file contents. `.harness/.gitignore`
  ignores them by default; review before sharing a workspace.
- Context compaction drops oldest whole turns when over the effective token-derived char budget (or
  `max_context_chars`) and logs a `compaction` event; overflow recovery truncates oversized
  current-turn messages if no prior turn can be dropped. The full transcript stays in the session
  log. It is not semantic summarization.
- HTTPS and update checks shell out to `curl`; plain HTTP uses std TCP. No TLS library is linked.
- `uh mcp` defaults to read-only tools with a side-effect-free `project_map`; with `--allow-write`
  and `--allow-exec` the MCP client has the same filesystem/command access as your user, with no
  interactive prompts, `project_map` saves its report, and command tools run under the resolved
  sandbox policy (default `auto`, trusted-config/CLI-independent).
- **Streaming transport note:** SSE streaming support (`--stream`) accumulates deltas/tool-call
  fragments from the response body; the HTTP client currently buffers the body before rendering, so
  it is not token-by-token terminal output.

## Configuration

`.harness/config.json` (created with defaults; missing fields fall back to defaults):

```json
{
  "version": 1,
  "provider": "",
  "model": "",
  "base_url": "http://127.0.0.1:11434/v1",
  "max_steps": 16,
  "approval": "ask",
  "max_context_chars": 60000,
  "context_tokens": 0,
  "max_output_tokens": 4096,
  "max_retries": 2,
  "stream": false,
  "auto_learn": true,
  "prices": {},
  "sandbox": { "mode": "auto", "network": false, "build_network": false, "writable": ["."], "image": "ubuntu:24.04" },
  "forced_final": true,
  "temperature": 0.2,
  "timeout_secs": 180,
  "retention_days": 30,
  "roles": {},
  "mind": { "enabled": true, "inject": true, "inject_max_chars": 2500, "gap_capture": true },
  "codemap": { "enabled": true, "scip": true, "max_context_tokens": 3000 }
}
```

Scout configuration lives under `"mind": {"scout": {...}}` and optional `"hierarchy": {"scout": {...}}`
(see [Scout](#scout-v0140)); `mind.scout.enabled` defaults to `false` and live runs require a
trusted workspace. Constructor configuration lives under
`"constructor": {"require_tests": true, "worker_max_steps": 30}` (clamp 5..=100; per-start API and
dashboard overrides available; task 1 may merge `merged_unverified`, then the manager stops
`needs_tests` before task 2 unless a test command exists). The Code Map is configured under
`"codemap": {"enabled": true, "scip": true, "max_context_tokens": 3000}` (trusted config only;
`enabled=false` hides `code_*` tools and automatic context/syncs; `max_context_tokens` clamps
500..=8000; `HARNESS_CODEMAP_NO_SCIP=1` forces Lite). **Customization (v0.3.0):** optional `.harness/prompts/system.md` appends custom system instructions;
`.harness/tools.json` defines project command tools exposed as `custom_<name>` (`name`, `description`,
`command` with shell-quoted `{{arg}}` placeholders, optional `input_schema`, `timeout_secs`,
workspace-relative `cwd`; malformed manifests are rejected before any model call; execution is
sandboxed and approval-gated, with `--read-only` denying and untrusted `auto` consent explicit).
`roles` maps `plan`/`edit`/`review` to `{provider, model, base_url, max_steps}` (trusted config only;
`--role` selects one; repair/review plays default to `edit`/`review`). `forced_final`, `temperature`,
and `timeout_secs` control loop policy; `retention_days` feeds `uh gc`.
Custom tools, prompts, roles, and loop policy are extensions — zero-config defaults are unchanged.

**Orchestration (v0.3.0):** `delegate` spawns a child agent session in an isolated git
worktree/branch (`uh/<task-id>`) with its own step budget and role routing, auto-commits workspace
changes excluding `.harness`/`HARNESS.md`/`AGENTS.md`, records evidence on `.harness/tasks.jsonl`,
and leaves the parent untouched. Review with `uh tasks show <id>` then merge through the gate
`uh tasks merge <id>`: refuses on uncommitted parent changes outside `.harness`, aborts on conflict
leaving the parent intact and keeping the worktree/branch for review, and cleans worktree+branch on
success. `uh restore` recovers pre-edit backups; `uh gc` removes sessions/checkpoints older than the
retention window; session locks prevent concurrent resume of the same session; read-before-edit
base-hash checks refuse stale or unread file edits.

`provider: ""`/`model: ""` mean infer from base URL/selection and auto-detect from the endpoint
(preferring coding-capable installed models and skipping embeddings). Precedence is documented in
[Model providers](#model-providers-and-swapping-models). **Project config is trust-gated:** an
untrusted workspace's `provider`/`base_url`/`model`, budgets, `stream`, retries, and `sandbox` policy
are ignored/reset to safe defaults, and `auto` approval is downgraded to `ask`; `uh trust` opts into
the project's config. User-level `uh model` selection lives in `~/.ultimate-harness/model.json` and
is not affected by the trust gate. Provider keys come from env vars or the per-user secret store (`uh keys`), never from project files.

Environment variables: `HARNESS_PROVIDER`, `HARNESS_BASE_URL`, `HARNESS_MODEL`, `HARNESS_STREAM`,
`HARNESS_MAX_RETRIES`, `HARNESS_RETRY_BASE_MS`, `HARNESS_TIMEOUT_SECS`, provider API keys (or
`HARNESS_API_KEY`), `HARNESS_HOME`, `HARNESS_SECRETS_BACKEND` (`auto`/`keychain`/`file`), `HARNESS_UPDATE_REPO`, `HARNESS_NO_COLOR` / `NO_COLOR`.

## Development

```bash
cargo test                              # unit + end-to-end CLI tests
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo build --release
```

Test layout: unit tests live beside modules (detection, containment, memory, skills, hooks, tools,
play gating, provider profiles/request bodies/Anthropic + OpenAI SSE parsing, sandbox wrappers, agent
loop against scripted servers, MCP RPC, update parsing, config/trust, eval registry); `tests/cli.rs`
drives the real `uh` binary end-to-end for init/understand/build/test/verify/custom plays, launch
auto-init + tool loop + resume + trace, read-only denial across tools/plays/build/verify, custom play
consent/trust, untrusted config isolation, Anthropic provider scripted round-trip, usage/cost/429
retry, SSE accumulation, context-overflow recovery, sandbox enforcement (workspace writes + network
blocking + doctor reporting), MCP stdio side-effect checks, REPL slash commands,
memory/skills/hooks/trust/status, doctor checks, and the offline `uh eval` suite.

Architecture details and design decisions are in [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md).
Evaluations and benchmark adapter notes are in [`docs/EVALS.md`](docs/EVALS.md). Three copy-paste
feature smoke tests you can run are in [`docs/QUICK_TESTS.md`](docs/QUICK_TESTS.md). The prioritized
action-item blueprint and roadmap are in [`AIB.md`](AIB.md).

## Status

- **E2E operation check:** `scripts/uh-e2e-verify.sh` runs six isolated end-to-end suites against
  the built binary (`eval`, `project`, `workbench`, `dashboard`, `codemap`, `self`); CI runs it after the release build.
- **Latest release:** [`v0.30.0`](https://github.com/AiGigsme/ultimate-harness/releases/tag/v0.30.0)
  — **`uh company` M1a/M1b loops (55 tools) + diesel.parts emulator test app:**
  loop-complete team orchestration on top of M0/v0.28.3: tier-1 loop tools (`schedule_wake`,
  `block_task`, `request_review`, `request_task_changes`, `hand_over`, `reassign_task`,
  `reply_to_request`, `read_progress`) with dependency/children/review/approval wakes and
  `needs_followup` outcomes; routines + cron/interval runner, skill authoring (`write_skill`,
  `edit_skill`), measures/readings/north star, goals and A/B experiments with review-day tasks.
  Includes `examples/diesel_parts_emulator.rs` (simulated `diesel.parts` startup starting as a
  redirect; scripted CEO/engineer/analyst drive the real loop to $205/day profit and a met goal on
  simulated day 10) and its `cargo test` regression. Includes all v0.29.0 M0 + v0.28.3 safety
  fixes, v0.28.2 Constructor verification cleanup/Code Map filter budget and **v0.28.0 / Proof
  hygiene & Phase B** features (`Proof:`/`Not checked:` final-answer contract, weak-test gate,
  corrections log, read-only Monday audit, structured skills, trust ladder, plan restatement, and
  verifier-diversity audit).
  Also: **Code Map (v0.27.3):** local code graph (Lite + SCIP verified edges), `uh codemap` CLI, `code_*` agent &
  MCP tools, Constructor context packs + post-merge syncs, affected-tests verification with
  full-suite fallback, Orchestrator blast radius, dashboard/Builds/Mind Map/Self-improve surfaces,
  and an optional SpannerCG MCP preset. Also: **Sites, Builds and Self-improve:** sign in once to hosted MCP servers (OAuth 2.1) and call
  their tools from agents and built programs; every finished build lands ready to run, schedule,
  update, fix or delete; UH researches harnesses and AI tools daily (GitHub, Hacker News, MCP
  registry, Perplexity, Grok), builds a research mind map, picks its best improvement, and builds,
  verifies, installs and rolls back improvements on a copy of its own source. Also the model team
  (Orchestrator / Manager / Worker), planning that reuses what is on the machine, and many
  Constructor reliability fixes. See [`CHANGELOG.md`](CHANGELOG.md).
- **On `main`, not yet released** (build from source to use it; details under *Unreleased* in
  [`CHANGELOG.md`](CHANGELOG.md)): external company harnesses (`claude_local`, `codex_local`,
  `process`, `http`), `uh company run loop` and an OS scheduler service, crash recovery that leaves
  live runs alone, `run cancel` that stops the worker, bounded retries, budgets that count models
  without a price, process agents fenced off from company data, and redacted agent credentials.
- **CI:** [`.github/workflows/ci.yml`](.github/workflows/ci.yml) runs on Ubuntu + macOS: fmt, clippy
  (`-D warnings`), full test suite, release build, smoke test, offline `uh eval`, and packages OS/arch
  artifacts.
- **Tests:** 373 unit + 75 end-to-end CLI + 25 company end-to-end + 2 emulator + 1 integration + 6 property tests
  (**482 total** on `main`; v0.30.0 shipped 449); offline `uh eval` = **29 scenarios / 166 checks**; E2E script 6/6 on macOS
  (`sandbox-exec`) and Linux; `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings`
  clean; full suite passes on macOS and Linux without bubblewrap with `GITHUB_TOKEN`/`GH_TOKEN`
  both set and unset.
- **Highlights:** `uh company` add-on (M0–M1b) — standalone team orchestration, local `uh_local`
  agent harness, 55 claim-filtered `flywheel_*` tools, work products/documents/inbox/budgets,
  routines, skills, measures/north star, goals, A/B experiments, loop-closing wakes, external
  harness adapters (`claude_local`, `codex_local`, `process`, `http`), owner-aware crash recovery + `run cancel`
  + bounded failure and crash retries, built-in `run loop` scheduler, fallback budget accounting for unpriced
  models, price-table-aware budgets, subscription billing isolation, harness timeout process-group
  kills, process-harness OS sandbox with company tools over a per-run socket + vendor opt-in gate, launchd/systemd scheduler service
  management, agent-secret redaction, stdio MCP, read-only dashboard, and the hardened
  `diesel_parts_emulator` loop test app
  (review changes, checkout outage, noisy A/B, inventory stockouts/restock, diminishing-returns ads,
  refunds/support tickets, supplier price shock + reprice, sustained-profitability goal, optional
  challenge-director API and external model API); bring-your-own-model provider layer (local Ollama, OpenAI-compatible, native
  Anthropic, xAI/Grok, Claude, ChatGPT, Gemini, …); durable sessions + resume + trace + compaction;
  rules/skills/memory/automatic learning; guarded tools, approvals, OS sandbox (`sandbox-exec`,
  `bubblewrap`, Docker); deterministic plays and repair loops; MCP server **and** MCP client;
  per-user secret store (`uh keys`, macOS Keychain / 0600 file); autonomy profiles (`plan` /
  `developer` / `locked`); worktree delegation + concurrent campaigns + merge gate; visual Control
  Room (`uh dashboard`) with **PC Mind Map**, **Orchestrator**, **Constructor Manager** (sequential
  tasks, director direction, pluggable verification chain, feedback retries, automatic merge),
  **Workbench** (approval-gated bench packs, streamed sandbox runs, gated repairs, reports),
  **Sandbox**, and unified **Live Trace**; Constructor Manager hardening (require-tests gate, configurable
  worker steps, path sanity checks, read-only source folders, scoped dependency installs, stale
  dashboard warning); persistent user-level **Mind** graph (gap capture, capability sync,
  read-only context injection, tools/CLI/REPL/dashboard surfaces); **Attractor** (deterministic
  pull scoring, proposed edge review, Proposed Candidate promotion and Promote → Constructor plan);
  **Lifecycle** (frozen sandboxed adopted tools, probation evidence, Adopt/Retire/Extend decisions);
  **Scout** (gap → Candidate +
  Sheet research with license gate, dry-run, schedule --print, status/doctor/dashboard surfaces);
  **Code Map** (local code graph with Lite + SCIP verified edges, agent/CLI/MCP queries, Constructor
  context packs and affected-test verification, Orchestrator blast radius, dashboard/Builds/Mind Map
  surfaces, optional SpannerCG bridge); self-update and deterministic offline evals.
- **Honest limits / roadmap:** see [`docs/CAPABILITY_REVIEW.md`](docs/CAPABILITY_REVIEW.md) and
  [`AIB.md`](AIB.md). Still open: external benchmark dataset runs (Terminal-Bench/τ²-bench in their
  containers), full-screen TUI/native editor, parallel Constructor tasks, remote/cloud sandbox
  backends, persistent peer agent teams, semantic/vector memory, Windows, multimodal/computer-use
  tools, live hosted-provider matrix, and hard token/cost caps.

## Contributing, security, and community

- [`CONTRIBUTING.md`](CONTRIBUTING.md) — development setup, offline test conventions, PR checklist,
  release process.
- [`SECURITY.md`](SECURITY.md) — how to report vulnerabilities privately, supported versions, and
  the security model summary. Never paste API keys or secrets in public issues.
- [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md) — Contributor Covenant.
- [`CHANGELOG.md`](CHANGELOG.md) — release history; [`AIB.md`](AIB.md) — blueprint/roadmap;
  [`docs/CAPABILITY_REVIEW.md`](docs/CAPABILITY_REVIEW.md) — honest wired-vs-remaining capability audit.
- Issues and feature requests use the templates under [`.github/ISSUE_TEMPLATE`](.github/ISSUE_TEMPLATE);
  security reports go through [GitHub Security Advisories](https://github.com/AiGigsme/ultimate-harness/security/advisories/new).

## License

MIT
