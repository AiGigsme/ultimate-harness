# Ultimate Harness — Action Item Blueprint (AIB)

**Baseline reviewed:** `uh` v0.1.0 (`4464316`) — 55 unit + 9 CLI tests, live Ollama checks  
**Blueprint date:** 2026-12-18  
**Releases:** v0.1.1 safety hotfix (P0, implemented) → v0.2.0 model/sandbox/evals (P1, implemented) → v0.3.0 orchestration/customization (P2, implemented); later releases through v0.29.0 are recorded in `CHANGELOG.md`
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

## P1 — v0.2.0: Model layer, sandbox, evals (implemented)

### AIB-P1-1 — Provider seam + profiles + native Anthropic adapter (`[x]`)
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
- **Implementation:** `src/provider.rs` (`ModelProvider` trait, `OpenAiCompatProvider`,
  `AnthropicProvider`, 13 built-in profiles + `custom`, `UserSelection` in
  `~/.ultimate-harness/model.json`, `resolve_target`, `resolve_api_key_for_target`); agent/wire loop
  switched to provider seam; `uh providers`, `uh model [name] --provider ID [--base-url URL]
  [--reset] [--json]`, `--provider`/`HARNESS_PROVIDER`; provenance in banner, `/status`, `uh status`,
  `uh doctor`; trust policy clears untrusted `provider` with warning.
- **Evidence:** unit profiles/resolution/selection roundtrip/Anthropic request shape & response &
  error/OpenAI+Anthropic SSE; CLI `providers_and_model_selection_and_anthropic_key_requirement`
  (profiles list, saved user selection, status provenance, reset, missing `ANTHROPIC_API_KEY` clear
  failure) and `anthropic_provider_scripted_roundtrip` (Anthropic wire body has top-level `system`/
  `max_tokens`, no OpenAI `choices`; model_call provider=anthropic tokens 9/4/13). Live local smoke
  uses default Ollama profile; hosted Anthropic live call not run (no API key in environment).
- **Depends on:** none (P0 effective-config policy already in place).
- **Status:** `[x]` Done

### AIB-P1-2 — Usage/cost, retries, context-window awareness (`[x]`)
- **Problem:** response `usage` ignored; no token/cost trace; fixed 60k-char budget; no retry/backoff;
  no context-overflow recovery; long tasks appear frozen while non-streaming request runs.
- **Action:** parse/log `usage` per model call and turn; `uh trace`/session summaries show tokens
  and optional cost from user price table; per-provider context limit; token-aware compaction;
  retry with backoff on 429/5xx/network transient errors (bounded, logged); detect context-overflow
  errors, compact once, retry; optional SSE streaming with incremental tool-call accumulation.
- **Acceptance:** scripted HTTP server tests for usage, 429 retry, overflow recovery, streaming
  chunks; trace JSON includes token totals; live local model smoke.
- **Implementation:** `Usage` parsing in both providers; `model_call` events (tokens, cost from
  `config.prices`, duration, retries, finish reason, stream flag, session totals); turn outcomes and
  launch footer/REPL `/usage`; session summaries/trace show tokens + cost; effective budget
  `min(max_context_chars, (context_tokens - max_output_tokens)*4)`; bounded retries on transport/
  408/409/429/5xx with exponential backoff + `retry` events; `complete_with_recovery` logs
  `overflow_recovery` and retries once after dropping old turns or truncating oversized current-turn
  messages; opt-in SSE accumulation for OpenAI + Anthropic (content deltas, fragmented tool-call /
  tool-use input JSON, finish reason, trailing usage). `--max-retries`, `--stream`, env/config
  equivalents. Trace formatter/session summaries render model_call/retry/overflow/token totals.
- **Evidence:** CLI `usage_cost_trace_and_429_retry` (429→200, retry event attempt=1 status=429,
  usage 11/7/18, cost exact 0.000078 for price 2/8), `sse_streaming_chunks_are_accumulated`
  (request stream=true, "Hello stream", trace total_tokens=7, stream=true),
  `context_overflow_compacts_and_retries_once` (tool result → 400 overflow → compact/truncate →
  retry → success, overflow_recovery + compaction events), provider SSE unit tests.
- **Depends on:** AIB-P1-1 (profile context limits); retry/usage core can land first.
- **Status:** `[x]` Done

### AIB-P1-3 — Sandboxed command execution backend (`[x]`)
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
- **Implementation:** `src/sandbox.rs` `SandboxPolicy`/`SandboxMode`/`ResolvedSandbox`
  (`auto|none|sandbox-exec|bwrap|docker`, `network`, `writable`, `image`), backend probing,
  fail-closed explicit missing backends; `exec::run_shell_sandboxed` with backend wrappers
  (sandbox-exec profile allowing only workspace/writable/temp//dev writes and denying network by
  default; bwrap --unshare-all/--share-net + binds; docker --network none + mounts); wired into
  `run_command`, `run_build`/`run_test`/`run_lint`, play command/verify steps, all trusted hooks,
  MCP execute tools; `--sandbox` / `--sandbox-network` on launch/build/test/verify/play run; config
  trust-gated; doctor sandbox check reports active policy + availability; status/banner show sandbox.
- **Evidence:** unit wrappers for all three backends + fail-closed test; CLI
  `sandbox_enforces_workspace_and_network_and_doctor_reports_it` — inside write succeeds; outside
  workspace write under sandbox-exec fails (no file, `outside: FAIL`); loopback connection succeeds
  with `--sandbox none` and fails under sandbox (exit 1); doctor check active=sandbox-exec; live
  binary `uh eval` read-only/custom/repair scenarios exercise default auto sandbox on macOS. Linux CI
  installs bubblewrap and probes `bwrap --ro-bind / / ...` (test skips if runner namespace probe
  fails). Docker daemon was unavailable in the dev environment (wrapper unit-tested, not live-run).
- **Depends on:** none; coordinate with P0 read-only/play command pipeline.
- **Status:** `[x]` Done

### AIB-P1-4 — `uh eval` + external benchmark adapters (`[x]`)
- **Problem:** 71 local tests + one fixture live check, but no multi-turn policy evaluation
  (τ²-bench) or Terminal-Bench baseline.
- **Action:** `uh eval [--suite NAME] [--json]` running scripted user/model/tool scenarios:
  approval denial, read-only, custom play consent, secret memory rejection, resume, compaction,
  tool-budget forced final, repair play, untrusted config. Each scenario has policy assertions and
  expected evidence; results saved optionally. Add Harbor/Terminal-Bench adapter/container recipe
  and a documented baseline run on a small task subset.
- **Acceptance:** `uh eval` suite deterministic offline in CI; JSON schema stable; benchmark
  adapter doc + smoke script; README “Status” cites eval numbers instead of only test counts.
- **Implementation:** `src/eval.rs` + `uh eval [--suite core] [--json] [--save] [--list]` running 9
  scenarios (52 checks): read-only, untrusted-config, approval-denial, custom-play-consent,
  secret-memory, resume-durability, compaction-on-resume, tool-budget-final, repair-play. Stable
  JSON report; `--save` writes `.harness/state/eval_result.json`; CI runs release
  `uh eval --json`; docs `docs/EVALS.md`; Terminal-Bench/Harbor recipe, wrapper and Dockerfile in
  `benchmarks/terminal-bench/`.
- **Evidence:** unit registry test; CLI `eval_suite_runs_offline_and_saves_report` (ok=true, 9/9,
  52/52, report saved); release `uh eval --json` 9/9 52/52. External Harbor/Terminal-Bench dataset
  run is not executed here (no Docker daemon/task dataset); adapter recipe documents required env,
  wrapper and baseline policy. τ²-bench-style policy assertions are embedded in eval scenarios.
- **Depends on:** P0 test patterns; can run in parallel with P1-1..3.
- **Status:** `[x]` Done

### P1 verification record

- Unit tests: **68 passed** (was 59; + provider resolution/Anthropic/OpenAI/SSE, sandbox wrappers,
  eval registry, config trust policy updates).
- End-to-end CLI tests: **19 passed** (was 12; + providers/model selection, Anthropic scripted
  round-trip, usage/cost/429 retry, SSE streaming, overflow recovery, sandbox enforcement/doctor,
  offline eval suite).
- Total: **87 tests**, `uh eval --json`: **9/9 scenarios, 52/52 checks**, `cargo fmt --check` clean,
  `cargo clippy --all-targets -- -D warnings` clean.
- Release binary: `uh 0.2.0` (~1.8 MiB). Live smoke against local Ollama `gpt-oss:20b` with isolated
  `HARNESS_HOME`: `uh providers --json` listed 13 profiles (`ollama` … `gemini`) and both API
  adapters; `uh status --json` reported `provider=ollama` (default), `context_tokens=32768`,
  `sandbox=sandbox-exec (network denied)`, stream=false, max_retries=2; `uh doctor --json` passed
  provider (`ollama` / `openai_compatible`), endpoint (2 models), model (`gpt-oss:20b` auto-selected),
  and sandbox (`active=sandbox-exec (network denied)`; sandbox-exec available, bwrap/docker
  unavailable because not installed/daemon not running) with only trust warn; `uh launch "Read
  src/main.rs ..." --read-only` made a real `read_file` tool call and answered in 9.15s, logging
  two `model_call` events totaling 5,652 tokens (2,723+48 and 2,847+34), and `uh trace latest`
  rendered provider/model/tokens/sandbox lines; source hash unchanged and no `target/` dir.
- Release `./target/release/uh eval --json` passed 9/9 scenarios and 52/52 checks. Docker backend
  wrapper is unit-tested but not live-run (Docker daemon unavailable in this environment); Linux
  bwrap is not live-run on this macOS host (CI installs bubblewrap and probes namespaces). Anthropic
  native adapter is verified by scripted wire tests, not a live hosted API call (no key present).

---

## P2 — v0.3.0: Customization, orchestration, polish (implemented)

### AIB-P2-1 — Configurable prompts, tools, and loop policy (`[x]`)
- **Signal:** SWE-agent (change prompts/tools/loop), OpenHands readable layers, mini-swe minimalism.
- **Action:** optional `.harness/prompts/system.md` / role prompts; `.harness/tools.json` custom
  command tools with JSON schema, trust + approval gating, timeout/cwd containment; loop policy in
  config (max steps, timeouts, retry, forced-final on/off, temp). Built-in defaults unchanged when
  files absent. Document extension API and template.
- **Acceptance:** tests for custom prompt override, custom tool execution approval/denial/trust,
  malformed manifests rejected; zero-config tests unchanged.
- **Implementation:** `context::build_system_prompt` appends `.harness/prompts/system.md` under a
  clearly labeled custom section; `tools.rs` `CustomTool`/`load_custom_tools`/`tool_definitions_for`
  exposes `.harness/tools.json` entries as `custom_<name>` with schema validation, duplicate/name/
  timeout/cwd/schema checks, shell-quoted `{{arg}}` template expansion, sandboxed execution with
  workspace-relative cwd, and Ask prompt/ReadOnly deny/Auto gate; `AgentSession::new` rejects
  malformed manifests before any model call and `complete` loads dynamic tool definitions. Config
  loop policy includes `forced_final`, `temperature`, and `timeout_secs` (trusted only; untrusted
  config resets with warning). `--role` on launch/build/test/verify/play run; repair/review plays
  default to `edit`/`review` roles.
- **Evidence:** unit custom manifest validation/expansion/sandboxed execution + context custom prompt
  test; CLI `p2_custom_tools_prompt_policy_and_validation` (schema+prompt in request, output
  `n=hello` returned to model, untrusted ask denial via stdin with denial sent to model, malformed
  manifest rejected before network, `forced_final=false` stops after budget with no final call);
  existing zero-config tests unchanged.
- **Depends on:** P1-1/P1-2 provider/usage hooks; P1-3 sandbox for custom tools.
- **Status:** `[x]` Done

### AIB-P2-2 — Model routing, campaign board, parallel worktree subagents (`[x]`)
- **Signal:** Citadel (routing, parallel agents, preserved progress), jcode.
- **Action:** role-based routing (`roles.plan/edit/review` → provider/model/budget); durable
  project campaign/task board under `.harness/tasks.jsonl` with `uh tasks`; `delegate` tool spawning
  child sessions in isolated git worktrees with max steps/budget, returning evidence, then parent
  review/merge gate. Conflict-aware worktree cleanup.
- **Acceptance:** scripted provider tests prove role selection; integration test creates parallel
  worktrees, completes two tasks, returns evidence, merges/cleans cleanly; failure/conflict path
  leaves parent intact; admin docs.
- **Implementation:** `Config.roles: HashMap<RoleConfig>` (`provider`, `model`, `base_url`,
  `max_steps`) applied after trust policy in `AgentSession::new` (untrusted roles cleared with
  warning); role provenance (`role:<name>`) shown for config-sourced provider/model/URL; `--role`.
  New `src/tasks.rs`: append-only `.harness/tasks.jsonl` replay board (`add_task`, `update_task`,
  `load_tasks`, `find_task`), worktree helpers (`create_worktree` at `.harness/worktrees/<task-id>`
  branch `uh/<task-id>`, `worktree_changed_files`, `commit_worktree` excluding `.harness`/
  `HARNESS.md`/`AGENTS.md`), and `merge_task` parent gate (requires `done` task + clean parent
  outside `.harness`; `git merge --no-ff --no-edit`; on failure runs `git merge --abort`, records
  conflict note, keeps worktree/branch and parent intact; on success removes worktree and deletes
  branch). `delegate` built-in tool validates mode, asks in `ask` mode, prevents ReadOnly,
  creates worktree + task record `in_progress`, runs child `AgentSession` (quiet, budgeted steps,
  optional role routing, inherited provider/model or role config, sandbox backend), records
  `done`/`failed` + result summary + session, commits child files, returns evidence including
  worktree/branch/session/steps/tool calls/tokens/changed files and merge command; `uh tasks
  list|show|add|set|merge [--json]` CLI.
- **Evidence:** unit `tasks::tests` (parallel worktrees coexist and merge/cleanup cleanly; conflict
  aborts with parent unchanged, worktree kept, conflict note recorded; dirty parent and non-done
  task refused); CLI `p2_role_routing_selects_configured_provider_model` (trusted role routes to
  Anthropic model `claude-plan`, request model asserted, trace provider/model asserted); CLI
  `p2_delegate_isolated_worktrees_evidence_and_merge_gate` (parent agent calls `delegate` twice;
  two isolated worktrees complete child write tasks; parent untouched; trace tool evidence contains
  `Delegated task` + `uh tasks merge`; merging both via `uh tasks merge --json` produces files in
  parent, cleaned_worktree true, tasks `merged`, worktrees removed).
- **Depends on:** P1-1, P1-2; P1-3 recommended isolation.
- **Status:** `[x]` Done

### AIB-P2-3 — Memory and session hardening (`[x]`)
- **Action:** `uh memory edit|forget`, retention/redaction policy for logs/checkpoints, optional
  session lock to prevent concurrent same-session resume writes, read-before-edit tracking with
  base hash enforcement for edit/write, optional semantic/summary compaction, file-checkpoint restore
  command.
- **Acceptance:** unit/CLI tests for forget/edit, secret redaction, lock contention, stale-base edit
  refusal, checkpoint restore; docs.
- **Implementation:** `memory::update_fact`/`forget_fact` + `uh memory edit|forget`; `util::
  redact_secrets` applied to every session event line in `memory::log_event` (credential-looking
  tokens replaced with `[REDACTED]`); per-session `.lock` files via `acquire_session_lock`/
  `release_session_lock` with stale PID cleanup, acquired in `AgentSession::new` before resume/new
  logging and released in `finish`/`Drop`; read-before-edit base-hash tracking stored in
  `.harness/state/reads/<session>.json` (sha2): `read_file` records SHA-256, `edit_file`/
  existing-file `write_file` require matching recorded hash (unread or externally changed file
  refused, error tells model to read again), successful writes refresh the recorded hash;
  `uh restore --list|<file> [--session] [--yes]` restores `.harness/checkpoints/<session>/<file>`
  with path/symlink checks + atomic write + overwrite confirmation; `uh gc` retention policy with
  config `retention_days`/`--days`/`--dry-run`/`--yes` removing old sessions/checkpoints.
  Optional semantic/summary compaction remains deferred (deterministic compaction + overflow
  recovery remain the supported behavior).
- **Evidence:** unit memory edit/forget/redaction/prune/lock tests; agent session lock contention
  test (second resume fails `already locked`, succeeds after finish); tools read-before-edit test
  (missing read refused, stale external change refused `changed on disk`, re-read + two edits with
  refreshed base succeed); CLI `p2_memory_edit_forget_gc_restore_global_flags_completions_and_guard`
  (memory edit/recall/forget, checkpoint restore + list, gc dry-run then delete, global reorder,
  completions, root guard). README/ARCHITECTURE/CHANGELOG documented.
- **Depends on:** none.
- **Status:** `[x]` Done

### AIB-P2-4 — CLI UX and release engineering (`[x]`)
- **Action:** accept global flags before subcommand (`uh --workspace X understand`), shell completions,
  guard `uh init`/`launch` in filesystem root/home unless explicit, `--no-init` flag; publish GitHub
  repo, run CI, signed release + `SHA256SUMS`, live-test `uh update --apply`; evaluate Windows
  support or document Unix-only explicitly (sh dependency); CHANGELOG.
- **Acceptance:** CLI tests for flag order/guard; GitHub Actions green on macOS + Linux; update
  apply test against a prerelease with checksum; release notes.
- **Implementation:** `reorder_global_flags` accepts global flags before subcommands; `uh
  completions bash|zsh|fish`; HOME/root scaffold guard in `init`/`launch` with `--no-init` and
  `--allow-home`; README/ARCHITECTURE explicitly document macOS/Linux support and Unix/`sh`
  dependency (Windows unsupported); `CHANGELOG.md`; CI uploads per-OS assets; repo/release/self-
  update in progress (see evidence).
- **Depends on:** none.
- **Status:** `[x]` Done
- **Evidence:** CLI `p2_memory_edit_forget_gc_restore_global_flags_completions_and_guard` (global
  `--workspace X understand --json` order, bash/zsh/fish completions, root init refusal, `--no-init`
  launch creates no HARNESS.md/AGENTS.md/config). Published public repo
  `https://github.com/AiGigsme/ultimate-harness`; CI run
  `https://github.com/AiGigsme/ultimate-harness/actions/runs/50358218821` green on Ubuntu (including
  bubblewrap install/probe and sandbox test) and macOS (Format, Clippy, Test, Release build, Smoke,
  Offline eval suite, artifact upload). Release
  `https://github.com/AiGigsme/ultimate-harness/releases/tag/v0.3.0` (not draft/prerelease) carries
  `uh-macos-aarch64` (2,009,152 bytes; Developer ID Application: Larry Grimes (525H784R3B),
  hardened runtime + timestamp signed; sha256 `b047d8f97d4b6feecd2abab1948028dad32570faa9996fc6904a00bbed6c1009`),
  `uh-linux-x86_64` (CI-built, 2,276,192 bytes; sha256
  `41ca4951ef7cc8982176f65353b7c6b609edf73b811fa88093777d190ec060e3`), and `SHA256SUMS`.
  Live self-update from the previously installed 0.2.0 binary: `uh update --check --json` reported
  current 0.2.0 / latest 0.3.0 with all three assets; `uh update --apply --json` returned
  `{"ok": true, "message": "Updated /Users/mackbook/.local/bin/uh from v0.2.0 to v0.3.0 (SHA-256 verified)"}`;
  installed `~/.local/bin/uh --version` is `ultimate-harness 0.3.0`, sha256 equals the signed macOS
  asset, codesign TeamIdentifier 525H784R3B, and installed `uh eval --json` passed 9/9 scenarios /
  52/52 checks.

---

## Cross-cutting verification matrix

| Area | Current (0.2.0) | Needed next |
|---|---|---|
| Safety unit/CLI tests | Read-only plays, untrusted config, MCP project_map, custom play consent/trust, sandbox workspace/network enforcement, cross-platform provider tests | Custom tool gating, concurrency, hook trust matrix |
| Live model checks | Ollama `gpt-oss:20b`: tool call, resume, `test --fix`, sandboxed read-only smoke; Anthropic scripted wire test | Hosted Anthropic/OpenAI live keys, provider matrix |
| Observability | JSONL events, trace tokens/cost/retries/overflow, play reports, doctor/status, eval reports | Cross-provider cost tables, routing budgets |
| Benchmarks | 87 tests + `uh eval` 9/9 52 checks + Terminal-Bench/Harbor recipe | External Terminal-Bench/τ²-bench dataset run + published baseline |
| Release | Local commit, CI workflow file, no GitHub release | Published repo, green CI, signed checksums, live self-update |

---

## Post-AIB — v0.4.0 "Trust & Flow" ergonomics fix (implemented)

**Problem accepted from review:** capabilities were gated behind too many separate consent desks
(untrusted default, trust + config auto + per-play/tool prompts), and sandbox defaults denied network
for normal dependency-fetching builds.

- **[x] One consent boundary — autonomy profiles.** Per-workspace profiles `plan | developer |
  locked` stored per-user in `trust.json` (`profiles` map; legacy trusted entries map to developer).
  `uh profile [plan|developer|locked] [--json]` shows/sets; `uh trust` = developer profile (project
  config/hooks/plays/tools/roles enabled + workspace edits/builds/tests/custom tools auto-approved
  inside sandbox); `uh trust --revoke` = locked. `--read-only` always plan; `--yes` per-run override.
- **[x] Collapsed duplicate prompts.** Trusted developer workspaces need no separate consent for
  custom plays/tools/roles/hooks; custom tools auto-pass in developer Auto; locked/untrusted keeps
  ask prompts; workspace containment, destructive blocks, read-only, read-before-edit still apply.
- **[x] Sandbox-aware build networking.** `sandbox.build_network` default `true`;
  `ResolvedSandbox::for_build(trusted)` allows network for trusted `run_build`/`run_test`/`run_lint`
  and built-in build/test/verify/fix/fix-tests command steps, while `run_command`, custom plays,
  custom tools, and locked workspaces stay network-denied unless `sandbox.network`/
  `--sandbox-network` explicitly opts in. Untrusted config resets sandbox policy as before.
- **[x] Visible policy.** Banner mode line shows `profile=… · approval=… · auto-edits=on/off ·
  sandbox=…`; `/status`, `uh status --json`, `uh doctor`, and `uh profile --json` report profile,
  effective approval, auto-edits, capability unlocks, trusted build network, and run_command network.
- **[x] Tests/evidence.** Unit tests for profile/trust boundary, profile-aware approval matrix,
  `for_build` network policy, and config trust/profile roundtrip. CLI
  `p4_developer_profile_one_boundary_and_trusted_build_network` proves: fresh workspace
  locked/ask/auto-edits-off; `uh trust` → developer/auto/auto-edits-on and all capabilities
  unlocked; a write_file tool call executes with **no `--yes` and no prompt**; `uh profile plan` →
  read-only with project config still trusted and write denied; `uh profile locked` → untrusted/ask;
  under a native sandbox a Makefile build fetching a local socket fails in locked profile and
  succeeds in developer profile via trusted build network. Offline `uh eval` 9/9 52 checks remains;
  82 unit + 24 CLI = 106 tests; fmt/clippy clean.

**Explicitly deferred (not gates, capability work):** concurrent/background campaign execution,
automatic skill synthesis/auto-memory distillation, MCP client support, real external benchmark
runs, UI/TUI editor surface.

### Post-AIB v0.4.0 release evidence

- CI run `https://github.com/AiGigsme/ultimate-harness/actions/runs/50390764600` green on
  `ubuntu-latest` (bubblewrap install/probe, sandbox tests, eval) and `macos-latest`.
- Release `https://github.com/AiGigsme/ultimate-harness/releases/tag/v0.4.0` assets:
  `uh-macos-aarch64` (Developer ID signed Larry Grimes / 525H784R3B, sha256
  `40daec13720c0ef6b58cdfcb45ce56e6eeb7a6e5296f79206478186531357274`), `uh-linux-x86_64` (CI-built,
  sha256 `37b7eeb5b79579ff1711982c5c6315d5dbc11bb7a0b854028d6f72d1062c19c5`), `SHA256SUMS`.
- Live self-update from installed 0.3.0: `uh update --apply --json` →
  `{"current":"0.3.0","message":"Updated /Users/mackbook/.local/bin/uh from v0.3.0 to v0.4.0 (SHA-256 verified)","ok":true}`;
  installed `uh --version` = 0.4.0, sha256 matches signed macOS asset, TeamIdentifier 525H784R3B,
  installed `uh eval --json` 9/9 scenarios / 52/52 checks.

### Post-AIB capability work v0.5.0 (MCP client + automatic learning)

- **[x] MCP client.** `.harness/mcp_servers.json` (`name`, `command`, `args`, `env`, `enabled`;
  validated, trusted workspaces only) starts external stdio MCP servers, performs
  `initialize` → `notifications/initialized` → `tools/list`, exposes tools as
  `mcp_<server>__<tool>` with schemas in model requests, routes `tools/call` through
  Ask/ReadOnly/Auto gating, caps/truncates results, and kills child servers on drop. Untrusted
  workspaces never launch repo-configured servers. Tested end-to-end with a real Python stdio MCP
  server in `tests/cli.rs::p5_mcp_client_and_automatic_learning` (schema `mcp_fake__echo` and result
  `echo:hi` reach the model; untrusted request omits MCP tools).
- **[x] Automatic skill synthesis + memory distillation.** `learn.rs` deterministically distills a
  session (goal, files touched, tools/commands, outcome) into `.harness/skills/learned-<id>.md` and
  a deduplicated, secret-checked memory fact (`distilled`/`session` tags). `config.auto_learn`
  (default true) runs on `finish` for tool-using auto-approved non-read-only sessions; explicit
  `uh learn [latest|SESSION] [--json]` and REPL `/learn`; outcome logged as `learned`. Tested in
  the same CLI test: auto-learned skill file + fact on finish, manual `uh learn latest --json`
  dedupes the fact and reports `tools_used` including `mcp_fake__echo`, and `uh skill list` shows
  the learned project skill.
- **Tests:** 84 unit + 25 CLI = 109 tests; offline `uh eval` 9/9 52 checks; fmt/clippy clean.
- **Still open:** concurrent/background campaigns (worktree delegate exists; orchestration is
  sequential per parent), external benchmark dataset runs, TUI/editor surface, automatic hosted
  MCP OAuth flows.

### Post-AIB v0.5.0 release evidence

- Release `https://github.com/AiGigsme/ultimate-harness/releases/tag/v0.5.0`:
  `uh-macos-aarch64` (Developer ID signed, sha256
  `f488dcdc89502624394ecee29cbae3df32450523dccec72b7419552e9e0754f9`), `uh-linux-x86_64`
  (CI-built, sha256 `9818d36ec97dfb528bbbb77b8f3a252a3375838bf22fb6ccdf1910cf7db54a23`),
  `SHA256SUMS`.
- Live self-update: installed 0.4.0 `uh update --apply --json` →
  `{"current":"0.4.0","message":"Updated /Users/mackbook/.local/bin/uh from v0.4.0 to v0.5.0 (SHA-256 verified)","ok":true}`;
  installed 0.5.0 sha matches signed asset, `uh eval --json` 9/9 scenarios / 52/52 checks.
- CI run 50393013116: Ubuntu green; macOS runner was still queued at release time (capacity delay).

### Post-AIB v0.6.0 capability work (concurrent campaigns + capability review)

- **[x] Concurrent/background campaigns.** `campaign.rs` + `uh campaign <task>... [--role]
  [--max-steps] [--concurrency 1-8] [--yes] [--background] [--sandbox] [--json]`: requires git repo +
  developer/--yes; pre-creates isolated worktrees/branches + board tasks; parallel worker threads run
  quiet budgeted child agents, commit changes excluding .harness/HARNESS.md/AGENTS.md, record
  done/failed evidence; parent untouched until `uh tasks merge`; `--background` detaches with a log
  in `.harness/state/campaign-<ms>.log`. Tested end-to-end with two parallel worktree children and
  content-routed scripted model; both merged cleanly.
- **[x] Capability inventory + review.** `uh capabilities [--json]` lists built-in/custom tools, MCP
  client configs, MCP server allowlists, skills incl learned, hooks, built-in/custom plays, roles,
  profile/sandbox, config flags. `docs/CAPABILITY_REVIEW.md` audits wired vs remaining capabilities.
- **Review result / remaining gaps:** external benchmark dataset runs, TUI/editor, hosted HTTP/OAuth
  MCP transports, remote cloud sandbox, persistent peer agent mailbox, semantic compaction/vector
  memory, Windows, multimodal/computer-use tools, live hosted provider matrix, hard token/cost caps.
- **Tests:** 84 unit + 26 CLI = 110 tests; offline `uh eval` 9/9 52 checks; fmt/clippy clean.


### Post-AIB v0.7.0 Control Room (admin dashboard)

- **[x] Local admin dashboard + JSON API.** `uh dashboard [--port 7788] [--workspace PATH]`
  (`src/dashboard.rs`) serves an embedded single-page Control Room on `127.0.0.1` only, guarded by
  a random per-run token (query or `X-UH-Token`). Overview shows profile/trust/approval/auto-edits,
  provider/model/endpoint with source provenance, context window, sandbox + network policy, counts,
  git state, latest session stats, API-key set/unset booleans. Tabs expose Live Trace, Controls
  (profile switches, user model selection, project config + sandbox forms, capabilities), Connections
  (MCP client server enable/disable with env redaction, hooks toggle, MCP server surfaces, skills/
  plays/roles), Campaigns (task board + merge/block), Memory & Skills (add/forget/compact facts, gc,
  learn latest), Diagnostics (run/save eval, update check, overview JSON). APIs listed in
  CHANGELOG/ARCHITECTURE. Secrets are never returned; test asserts non-leak and env redaction.
- **Tests:** new CLI test `p7_dashboard_control_room_api_and_ui` spawns the real server, verifies
  403 without token, HTML shell, auth-header use, profile/config/model/memory/tasks/MCP toggles,
  redaction, capabilities/skills/hooks/trace/eval/404 endpoints. Totals: 84 unit + 27 CLI = 111 tests;
  eval 9/9 52 checks; fmt/clippy clean.
- **Capability review update:** dashboard closes the "no visibility surface" gap; the remaining
  open items are external benchmark dataset runs, full-screen TUI/editor, hosted HTTP/OAuth MCP
  transports, remote sandbox backends, persistent agent teams, semantic/vector memory, Windows,
  multimodal/computer-use tools, live hosted provider matrix, hard token/cost caps.

### Post-AIB v0.7.0 release evidence

- CI run `https://github.com/AiGigsme/ultimate-harness/actions/runs/50399522116` green on
  `ubuntu-latest` (bubblewrap live sandbox tests + eval) and `macos-latest`.
- Release `https://github.com/AiGigsme/ultimate-harness/releases/tag/v0.7.0` assets:
  `uh-macos-aarch64` (Developer ID signed, sha256
  `3e50c4e13098d0470b96cb96adf210fe8f26f1c266375383e1c5ddec3be5854c`), `uh-linux-x86_64`
  (CI-built, sha256 `72f29980f3ef3e12b40a3c2f9216bdf56c11bbae517a25967157c86e0517b2c6`),
  `SHA256SUMS`. Covers v0.6.0 capability work + v0.7.0 Control Room.
- Live self-update: installed 0.5.0 `uh update --apply --json` →
  `Updated /Users/mackbook/.local/bin/uh from v0.5.0 to v0.7.0 (SHA-256 verified)`; installed binary
  hash matches signed asset, TeamIdentifier 525H784R3B, `uh eval --json` 9/9 52/52, and installed
  `uh dashboard --port 0` smoke test passed (overview 0.7.0 locked, 17 builtin tools, 7 skills, 7
  plays, unauthenticated API 403).

### Post-AIB v0.7.1 Control Room fix

- Overview `mcp_client_servers` and `hooks` were serialized as `{"Ok":n}` objects (displayed as
  `[object Object]`); now numeric counts plus `mcp_client_error`/`hooks_error` fields rendered in
  the card. Header got a live refresh badge + offline state; Overview notes 5s auto-refresh and
  clickable tabs; `uh dashboard --help` newline escaping fixed. Test asserts numeric counts.

### Post-AIB v0.7.1 release evidence

- CI run `https://github.com/AiGigsme/ultimate-harness/actions/runs/50403776666` green on
  `ubuntu-latest` + `macos-latest`; release
  `https://github.com/AiGigsme/ultimate-harness/releases/tag/v0.7.1` (`uh-macos-aarch64` signed
  sha256 `e37b7f762787c88601b810f50ea9d3e6d243d846a91130a4f707b3e88345666b`, `uh-linux-x86_64` sha256
  `82fe21fbbf407c5c4686179fe1b31153b1c8e5e20599862107af2face810bbe9`, `SHA256SUMS`).
- Live `uh update --apply --json` upgraded installed 0.7.0 → 0.7.1 (SHA-256 verified); installed
  eval 9/9 52/52; live dashboard smoke: overview 0.7.1, numeric counts (`mcp_client_servers`: 0,
  `hooks`: 0, `skills`: 8, `tasks`: 0, `mcp_client_error`: null), live badge present.

### Post-AIB v0.7.2 provider key hygiene

- `exec::SECRET_ENV_VARS` + `strip_secret_env` strip harness/provider credential env vars from all
  child shell commands (tools, builds/tests/lint, plays, hooks, custom tools). `mcp_client` strips
  them before applying the manifest's explicit `env` (so explicit env still works, parent keys never
  leak). Dashboard overview API-key booleans now cover all known provider keys including
  `XAI_API_KEY`; still set/unset only. README documents xAI/Grok setup + macOS Keychain workflow.
- Test `p8_child_commands_and_mcp_do_not_inherit_provider_keys`: scripted `run_command` and Python
  MCP server verify provider keys are scrubbed and explicit MCP env passes. 84 unit + 28 CLI = 112.

### Post-AIB v0.7.2 release evidence

- CI run `https://github.com/AiGigsme/ultimate-harness/actions/runs/50407050533` green on
  `ubuntu-latest` + `macos-latest`; release
  `https://github.com/AiGigsme/ultimate-harness/releases/tag/v0.7.2` (`uh-macos-aarch64` signed
  sha256 `315501867e64ab11c3c51b6542acf2ae42f914b89eb6730d4be418460ad8e8e2`, `uh-linux-x86_64` sha256
  `fe08963efbda601d55ad346f9a8b30d99a048b3b3be5b9c9ab0d3fb482ba06cf`, `SHA256SUMS`).
- Live `uh update --apply --json` upgraded installed 0.7.1 → 0.7.2 (SHA-256 verified); installed
  eval 9/9 52/52.

### Post-AIB v0.8.0 release evidence

- CI run `https://github.com/AiGigsme/ultimate-harness/actions/runs/50410641545` green on
  `ubuntu-latest` + `macos-latest`; release
  `https://github.com/AiGigsme/ultimate-harness/releases/tag/v0.8.0` (`uh-macos-aarch64` signed
  sha256 `7710afe14662a42271e40e4932f0450702baa43d48e7c9586577d7a3c8541082`, `uh-linux-x86_64` sha256
  `8aadbe99a5e7e0544a3be89f385264e66e00dc48dd67a461e05f82040d7c6a61`, `SHA256SUMS`).
- Live `uh update --apply --json` upgraded installed 0.7.2 → 0.8.0 (SHA-256 verified); installed
  `uh eval --json` 9/9 52/52. Installed smoke: `uh keys list --json` uses macOS Keychain by default;
  dashboard on ephemeral port with temp file-backend home exposes keys/hierarchy cards, `GET
  /api/keys` lists 11 keyed providers + local providers, `POST /api/keys` `grok` → provider `xai`
  (`XAI_API_KEY`, source stored) with no secret in response, remove works. macOS Keychain backend
  smoke verified with a temp HARNESS_HOME (set/list/remove, no file created, item deleted).

### Post-AIB v0.9.0 provider connection status + models

- `GET /api/models` + `uh models` probe hosted providers with stored/env keys and local Ollama
  without a key; return connected + models or structured `missing_key`/`missing_base_url`/
  `connection_failed` (redacted). Dashboard Controls adds Connection status card with green-dot
  chips for keyed providers and Ollama, auto-probe on open/save, model datalist + clickable chips,
  and immediate save-key connection test. Tests covered in p7 (/api/models success + failure) and
  p9 (`uh models` stored-key + Ollama + remove guidance); 84 unit + 30 CLI = 114.

### Post-AIB v0.9.0 release evidence

- CI run `https://github.com/AiGigsme/ultimate-harness/actions/runs/50416880213` green on
  `ubuntu-latest` + `macos-latest`; release
  `https://github.com/AiGigsme/ultimate-harness/releases/tag/v0.9.0` (`uh-macos-aarch64` signed
  sha256 `a5061ee030ac7b5a3ebf98504ba1648e64cc87a22193c93e5edd548991d9f3ba`, `uh-linux-x86_64` sha256
  `28f2e121590ec18360014ee7e8e67075dedbd0e11236e97719343b02d90887f9`, `SHA256SUMS`).
- Live `uh update --apply --json` upgraded installed 0.8.0 → 0.9.0 (SHA-256 verified); installed
  eval 9/9 52/52. Live dashboard smoke (installed 0.9.0, real background Ollama): Controls status
  chip `Ollama connected · 2 models`, model chips `gpt-oss:20b` / `qwen3.6:35b-a3b-64k`, status
  `Connected — 2 models available at http://127.0.0.1:11434/v1`, no browser console errors.
  `uh models --provider ollama --json` returns connected true count 2. Actual user key store was
  empty at diagnosis (`keys list` set: []) — user needs to click Save key after restart.

### Post-AIB v0.9.1 Keychain hang fix

- Root cause of user's stuck "Saving key…": dashboard launched from Terminal gives `/usr/bin/security
  add-generic-password -w` a controlling tty; its password prompt reads `/dev/tty` (ignoring our
  stdin pipe), leaving orphan security processes waiting. Fixed in `credentials.rs::keychain_set` by
  calling `security -i` and sending `add-generic-password ... -U -X <hex>` over stdin (no tty
  prompt, no secret in argv, exits on EOF). Verified via real pty-forked dashboard with temp
  HARNESS_HOME: POST /api/keys returned in 0.049s, source stored, key not echoed, remove=true.

### Post-AIB v0.9.1 release evidence

- CI run `https://github.com/AiGigsme/ultimate-harness/actions/runs/50419105480` green on
  `ubuntu-latest` + `macos-latest`; release
  `https://github.com/AiGigsme/ultimate-harness/releases/tag/v0.9.1` (`uh-macos-aarch64` signed
  sha256 `bd14342eb3f299a7317a2edc6612ffa3da4f5480449516971479c82c29d08c14`, `uh-linux-x86_64` sha256
  `fa9465cd6385b78c0b73c354bab0367fa4f2cd992b89b24504faef91ae4ebbd1`, `SHA256SUMS`).
- Live `uh update --apply --json` upgraded installed 0.9.0 → 0.9.1 (SHA-256 verified); installed
  eval 9/9 52/52. Pseudo-terminal dashboard + macOS Keychain temp-home smoke: POST /api/keys 0.049s,
  source stored, no secret echo, remove true. Killed two orphaned `security add-generic-password -w`
  processes from the user's stuck 0.9.0 dashboard; user restarts dashboard to pick up 0.9.1.

### Post-AIB v0.9.2 model dropdowns

- Dashboard Model/provider card Model field changed to `<select id="mModelSelect">` populated on
  provider probe with available models (12 xAI Grok models / running Ollama models), synced to
  hidden `mModel` for save; saved values not in the list kept as `(saved)` options. Hierarchy
  Director/Worker model fields are dropdowns (`hDirModelSelect`, `hWorkerModelSelect`) probed from
  their providers, synced to hidden inputs; provider change reprobes models. Tested JS syntax and
  live browser smoke with real xAI key (12 options) and Ollama.

### Post-AIB v0.9.2 release evidence

- CI run `https://github.com/AiGigsme/ultimate-harness/actions/runs/50421826522` green on
  `ubuntu-latest` + `macos-latest`; release
  `https://github.com/AiGigsme/ultimate-harness/releases/tag/v0.9.2` (`uh-macos-aarch64` signed
  sha256 `97d5f8cdb0d879bd742fc85d581e083dfa64df3d6b1578b932ea3583347250b0`, `uh-linux-x86_64` sha256
  `c64b1b0567049eaa3324b895e704fb67fbb7a3bd603ba1c1169c13eec2586112`, `SHA256SUMS`).
- Live `uh update --apply --json` upgraded installed 0.9.1 → 0.9.2 (SHA-256 verified); installed
  eval 9/9 52/52. Real-key browser smoke: Grok chip connected 12 models at api.x.ai/v1; model
  dropdown listed 12 Grok models; hierarchy worker prefilled ollama:gpt-oss:20b with 2 Ollama model
  options; no console errors. Fixed prior onProviderChange null datalist ref and cleared stale model
  on provider switch. Save user model auto-writes hierarchy side (hosted=director, local=worker)
  preserving other side; empty hierarchy prefilled from selection.

### Post-AIB v0.9.3 HTTPS body fix

- Root cause of user's HTTP 400 `EOF while parsing a value at line 1 column 0`: `https_via_curl`
  ran `curl -X POST` with body written to stdin but omitted `--data-binary @-`, so curl sent an empty
  POST body. GET `/models` was unaffected (hence connection/12 models worked; launch failed). Fixed
  by adding `--data-binary @-` when body.is_some(). New p11 test uses a fake curl in PATH to assert
  args and captured JSON body; live xAI check verified.

### Post-AIB v0.9.3 release evidence

- CI run `https://github.com/AiGigsme/ultimate-harness/actions/runs/50431258561` green on
  `ubuntu-latest` + `macos-latest`; release
  `https://github.com/AiGigsme/ultimate-harness/releases/tag/v0.9.3` (`uh-macos-aarch64` signed
  sha256 `0cb2a65f2191293354309835dfa52558a588fd6cb5df327a5183b471c080b79f`, `uh-linux-x86_64` sha256
  `564da16551916fc51bd81774afa18f8531e90a9ac8cfecf2bd66ad886a2f081d`, `SHA256SUMS`).
- Live `uh update --apply --json` upgraded installed 0.9.2 → 0.9.3 (SHA-256 verified); installed
  eval 9/9 52/52. Live xAI Grok launch from release build in temp workspace returned `OK` (fix
  confirmed end-to-end). New p11 fake-curl test asserts `--data-binary @-` + non-empty JSON body.

### Post-AIB v0.10.0 Visual Orchestration

- **[x] PC Mind Map:** dynamic PC scan, interactive constellation, green-dot connected status,
  select/deselect targets persisted for Orchestrator.
- **[x] Orchestrator:** director-model chat + structured JSON plan generation with selected target
  context; conversation/plan state persisted per-user.
- **[x] Constructor:** worker-model background build of plan tasks in fresh git project via campaign
  worktrees + auto-merge; status/log/tasks polled in panel.
- **[x] Sandbox panel:** connected resource cards + safe-testing/real-work presets + profile and
  sandbox policy switches + MCP/hook toggles.
- **Tests:** p12 end-to-end dashboard test covers map scan/select, sandbox presets, director chat +
  plan with scripted route, worker constructor auto-merge and constructed file. 85 unit + 32 CLI = 117.

### Post-AIB v0.10.0 release evidence

- CI run `https://github.com/AiGigsme/ultimate-harness/actions/runs/50447326646` green on
  `ubuntu-latest` + `macos-latest`; release
  `https://github.com/AiGigsme/ultimate-harness/releases/tag/v0.10.0` (`uh-macos-aarch64` signed
  sha256 `473889eef41fe3a49b7398dbbcd96916cd57db4c0a7161751de300561f89d673`, `uh-linux-x86_64` sha256
  `0ca297d37bec9232e773e94d21f83cf7dc972c0a65000051fc9d3b75c0268c12`, `SHA256SUMS`).
- Note: first CI run 50447027736 failed `p12` on Ubuntu because fresh constructor project had no
  repo-local git identity for worker commits (macOS used global identity); fixed in 52a6908 by
  configuring repo-local fallback user.name/user.email before initial commit; re-run green.
- Live `uh update --apply --json` upgraded installed 0.9.3 → 0.10.0 (SHA-256 verified); installed
  eval 9/9 52/52. Browser smoke (real hierarchy director xai:grok-4.20-0309-non-reasoning /
  worker ollama:gpt-oss:20b in trusted uh-playground): Orchestrator/Constructor route dots green
  `connected · 12 models` / `connected · 2 models`, PC Mind Map rendered 89 projects / 6 domains
  with `Connected to Orchestrator` badge and canvas 1132x1276, Sandbox showed developer/trusted +
  backend availability + resource rows + switches, zero console errors.

### Post-AIB v0.10.1 Constructor no-change honesty

- After a live 6-task gpt-oss:20b construction reported `merged 6` but only 2 tasks had commits (4
  tasks `committed: no changes`, worktrees pruned), fixed `run_constructor_job` to check
  `rev-list --count HEAD..branch`; zero-commit done tasks become plan status `no_changes`, increment
  `empty`, skip merge, clean worktree/branch, and force job `partial`. Added ConstructorJob.empty
  (serde default); UI displays `empty N` and warns on no_changes; constructor task prompt explicitly
  requires real file edits via write_file/edit_file instead of describing a plan.

### Post-AIB v0.10.1 release evidence

- CI run `https://github.com/AiGigsme/ultimate-harness/actions/runs/50449241389` green on
  `ubuntu-latest` + `macos-latest`; release
  `https://github.com/AiGigsme/ultimate-harness/releases/tag/v0.10.1` (`uh-macos-aarch64` signed
  sha256 `9f4e716a56b9a95b3f06c01da8381d3d7808777844067e340942159a7ecd3954`, `uh-linux-x86_64` sha256
  `f5552b909401a318b63f1f29a9af03d05c5134e1ca07daf11b61e5de15f2e43a`, `SHA256SUMS`).
- Live 6-task construction inspection: `/Users/mackbook/uh-constructs/uh-skill-harness` git log showed
  only 2 real task branches (`demo_runner_cli.py`, `SKILL_MAPPING.md`); 4 tasks had `committed: no
  changes` yet old constructor reported merged 6. v0.10.1 fixes accounting + worker prompt.
- Live update installed 0.10.0 → 0.10.1 SHA-256 verified; installed eval 9/9 52/52.

### Post-AIB v0.10.2 Live Trace unified

- `/api/live` + Live Trace UI now auto-refresh unified events from Orchestrator chat/plan,
  Constructor log, live worker sessions in constructed project `.harness/worktrees/*/.harness/sessions`,
  and recent workspace sessions, with source filter/live badge/status metadata. p12 verifies live
  view includes orchestrator chat/plan + constructor Merged task events.

### Post-AIB v0.10.2 release evidence

- CI run `https://github.com/AiGigsme/ultimate-harness/actions/runs/50451270823` green on
  `ubuntu-latest` + `macos-latest`; release
  `https://github.com/AiGigsme/ultimate-harness/releases/tag/v0.10.2` (`uh-macos-aarch64` signed
  sha256 `f67ba13fc1eebd1168244579e9118e189a7aa1e87ef8271b258e6f83c59eb878`, `uh-linux-x86_64` sha256
  `436d767f935032bc5163475365da4e9939922388b967b99278a641dfde679f4f`, `SHA256SUMS`).
- Live update installed 0.10.1 → 0.10.2 SHA-256 verified; installed eval 9/9 52/52. User's running
  dashboard job (v2 with qwen3.6:35b) was not restarted; note to let constructor finish before
  restarting dashboard to load unified Live Trace.

### Post-AIB v0.11.0 release evidence

- CI run `https://github.com/AiGigsme/ultimate-harness/actions/runs/50452354677` green on
  `ubuntu-latest` + `macos-latest`; release
  `https://github.com/AiGigsme/ultimate-harness/releases/tag/v0.11.0` (`uh-macos-aarch64` signed
  sha256 `3952bbbf1b8ca6b384e5cf2cc21c8fcc1c9c2e850b810497ffab56d2cd11924c`, `uh-linux-x86_64` sha256
  `15acc5e64a171d2428fef32a4c1c6fffd62ee81194bb8e8cd8234c74aec66ab5`, `SHA256SUMS`).
- Live update installed 0.10.2 → 0.11.0 SHA-256 verified; installed eval 9/9 52/52. User's v2
  qwen3.6 construction ended partial 4 merged / 2 no_changes; Manager loop released for next run.

### Post-AIB v0.12.0 Manager verification gate

- Manager now runs detected test command in sandboxed worktree before merging; failing tests become
  Manager/worker retry feedback; non-passing work is never merged (worktree kept after final failure);
  job tracks verified/verify_failed and UI shows them. p13 test validates failing attempt retry and
  passing merge; 118 tests.

### Post-AIB v0.12.0 release evidence

- CI run `https://github.com/AiGigsme/ultimate-harness/actions/runs/50455654572` green on
  `ubuntu-latest` + `macos-latest`; release
  `https://github.com/AiGigsme/ultimate-harness/releases/tag/v0.12.0` (`uh-macos-aarch64` signed
  sha256 `4cf1d785f229b52465dad5f8209bf01c94643c404e3712261b379fffc58d7be1`, `uh-linux-x86_64` sha256
  `e9ac7572e967eda58d4814920e5249c6b2978d64ea91878f1771624a3e35bacd`, `SHA256SUMS`).
- Live update installed 0.11.0 → 0.12.0 SHA-256 verified; installed eval 9/9 52/52.

### Post-AIB v0.12.0 public-readiness polish

- Public repo metadata: description/topics set on GitHub; README now has CI/release/license badges,
  prebuilt release install instructions with SHA-256 verification (macOS arm64 + Linux x86_64),
  fixed stale environment-only key wording, and a concise current Status section. Added
  SECURITY.md, CONTRIBUTING.md, CODE_OF_CONDUCT.md, issue/PR templates, dependabot, and CI
  permissions/concurrency/tag triggers. License MIT. No secrets tracked (test fixtures are obvious
  fake tokens).
