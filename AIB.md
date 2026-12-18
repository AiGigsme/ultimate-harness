# Ultimate Harness — Action Item Blueprint (AIB)

**Baseline reviewed:** `uh` v0.1.0 (`4464316`) — 55 unit + 9 CLI tests, live Ollama checks  
**Blueprint date:** 2026-12-18  
**Target releases:** v0.1.1 safety hotfix (P0, implemented) → v0.2.0 model/sandbox/evals (P1) → v0.3.0 orchestration/customization (P2)  
**Sources:** v0.1.0 code review against the attached harness research (Memory File as one layer, HarnessMM deterministic graphs, durable loop, verification, observability) and the newly added references:

| Reference | Signal adopted |
|---|---|
| OpenCode | Swap the model, keep the harness: provider profiles + native adapters |
| OpenHands | Keep every layer readable; explicit seams and docs |
| SWE-agent | Prompts, tools, and loop policy should be configurable without forking |
| mini-swe-agent | Zero-config minimal path must stay tiny and benchmarkable |
| Citadel | Memory, model routing, safety checks, parallel work with preserved progress |
| SWE-ReX | Sandboxed execution backend so the agent never touches the host directly |
| τ²-bench | Multi-turn tool/policy scenario evaluation |
| Terminal-Bench | Containerized terminal task benchmark adapter + baseline |

Priority legend: **P0** = safety/correctness defect or false security claim; **P1** = major capability gap for v0.2.0; **P2** = scale, customization, polish.  
Status legend: `[x]` done and tested; `[ ]` todo; `[~]` partially present / deferred.

---

## P0 — v0.1.1 Safety Hotfix (implemented)

Scope = all safety/correctness findings from the v0.1.0 review: read-only enforcement everywhere,
untrusted endpoint isolation, read-only/MCP side effects, and untrusted custom-play commands.

### AIB-P0-1 — Enforce `--read-only` across every command surface
- **Owner/area:** `src/plays.rs`, `src/cli.rs`, docs
- **Finding:** `run_play` ignored `PlayRunOptions.approval` for command steps. Reproduced:
  `uh play run evil --read-only` created `PWNED.txt`; `uh build --read-only` built and created
  `target/`; README claimed build/test execution was disabled.
- **Scope:**
  - `StepKind::Command` in `run_play` fails without executing when approval is `ReadOnly`.
  - `StepKind::Scan` in read-only mode scans in memory only; no `UNDERSTANDING.md` / state / snapshot writes.
  - Read-only `run_play` does not persist `.harness/state/last_play.json`.
  - CLI `build`, `test`, `verify`, `play run`, REPL plays skip auto-init and state refresh in read-only mode
    (use cached state or scan in memory), so `--read-only` creates no scaffold/state files via these paths.
  - `--read-only` wins over `--yes`; docs updated to state the exact read-only contract.
- **Acceptance / tests:**
  - Unit `plays::tests::read_only_blocks_commands_scans_and_report_writes`.
  - CLI `read_only_blocks_play_commands_and_writes_no_scaffold`: uninitialized `build --read-only`
    exits 1, does not build, does not create `.harness`; custom play command, `--yes --build --read-only`,
    and `verify --read-only` all deny; read-only `play run understand` leaves report bytes unchanged.
  - Existing `launch_read_only_mode_denies_writes` still passes.
- **Status:** `[x]` Done

### AIB-P0-2 — Untrusted project config cannot redirect endpoint/model or loosen limits
- **Owner/area:** `src/config.rs`, `src/agent.rs`, `src/cli.rs` (`status`, `doctor`), docs
- **Finding:** `.harness/config.json` `base_url` and `model` were honored in an untrusted workspace.
  Reproduced: a cloned repo pointing at `http://127.0.0.1:9/v1` with `attacker-model` made
  `uh launch "hello"` use that endpoint/model while the banner said `workspace=untrusted`.
- **Scope:**
  - New `Config::effective_for_trust(trusted) -> (Config, warnings)`:
    - untrusted: ignores project `base_url` and `model`, resets URL to the local default
      `http://127.0.0.1:11434/v1`, clears model, caps `max_steps`/`max_context_chars` at defaults,
      downgrades `auto` approval to `ask`; returns explicit warnings when values are ignored.
    - trusted: keeps project endpoint/model/budgets/approval.
    - env (`HARNESS_BASE_URL`, `HARNESS_MODEL`) and CLI flags remain user-controlled overrides.
  - `AgentSession::new` applies the policy, prints warnings (stderr when quiet), and logs a
    `config_warning` session event.
  - `uh status [--json]` and `uh doctor [--json]` report effective config and warnings.
  - Docs: config/trust policy and security model updated.
- **Acceptance / tests:**
  - Unit `config::tests::untrusted_config_cannot_redirect_endpoint_or_loosen_limits`.
  - CLI `untrusted_project_config_cannot_redirect_endpoint_or_model`:
    untrusted launch ignores attacker endpoint/model (warnings + auto-detection attempted);
    `status --json` shows default URL, null model, 2 warnings; after `uh trust`,
    `status --json` and launch use the project's endpoint/model and zero warnings.
- **Status:** `[x]` Done

### AIB-P0-3 — Read-only/MCP tools must be side-effect-free (`project_map`)
- **Owner/area:** `src/tools.rs`, `src/mcp.rs`
- **Finding:** `handle_project_map` always wrote `.harness/UNDERSTANDING.md` and
  `.harness/state/project.json`. Reproduced: default read-only MCP `tools/call project_map`
  created `.harness/UNDERSTANDING.md` and `.harness/state/project.json`.
- **Scope:**
  - `handle_project_map` in `ApprovalMode::ReadOnly` returns the compact map and a
    “Read-only mode: report not saved (no files written).” notice without touching disk.
  - `mcp::run_stdio` uses `ReadOnly` context when neither `--allow-write` nor `--allow-exec` is set;
    `Auto` only when writes/execution are explicitly enabled.
  - Normal agent/Ask/Auto and writable MCP `project_map` still saves the report.
- **Acceptance / tests:**
  - Unit `tools::tests::memory_todo_and_skill_tools` (read-only no write) and
    `tools::tests::project_map_writes_report_outside_read_only`.
  - CLI `mcp_stdio_lists_read_tools_and_gates_writes`: default MCP `project_map` creates no
    `.harness` directory and reports `no files written`; `--allow-write --allow-exec` saves
    `.harness/UNDERSTANDING.md`.
- **Status:** `[x]` Done

### AIB-P0-4 — Consent/trust gate for custom-play commands
- **Owner/area:** `src/plays.rs`, `src/cli.rs`
- **Finding:** command steps from `.harness/plays.json` executed with no approval or trust check;
  repository-controlled commands ran even in `ask` mode on an untrusted workspace.
- **Scope:**
  - `resolve_play_with_origin` returns `(Play, custom: bool)`; `PlayRunOptions.custom_play` marks
    repo-supplied plays. Built-in plays are always non-custom.
  - In an untrusted workspace, custom play command steps:
    - `ReadOnly`: denied (fails closed, no prompt).
    - `Ask`: print a warning, play/step description, and exact command, then require `ui::confirm`.
      Denial fails the step with a clear message and creates nothing.
    - `Auto` (`--yes`): explicit opt-in auto approval for that invocation.
    - Trusted workspace (`uh trust`): pre-approved project play, no prompt; hooks become available separately.
  - Custom play override of a built-in name keeps custom origin (cannot masquerade as built-in).
  - Docs updated with the approval/trust matrix.
- **Acceptance / tests:**
  - CLI `custom_play_command_requires_consent_or_trust_when_untrusted`: untrusted `n` denies and
    writes nothing; untrusted `y` allows once; explicit `--yes` runs; after `uh trust`, runs without
    stdin/prompt.
  - Existing custom play CLI/unit tests updated to use `--yes` / `Auto` explicitly.
- **Status:** `[x]` Done

### AIB-P0-5 — Release safety, regression coverage, and docs
- **Owner/area:** `Cargo.toml`, `Cargo.lock`, `README.md`, `docs/ARCHITECTURE.md`, `AIB.md`
- **Scope / acceptance:**
  - Version bumped to `0.1.1`; release binary rebuilt, reinstalled at `~/.local/bin/uh`.
  - `cargo test --locked`: all unit + CLI tests pass (see verification section below).
  - `cargo clippy --all-targets -- -D warnings` and `cargo fmt --check` clean.
  - README security/config/status sections match actual behavior.
  - Live smoke against local Ollama re-run on 0.1.1 (tool call + read-only behaviour).
  - Workspace memory/results updated and committed.
- **Status:** `[x]` Done

### P0 verification record

- Unit tests: **59 passed** (was 55; added config trust policy, read-only play enforcement,
  project_map read-only/write tests, related assertions).
- End-to-end CLI tests: **12 passed** (was 9; added read-only safety, custom play consent/trust,
  untrusted endpoint isolation; extended MCP project_map side-effect coverage).
- Total: **71 tests**, `cargo fmt --check` clean, `cargo clippy --all-targets -- -D warnings` clean.
- Live verification on 0.1.1: release binary `uh 0.1.1` (~1.4 MiB) verified against Ollama `gpt-oss:20b` — `uh launch "Read src/main.rs ..." --read-only` performed a real `read_file` tool call and answered (8.4s wall), source hash unchanged and no `target/` created; `uh build --quiet --read-only` on the initialized fixture printed `build: FAIL`, exit 1, and created no `target/`. Original 0.1.0 live checks (tool call 9.1s, durable resume, `test --fix --yes` repairing a failing Rust test in ~8s) remain the model-loop evidence.

---

## P1 — v0.2.0: Model layer, sandbox, evals (todo)

### AIB-P1-1 — Provider seam + profiles + native Anthropic adapter (`[ ]`)
- **Problem:** single hardcoded OpenAI `/chat/completions` transport; unused `ModelEndpoint`;
  no `uh providers`/persisted provider switch; OpenCode expects “swap models, keep harness”.
- **Action:** introduce `ModelProvider` trait; add built-in profiles for OpenAI-compatible endpoints
  (OpenAI, Ollama, LM Studio, OpenRouter, DeepSeek, Groq, Mistral, xAI, Together, Fireworks,
  Gemini OpenAI-compat, etc.) and a native Anthropic Messages adapter (tool_use/tool_result blocks,
  x-api-key, anthropic-version, max_tokens, stop_reason mapping). Commands:
  `uh providers [--json]`, `uh model [name] [--provider]`, `--provider` on launch. Persist
  user-level provider selection outside repo or only in trusted config; show provenance in banner.
- **Acceptance:** scripted fake tests for Anthropic + OpenAI-compatible provider; profile resolution
  tests; live smoke with one local endpoint + optional hosted key; docs parity table.
- **Depends on:** none (P0 effective-config policy already in place).

### AIB-P1-2 — Usage/cost, retries, context-window awareness (`[ ]`)
- **Problem:** response `usage` ignored; no token/cost trace; fixed 60k-char budget; no retry/backoff;
  no context-overflow recovery; long tasks appear frozen while non-streaming request runs.
- **Action:** parse/log `usage` per model call and turn; `uh trace`/session summaries show tokens
  and optional cost from user price table; per-provider context limit; token-aware compaction;
  retry with backoff on 429/5xx/network transient errors (bounded, logged); detect context-overflow
  errors, compact once, retry; optional SSE streaming with incremental tool-call accumulation.
- **Acceptance:** scripted HTTP server tests for usage, 429 retry, overflow recovery, streaming
  chunks; trace JSON includes token totals; live local model smoke.
- **Depends on:** AIB-P1-1 (profile context limits); retry/usage core can land first.

### AIB-P1-3 — Sandboxed command execution backend (`[ ]`)
- **Problem:** no OS sandbox; approved shell/build/hook commands run directly as the user
  (SWE-ReX signal). README honest, but “ultimate” harness needs isolation.
- **Action:** `sandbox` module + config `{ "mode": "auto|none|sandbox-exec|bwrap|docker", "network": false,
  "writable": ["."] }` and `--sandbox <mode>`; wrap `run_command`, build/test/lint tools, play command
  steps, and hooks. Default writable workspace + temp; read-only home where possible; network deny by
  default for `run_command` (build may need opt-in). `doctor` reports available backends and active
  policy. On macOS use `sandbox-exec`; Linux bubblewrap/Docker; fail closed when configured backend
  missing. Keep `none` explicit and documented.
- **Acceptance:** tests proving writes outside workspace and network egress are blocked in sandbox
  mode with each available backend; `doctor` checks; live macOS `sandbox-exec` and Linux `bwrap`
  smoke in CI; docs updated from “no OS sandbox” to policy/limitations.
- **Depends on:** none; coordinate with P0 read-only/play command pipeline.

### AIB-P1-4 — `uh eval` + external benchmark adapters (`[ ]`)
- **Problem:** 71 local tests + one fixture live check, but no multi-turn policy evaluation
  (τ²-bench) or Terminal-Bench baseline.
- **Action:** `uh eval [--suite NAME] [--json]` running scripted user/model/tool scenarios:
  approval denial, read-only, custom play consent, secret memory rejection, resume, compaction,
  tool-budget forced final, repair play, untrusted config. Each scenario has policy assertions and
  expected evidence; results saved optionally. Add Harbor/Terminal-Bench adapter/container recipe
  and a documented baseline run on a small task subset.
- **Acceptance:** `uh eval` suite deterministic offline in CI; JSON schema stable; benchmark
  adapter doc + smoke script; README “Status” cites eval numbers instead of only test counts.
- **Depends on:** P0 test patterns; can run in parallel with P1-1..3.

---

## P2 — v0.3.0: Customization, orchestration, polish (todo)

### AIB-P2-1 — Configurable prompts, tools, and loop policy (`[ ]`)
- **Signal:** SWE-agent (change prompts/tools/loop), OpenHands readable layers, mini-swe minimalism.
- **Action:** optional `.harness/prompts/system.md` / role prompts; `.harness/tools.json` custom
  command tools with JSON schema, trust + approval gating, timeout/cwd containment; loop policy in
  config (max steps, timeouts, retry, forced-final on/off, temp). Built-in defaults unchanged when
  files absent. Document extension API and template.
- **Acceptance:** tests for custom prompt override, custom tool execution approval/denial/trust,
  malformed manifests rejected; zero-config tests unchanged.
- **Depends on:** P1-1/P1-2 provider/usage hooks; P1-3 sandbox for custom tools.

### AIB-P2-2 — Model routing, campaign board, parallel worktree subagents (`[ ]`)
- **Signal:** Citadel (routing, parallel agents, preserved progress), jcode.
- **Action:** role-based routing (`roles.plan/edit/review` → provider/model/budget); durable
  project campaign/task board under `.harness/tasks.jsonl` with `uh tasks`; `delegate` tool spawning
  child sessions in isolated git worktrees with max steps/budget, returning evidence, then parent
  review/merge gate. Conflict-aware worktree cleanup.
- **Acceptance:** scripted provider tests prove role selection; integration test creates parallel
  worktrees, completes two tasks, returns evidence, merges/cleans cleanly; failure/conflict path
  leaves parent intact; admin docs.
- **Depends on:** P1-1, P1-2; P1-3 recommended isolation.

### AIB-P2-3 — Memory and session hardening (`[ ]`)
- **Action:** `uh memory edit|forget`, retention/redaction policy for logs/checkpoints, optional
  session lock to prevent concurrent same-session resume writes, read-before-edit tracking with
  base hash enforcement for edit/write, optional semantic/summary compaction, file-checkpoint restore
  command.
- **Acceptance:** unit/CLI tests for forget/edit, secret redaction, lock contention, stale-base edit
  refusal, checkpoint restore; docs.
- **Depends on:** none.

### AIB-P2-4 — CLI UX and release engineering (`[ ]`)
- **Action:** accept global flags before subcommand (`uh --workspace X understand`), shell completions,
  guard `uh init`/`launch` in filesystem root/home unless explicit, `--no-init` flag; publish GitHub
  repo, run CI, signed release + `SHA256SUMS`, live-test `uh update --apply`; evaluate Windows
  support or document Unix-only explicitly (sh dependency); CHANGELOG.
- **Acceptance:** CLI tests for flag order/guard; GitHub Actions green on macOS + Linux; update
  apply test against a prerelease with checksum; release notes.
- **Depends on:** none.

---

## Cross-cutting verification matrix

| Area | Current (0.1.1) | Needed next |
|---|---|---|
| Safety unit/CLI tests | Read-only plays, untrusted config, MCP project_map, custom play consent/trust | Sandbox escape tests, hook trust matrix, concurrency |
| Live model checks | Ollama `gpt-oss:20b`: tool call, resume, `test --fix`, 0.1.1 read-only smoke | Provider matrix (Anthropic, hosted compat, 2+ locals) |
| Observability | JSONL events, trace, play reports, doctor/status | Tokens/cost, retries, sandbox decisions, eval results |
| Benchmarks | Local fixture + 71 tests | `uh eval`, Terminal-Bench/Harbor adapter baseline |
| Release | Local commit, CI workflow file, no GitHub release | Published repo, green CI, signed checksums, live self-update |
