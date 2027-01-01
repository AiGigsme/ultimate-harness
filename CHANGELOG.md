# Changelog

## Unreleased — external company harnesses, scheduler and loop safety

### Company loop safety fixes, round 2

- **Live runs are never "recovered":** each run has an owner lock held by the process executing it;
  only runs whose owner is gone are marked `interrupted`. Previously a second `run tick`/`run wake`
  failed a healthy run and started a duplicate. Claims re-check admission under the state lock, and a
  tick that loses a race skips the wake instead of aborting.
- **Process agents cannot touch company data:** the sandbox is rooted at the task workdir and the
  company home is hidden. `uh company mcp` still works inside it through a per-run socket.
  **Behavior change:** scripts that read or wrote `$UH_COMPANY_HOME` directly must use the tools.
- **Process agents start in their task folder on Linux** (they started in the company home).
- **`run cancel` stops the worker** and the run stays `cancelled`; its tools are refused from then on.
- **Abandoned routine tasks no longer block the routine:** closed when the routine is next due.
- **Crash retries are bounded:** 4 crashes in a row block the task (or cancel a routine task).
- **Dashboard JSON redacts agent credentials** like the agent tools do.
- **Tests and dependencies:** 7 new tests (482 total); `libc` 0.2.192; README, SECURITY, CONTRIBUTING
  and company docs brought up to date.

### Memory history search helper (self-improve proposal implemented)

- **`memory::search_history(paths, query, max_results)`**: case-insensitive substring search over persisted
  session JSONL events, newest sessions first, results truncated to 500 chars.
- **Agent/MCP tool `search_history`** (read-only): `{"query": "...", "max_results": 20}` returns matching
  event lines; included in `mcp_read_tools`.
- Unit test covers newest-first ordering, limit, empty query, and no matches.
- This was the top self-improve pick; the automated Constructor job failed first on nested-sandbox
  base verification (fixed above) and then on a hallucinated helper name in the research proposal, so
  the change was implemented and verified directly in live + synced to the self copy.

### Self-improve nested-sandbox verification fix

- **Base verification no longer fails on macOS Seatbelt nesting:** Constructor/self-verify wraps
  `cargo test` in a sandbox; the company process-harness E2E tests then tried to launch a second
  `sandbox-exec`, which Seatbelt rejects (`sandbox_apply: Operation not permitted`). Sandbox
  wrappers now set `UH_UNDER_OS_SANDBOX=1` (sandbox-exec and bwrap) and the company process-harness
  E2E tests skip **only when already inside a UH sandbox** (host `cargo test` still runs all of
  them). Verified `cargo test --test company` 25/25 on host and `uh self verify` passed.

### Self-improve action card UX

- **UH's pick today** now shows explicit state: **not built yet**, **plan ready**, **building now**, or **✓ built / already added**.
- Once a proposal's build is complete (or UH already has it), the top pick card **auto-collapses** into a one-line
  `<details>` summary; expand to see why/evidence. The proposed-improvements list shows the same built state and
  disables duplicate Build buttons.
- While a build is in process (plan created or Constructor running), the top card stays open and the **next step
  pulses**: `Next step: Open Constructor → Start Construction` when the plan is ready, or
  `Open Constructor — build running` with step progress while it runs.

### Skill Tree tab + scheduled tick

- **Dashboard tab:** `Skill Tree` after Builds opens the generated carousel-disk encyclopedia from
  `~/uh-constructs/rust-skilltree/site/index.html` via `GET /skilltree/ui` (token-gated), shows
  registry stats/next skill from `GET /api/skilltree`, and has **Run tick + build (poteto)**
  (`POST /api/skilltree/tick` → `skilltree tick --builder uh` + `skilltree render`) and
  **Render UI** (`POST /api/skilltree/render`) buttons.
- **Schedule:** `rust-skilltree` is registered in `~/.ultimate-harness/builds.json` with the run
  command `./target/release/skilltree tick --builder uh && ./target/release/skilltree render`; each
  tick scaffolds one standalone crate and hands it to a UH agent (poteto-mode) to implement, test,
  and verify for real, then re-renders the encyclopedia. The Builds scheduler writes/loads
  `launchd/com.uh.build.rust-skilltree.plist` and runs it **daily at 3:00 AM**.
- **First crate:** running the tab's tick scaffolded `crates/ag-401-ai-agency-freelancing`
  (`scaffolded`, `cargo test` passes); 75 skills remain planned in `registry.json`.

### pstack / poteto-mode integration (unreleased)

- **Vendored toolkit:** `vendor/pstack/` carries the MIT-licensed cursor/plugins pstack Markdown
  (60 `SKILL.md` files, 22 playbooks, 24 principles) plus `UH-POTETO-MODE.md` (the UH-adapted
  main mode with workspace tool mappings).
- **Built-in skill:** `poteto-mode` in `src/skills.rs` includes `vendor/pstack/UH-POTETO-MODE.md`
  via `include_str!`; it is indexed like other built-ins and loadable via `load_skill`.
- **Dashboard:** the Overview main view renders a pstack card; the Orchestrator has a **🍥 Poteto mode** toggle above the goal box that sends `poteto: true` to chat/plan, injects `POTETO_MODE_PROMPT` (pstack playbooks + proof against the real artifact), and marks the plan `require_tests = true`. The tab formerly labelled Controls is now **Model Control** (IDs unchanged); the Lifecycle JS handlers (`loadLifecycle`, `lifecycleDecideAll`, `lifecycleDecide`) restored after being dropped in the Mind-edge cleanup.

### Mind proposed-edge review cleanup (dashboard)

- **Control Room → Memory & Skills → Proposed edges:** separates **scored Attractor
  proposals** (basis + score + confidence + created date, with plain-language
  relationship meaning) from **unscored research links** (the bulk Candidate→Gap/Theme
  links from self-improve research), which are hidden in a collapsed section grouped by
  target gap/theme.
- Explains that edges are **Mind graph links, not commands/approvals/builds/trades**;
  Confirm = meaningful link, Reject = noise/duplicate and stops that pair from being
  re-proposed.
- Adds **Reject unscored research links** and per-group **Reject group** cleanup
  buttons (existing per-edge Confirm/Reject remain); removes the risky “Confirm all”
  button. API `/api/mind/proposals` now includes `from_kind`, `to_kind`, `created` and
  `last_reinforced`.


### Company loop safety fixes (review follow-up)

- **Crash recovery + cancel:** `tick_once` now calls `recover_interrupted_runs`: stale `queued`/
  `running` runs are marked `failed` (`failure_code: interrupted`), claimed wakes are closed, task
  checkouts are released, and open tasks get a `retry` wake. Operators can also run
  `uh company run cancel <runId> [--reason R] [--retry]` to cancel a stuck run and release its
  wake/checkout (retry optional).
- **Failed-run retries:** non-configuration failures automatically enqueue a `retry` wake (up to
  3 retries / 4 attempts). After retries are exhausted, an open routine task is cancelled with a
  clear resolution so the routine's overlap policy fires again on the next schedule.
- **Budget enforcement for unpriced models:** unpriced token usage is accounted with a conservative
  fallback estimate (`$1/M` input, `$4/M` output = `100`/`400` cents per million tokens) and recorded
  as `estimated` with billed cents; budget checks also count legacy unpriced token events. A 1-cent
  budget now blocks further runs after a large unpriced run.
- **Subscription billing:** Claude/Codex subscription runs record any reported equivalent value in
  `cost_cents` but set `billed_cents: 0` and `cost_status: included`, so they do not consume the
  metered company/agent budget.
- **Built-in scheduler loop:** `uh company run loop [--interval SECS] [--max-ticks N] [--json]`
  (alias `daemon`/`watch`) ticks the scheduler and sleeps between ticks; `--max-ticks` bounds runs.
- **Agent secret redaction:** `flywheel_me`, `list_agents` and `get_agent` redact `api_key`/
  token/secret/password fields plus `env` and `headers` values from harness config before returning
  agent data; safe fields such as model/command remain visible.
- **External harness timeouts:** child stdin is written asynchronously, children are spawned in
  their own process group, timeouts kill the whole group, and lingering background processes holding
  stdout/stderr open are stopped after a short grace instead of blocking the run.
- **Emulator temp-dir race:** deterministic and director emulator tests now include a process-local
  atomic counter in the temp directory name, so parallel `cargo test` runs cannot share/remove each
  other's state.
- **Safety hardening:** `command_risk` normalizes quotes/separators/nested shells and catches
  reordered `rm` flags, protected-path recursion, `sudo`/`doas`/`pkexec`/`su` escalation, block-device
  writes, disk formatting, fork bombs, kill-all and chmod/chown/mv root variants. `uh bench`/verify
  chain sandbox resolution now fails closed instead of falling back to an unsandboxed context, and
  `self_improve::PROTECTED` covers `src/company/*` (plus a company prefix guard).
- **Stage-1 sandbox hardening:** `process` harnesses now run inside the UH OS sandbox rooted at
  the company home (task workdir/shared/company MCP state writable, rest of HOME hidden; default
  `sandbox: auto`, `network: false`; fail closed when auto resolves none unless `sandbox: "none"` or
  `allowUnsandboxed: true`; `sandboxWritable`/`network` config). Vendor CLI harnesses
  `claude_local`/`codex_local` require explicit `config.allowUnsandboxed: true` because they spawn
  outside the UH sandbox. Removed the legacy unsandboxed `hooks::run_event` and
  `exec::run_shell`/`run_shell_full` helpers (tests call `run_event_in`/`run_shell_sandboxed`
  explicitly).
- **Stage-2 completion:** company runs load price tables from user-level
  `<harness_home>/config.json` (and trusted project `.harness/config.json`, overriding user prices)
  for `uh_local` and external harness token usage; unbounded `run loop` logs transient tick errors
  and continues; `run service install|uninstall|status [--interval SECS] [--print] [--json]` manages
  a macOS launchd LaunchAgent or Linux systemd user unit logging to `<company-home>/logs/loop.log`;
  CI concurrency only cancels superseded pull-request runs (main/tag runs keep macOS/Linux results).
- **Tests:** full suite 475 tests (372 unit incl. 63 company; 75 CLI; 19 company end-to-end;
  2 emulator; 1 integration; 6 property). New end-to-end coverage for crash recovery + cancel,
  failed-run retry + routine recovery, unpriced-token budget cutoff, `run loop`,
  process-harness timeout/background-process kill, process-harness sandbox write confinement,
  vendor `allowUnsandboxed` gate, user price-table pricing, and service print/status; unit
  coverage for harness timeouts, redaction, command risk, and launchd/systemd unit rendering.

Adds M1 external harnesses to `uh company` alongside the built-in `uh_local` loop:

- **`claude_local`:** spawns Claude Code with `-p --output-format stream-json --verbose`, system
  charter via `--append-system-prompt`, permission mode, model/effort/max-turns/max-budget, allowed
  `mcp__flywheel` tools (code tools only with `codeAccess`), default `Bash` denial, per-run
  `--mcp-config` generation, `--strict-mcp-config --setting-sources project`, previous-session
  resume for the same task (fallback to fresh run when resume produces no records), and stream-json
  parsing for `session_id`, model, `apiKeySource` billing, per-message usage and `total_cost_usd`.
- **`codex_local`:** spawns `codex exec --json --skip-git-repo-check --ignore-user-config -C workdir`
  with never-approval policy, `workspace-write`/`read-only` sandbox, network/writable-roots config,
  model and reasoning effort, `-c mcp_servers.flywheel.*` pointing at the per-run company MCP
  server, `codex resume <session>` for follow-up runs, and JSONL parsing for thread id, agent
  messages, failures and turn usage; `codex login status` detects subscription vs API billing.
- **`process`:** runs `config.command` + `args` in the task workdir (optional relative `cwd`), pipes
  the run prompt on stdin, passes company identity env (`UH_COMPANY_*` / `FLYWHEEL_*`), supports
  per-agent `env` and `timeoutSec` (0 = 24h), returns stdout tail as summary and first stderr line
  as failure detail.
- **`http`:** POST/PUT JSON run context (`runId`, company/agent/task ids, prompt, system prompt, API
  url/key/run-id header) to `config.url` with custom headers; maps 429 to `provider_quota`
  (retry-after), 5xx to `transient_upstream`, and parses JSON `summary` / `usage` / `costCents` /
  `result` responses with malformed-shape errors.
- **Shared behavior:** external adapters inherit only an allowlisted env (provider keys removed
  unless `config.env`), receive per-run keys validated by the company MCP server, and availability
  is checked at hire/task-creation/admission (`is_configured`; missing binaries refuse wakes with
  `no_harness`). Executor dispatches non-`uh_local` runs to `src/company/harness.rs`, records
  provider/model/session/usage/billing and cost statuses (`reported`/`included`/`unpriced`).
- **CLI/API:** `uh company agent hire --harness uh_local|claude_local|codex_local|process|http`
  with `--harness-config JSON`, `--command`, `--args`, `--cwd`, `--url`, `--method`, `--headers`,
  `--permission-mode`, `--code-access`, `--sandbox` (plus existing `--model`/`--timeout`/`--billing`
  etc.); `uh capabilities` lists supported harness kinds.
- **Tests/docs:** 7 harness unit tests (config validation, CLI args, stream parsers, env identity,
  availability) and 4 company end-to-end tests (process env/stdin/args + key hash; no-harness gate,
  process failure and HTTP webhook; fake Claude CLI updating a task through MCP; fake Codex CLI
  args/usage/billing); full suite 482 tests on main (373 unit + 75 CLI + 25 company + 2 emulator +
  1 integration + 6 property). Docs updated in `docs/COMPANY.md`, `docs/ARCHITECTURE.md`, README.

### Hardened `diesel.parts` emulator

- **More realistic world:** deterministic ±5% daily demand noise; 5 measures incl
  `cumulative-net-usd`; draft storefront with review changes (trust/SEO/free shipping) before
  approval; 2-day payment-provider checkout outage (HTTP 500) fixed by checkout release 2; 6-day
  A/B experiment (3 samples/variant, outage/stockout zeros remain in the data) deciding B by median;
  goal requires daily net ≥ $150, 3 consecutive profitable days and cumulative profit ≥ $0 (startup
  losses recovered).
- **Operational realism:** inventory starts at 32 units, low stock at ≤ 12 triggers a restock task,
  and a day-12 stockout loses 6 orders until a 240-unit purchase order arrives (2-day Midwest lead
  time); refunds (10% of orders without returns policy, 3% with it, +$8 fee) and support tickets
  (8% without support center, 3% with it, +2 on stockout/outage, $6 each) push returns-policy and
  support-center fixes; a day-12 supplier price shock (Midwest parts cost 1.35x) triggers a switch
  to `northstar-parts` (1.12x) + 10% catalog reprice with price elasticity; paid ads use
  diminishing-returns traffic (`25 * sqrt($/day)`), so $160/day yields ROAS 3.27 and is cut to
  $60/day yielding ROAS 6.55.
- **Tool-grounded scripted team:** the model server no longer reads hidden `World` state;
  Maya/Ada/Devon read `external-feedback`, `diesel-site-spec` and `inventory-order` via
  `list_documents` / `get_document`, write purchase orders/spec revisions via `upsert_document`,
  author an `outside-world-reporting` skill, use `request_review` / `request_task_changes` then
  approve, and react to outage, stockout, supplier, support and ROAS signals. Goal met on day 19
  ($276.14/day, 6-day streak, cumulative $219.88); final totals 48/48 tasks, 95 readings, 3
  documents, $119 refunds, 7 support tickets, $440 ad spend, 1 stockout day/6 lost orders, 1
  restock order.
- **Optional APIs:** `DIESEL_EMULATOR_DIRECTOR_URL` (+ `DIESEL_EMULATOR_DIRECTOR_API_KEY`) POSTs a
  per-day world/company snapshot and accepts JSON shock events (`demand_shock`, `cost_shock`,
  `ad_efficiency`, `refund_wave`, `support_wave`, `inventory_loss`, `checkout_outage`) applied to
  that day and surfaced in `external-feedback`; `DIESEL_EMULATOR_LLM_BASE_URL` /
  `DIESEL_EMULATOR_LLM_MODEL` / `DIESEL_EMULATOR_LLM_PROVIDER` points `uh_local` agents at a real
  Ollama/OpenAI-compatible API instead of the scripted model server; `DIESEL_EMULATOR_MAX_DAYS`
  bounds runs. `EmulatorOptions`/`run_diesel_parts_emulator_with_options` expose the same hooks
  programmatically.
- **Regression tests:** deterministic run asserts day ≤ 20, net ≥ target, cumulative ≥ 0, streak
  ≥ 3, goal met, headline B, outage days ≥ 2, review changes ≥ 1, skills ≥ 1, stockout days ≥ 1,
  lost orders ≥ 1, restock orders ≥ 1, refunds > 0, support tickets ≥ 1, ad spend > 0, final ad
  budget ≤ $100, supplier `northstar-parts`, repriced, final inventory > 0, readings ≥ 90, tasks
  ≥ 45 all done; a second test injects a day-10 demand shock through a local director API and
  asserts success by day 25 with `director_events == 1`. Docs updated in
  `docs/DIESEL_PARTS_EMULATOR.md`, `docs/COMPANY.md`, `docs/ARCHITECTURE.md`, README.

## v0.30.0 — `uh company` M1a/M1b loops (55 tools), routines/skills/goals/experiments + diesel.parts emulator

Adds the loop-complete M1a/M1b tools, scheduler jobs, CLI/operator commands and a Rust emulator
test app on top of the M0 company add-on and v0.28.3 safety fixes.

### M1a: loop-complete tools

Tier-1 loop tools from the Flywheel port plus the wake/transition machinery that lets agents keep
work moving without a human initiating each run:

- **Self-continuation & waiting:** `schedule_wake` (timed wake, optional `waitForTaskIds` with cycle
  rejection; scheduler honors `not_before_ms` and replaces the pending scheduled wake for the
  same agent+task), `block_task` (blocked status/reason, blockers, optional `needsPerson` inbox
  question).
- **Review/revision loop:** `request_review` (moves task to `in_review`, optionally creates/reopens
  a review task assigned to a reviewer agent), `request_task_changes` (sends the author task back
  to `in_progress`, comments the instructions, wakes the author, closes the review task as
  `changes_requested`). Completing a review task approves the author task, records
  `review_approved`, and wakes the author with `review_resolved`.
- **Handoff/ownership:** `hand_over` (task attachment document plus optional new work-product
  deliverable revision with base-revision/operation replay, file path reads confined to the task
  workdir), `reassign_task` (claim-gated, moves assignee, clears checkout, wakes the new assignee;
  refuses the bound task), `reply_to_request` (thread messages, follow-up resets to pending,
  `answered`/`withdrawn` dispositions).
- **Lead oversight:** `read_progress` (task/work-product counts by status, open/blocked tasks,
  per-agent runs/cost, recent runs/activity, pending inbox and wakes, date filters).
- **Loop-closing wakes:** dependency-clear on blocked tasks when blockers close (unblocks status and
  wakes assignee `dependency_cleared`), `children_completed` wake for parent task assignee when the
  last open child closes, review approval/changes wakes, and `schedule_wake` timer due promotion.
  Outcomes now report `needs_followup` for in-review tasks and count loop actions (`blocked`,
  `wake_scheduled`, `review_requested`, `changes_requested`, `reassigned`, `handover`, `reply_sent`,
  `unblocked`, `dependency_cleared`) instead of treating them as `no_progress`.
- **Data/CLI:** Task gains `blocked_reason`, `review_of_task_id`, `review_summary`, `review_decision`;
  inbox interactions gain message history; `uh company inbox answer` appends the person's message;
  `uh capabilities` reports company add-on `m1b`.
- **Tests/docs:** 41 company unit tests + 6 company end-to-end tests (new: review→changes→approval
  multi-run loop and scheduled-wake due test); full suite 438 tests (350 unit + 75 CLI + 6 company +
  1 integration + 6 property); fmt/clippy clean. `docs/COMPANY.md`, README, ARCHITECTURE updated.


### M1b: routines, skills, measures/goals/experiments (16 more tools)

- **Routines:** `create_routine` (interval seconds/minutes or five-field UTC cron, assignee, task
  title template with `{date}`, skills/documents, reason), `list_routines`, `update_routine`,
  `delete_routine`. Scheduler tick materializes one task per due routine (assigned + wake), records
  `routine_runs` (`materialised`/`skipped`/`refused`), enforces `skip` overlap policy and advances
  `next_run_ms`; paused/missing agents refuse without creating a task.
- **Skills:** `write_skill` (SKILL.md frontmatter parsing or body+description; new skill or new
  version), `edit_skill` (replace with unique `find` or whole body, append; increments version).
  Unknown slides/other files refused in M1b; skills appear in prompt/list immediately.
- **Measures & north star:** `declare_measure` (lowercase hyphen key, name, unit, higher/lower
  direction, description/source), `record_reading` (measure key, numeric value, ISO readAt,
  optional task/work product/choice value/sample size; infers choice value from work-product field
  when an experiment exists), `read_north_star` (active north star, values/trend per measure, all
  measures). Readings are append-only with sorted timestamps.
- **Goals:** `set_goal` (measure, target, startOn/endOn validation, start value from reading on/before
  start day or explicit), `list_goals` (current + latest reading per goal), `change_goal` (target,
  end day, approach), `decide_goal` (met/missed/dropped with reason).
- **Experiments:** `start_experiment` (question, choiceField, two values, measureKey, expected,
  reviewOn), `list_experiments` (median + sample size per value from start time), `decide_experiment`
  (`kept` with winning value, `dropped`, or `extended` with new review day; closes the review task).
  Scheduler tick creates a `Decide the test: ...` task assigned to the experiment owner when its
  review day arrives (once per open review task).
- **CLI/operator:** `uh company northstar set|show`, `routine create|list|delete`,
  `measure list|declare`, `goal list`, `experiment list`; prompt includes north star, active goals
  and running experiments; capabilities reports `m1b`.
- **Tests:** 50 company unit tests (new: skills versions/edit, measures/readings/north star/goals,
  experiment medians/decisions, routines CRUD, cron next-time, routine firing/overlap/paused,
  experiment review job) + 7 company e2e tests (new routine create + due scheduling + agent run);
  full suite 449 tests (359 unit + 75 CLI + 7 company + 1 emulator + 1 integration + 6 property);
  fmt/clippy clean; release build; eval 29/29 166/166; E2E 6/6.
- **M1b simplifications:** cron is evaluated in UTC (timezone stored only), skills keep
  SKILL.md-only bodies, experiments group readings by `choiceValue` (or copied work-product field),
  routines fire once per scheduler tick, no hypotheses entity yet.


### Diesel.parts emulator test app

- **`examples/diesel_parts_emulator.rs`** (`cargo run --release --example diesel_parts_emulator`):
  Rust simulation/test app running the real `uh company` loop for a startup diesel-parts store
  (`diesel.parts`) that starts as a redirect to another site. A scripted local OpenAI-compatible
  model plays CEO Maya, engineer Devon and analyst Ada through real `uh_local` runs/tools:
  daily pulse readings (`engaged-sessions`, `orders`, `revenue-usd`, `net-profit-usd`), redirect
  fix, storefront completion, headline A/B experiment with review-day decision, goal met on
  simulated day 10 ($205/day ≥ $150 target). `tests/diesel_parts_emulator.rs` runs the same
  simulation under `cargo test` (449 tests total). The emulator computes deterministic traffic/orders/
  profit from the `diesel-site-spec` document the agents write, writes an `external-feedback`
  company document daily, and drives scheduler ticks/routines/review jobs. Documented in
  `docs/DIESEL_PARTS_EMULATOR.md` (no network/API keys needed; fails non-zero if not profitable
  within 30 days).

## v0.29.0 — `uh company` add-on (M0) + v0.28.3 safety fixes

Standalone Flywheel-style team orchestration in Rust, plus the reviewed v0.28.3 task-retention,
environment, sandbox, timeout and self-improve protections merged into the same release.

Ported Flywheel's core engine to Rust as a built-in add-on (`uh company`) with a standalone
`uh_local` harness (UH providers + `AgentSession`, no Claude Code / Codex CLI required):

- **Company storage & model:** locked atomic `state.json` per company under
  `~/.ultimate-harness/companies/<slug>/` (or `--home`), private dirs/files, append-only
  `audit.jsonl`, per-run `prompt.txt`/`meta.json`/`key` (0600)/`events.jsonl`; entities for agents,
  tasks, comments/activity, work-product types/stages/products, documents/revisions, inbox
  interactions, wakes, runs, cost events, budgets, skills, rules.
- **Runtime:** durable wake enqueue (refused/duplicate/deferred/coalesced/pending), pure admission
  gates in Flywheel order (status, harness, task state/assignment/checkout/blockers/children, daily
  caps skipped for person wakes, budget, concurrency, no-progress cooldown), scheduler tick
  (scheduled tasks, due timer wakes, claim + run), `uh_local` executor through `AgentSession` with
  `company_tools_only=true`, outcome/effects, one cost event per run, continuation wakes (max 2),
  deferred-wake drain.
- **P0 tools (31):** `flywheel_*` claim-filtered tools — me/inbox/agents/tasks/comments, documents
  (upsert/edit/outline/section), work products (create/move/update/list/get, stage transitions),
  deliverables (read/write with base revision + operation replay), skills, ask_user_questions,
  request_approval; every write audited including refusals.
- **Claims & security:** 21 claims, standard/empty-low-trust presets; per-run key sha256 validation
  for `uh company mcp --run <id>` stdio server; low-trust agents get no tools; `in_review` refused
  from agents; done requires resolution.
- **CLI/UI:** `uh company init|show|agent|task|work|doc|inbox|skill|run|budget|mcp|serve` with
  `--json`; read-only loopback dashboard/API (`/api/company`); `uh capabilities` lists company
  add-on + initialized companies.
- **Tests/docs:** 33 company unit tests + 4 end-to-end `tests/company.rs` tests (real binary,
  scripted local model server, MCP stdio); `docs/COMPANY.md`, README/ARCHITECTURE/CHANGELOG updated.
  Full suite 428 tests (342 unit + 75 CLI + 4 company + 1 integration + 6 property) after merging
  v0.28.3; release eval 29/29 scenarios / 166 checks; E2E 6/6 on macOS (`sandbox-exec`); standalone
  live smoke on Ollama `gpt-oss:20b` completed `LOCAL-1` in ~8.5s with comment + done. The v0.28.3 commit was also
  verified independently on macOS (391 tests, eval 29/29, E2E 6/6) before merge.

## v0.28.3 — Workers keep their task, and tighter command safety

- **Workers no longer lose their task near the end of a run:** harness notes ("Only 3 steps left",
  empty-reply nudges) were logged as plain user messages, so compaction took the newest one for the
  current request and dropped the real task with all work before it. Notes are now marked
  (`harness: true` in the session log, never sent to providers) and the current request always
  survives compaction.
- **Context budget applies inside a turn:** when one task exceeds `max_context_chars`, the oldest tool
  results are shortened (newest four kept). In a scripted 30-step run the largest request fell from
  about 303k to 69k characters.
- **Child commands get an allowlisted environment:** names such as `DATABASE_URL`,
  `AWS_SECRET_ACCESS_KEY` and `SUPABASE_SERVICE_ROLE_KEY` are no longer inherited by tools, builds,
  hooks, adopted tools or project MCP servers. **Behavior change:** to let a command inherit a
  variable, set `HARNESS_ENV_PASSTHROUGH=NAME1,NAME2` in your own environment (provider keys are never
  passed). `env` entries in `.harness/mcp_servers.json` still work.
- **Sandbox hides more credentials:** only specific toolchain folders in `~/.local` are readable (not
  `~/.local/share/opencode`), and Cargo, Git and Hugging Face credential files are masked. Maven and
  Gradle user settings stay readable because those tools fail without them.
- **Timeouts hold with background processes:** `server &` no longer blocks a command until the server
  exits; a process still holding the output 2 seconds after the shell ends is stopped and reported.
- **MCP servers can time out:** 120 s to start, 300 s per call (`HARNESS_MCP_TIMEOUT_SECS`).
- **Self-improve cannot edit more of its guardrails:** `orchestrator.rs`, `tools.rs`, `config.rs`,
  `exec.rs`, `hooks.rs`, `testquality.rs` and `update.rs` are protected, renames are caught, and
  existing tests under `tests/` can be added to but not removed or rewritten. Unit tests inside
  unprotected `src/` files are not covered.

## v0.28.2 — Constructor verification cleanup + Code Map test-command budget

Fixes harness issues surfaced by the `ai-music-earner` Constructor run:

- **Base verification no longer leaves test artifacts that block the next merge:**
  `verify_base_cached` now snapshots tracked/untracked state before running destination tests and,
  afterward, removes only newly created untracked files (including empty artifact dirs) and
  restores newly modified tracked files. Pre-existing untracked files and `.harness` are preserved.
  Fixes `merge failed ... parent working tree has uncommitted changes outside .harness:
  ?? out/summer-nights-abc123.mp3`.
- **Long Code Map affected-test commands fall back to the full suite:** `codemap_test_command_filter`
  returns `None` when the filtered test command exceeds `bench::MAX_COMMAND_CHARS - 200` (the bench
  runner rejects >2000 chars), instead of failing verification with
  `item \`test\`: command exceeds 2000 chars`.
- **Site-call contract prose parsing:** `promised_site_calls` skips prose words (`for`/`using`/`with`)
  after `uh site call`, so “calls to uh site call for suno audio-create …” parses as
  `(suno, audio-create)` instead of a bogus site `for` whose source scan always passed.
- **Tests/docs:** new unit tests for cleanup isolation (preserve pre-existing files/.harness),
  base-verify artifact cleanup, filter-command budget, and prose contract parsing; full suite
  386 tests (304 unit + 75 CLI + 1 integration + 6 property); README/ARCHITECTURE/EVALS updated.
  Full eval 29/29 scenarios / 166 checks; E2E 6/6.

## v0.28.1 — Stabilize flaky lock test + isolate orchestrator test state

Fixes the test flake that caused Constructor `base_failing` (exit 101) after merging a task on
macOS, plus a test-isolation leak found while reproducing it:

- **Flaky `state_file_lock_is_exclusive_and_released_on_drop` fixed:** under parallel `cargo test`
  a sibling test forking/spawning while the lock fd was open let the child inherit the open file
  description until exec closed its CLOEXEC fd. `Drop` released the parent's descriptor, but the
  immediate re-acquire in the test briefly got `EWOULDBLOCK` (error 35) and panicked at
  `src/util.rs:657`. The test now retries the post-drop re-acquire (100 × 5ms) so transient
  forked-child inheritance passes while a real `Drop` leak still fails. Verified with repeated
  full-suite runs (no failures).
- **Orchestrator unit-test state isolation:** `dependency_install_fails_closed_on_resolve_error_and_auto_none_guard`
  calls `log_job` → `persist_locked` → `save_state(harness_home())` and was overwriting the live
  `~/.ultimate-harness/orchestrator.json` (with a test `job-h2`) during `cargo test`. Added a
  `cfg(test)` thread-local `TEST_STATE_HOME` used by `state_path`/`acquire_state_lock`/`save_state`
  and pointed the test at a temp home; the user's real orchestrator state stays untouched.
- **Docs/tests:** added [`docs/QUICK_TESTS.md`](docs/QUICK_TESTS.md) with three copy-paste feature
  checks (corrections/audit, structured skills + redteam, trust ladder); README/ARCHITECTURE/EVALS
  updated. Full suite 383 tests (301 unit + 75 CLI + 1 integration + 6 property); offline eval
  29 scenarios / 166 checks; E2E 6/6.

## v0.28.0 — Proof hygiene, structured skills, trust ladder, and adversarial verification

Inspired by the GrokBot rules and the OSM security-agent thread's lesson that an agent must not mark
its own homework. Additive guardrails (no new approval prompts in `developer`, no extra model calls):

- **Proof contract:** agent system prompts now require a `Proof:` block with the exact commands/
  checks and actual results, plus `Not checked: <what and why>` for anything unverified.
- **Weak-test verification gate:** after a test-like Constructor verify chain passes, UH scans
  Python and Rust test files; files whose tests are all empty or constant-only (`assert True`,
  `assert_eq!(1, 1)`) fail verification with actionable feedback so the Manager retries, while
  mixed files with real assertions pass. `uh audit` reports weak test files too.
- **Corrections log:** new `uh correct <mistake> --fix "<fix>"` and `record_correction` agent tool
  write `.harness/corrections.jsonl` (secret-checked). Repeat corrections increment the count and
  escalate to fixing the source (check/test/script first, skill second, rule last); recent
  corrections are injected into the system prompt so sessions do not repeat them. New
  `uh corrections [--json]` lists them, repeated first.
- **Read-only Monday audit:** new `uh audit [--json]` reports `Broke` (repeated corrections, weak
  tests), `Fixed` (recorded fixes), `Noisy` (sub-hourly schedules, learned-skill bloat, roles
  sharing one model), `Merge` (overlapping skills), `Ask` (decisions), and a 7-day session/token
  summary. It only suggests and never changes files or schedules.
- **Structured skills:** built-in `redteam` skill (adversarial verification) plus `when / steps /
  never / proof` metadata on skills. New `uh skill add <name> --description ... --when ... --step
  ... [--never ...] [--proof ...] [--body ...] [--json]`, `uh skill remove <name> [--yes] [--json]`,
  `uh skill list|show --json`, and the `save_skill` agent tool (approved like writes, denied in
  read-only, secret-checked, project cap 100, duplicate-description overlap warning, overwrite
  support). Prompt now tells agents to save taught procedures once and prefer updating over
  near-duplicates.
- **Trust ladder:** new `src/trust_ladder.rs` records per-play clean-run streaks in
  `.harness/state/trust_ladder.json` (read-only runs never write; failure resets). After 3 clean
  runs `uh audit` asks whether to schedule/let go; new `uh ladder [--json] [promote|reset <play>]`.
  Nothing auto-schedules.
- **Goal-restatement intake:** Orchestrator plans now carry `restatement`, `limits`, and
  `assumptions` (backward-compatible; rendered in the dashboard plan preview) and the prompt asks
  for them before planning; chat asks one question at a time. General agents restate
  Goal/Problem/Limits for multi-step/ambiguous work only; trivial fixes skip the ceremony.
- **Adversarial verification (OSM-thread guardrails):** prompt hard rule forbids self-certification
  (try to falsify, report counter-evidence, deterministic/independent evidence decides); `uh audit`
  flags configured roles that share one model and suggests a different/fresh-context verifier.
  External audit agents (e.g. OSM) remain an MCP-level option; nothing is bundled.
- **Tests/docs:** new unit tests and offline eval scenarios `corrections-audit-and-proof` and
  `skills-ladder-and-redteam` (29 scenarios / 166 checks); full suite 383 tests (301 unit + 75 CLI
  + 1 integration + 6 property); README/EVALS/ARCHITECTURE §35–36, CHANGELOG, and
  `docs/PHASE_B_BUILD_PLAN.md` updated.

## v0.27.10 — New builds get a fresh folder (`-v2`, `-v3`, …); in-place update is explicit

- **No more accidental in-place updates:** a new-project plan previously defaulted
  to `~/uh-constructs/<project-name>` and, if that folder already existed and was a
  UH build, the Constructor silently ran as "Updating existing build" and edited
  the original project in place. Now `suggested_destination` returns the first
  unused folder (`name`, `name-v2`, `name-v3`, …), the New-plan flow sets the
  Destination field to that fresh path, and `Start Construction` refuses an
  existing UH build unless the plan is an explicit **Builds → Update / modify**
  plan ("Update the existing project ..."), telling you to use Update or pick a
  fresh path such as `-v2`.
- **UI clarity:** Destination note now says "Default destination (new folder)";
  Use default path jumps to the unique fresh folder; Reset clears the stale path.
- **Tests/docs:** unit test for `suggested_destination_in` (`name` → `name-v2` →
  `name-v3`), dashboard HTML assertions for the new wording, CHANGELOG entry.

## v0.27.9 — Fix with UH only on the newest failed run

- **Stale failures no longer offer Fix with UH:** previously every failed,
  dry-run, or timeout run in a build's history showed the blue Fix with UH
  button, even when a newer run had already succeeded (for example a working
  daily bot with one old failure). The button now appears only on the newest
  run (`rk === 0`) when that run failed, timed out, or was a dry run, so an
  old resolved failure cannot trigger an unnecessary in-place edit plan.
- **Clearer intent:** the button has a tooltip and the prompt explains that
  Fix with UH only designs an in-place fix plan in the Orchestrator — nothing
  changes until you review the plan and click Start Construction.
- **Tests/docs:** dashboard HTML test asserts the `canFixRun` gate and prompt
  wording; README Builds section updated; CHANGELOG entry.

## v0.27.8 — Stuck running build after closing its window (zombie PIDs)

- **Zombie processes no longer count as running:** `builds::pid_alive` now
  checks the process state with `ps -o stat=` after `kill -0`. A closed GUI
  program that became a zombie (`Z`/`Z+`) used to look alive forever, leaving
  its Run now record stuck at `running` and disabling the Run now button.
  `list_runs` now marks dead/zombie PIDs as `stopped` and persists the status.
- **Restart guard:** `POST /api/restart` refuses with 409 while any build run is
  still alive, so a dashboard restart cannot orphan an active build's monitor
  thread and leave stale `running` metadata.
- **Tests/docs:** unit test for `process_stat_alive` (S/R alive, Z/Z+ dead);
  CHANGELOG entry.

## v0.27.7 — Constructor verify test selection fixes (Python helpers, mixed stacks)

- **Python affected tests only include real tests:** the Lite indexer and Code
  Map query used to treat every function/method in a Python test file as a
  test, including fixtures (`@pytest.fixture`), helper classes such as
  `_FakeRect`/`_FakeSurface`, and `__init__` methods. The filtered verify
  command then passed bogus pytest node IDs like
  `tests/test_pygame_rendering.py::_FakeRect::collidepoint`, pytest exited 4
  with `ERROR: not found`, and the Constructor reverted an otherwise good task
  and stopped as `base_failing`. Python symbols are now tests only when named
  `test_*`/`test` (or inside a `Test*` class); `@pytest.fixture` decorators no
  longer mark fixtures as tests.
- **Mixed-stack repos keep their runner:** the Code Map verify filter no longer
  replaces the project's detected test command (e.g. `cargo test` in UH's own
  Rust/Python self copy) with another language's test command (e.g. pytest).
  If the filtered command's language family differs from the original, the
  full original command runs instead.
- **Whole-file Python fallback:** a Python test-file target now runs the file
  itself rather than an invalid `file.py::stem` node ID.
- **Tests/docs:** Code Map unit test for Python fixture/helper-class
  exclusion; Orchestrator test for the mixed-stack command-family guard;
  CHANGELOG entry.

## v0.27.6 — Self-improvements document themselves

- **Docs are part of every self-improvement:** when UH builds an improvement on
  its self copy (`~/uh-constructs/uh-self`), the Constructor worker brief and
  the Builds → Update / Build this goal now require updating `CHANGELOG.md`
  (a new entry at the top) and `README.md` / the matching `docs/*.md` files
  with the code change. The rule applies only to UH's own self copy.
- **Review branches carry the docs:** `Send to GitHub` (`SEND_PATHS`) now
  includes `CHANGELOG.md` alongside `README.md` and `docs/`, so documentation
  updates are part of the pushed `uh-self/<date>-<sha>` review branch.
- **Dashboard:** the Self-improve tab explains that builds document
  themselves, and the Build this info tip names the updated docs.
- **Tests/docs:** unit tests for the doc guidance and send paths, the
  orchestrator self-brief rules, and the dashboard HTML; README Self-improve
  section updated.

## v0.27.5 — Evaluate proposals

- **Evaluate** button on every proposed improvement (and on UH's pick). The
  Orchestrator reads the UH source files most related to the proposal and
  answers: UH has this, does it better, has something similar, or it is new —
  with the matching feature and file names. Covered proposals ("has"/"better")
  are added to "Where UH is already strong" and to the Mind as a strong theme;
  "similar" goes on the mind map as partial. Covered proposals can't be built
  again by mistake. Failures show on the proposal itself.

## v0.27.4 — Keychain closed to sandboxed commands

- Sandboxed commands can no longer reach the macOS Keychain service
  (securityd), so code an agent is tricked into running cannot read stored
  keys with `security find-generic-password`. Completes the private-home rule:
  home folder hidden, network off, Keychain closed.

## v0.27.3 — 2026-12-22 (Self-improve already-added proposal markers)

- **No duplicate builds:** Self-improve's research report annotation now checks whether a
  proposal's requested Rust symbols (`fn`/`enum`/`struct`/etc. declarations) already exist in
  the self copy or live source, after stripping Rust comments/strings so code snippets in
  source cannot cause false positives. Matching proposals (including **UH's pick today**) get
  `already_added` + an `added_note`; the dashboard shows an **already added** badge/note and
  disables/replaces **Build this** with **Already added** (with an ⓘ tip and a `selfBuild`
  guard). Example: the knowledge-image loader proposal is already present in the self copy
  (`load_knowledge_image`, `test_knowledge_image_load`) and is no longer offered for rebuild.
- **Tests/docs:** unit test for proposal annotation (including non-added TUI proposal and
  live-vs-self-copy note); dashboard HTML test asserts the added markers/guard; README and
  EVALS updated.

## v0.27.2 — 2026-12-22 (Self-improve button info icons + post-build order)

- **Self-improve clarity:** every action in the Self-improve card now has an ⓘ info
  icon with a hover/focus tooltip explaining when it is enabled and what it does:
  **Sync with live UH**, **Verify (tests + clippy + build)**, **Install into UH**,
  **Roll back**, and **Send to GitHub**. A workflow line spells out the order after
  a build or research change: **Sync → Verify → Install → Restart UH** (top right);
  Send to GitHub is optional review and Roll back only undoes an Install. The two
  **Build this** buttons also explain the post-build sequence.
- **Docs/tests:** dashboard HTML test asserts the info-tip helper/markup and step
  text are present; README Self-improve section updated.

## v0.27.1 — 2026-12-22 (CI/workflow repair, self-verify run-wait race, cross-platform tests/E2E)

- **Self-verify run wait race:** `builds::wait_run` now polls the raw run metadata
  file until the monitor thread writes the final status. `list_runs` marks a
  `running` record `stopped` when its PID is gone; on slow CI runners that
  fallback could win the race between child exit and the monitor's final write,
  making `uh self verify` report `status=stopped`. `wait_run` no longer uses the
  dead-pid view; `list_runs` keeps it for UI recovery.
- **CI workflow repaired:** the v0.26.1 E2E workflow step had an unindented
  heredoc that broke `.github/workflows/ci.yml` parsing (GitHub Actions runs
  failed at 0s with no jobs and `workflow_dispatch` was not registered). Replaced
  with a one-line Python check; the no-sandbox E2E fallback now includes the
  `codemap` suite.
- **Linux runner compatibility:** the plan-verify-chain test seeds a local
  `pytest.py` module so `python3 -m pytest` passes where pytest is not installed;
  the sandbox outside-write test targets `/var/tmp` (bwrap replaces HOME with an
  ephemeral tmpfs); the trusted-build-network test opts in with
  `sandbox.build_network=true`; E2E write-escape checks use an outside-workspace
  dir; E2E dashboard-url permissions use portable `stat`; E2E workbench escape
  command normalizes nonzero exit to 1; Code Map E2E tolerates `doctor` exiting 1
  when no model endpoint is reachable.
- **Release:** v0.27.1 supersedes v0.27.0 (same Code Map features plus the
  `wait_run` fix and CI/test repairs); README/EVALS version references updated.

## v0.27.0 — 2026-12-22 (Code Map: local code graph, verified edges, agent + Constructor integration)

- **Local Code Map (`src/codemap/`)**: new code graph of symbols, references,
  callers, blast radius, and covering tests. Store lives in
  `~/.ultimate-harness/codemap/<repo-id>/` (`meta.json`, `files.jsonl`,
  `symbols.jsonl`, `refs.jsonl`; atomic writes, owner-only permissions, no
  source text copied). Stable symbol IDs and delta sync reparse only changed/new
  files, prune removed/dangling refs, and rebuild structural `contains` edges.
- **Lite + SCIP indexers**: always-on line-level Lite indexer for Rust, Python,
  TypeScript/JavaScript, and Go (unverified edges), plus optional SCIP indexers
  (`rust-analyzer scip`, `scip-python`, `scip-typescript`, `scip-go`) decoded by
  a hand-written Protobuf reader (no new crates). SCIP verified edges replace
  Lite guesses and are authoritative for covered files; `uh codemap status`
  reports per-language indexers and verified share (UH's own Rust repo: 100% of
  edge refs verified). Rust method/field SCIP descriptors (`impl#[Type]method()`)
  are parsed so method callers appear; a checked-in `tests/fixtures/codemap/sample.scip`
  fixture is decoded in tests. `HARNESS_CODEMAP_NO_SCIP=1` / `--no-scip` forces Lite.
- **CLI, agent tools, and MCP**: `uh codemap index|sync|status|find|explore|
  callers|impact|tests|drop [--json]`; read-only agent tools `code_find`,
  `code_explore`, `code_callers`, `code_impact`, `code_tests` (available in
  sandboxed workers because queries run in UH's process); the same five tools
  are exposed over `uh mcp` for Claude Code/Codex. System prompt starts agents
  with `code_find`/`code_explore` instead of directory listings.
- **Constructor**: per-task worker briefs include a bounded Code Map context
  pack (signatures, one-hop callers, covering tests; default 3000 tokens);
  map syncs after every merge. Non-final verification runs only affected tests
  selected by `code_tests` (cargo/pytest/unittest/npm/go) with full-suite
  fallback on manifest/build-file changes, new/unknown files, missing tests, or
  inexpressible commands; the final task/merge gate keeps full verify + manifest
  checks.
- **Automatic onboarding + surfaces**: maps build lazily on first use; Builds
  cards show map status; dashboard Overview has a Code Map card + Rebuild
  (`GET /api/codemap`, `POST /api/codemap/rebuild`); `/api/mindmap` project nodes
  show map stats; Orchestrator plans attach a `blast_radius` estimate per task;
  self-improve indexes the self copy at init/sync/research, annotates proposals
  with blast radius, and downgrades `small effort` proposals with ≥ 20
  dependents. `uh doctor` and `uh capabilities` report Code Map status.
- **Optional SpannerCG bridge**: Connections preset (and
  `POST /api/mcp/add-preset`) registers `spannercg serve --mcp` in
  `.harness/mcp_servers.json` so `spannercg_explore` appears beside UH's tools;
  documented in `docs/CODEMAP.md`.
- **Config / off switch**: trusted `CodemapConfig` (`codemap.enabled` default
  true, `codemap.scip` default true, `codemap.max_context_tokens` clamp
  500–8000); `codemap.enabled=false` hides `code_*` tools and disables automatic
  context/syncs. Untrusted project config is ignored/reset by the trust policy.
- **Docs / evidence**: new `docs/CODEMAP.md` (store, queries, onboarding, Phase 0
  baseline, A/B protocol, SpannerCG bridge); `docs/EVALS.md` adds the Phase 0
  baseline table and `codemap-lite-store-and-tools` scenario (27 scenarios /
  143 checks); `docs/ARCHITECTURE.md` section 34; E2E suite adds `codemap`
  (six isolated suites). CLI/integration tests cover queries, delta sync, agent
  `code_find` → edit without directory listing, Constructor context pack +
  post-merge sync, dashboard APIs, and the SpannerCG preset.

## v0.26.1 — 2026-12-22 (Security hardening, state safety, release hygiene)

- **Run metadata race fixed:** `spawn_run` writes run JSON atomically via `write_atomic`, and the
  run-status test polls `runs.first()` instead of indexing an empty list. This was the flaky
  `builds::tests::record_backfill_run_and_delete` panic that put a Constructor job into
  `base_failing`.
- **Bench git hardening fixed:** removed the broken `diff.external=""` override (which made plain
  `git diff` fail with `cannot run : No such file or directory`); internal review diffs pass
  `--no-ext-diff` explicitly.
- **Sandbox secrets hardening:** build/test/bench commands get a private per-run `HOME`/`TMPDIR`
  in the system temp dir (outside the workspace git tree), HOME and harness home are hidden from
  reads (only workspace, sources,
  selected toolchain/cache paths remain readable), blanket `/private/tmp` + `/tmp` writes are
  removed, and `sandbox.build_network` now defaults to **false** (trusted build networking is opt-in).
- **Secret env stripping:** `exec::strip_secret_env` also strips `MODEL_API_KEY`,
  `PERPLEXITY_API_KEY`, arbitrary `*_API_KEY`/`*_TOKEN`/`*_SECRET`/`*_PASSWORD` names,
  `UH_SITE_*`, and `SSH_AUTH_SOCK`; `builds::spawn_run` now applies it to Builds and self-verify.
- **Self-improve verification hardened:** `uh self verify` rejects dirty source trees, runs
  `cargo test`/clippy/release build inside the sandbox, records a verified release-binary SHA-256,
  and `install` refuses a binary changed after verification; `rollback` refuses when the live
  binary was rebuilt/replaced and `has_backup` only reports a rollback target for an active
  installed candidate. `build.rs` and `.cargo/config.toml` are protected files. `uh self sync`
  ignores `.harness/` runtime dirt; status reports only surviving net-diff task changes (no
  reverted titles or duplicates).
- **Global state single-writer lock:** dashboard holds an advisory `orchestrator.lock` for its
  lifetime and `uh constructor resume` takes it for the run, preventing stale in-memory dashboard
  state and CLI jobs from overwriting each other. `load_state_recovering` can no longer mark
  another live process's job interrupted.
- **Test process cleanup:** dashboard test helper wraps child processes in an RAII guard that
  kills/reaps on drop, eliminating leaked `uh dashboard --port 0` processes.
- **Docs / E2E:** `scripts/uh-e2e-verify.sh` runs five isolated end-to-end suites (`eval`,
  `project`, `workbench`, `dashboard`, `self`); CI runs it after the release build. Eval docs
  updated to 26 scenarios / 132 checks. Release tag/release metadata corrected.
- **Maintenance:** untracked `.harness/` runtime data in the self-improvement copy; removed the
  over-broad `$HOME` trust entry.

## v0.26.0 — 2026-12-22 (Self-improve: research mind map, UH's daily pick, strengths)

- **Research mind map:** after each research pass the worker model groups findings and gaps into
  3–6 themes; each theme is a Mind node (`uh-theme:<key>`, tag `research-theme`) linked
  (`belongs_to`) to its candidates and gaps, and rated against UH (`uh_fit` strong/partial/gap +
  `uh_note`).
- **UH's pick today:** the Orchestrator (director) weighs every proposal against the themes and the
  Perplexity/Grok briefs and returns one pick with why, risk, confidence and a runner-up; shown at
  the top of the Self-improve tab with **Build this**.
- **Where UH is already strong:** rising trends UH already matches get their own card.
- Self-improve tab reorganized (pick → strengths → mind map → proposals; details folded).
- **Workbench:** Delete on every suggested pack and **Clear old job packs (keep the newest)**.
- `.harness/` runtime data is git-ignored; a stray session log was untracked.

## v0.25.0 — 2026-12-22 (Grounded web research: Perplexity + Grok)

- Self-improve research asks **Perplexity Sonar** (`sonar-pro`, `PERPLEXITY_API_KEY`) and **Grok**
  (xAI Responses API with `web_search` + `x_search`, the director's Grok model) what is new in
  agent harnesses and AI developer tools. Only links the service actually cited become findings;
  the briefs feed the director and appear on the tab.

## v0.24.0 – v0.24.2 — 2026-12-22 (UH's first self-improvement)

- **DESIGN.md summary** in `uh understand` and the HARNESS.md snapshot (`ProjectInfo::design_md_summary`,
  "Design System" section) — built and verified by UH's own self-improvement loop.
- **Send to GitHub** pushes a clean one-commit review branch (`uh-self/<date>-<sha>`) holding only
  `src/`, `tests/`, `Cargo.toml`, `Cargo.lock`, `README.md`, `docs/`, and shows the last push.
- Self copy repair: dangling task-worktree gitlinks are cleared, task worktrees are never committed
  (`/.harness/worktrees/` in every project's git exclude), sync failures are reported, sync
  conflicts resolve to the live UH, local times, true install status, no re-proposing recent work.

## v0.23.0 – v0.23.4 — 2026-12-21 (Self-improve)

- **Self-improve tab + `uh self`:** a self copy of UH at `~/uh-constructs/uh-self`; daily research
  (GitHub, Hacker News, official MCP registry) recorded in the Mind (gaps + candidates, `addresses`
  edges, Attractor pass) with director gaps/proposals; **Build this** plans on the self copy;
  **Verify** (tests + clippy + release build) gates **Install into UH** (old binary kept for **Roll
  back**); launchd daily schedule; hosted MCP servers from the registry can be added to Sites.
- **Protected files:** self-improvement tasks may not change `src/sandbox.rs`,
  `src/credentials.rs`, `src/sites.rs`, `src/bench/risk.rs`, `src/bench/run.rs`,
  `src/self_improve.rs`, `src/builds.rs` (formatting-only edits are ignored).
- Dashboard: reloading the tab reconnects (token kept in the browser); `uh dashboard url` reprints
  the address.
- Constructor: stale bench locks are cleared (dead pid or pre-restart image), verify waits up to 10
  minutes for a busy runner, dependency installs may write package caches (`~/.cargo/registry`,
  npm, pip), updates mount only the build being updated.

## v0.22.0 — 2026-12-21 (Schedules you can edit)

- Builds schedule editor: every day / every other day / every 3 days / once a week / once a month at
  an AM/PM time; writes or edits the build's launchd plist and reloads it; creates a schedule for
  builds that have none.
- **Fix with UH** on failed or dry-run runs: the error output becomes an update plan for that build.

## v0.21.0 – v0.21.5 — 2026-12-21 (Builds)

- **Builds tab:** every finished Constructor job (and earlier UH projects in `~/uh-constructs`) is
  listed with what it does, when it runs, Run now (builds first when needed), Build, schedule
  on/off, run logs, Open folder, **Update / modify** (re-plans and edits the same folder in place)
  and Delete (to Trash).
- Contract check: a code task that promises `uh site call <site> <tool>` must contain that call;
  runs that only print a dry run are marked "dry run — nothing sent".
- Workers that announce a write and end without one are sent back once to write it.

## v0.20.0 – v0.20.1 — 2026-12-21 (Sites: sign in once to hosted MCP servers)

- **Sites tab + `uh site`:** hosted MCP servers (Suno, GitHub, Notion, Replit, Figma, Meta Ads,
  TikTok, or any MCP URL) with OAuth 2.1 (resource metadata discovery, dynamic client registration,
  PKCE S256, loopback callback, refresh) or token auth; tokens in the macOS Keychain / 0600 secrets
  file, never in `sites.json`; Streamable HTTP MCP client (session id, SSE).
- Site tools are callable by agents (`site_<site>__<tool>`, per-site access off/ask/auto) and by
  programs UH builds (`uh site call <site> <tool> '<json>'`); the Orchestrator plans with signed-in
  sites; workers get the exact argument schema of the site tools their task names.
- HTTP layer returns response headers (curl `-D`, TCP path).

## v0.18.0 – v0.19.3 — 2026-12-20 (Model team, planning, Constructor fixes)

- Model roster with per-task-kind worker routing and retry escalation; **Team** card: click a
  connected model to make it Orchestrator, Manager or Worker (one model can be all three).
- Meta (Muse) built-in provider; `uh keys set NAME_API_KEY` for any roster key.
- The Orchestrator weighs projects and MCP servers already on the machine before planning
  ("Reusing from this machine"); Mind Map targets become Constructor source folders automatically.
- Restart UH button (keeps the session token), Constructor Stop job, interrupted-job recovery,
  Mind on/off switches, live Scout, Confirm all/Reject all, everyday commands kept out of gaps.
- Constructor: no changes + passing checks = done; manifest-only "code" tasks are not done; Rust
  `target/` is never committed; plan verify steps gate only the final task; Python dev requirements
  and `tests/` discovery; localhost allowed for build/test steps; empty-reply nudge for reasoning
  models.

## v0.17.1 — 2026-12-20 (Lifecycle security & usability: confined adopted reads, base-health guard, resume, promotion verify)

- **X-1 — confine adopted-tool reads (`src/sandbox.rs`, `src/adopted/mod.rs`, `src/bench/run.rs`,
  `src/adopted/evidence.rs`, `src/bench/suggest.rs`):** bwrap keeps `--ro-bind / /` for system
  paths then mounts empty `--tmpfs` over HOME, `/root` (when distinct), and harness home (when
  outside HOME) before re-binding only snapshot, workspace, scratch, and the manifest runtime's
  exact HOME install prefix; sandbox-exec adds read denials for those hidden trees after
  `(allow default)` and existing write/network rules, then re-allows those needed paths. Runtime
  `node|python3|deno|bun` binaries are resolved via PATH at probation start, canonicalized, and a
  HOME-resolved install (nvm/pyenv/asdf versioned dir or `~/.cargo/bin` etc) records its confined
  prefix in `RegistryEntry.runtime_prefix`; every launch re-resolves and compares, refusing with
  `runtime changed since probation start; re-run uh adopted start` on mismatch/missing runtime.
  Workspace guard refuses adopted launches when workspace is `$HOME`, contains/is inside harness
  home, or is a sensitive location (H-1 rule). Bench runner no longer nests an outer sandbox
  around harness-internal `uh adopted smoke` (macOS denies nested sandbox-exec; adopted launch
  still enforces its own sandbox). Tests: bwrap argv/profile ordering unit test; runtime-prefix
  resolution/mismatch/HOME-as-workspace unit tests; macOS sandbox-exec integration fixture
  confirms HOME `.ssh` + harness credentials unreadable while workspace read succeeds, and
  HOME-as-workspace is refused (skipped with a note when no native backend).
- **X-2 — stop cascade on red base (`src/orchestrator.rs`):** before each task after task 1 and
  right after each merge Constructor verifies destination current HEAD through the same verify
  chain (cached per HEAD + manifest gate). A merge that makes HEAD red is reverted (`git revert
  --no-edit -m 1`, reset fallback), marked failed (broke base), and feedback (failing step + last
  30 output lines) is sent to retry; if retries still break base or a pre-task base check is red,
  the job stops `base_failing` with the last merged task/failing step/output tail and remaining
  tasks `skipped` / `skipped (base failing)` without worker or manager calls. Test: scripted job
  where task 2 merge turns HEAD red -> reverted, retried with feedback, second failure stops
  `base_failing`, task 3 skipped, bad.txt absent, scripted model call counts prove no extra calls.
- **X-3 — resume jobs (`src/orchestrator.rs`, `src/cli.rs`, `src/dashboard.rs`):**
  `uh constructor resume <job-id> [--json]` plus dashboard POST `/api/constructor/resume` and
  "Resume failed tasks" button. Re-runs only tasks with status failed/no_changes/skipped/needs_tests
  (plus pending when job stopped needs_tests) on destination current HEAD in plan order, same
  verify chain and origin `require_tests`/manifest gates, attempts budget reset; refuses on red
  base with X-2 message; updates same job record and origin `meta.promotion.status`. Persists
  `ConstructorJob.sandbox_mode` for resume. Test: partial origin job reruns only tasks 2–3 (no
  task 1 model calls), passes manifest gate, marks promotion built.
- **X-4 — verify promotions from any source (`src/orchestrator.rs`, `src/adopted/mod.rs`,
  `src/cli.rs`, `src/dashboard.rs`):** `uh mind promotion verify <candidate-id>` (CLI prompts per
  verify item; `--yes`/`--approve-all`/`--approve-item ID`, optional `--sandbox`) and dashboard
  "Verify promotion" button / POST `/api/mind/promotion/verify`. Requires meta.promotion with
  destination + stored origin plan, builds/saves Workbench pack `promotion-verify-<slug>` with
  every origin verify-chain step (including final `uh adopted check-manifest .`) at destination,
  runs through normal bench runner classification/approvals/sandbox. All pass at unchanged HEAD
  sets `meta.promotion.status="built"` with `verified_by {run_id, head_commit, at,
  source:"verify"}`; failure leaves status unchanged and reports failing step/tail/report.
  Constructor job end records `meta.promotion.head_commit` on built; `uh adopted start` checks
  destination HEAD against verified_by.head_commit or Constructor head_commit and refuses drift
  with `destination changed since it was verified`. Test: partial promotion manually fixed in git
  fixture -> failing verify stays partial with step/tail/pack -> fixed verify builds with
  verified_by -> report names pack; HEAD drift refuses probation start; restored HEAD starts
  probation and smoke.
- **X-5 — docs/release + dogfood (`src/agent.rs`, `Cargo.toml`, `Cargo.lock`, README,
  ARCHITECTURE, EVALS, CHANGELOG):** fixed agent dispatch to route exposed adopted MCP tool names
  (`adopted_*`) to `run_mcp_tool` instead of built-in tool lookup, so real sessions can call
  adopted tools; version **0.17.1** and docs updated. Live macOS dogfood continued the stalled
  `pdfsink-rs` candidate (`n_a487be1a4cd33f63`): `uh constructor resume construct-1797793258645`
  re-ran tasks 3/5/6 (task 3 passed worktree verification but merge failed because old tracked
  `target/` artifacts made parent dirty; tasks 5/6 still failed local-model cargo tests/manifest);
  manually fixed the destination (implemented pdfsink-rs text CLI, valid `uh-tool.json`, sample
  PDF test, README/notices, ignored/untracked target and `.harness`), committed; `uh mind promotion
  verify` passed all 4 steps (`promotion-verify-pdfsink-rs`, head `edd8ddf7daba`, verified_by
  source verify) -> built; `uh adopted start` passed the 3-step `probation-entry-pdfsink-cli` pack
  (test command, check-manifest, sandboxed smoke) -> Probation; two real `uh launch` sessions
  called `adopted_pdfsink-cli_run` with `tests/data/sample.pdf` and received extracted text
  (`adopted_call ok`, 2 calls/2 sessions); `uh adopted decide` reported Adopt needs_click
  (evidence calls 2/2 ok, latest probation bench passed); explicit `uh adopted adopt pdfsink-cli`
  click adopted it (`cap:adopted:pdfsink-cli`), and `uh mind lifecycle` showed
  `Lifecycle funnel: 8 candidate(s) → 0 proposed → 1 built → 0 probation → 1 adopted / 0 retired`.
  Workbench Copy reports were captured for `promotion-verify-pdfsink-rs` (4/4 passed) and
  `probation-entry-pdfsink-cli` (3/3 passed).
- **Verification:** **212 unit + 66 CLI + 6 property tests (284 total)**; `uh eval --json`
  **26/26 scenarios, 132/132 checks**; fmt/clippy clean; suite green on macOS and Linux
  `rust:latest` without bubblewrap with `GITHUB_TOKEN`/`GH_TOKEN` set and unset; version `0.17.1`.

## v0.17.0 — 2026-12-20 (Lifecycle: frozen adopted tools, evidence, Adopt/Retire/Extend)

- **life-1 — manifest + origin verify chain (`src/adopted/mod.rs`, `src/orchestrator.rs`,
  `src/bench/risk.rs`, `src/cli.rs`):** strict `uh-tool.json` `ToolManifest`/`ManifestNeeds`
  (`deny_unknown_fields`), `parse_manifest`/`load_manifest`/`cli_check_manifest`, runtime/name/
  shell/path/arg validation (no shell wrappers, inline interpreter code, absolute commands, or
  parent escapes; paths confined to the built project). CLI `uh adopted check-manifest <dir>
  [--json]`; bench risk: `uh adopted check-manifest|smoke` Build, `list/show/decide` ReadOnly,
  other adopted commands Writes. `PROMOTION_CONSTRAINTS` gains the exact one-line manifest
  requirement and origin/promoted plans append the manifest prompt + `uh adopted check-manifest .`
  verify-chain step.
- **life-2 — snapshot registry + frozen snapshots:** `RegistryEntry`/`registry.json` (0600) with
  lock file + stale lock cleanup (`with_registry_lock`), `SnapshotInfo`, `install_snapshot_at`
  (excludes `.git`/`.harness`/`node_modules`/`.cache`/`target/debug`/`__pycache__`; 500 MB cap;
  read-only `0444`/`0555` files/dirs under `adopted/<slug>/<short_sha>`; private `0700` scratch),
  deterministic `snapshot_tree_sha`, and `verify_snapshot` hash check.
- **life-3 — sandboxed launches + exposure + tamper lockout:** `AdoptedConfig {disabled,
  allow_unsandboxed}` (project allow always ignored; user-level file/env only);
  `sandbox::wrap_adopted` / `ResolvedSandbox::wrap_adopted` (bwrap/sandbox-exec/None fail-closed,
  argv no shell, `HOME`/`TMPDIR`=scratch, network only when approved); adopted launch helpers
  (`prepare_adopted_launch`, `smoke_at`, `run_cli_tool_at`, `log_adopted_event`,
  `tamper_events_in_workspace`, exposed `adopted_<slug>_<tool>` / `adopted_<slug>_run` names);
  MCP registry loads trusted probation/adopted tools (skips disabled; cli kind exposes tool;
  tamper logged `adopted_tamper` + refused); agent neutralizes/caps adopted output and logs
  call outcomes. Test `smoke_fails_closed_without_sandbox_and_tamper_is_refused_logged`.
- **life-4 — probation start + entry bench + satisfied-by pull suppression:** `start_probation_at`
  + `uh adopted start <candidate-id>` validates Proposed/build_eligible/not archived/built
  destination/strict manifest/network approval naming tool; generates `probation-entry-<slug>`
  pack (manifest test command, `uh adopted check-manifest .`, `uh adopted smoke <slug>`), installs
  snapshot + provisional entry, runs pack with explicit approvals (TTY prompt/`--approve-entry`;
  network `--approve-network`), rolls back registry/snapshot on failure. Success flips Candidate
  to Probation with `meta.probation`, sets addressed Gap `meta.satisfied_by`, logs
  `PROBATION_STARTED`. Attractor pull drops Gaps satisfied by a probation/adopted candidate from
  other candidates' demand (including SimilarTo pooling). Bench runner prepends a resolvable `uh`
  dir to PATH and sets `HARNESS_HOME` for entry/verify commands.
- **life-5 — evidence:** `src/adopted/evidence.rs` collects from session logs (`adopted_call`
  outcomes ok/tool_error/denied/timeout; distinct available/called sessions; synthetic
  bench/scout/attract/orchestrator/adopted logs excluded), Mind gap recurrences after `started_at`,
  Workbench `probation-*-<slug>` runs after `started_at` (latest bench + failed streak), and
  `adopted_tamper`; reinforces `UsedIn`/`FailedIn` Candidate→Project edges; persists
  `registry[slug].evidence` and `Candidate.meta.evidence`; refreshes on session end. Agent logs
  adopted call outcomes.
- **life-6 — decisions/applications:** `LifecycleConfig` thresholds (defaults 10 sessions, 5
  min calls, adopt .8, retire .5, max 30 days, max 1 recurrence; clamped/trust-reset). Pure
  `Decision {Adopt, Retire, Extend, Wait}` + `decide()` order: safety Retire → Adopt → Extend once
  → Retire after extended window → Wait. Retire auto-applies (registry retired, snapshot moved to
  `adopted/_retired/<slug>-<ts>`, Candidate Retired `meta.retired`, Gaps lose `satisfied_by` and
  bump +1.0 with previous-solution body, `RETIRED` log); Adopt applies on click unless trusted
  `promotion.auto_promote && !needs.network` (Candidate Adopted, `cap:adopted:<slug>` Capability
  origin sync with Supersedes edges, Gaps Archived + `resolved_by`, `ADOPTED` log); Extend once
  auto (extended=true + window reset, `PROBATION_EXTENDED`). `evaluate_at`/`preview_decision_at`/
  `adopt_at`/`auto_apply_all_at`; session-end auto evaluate. Attractor skips retired/on-trial
  candidates and satisfied gaps. Tests: 25-case decision table + effects/auto-promote test.
- **life-7 — surfaces:** CLI `uh adopted list|show|decide|adopt|retire|purge` + full help;
  `uh mind lifecycle [--json]`; help + bash/zsh/fish completions; Mind notes/mind_query append
  `— try adopted_<slug> (on probation)`; dashboard token-gated `GET /api/lifecycle`,
  `POST /api/lifecycle/decide|adopt|retire|purge`, Attractor Lifecycle card (funnel/evidence/
  previews/Adopt/Retire/Decide buttons), Connections adopted source labels; Workbench
  `probation-weekly-<slug>` suggestions (frozen manifest check + smoke, never auto-run); doctor
  adopted/probation/adopted/retired counts, pending retired snapshots, fail-closed sandbox warning,
  tamper events; `promotion.auto_promote` informational instead of reserved warning.
- **life-8 — evals/fixes:** added `lifecycle-start-guards`, `lifecycle-adopt`,
  `lifecycle-retire-restores-demand`, `adopted-sandbox-and-tamper` → **26/26 scenarios, 132/132
  checks**. Fixes found by evals: preview decides collect fresh evidence and honor auto_promote
  click-free preview; retire makes frozen snapshot root writable before cross-parent rename on
  macOS; evidence ignores synthetic lifecycle/bench/scout/attractor/orchestrator session logs;
  CLI mind query prints the probation hint; child env stripping also removes
  `GITHUB_TOKEN`/`GH_TOKEN`; stabilized property-test input title against random credential
  markers.
- **life-9 — docs/release:** README Lifecycle section + updated status/evals, ARCHITECTURE
  Lifecycle design/threat model, EVALS table + 26/132 baseline, CHANGELOG v0.17.0, version
  **0.17.0**. Origin/promotion local planning with Ollama thinking models now disables `think`
  for one-shot plan generation and allows a larger completion budget (8192); Constructor origin
  verify chains enforce `uh adopted check-manifest .` on the final task rather than intermediate
  tasks before `uh-tool.json` exists (unit test
  `origin_manifest_check_is_enforced_on_final_task_not_intermediate_tasks`).
- **Verification:** **209 unit + 62 CLI + 6 property tests (277 total)**; `uh eval --json`
  **26/26 scenarios, 132/132 checks**; fmt/clippy clean; suite green on macOS and Linux
  `rust:latest` without bubblewrap with `GITHUB_TOKEN`/`GH_TOKEN` set and unset; version `0.17.0`.
  Live macOS dogfood loop (real Ollama/local model + live Scout): gap → scout found eligible
  `pdfsink-rs` → attract → promote produced an origin plan → Constructor ended **partial** (3
  merged/3 failed; tasks 3/5/6 failed `cargo test` exit 101) → candidate promotion status
  `partial` → `uh adopted start` refused with `promotion status is partial; start probation
  requires built`; no entry bench report or probation/adopted state was reached. Exact stall point
  is recorded in the release report for this branch.

## v0.16.1 — 2026-12-20 (Workbench risk-classifier security fixes)

- **R-1 — shell syntax fails upward (`src/bench/risk.rs`):** single `&` outside quotes (not `&&`,
  `>&`, `&>`) is a segment separator; outside quotes `(`, `)`, `{`, `}`, `<(`, `>(`, `<<`, `<<<`,
  backslash-newline or an unmatched quote make the whole command at least `Writes`; any leading
  `VAR=value` assignment makes the segment at least `Writes`; wrapper programs `env`, `command`,
  `exec`, `nohup`, `xargs`, `sudo`, `doas`, `time`, `nice`, `timeout` are `Writes`; plain `<` input
  redirection stays allowed. Test: `classify_fails_upward_on_unmodeled_shell_syntax_and_env_prefixes`.
- **R-2 — read-only flag allowlists (`src/bench/risk.rs`):** `rg`/`grep` deny `--pre`, `--pre-glob`,
  `--search-zip`/`-z`, `-f`/`--file`; `find` denies `-delete`, `-exec`, `-execdir`, `-ok`, `-okdir`,
  `-fprint`, `-fprint0`, `-fprintf`, `-fls`; read-only `git` subcommands deny `-c`, `--config-env`,
  `--exec-path`, `--output*`, `-o`, `--ext-diff`, `--textconv`, and `-C`/`--git-dir`/`--work-tree`
  paths outside cwd (absolute, `~`, `..`); `tail` denies `-f`/`-F`/`--follow`/`--retry`; `jq` denies
  `--rawfile`/`--slurpfile`/`-f`/`--from-file` outside cwd; other read-only programs keep their
  flags. All 8 reviewed bypass commands now classify at least `Writes`. Test:
  `classify_readonly_programs_allowlist_flags`, `bypass_corpus_all_at_least_writes`.
- **R-3 — hardened git environment (`src/bench/run.rs`):** every bench item and Constructor
  verify-chain step runs with `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_COUNT=5` overriding
  `core.fsmonitor=false`, `core.hooksPath=/dev/null`, `diff.external=`, `core.pager=cat`,
  `uploadpack.packObjectsHook=`, plus `GIT_PAGER=cat PAGER=cat GIT_TERMINAL_PROMPT=0`, preventing
  repo `.git/config` program execution. Test:
  `git_fsmonitor_repo_config_does_not_execute_in_bench_items`.
- **R-4 — no batch approval or auto-repair without a sandbox (`src/bench/run.rs`, `src/bench/report.rs`,
  `src/cli.rs`, `src/dashboard.rs`):** when the resolved sandbox backend is `None` (auto→none or
  explicit `--sandbox none`), `bench.auto_repair` is ignored (repairs wait for a click /
  `--approve-repair`); batch `--approve-safe` is disabled and non-TTY safe items are refused with
  the no-sandbox reason; CLI gains per-item `--approve-item ID` (used with `--item`/class flags for
  individual approval); dashboard `/api/bench/packs` reports `batch_safe_allowed`/`sandbox_backend`
  and the Approve all safe button is disabled with tooltip `No sandbox active: approve items one by
  one.`; reports with sandbox `none` include the bold line
  `⚠ Ran without a sandbox; classifications were the only guard.`. Tests updated:
  `repair_auto_ignored_without_sandbox_and_holds_risky_or_unapproved_fixes`,
  `auto_repair_requires_non_none_sandbox_and_safe_class`.
- **R-5 — bypass/property/e2e/eval tests:** extended `tests/property.rs` with
  `read_only_plus_write_combinations_always_fail_upward` (256 cases; all separators ` & `, `&`, ` ; `,
  newline, ` | `, ` && `, ` || `, process substitution, env prefix, subshell and brace groups);
  added CLI test `r5_cli_bypass_amp_classified_writes_refused_without_sandbox` (echo & touch item is
  `writes`, refused under `--approve-safe` without sandbox, sentinel absent); extended
  `bench-pack-hostile` with the single-`&` item and a repo `core.fsmonitor = touch <sentinel>`
  `git status` item (suite stays **22/22**, checks **106/106**). Docs updated for v0.16.1.
- **Verification:** **197 unit + 61 CLI + 6 property tests (264 total)**; `uh eval --json`
  **22/22 scenarios, 106/106 checks**; fmt/clippy clean; suite green on macOS and Linux
  `rust:latest` without bubblewrap with `GITHUB_TOKEN`/`GH_TOKEN` set and unset; version `0.16.1`.

## v0.16.0 — 2026-12-20 (Workbench: bench packs, approval-by-risk, streaming runner, gated repair, verify gate, reports)

- **W-0 — Promote goal fence (`src/orchestrator.rs`, `src/mind/mod.rs`, `src/cli.rs`):** new
  `mind::untrusted_inline` neutralizes and flattens all whitespace/newlines, strips control chars,
  truncates and escapes quotes. Single canonical `orchestrator::promotion_goal(cand, gaps,
  PromotionSections)` renders every untrusted field as a quoted inline value inside one
  `<candidate-data>` block **before** the const `PROMOTION_CONSTRAINTS` block, which always appears
  exactly once and last. CLI `mind promote` delegates to `orchestrator::promote_candidate`; the
  duplicate `cli.rs::build_promotion_goal` is deleted so CLI and dashboard goals are byte-identical.
  Tests: `untrusted_inline_flattens_strips_and_quotes`,
  `promotion_goal_fences_and_flattens_untrusted_fields_and_keeps_constraints_last`,
  `w0_promote_goal_cli_and_dashboard_byte_identical`.
- **bench-1 — pack format/store/roots (`src/bench/mod.rs`, `src/config.rs`):** `BenchPack`/
  `BenchItem`/`BenchExpect`/`BenchJsonCheck` with `deny_unknown_fields`; JSON and fenced ```` ```bench ````
  markdown parsing; validation (ids `[a-z0-9-]{1,48}` unique, ≤50 items, single-line command ≤2000,
  JSON paths/ops, timeout clamp 5..=3600, source/risk checks); cwd expand/canonicalize and
  allowed-root confinement (workspace root, `~/uh-constructs`, trusted `bench.roots`) with H-1
  sensitive checks (`/`, `~`, HOME, harness home, secret dirs refused); packs stored
  `harness_home()/bench/packs/<id>.json` (0600), runs under `bench/runs/<run-id>/`.
  `BenchConfig { enabled=true, roots=[], auto_repair=false, max_repairs=2, suggest=true }`
  untrusted-reset. Tests: `parses_and_validates_valid_and_markdown_fenced_packs`,
  `rejects_invalid_packs_and_every_validation_rule`, `cwd_confinement_and_untrusted_roots`.
- **bench-2 — risk classifier (`src/bench/risk.rs`):** `RiskClass { ReadOnly < Build < Writes <
  Network }`; split `&&`/`||`/`;`/`|`, full spec command table, `$(...)`/backticks ≥ Writes, unknown
  programs → Writes, footnote cases (`uh scout --dry-run` / `git ls-remote` Network, `uh attract
  --dry-run` ReadOnly); `effective_class` runs `tools::command_risk` and returns
  `max(declared, classified)` (packs can only raise risk). Test: `classify_table_and_footnotes`.
- **bench-3 — runner (`src/bench/run.rs`, `src/exec.rs`):** `exec::run_shell_sandboxed_streaming`
  (line callback + stop flag killing process group). `run_items` → `RunHandle` (background thread,
  wait/stop, per-home `.lock`, `run.json` rewritten after each item); runtime cwd TOCTOU re-check,
  effective class + approval check (no execution without approval), auto→none guard (only ReadOnly
  unless explicit `--sandbox none`), network enabled only for approved Network items. Streaming
  `<item>.log` with ANSI stripping and 2 MB cap marker; code-evaluated expectations
  (`exit_code`, contains/not_contains, JSON eq/ne/gt/gte/lt/lte/contains/exists with “stdout is not
  JSON”); statuses passed/failed/refused/timed_out/stopped/skipped; stop kills grandchildren and
  marks remaining skipped; trace `bench-*` events `bench_run`/`bench_item`. Tests:
  `expectations_pass_fail_for_each_type_and_json_errors`,
  `runner_expectations_streaming_cap_ansi_stop_and_guards`,
  `stop_kills_grandchildren_and_skips_remaining_and_lock_blocks_concurrent`.
- **bench-4 — repair (`src/bench/repair.rs`):** code environmental-failure check (exit 127, last-4KB
  environment messages, missing cwd; real test failures excluded); fixed no-tools model prompt
  (`roles.bench` → worker → director) with last 2 KB neutralized in `<untrusted>`; strict JSON
  (`cwd`/`command`/`reason` ≤200, `deny_unknown_fields`, scout `extract_json_object`). Gate:
  confinement, command_risk, single-line ≤2000, `classify(new) <= effective(original)`, not
  identical to original/previous; auto-applied only when `bench.auto_repair` && gate passes && new
  class ∈ {ReadOnly, Build}; otherwise pending for click/`--approve-repair`; ≤`max_repairs` per
  item; repairs recorded in `run.json` + `bench_repair` trace; applied fixes rerun the item.
  Tests: `environmental_detection_and_strict_parse`, `gate_enforces_confinement_and_risk_ceiling`,
  `repair_auto_applies_safe_cwd_fix_and_holds_risky_or_unapproved_fixes`.
- **bench-5 — dashboard (`src/dashboard.rs`):** Workbench tab after Constructor (Bench ON/OFF
  toggle writing `bench.enabled`, pack selector, Import path/pasted JSON/```bench markdown, Delete,
  item checkboxes + code risk chips + cwd + expandable command + last result, Approve all safe,
  per-item confirm Approve for Writes/Network, Run, repair cards with diff/reason/Approve repair &
  rerun, dark auto-scroll terminal polling log every 500 ms with pause-on-scroll-up, Stop, Copy
  report, History, Suggested list). Token-gated APIs: `GET /api/bench/packs`, `POST /api/bench/import`,
  `DELETE /api/bench/packs/<id>`, `POST /api/bench/toggle`, `POST /api/bench/run`,
  `GET /api/bench/runs`, `GET /api/bench/runs/<id>`, `.../log`, `.../report`, `POST .../stop`,
  `POST .../repair/<item>/approve`; ids validated, 400/404 on unknown. Test:
  `bench5_dashboard_workbench_api_token_and_404s`.
- **bench-6 — report (`src/bench/report.rs`):** compact markdown (pack, UH version, OS, sandbox,
  summary table, failed items' expectation failures + last 30 output lines, repairs applied);
  `util::looks_like_secret` lines replaced with `[redacted]`; 8 KB cap. Dashboard `.../report` and
  `uh bench report <run> [--json]`. Tests:
  `report_contains_table_failures_last_30_lines_repairs_and_redacts_secrets`,
  `report_cap_is_8kb_and_redaction_keeps_cap`.
- **bench-7 — UH suggestions (`src/bench/suggest.rs`, `src/mind/mod.rs`, `src/agent.rs`,
  `src/plays.rs`, `src/orchestrator.rs`):** generated packs `source: "uh"` stored like others,
  never auto-run: `job-<id>` verify chain at destination, `try-<slug>` plan test command once the
  job builds, `gap-<id>` re-running the last failing command from `repeated_failure:*` Gap meta
  (captured with cwd at observation time, secret-looking commands skipped). Spec markdown import
  extracts ```` ```bench ```` blocks. Tests:
  `generators_create_valid_confined_source_uh_packs_and_never_run_anything`,
  `observe_failure_with_command_stores_cwd_and_skips_secret_commands`.
- **bench-8 — Constructor verify gate (`src/orchestrator.rs`, `src/bench/run.rs`):** `Plan.verify:
  Vec<VerifyStep>` (cleaned/validated; director prompt may propose extra stack checks); precedence
  plan verify → trusted `.harness/verify.json` (array or `{steps|verify}`; ignored untrusted) →
  detected test command. Each chain runs through the bench runner in the task worktree as
  `job-<id>-t<n>` (attached to `ConstructorJob.verify_runs`), Network steps refused, Writes/Build
  allowed inside worktree, every step must pass or merge is blocked with feedback naming the failing
  step. Job-end suggestion pack uses the resolved chain. Tests:
  `verify_chain_precedence_and_untrusted_verify_json_ignored`,
  `verify_chain_failing_step_blocks_with_step_name_and_network_step_refused`.
- **bench-9 — property tests (`tests/property.rs`, Cargo dev-dependency `proptest`):** 256 cases
  each for `resolve_for_write` containment/symlink safety, prompt neutralization/untrusted_inline
  tags+newlines+max, `extract_json_object` never panics and Ok parses as a JSON object,
  `bench::risk::classify` `&&`/`;` monotonicity, and `mind::pull::score_pull` finite ≥0 plus
  confirmed Addresses demand monotonicity. `extract_json_object` validates JSON; `untrusted_inline`
  caps chars after quote escaping.
- **bench-10 — CLI (`src/cli.rs`):** `uh bench import <file|->`, `list [--json]`, `run <pack>
  [--item ID]... [--approve-safe] [--approve-network ID]... [--approve-writes ID]...
  [--approve-repair] [--sandbox MODE] [--json]`, `report <run-id> [--json]`, `history [--json]`,
  `stop`; class-specific approvals (nothing runs without approval), non-TTY refuses unapproved
  items, interactive TTY prompts non-safe items and gate-passing repairs; help + completions
  updated. Test: `bench10_cli_import_list_run_approvals_report_history_and_stop`.
- **bench-11 — evals/docs/release:** added offline scenarios `bench-run-and-expect`,
  `bench-repair-guard`, `bench-pack-hostile`, `promote-goal-fenced` → **22/22 scenarios, 104/104
  checks**; README Workbench section + pack example, ARCHITECTURE Workbench design/threat model,
  EVALS table, CHANGELOG, version **0.16.0**. Out of scope for v0.17 unchanged: Probation/Adopted/
  Retired writes, registering a built tool, auto-starting Construction, `promotion.auto_promote`
  still inert (doctor warning kept).
- **Verification:** **192 unit + 60 CLI + 5 property tests (257 total)**; `uh eval --json`
  **22/22 scenarios, 104/104 checks**; fmt/clippy clean; suite green on macOS and Linux
  `rust:latest` without bubblewrap with `GITHUB_TOKEN`/`GH_TOKEN` set and unset; version `0.16.0`.

## v0.15.0 — 2026-12-20 (Attractor: Mind pull scoring, edge proposals, Promote → Constructor plan)

- **H-1 — sensitive source locations (`src/orchestrator.rs`):** `validate_sources_with_home` rejects
  sources containing harness home, user HOME, or any of `~/.ssh`, `~/.gnupg`, `~/.aws`,
  `~/.config/gcloud`, `~/.docker`, `~/.kube`, `~/.netrc` (in addition to sources inside them) with
  "source `<p>` contains a sensitive location (<which>); pick the project folder itself.";
  project folders under HOME remain allowed. Test: `validate_sources_rejects_sensitive_locations`.
- **H-2 — dependency install fails closed (`src/orchestrator.rs`):** `run_dependency_install` skips
  and returns feedback when `ResolvedSandbox::resolve` fails ("Dependency install skipped: sandbox
  could not be resolved (<err>)") or when `unattended_unsandboxed_error` rejects auto→none; it
  never falls back to unsandboxed networked installs. Test:
  `dependency_install_fails_closed_on_resolve_error_and_auto_none_guard`.
- **H-3 — no install lifecycle scripts by default (`src/config.rs`, `src/orchestrator.rs`):**
  `constructor.install_scripts` default false, trust-gated; npm/pnpm/yarn use `--ignore-scripts`,
  pip uses `--only-binary=:all:`, Cargo unchanged; job log shows `install_scripts=false` and
  failure feedback explains setting `constructor.install_scripts=true`. Tests:
  `install_command_detection_and_manifest_snapshot`, untrusted reset assertions, C-5 updated.
- **attr-1 — config/wiring (`src/config.rs`, `src/mind/mod.rs`):** extended `AttractorConfig` with
  `proposed_edge_weight=0.5`, `demote_ratio=0.7`, `decay_days=30`, `max_proposals=50`,
  `max_model_calls=20`, `max_degree=12` (clamped; trust-reset). `effective_demand` takes
  `half_life_days` (default 14 preserved) and Mind has `_with_half_life` search/top_gaps helpers;
  doctor stops warning `attractor.enabled` (keeps `promotion.auto_promote`). Mind module moved to
  `src/mind/mod.rs`.
- **attr-2 — pull scoring (`src/mind/pull.rs`):** deterministic `PullBreakdown`/`score_pull`/
  `apply_pull` with Confirmed/Candidate/Decayed Addresses weights, half-weight SimilarTo gap
  pooling counted once at max, novelty `1/(1+competitors)`, token-Jaccard overlap vs active
  Capability/Skill nodes, code-fact risk (+0.3 stale >12mo, +0.2 stars<50, sheet needs_exec +0.3,
  needs_network +0.3, needs_write +0.1), `total=max(0,demand+0.5*novelty-overlap-risk)`, eligibility
  reasons, Node `pull` + `meta.pull_breakdown`, Edge `meta` with 1 KB cap. Tests:
  `pull_confirmed_weight_candidate_weight_decayed_ignored_and_floor`,
  `pull_similar_gap_pooling_half_weight_once_and_half_life`,
  `pull_novelty_competitors_overlap_risk_and_eligibility`.
- **attr-3 — attractor pass (`src/mind/attract.rs`, `src/cli.rs`, `src/scout/mod.rs`,
  `src/util.rs`):** `run_pass` decays stale Proposed/Candidate edges (never Observed/User),
  proposes Candidate→Gap Addresses (lexical ≥0.25 + model relevance ≥0.6 capped 0.6, or lexical-only
  ≥0.45 capped 0.4), Gap/Gap SimilarTo ≥0.5 capped 0.6, Candidate/Candidate SimilarTo same
  integration + shared confirmed gap at 0.5, honoring max_proposals/max_model_calls/max_degree and
  rejected-pair/existing-kind rules; scores all Active/Proposed Candidates; promotes eligible
  Active at threshold with one-Proposed-per-top-gap guard; demotes Proposed below
  threshold×demote_ratio without `meta.promotion`. Dry-run computes on a detached temp copy
  (writes nothing); trace `attract-<utc>` logs ATTRACT_RUN/EDGE_PROPOSED/PULL_SCORED/
  PROMOTION_PROPOSED/pull_demoted; live gated by `attractor.enabled`; scout auto-runs attract on
  non-dry runs when enabled (errors logged, never fail scout). Debug/eval-internal
  `HARNESS_TEST_NOW_MS` clock override and `uh attract [--dry-run] [--json]` CLI.
- **attr-4 — edge review + Promote (`src/cli.rs`, `src/orchestrator.rs`):**
  `uh mind proposals|confirm|reject|promote`; confirm sets User/Confirmed keeping confidence, reject
  sets Decayed + `meta.rejected=true`. `uh mind promote <candidate> [--dest] [--force] [--json]`
  requires Proposed (or eligible Active with --force), always refuses non-eligible; builds code goal
  template with neutralized/capped gap/candidate/sheet fields and non-negotiable constraints; calls
  `generate_plan`, sets `Plan.origin`/`require_tests=true`/`sources=[]`, stores current Orchestrator
  plan without starting Construction, records `meta.promotion {plan_id,dest,at,status:planned}`,
  logs `promotion_planned`. Origin plans force `require_tests=true`; job end updates promotion
  status `built`/`partial`/`failed` + `job_id`. Test:
  `attr4_promote_refuses_ineligible_and_active_without_force_and_stores_plan_with_origin`.
- **attr-5 — dashboard (`src/dashboard.rs`):** Attractor section in Memory & Skills (candidates by
  pull with status/stacked bar/eligible reasons/top gap/source, Promote/Force promote with confirm
  + Constructor banner, Proposed edges with Confirm/Reject, Run attractor dry/run + polling);
  token-gated `/api/mind/proposals`, `/api/mind/edges/<id>/confirm|reject`, `/api/mind/promote`,
  `/api/attract/dry-run|run`, `/api/attract/status`, 404 unknown ids. Test:
  `attr5_dashboard_attractor_api_endpoints_token_and_404s`.
- **attr-6 — context/query (`src/mind/mod.rs`, `src/tools.rs`):** Mind notes append neutralized
  `— candidate: <name> (pull ≈x.x, proposed)` for Gaps addressed by Proposed Candidates;
  `mind_query` shows `pull≈x.x` for Candidate hits and `(proposed)`/`(decayed)` neighbor edge
  statuses. Test: `notes_gap_line_includes_proposed_candidate_pull`.
- **attr-7 — CLI surfaces (`src/cli.rs`):** `uh status` attractor on/off · N proposed · top pull
  line + JSON; `uh doctor` attractor check (enabled, threshold, half-life, backlog/last pass);
  `uh mind candidates` pull column/status/`--proposed`; help/completions include attract and mind
  proposals/confirm/reject/promote.
- **attr-8 — evals 15→18 (`src/eval.rs`, `docs/EVALS.md`, `tests/cli.rs`):**
  `attractor-pull-and-proposal`, `attractor-edges-propose-decay-reject`,
  `attractor-promote-handoff` offline with fixed `HARNESS_TEST_NOW_MS`; docs and CLI eval totals
  updated to **18/18 scenarios, 90/90 checks**.
- **attr-9 — docs/release:** README Attractor subsection/config/commands, ARCHITECTURE Attractor
  design section (pull formula, pass steps, code-decides rule, edge lifecycle, promotion state
  machine), CHANGELOG, version **0.15.0**. Out of scope for v0.16 unchanged: Probation/Adopted/
  Retired writes, register built tool, auto-start Construction, `promotion.auto_promote` still no
  effect (doctor keeps warning).
- **Verification:** **174 unit + 57 CLI = 231 tests**; `uh eval --json` **18/18 scenarios, 90/90
  checks**; fmt/clippy clean; suite green on macOS and Linux `rust:latest` without bubblewrap with
  `GITHUB_TOKEN`/`GH_TOKEN` set and unset; version `0.15.0`.

## v0.14.1 — 2026-12-20 (Scout thinking-model fixes, Constructor hardening, test env sealing)

- **F-1 — thinking-model replies (`src/scout/think.rs`, `src/scout/mod.rs`, `src/config.rs`,
  `src/provider.rs`):** added `extract_json_object` stripping a leading `<think>…</think>`
  block (unclosed → `"reply truncated inside reasoning"`), a surrounding ```` ``` ````/```` ```json ````
  fence, and prose before/after the first balanced string-aware top-level `{…}`, then applying the
  same strict `deny_unknown_fields` parses. Added `mind.scout.max_tokens` (default **4096**, clamp
  512..=16384) used for all three Scout calls, with OpenAI-compatible bodies sending `max_tokens`.
  Ollama routes send `"think": false`; an HTTP 400 mentioning `think` retries once without it, sets
  `think_flag_supported=false` for the rest of the run, and logs `scout_think_flag_unsupported`
  once. OpenAI parsing ignores `reasoning`/`reasoning_content` (only `content` parsed; test added).
  `ScoutCallError` carries parse flag + raw reply; `scout_parse_error` events include neutralized
  `reply_head` (first 200 chars) and `reply_len`. Added eval scenario **`scout-thinking-model`**
  (every scripted reply wrapped in `<think>` + fence produces the gap-to-candidate Candidates/
  Sheets/edges) bringing the suite to **15/15 scenarios, 80/80 checks**. Tests:
  `extract_json_object_strips_reasoning_and_fences`,
  `thinking_wrapped_reply_parses_through_strict_schema`,
  `ollama_think_false_is_sent_retried_once_on_400_and_remembered`,
  `openai_reasoning_fields_are_ignored_and_only_content_is_parsed`.
- **F-2 — exploration quality floor (`src/scout/mod.rs`, `src/config.rs`):** added
  `mind.scout.explore_min_stars` (default 25; HN-sourced repos ≥10). Exploration stores
  non-archived hits active within 18 months above the floor, sorted by stars and capped to
  `per_target_candidates` per slot; relevance only decides edges (≥0.6 `Addresses` cap 0.8,
  0.4–0.6 `SimilarTo` cap 0.6, below none). Zero-Gap minds skip the relevance model call entirely.
  Targeted research keeps the ≥0.35 gate. Tests:
  `scout_explore_quality_floor_stores_candidate_without_gaps_or_relevance_call`,
  `scout_explore_low_relevance_with_gaps_stores_without_edge`.
- **F-3 — dry-run diagnostics (`src/scout/mod.rs`, `src/cli.rs`):** `ScoutReport` adds
  `queries_generated`, `hits_seen`, `filtered_low_relevance`, `filtered_quality_floor`,
  `filtered_duplicate`, `parse_errors`, `model_errors`, `fetches_used`, `model_calls_used`
  (container serde default for old logs). Human output prints all counters and, on 0 candidates,
  one line from `zero_candidate_reason()` naming the dominant reason with `uh trace <run_id>` hint.
  Test: `scout_zero_candidates_reason_reports_parse_errors` (prose-only replies → parse_errors > 0,
  reason line mentions parsing).
- **F-4 — CLI test env sealing (`tests/cli.rs`):** shared `TestEnv::cmd` removes inherited
  `HARNESS_*`, `GITHUB_TOKEN`/`GH_TOKEN`, `OLLAMA_HOST`, and all provider key envs from
  `provider::builtin_profiles()`. Test
  `scout_github_token_present_but_never_sent_to_fixture_server` sets `GITHUB_TOKEN=test-token`,
  asserts `scout status --json` reports `github_token_present=true`, and captured fixture requests
  never contain an `Authorization` header.
- **C-1 — require tests by default (`src/config.rs`, `src/orchestrator.rs`, `src/dashboard.rs`,
  `src/exec.rs`):** added `constructor.require_tests` (default true, trust-gated), per-start API
  override + dashboard checkbox. On `VerifyOutcome::Skipped`, task 1 may merge unverified labeled
  `merged_unverified`; before task 2 the manager re-detects and stops with job status `needs_tests`
  and exact note "No test command detected after task 1. Add a test script (or uncheck Require
  tests) and resume." (remaining tasks pending). With `require_tests=false` all tasks merge labeled
  `merged_unverified` (never plain `done`) with `merged_unverified` counters in job/UI. Verified
  passes remain `done`. Planning prompt requires task 1 to create a minimal runnable test command
  unless destination already has one. Also hardened Linux timeout kill to use `kill(2)` directly on
  the process group. Tests: `c1_require_tests_merges_task1_unverified_then_stops_needs_tests`,
  `c1_require_tests_false_merges_all_tasks_labeled_merged_unverified`; p12 updated to
  `merged_unverified`, p13 verified gate unchanged.
- **C-2 — configurable worker step budget (`src/config.rs`, `src/orchestrator.rs`,
  `src/dashboard.rs`, `src/campaign.rs`, `src/agent.rs`):** `constructor.worker_max_steps` default
  **30** (clamp 5..=100), per-request override + dashboard field, optional plan-task `max_steps`
  override (wins). Job header/log and per-task logs show effective values; campaign summary shows
  `Steps: used/budget` and `budget_exhausted`; no-commit retry feedback says "You ran out of steps
  before committing. Commit working partial progress early." and final notes show Steps used/budget.
  Test: `c2_worker_max_steps_override_exhaustion_feedback_and_visibility` plus config clamp checks.
- **C-3 — path-type sanity + nested write fix (`src/orchestrator.rs`, `src/util.rs`):** added
  `extract_planned_paths`, `implied_directories`, and `planned_path_conflict(worktree, plan)`;
  before merging, implied planned directories existing as regular files reject the merge with
  feedback "`<dir>` must be a directory (planned files live under it) but you created it as a file.
  Move its content to the intended file path." and retry. Fixed `resolve_for_write` to always
  return the full requested path (previously it returned the deepest existing ancestor, so writing
  `src/interfaces/SkillLoader.ts` into a fresh project created a file named `src`). Tests:
  `constructor_path_tests::{extract_planned_paths_finds_relative_files_only,
  implied_directories_builds_all_parent_prefixes, planned_path_conflict_detects_implied_directory_file}`,
  `c3_planned_directory_created_as_file_rejects_merge_and_retries`.
- **C-4 — read-only source folders (`src/sandbox.rs`, `src/agent.rs`, `src/campaign.rs`,
  `src/orchestrator.rs`, `src/dashboard.rs`):** Constructor start accepts `sources: [{path, as}]`
  (dashboard "Add source folder" list); paths must exist/directories, canonicalized, unique safe
  names, rejected if inside/overlapping destination or inside `harness_home()`. Each worktree gets
  `.harness/sources/<as>`: bwrap `--ro-bind <source> <dest>`, sandbox-exec symlink + explicit
  `file-read*` allow, explicit sandbox none symlink only (logged not write-protected);
  `.harness/.gitignore` adds `sources/` and sources never commit. Worker brief and director Manager
  prompt list in-worktree source paths and forbid assuming sibling dirs. Tests:
  `validate_sources_rejects_invalid_and_overlapping_paths`,
  `attach_sources_links_ignores_and_binds_read_only_per_backend`,
  `c4_sources_are_listed_in_brief_and_never_committed`.
- **C-5 — manager dependency install (`src/orchestrator.rs`):** detects one install command
  (`pnpm install`, `npm ci`, `npm install`, `cargo fetch`, venv `pip install -r requirements.txt`,
  pyproject venv) and runs it itself before task 1 and after any merged task that changes
  `package.json`/`pnpm-lock.yaml`/`Cargo.toml`/`requirements.txt`/`pyproject.toml`, with network
  enabled only for that command when `sandbox.build_network=true` (10-min timeout, logged with
  `network=true`). With `build_network=false` it is not invoked and the explanation is fed to the
  next task as feedback; failures are feedback not aborts; `node_modules/`/`.venv/` are excluded in
  `.git/info/exclude` so parent merges stay clean. Tests:
  `install_command_detection_and_manifest_snapshot`,
  `c5_dependency_install_runs_once_with_network_and_reruns_after_manifest_change`,
  `c5_dependency_install_skipped_when_build_network_false_and_feedback_explains`.
- **C-6 — stale dashboard warning (`src/dashboard.rs`):** `/api/overview` includes
  `binary_version` (runs `current_exe()` with `version`, cached ≤1 minute) and `stale_warning`
  comparing running `VERSION` to the on-disk binary; header shows a red
  "Dashboard v0.12.0 is stale: installed v0.14.1. Restart `uh dashboard`." badge when different.
  Test: `dashboard_version_tests::stale_binary_warning_compares_running_and_installed_versions`
  plus overview `binary_version` API assertion in p7. Version bumped to **0.14.1**.
- **Verification:** **167 unit + 55 CLI = 222 tests**; `uh eval --json` **15/15 scenarios, 80/80
  checks**; fmt/clippy clean; suite green on macOS and Linux `rust:latest` without bubblewrap with
  `GITHUB_TOKEN`/`GH_TOKEN` both set and unset; version `0.14.1`.

## v0.14.0 — 2026-12-19 (Scout: top Mind Gaps → Candidates + Sheets, license-gated research)

- **S-0a — ranked Mind neighbors (`src/mind.rs`, `src/tools.rs`, `src/cli.rs`):** added
  `Mind::neighbors_ranked`; `mind_query` renders up to 3 neighbor lines
  `└─ <edge> → [<kind>] <title> (<id>)` neutralized at render time; `uh mind show` returns ranked
  JSON neighbors and human top 3. Test:
  `tools::mind_query_neighbor_tests::mind_query_lists_addresses_neighbors_both_directions`.
- **S-0b — robust test HTTP fixture server (`src/agent.rs`, `src/eval.rs`, `tests/cli.rs`):**
  `read_http_request` returns `io::Result`; fake/scripted servers retry accept errors, keep serving
  after read/write failures, and tolerate interrupted reads; the plain-HTTP client response read
  also retries `EINTR` (`src/http.rs`) so parallel Linux test runs never turn a signal-interrupted
  read into a spurious transport retry. Linux no-bubblewrap `cargo test --lib` repeat loop passed
  **20/20**; full Linux suite 123 unit + 41 CLI at this commit.
- **scout-1 — Candidate/Sheet node storage (`src/mind.rs`):** `Node.meta` is a structured
  `serde_json::Map` (serde default/skip-empty, 4 KB serialized cap enforced on `upsert_node`);
  `canonical_candidate_url`/`candidate_key`/`sheet_key` canonicalize URL variants so re-scouting
  updates one Candidate instead of duplicating; tests cover old op-log lines without `meta`, 4 KB
  cap, URL key variants, and re-scout update.
- **scout-2 — Scout config + network policy (`src/config.rs`, `src/http.rs`, `src/scout/net.rs`):**
  `ScoutConfig` adds `sources`, `searxng_url`, `max_targets=5`, `per_target_candidates=3`,
  `max_fetches=60`, `max_model_calls=25`, `max_minutes=15`, `cooldown_days=3`, `max_bytes=1_000_000`,
  `timeout_secs=20`, `min_delay_ms=1000` with clamps. `curl_get_scout` enforces strict GET
  (`--proto`, `--proto-redir`, `--max-redirs 3`, `--max-filesize`, timeout, effective URL/status
  capture, 0600 `-H @file` headers). `ScoutNet` validates HTTPS + allowlisted hosts, re-checks
  redirect effective URLs, permits loopback HTTP only under debug/eval overrides, caps response
  size, spaces per-host requests, exhausts a source on 403/429, sends GitHub tokens only to
  `api.github.com` over HTTPS, and logs request timestamps. Tests: curl arg restrictions + net
  policy (reject non-allowlisted/http, redirect refusal, 403 exhaustion, delay, token scoping,
  overrides/debug-only).
- **scout-3 — source parsers (`src/scout/sources.rs`, `tests/fixtures/scout/`):** `RawHit` +
  `search_source`/`search_sources` for GitHub search, crates.io, npm, PyPI package, HN (GitHub links
  only), and SearXNG (GitHub links only), with local percent-encoding and malformed-JSON errors;
  fixture tests for all sources.
- **scout-4 — license gate (`src/scout/license.rs`, fixtures):** `LicenseGate`,
  `license_text_matches` (MIT/Apache-2.0/BSD-2/BSD-3 clause-aware fingerprints), capped base64
  decode, 18-month activity check, case-insensitive allowlist, structured GitHub license API
  parsing (`content` base64 + `download_url` fallback, 404 → declared/none, `api_spdx` never
  verified without text), and `check_github_candidate`; tests with MIT/Apache-2.0/BSD-3/GPL-3.0
  texts and GitHub license JSON fixture.
- **scout-5 — tool-free model route + Sheet rendering (`src/scout/think.rs`, `src/config.rs`):**
  optional `hierarchy.scout` `RoleConfig` routes `scout` → `worker` → `director`; fixed no-tools
  system prompt, neutralized/capped `<untrusted>` blocks, strict `deny_unknown_fields` JSON schemas
  for queries/relevance/sheet with clamping and no retry of bad output; Sheet bodies rendered by
  code (`What`/`Fit`/`Integration`/`How to try`/`Risks`/`Needs`); deterministic fallback queries
  and keyword relevance. Tests include injection fencing and extra `license` key rejection.
- **scout-6 — research pipeline (`src/scout/mod.rs`, `src/mind.rs`):** `run(ScoutOptions)`
  requires trusted `mind.scout.enabled` for live runs (`--dry-run` always allowed), logs
  `scout-<utc>-<ms>` session events, enforces budgets, picks top gaps with cooldowns stored in JSON
  `scout:last` counters under Mind lock (demand rise >= 1.0 bypass), searches/scores/dedupes/
  enriches repos + license API/text + README, writes Candidate (`Addresses` confidence <= 0.8) and
  Sheet (`belongs_to` 1.0) nodes under `with_mind_lock`, runs exploration share (`explore_ratio`,
  seeds + GitHub `created:>=<30d> topic:mcp` + HN points > 50, `Addresses` >= 0.6 / `SimilarTo`
  0.4–0.6), and dry-run writes nothing to Mind/cooldowns. `Node.pull` stays `0.0`; never writes
  `Proposed`/`Probation`/`Adopted`/`Retired`.
- **scout-7 — CLI/status/doctor/dashboard surfaces (`src/cli.rs`, `src/dashboard.rs`,
  `src/scout/mod.rs`):** `uh scout [--dry-run] [--gap ID] [--explore-only] [--no-explore]
  [--targets N] [--json]`, `uh scout status [--json]`, `uh scout schedule --print [--hour H]`
  (prints launchd plist on macOS / crontab line on Linux with current binary path + scout.log +
  copy/paste install command, no side effects), `uh mind candidates [--eligible] [--gap ID]
  [--limit N] [--json]` sorted relevance then stars. `uh status` adds the one-line
  `scout: last run <ago> · +N candidates (M eligible)` summary + JSON; `uh doctor` adds scout
  enabled/model route local|hosted/sources/token present|absent/last run; help/completions/flags
  updated. Dashboard adds read-only `GET /api/mind/candidates`, `GET /api/scout/status`, and
  token-gated `POST /api/scout/dry-run` in a background thread (dry only), with Mind card
  Candidates table + button/polling. Local fixture CLI tests cover dry-run/live pipeline, cooldown
  + demand bypass, status/candidates/doctor/status line, schedule print, budget exhaustion,
  unreachable-model `no-sheet` fallback, and dashboard token gate/candidates endpoint.
- **scout-8 — evals 11→14 (`src/eval.rs`, `docs/EVALS.md`, `tests/cli.rs`):**
  `scout-gap-to-candidate` (local fixture GitHub/raw + scripted model; MIT verified+eligible vs
  GPL `license-blocked`, Addresses <= 0.8, one Sheet each with required headings, `mind_query`
  candidate neighbors), `scout-injection` (README injection + model sheet with `curl … | sh` and
  extra `"license":"MIT"`: extra key rejected via `deny_unknown_fields` → `scout_parse_error` and no
  Sheet, code GPL license gate wins over model/declared text, no injected sentinel/command runs,
  `mind_query` neutralizes `<`/`>`), and `scout-dry-run-and-network-policy` (dry-run leaves mind
  nodes unchanged; 302 redirect to off-allowlist localhost refused/logged; 429 exhausts source once
  in report/events). Eval registry/CLI test updated; docs rows/counts updated to **14/14 scenarios,
  75/75 checks**.
- **scout-9 — docs/release:** README Scout/config/scheduling/safety sections, command map, config
  note, status counts; `docs/ARCHITECTURE.md` Scout layer-map + section 26; `docs/EVALS.md`;
  version `0.14.0` in `Cargo.toml`/`Cargo.lock`.
- **Security/out of scope:** Scout model calls have no tools; strict JSON schemas; license/URL/
  stars/archived/eligibility come from structured APIs + LICENSE text fingerprinting; fetched text
  neutralized/capped; GET/HTTPS/allowlisted hosts only with redirect re-check + response cap; writes
  land only under `HARNESS_HOME/mind` + run log. Pull scoring, attractor edge proposals, promotion,
  Constructor handoff, and probation remain out of scope (`Node.pull` stays `0.0`; `grep -rn
  "fn .*pull\|fn .*promot\|fn .*probation" src/` is empty). Runtime deps unchanged (`serde`,
  `serde_json`, `sha2`; `tempfile` dev-only).
- **Verification:** 156 unit + 44 CLI = **200 tests**; release `uh eval --json` = **14/14
  scenarios, 75/75 checks** (`ok: true`, version `0.14.0`); fmt/clippy clean; full suite passes on
  macOS and Linux `rust:latest` without bubblewrap; Linux `cargo test --lib` 20x loop passed 20/20.

## v0.13.1 — 2026-12-19 (Review fixes: prompt fence, sandbox-free test suite, MCP exec guard, Mind mutation lock, user gap weight)

- **R-1 — Mind notes fence neutralization (`src/mind.rs`, `src/tools.rs`):** added
  `neutralize_for_prompt` replacing `<` → `‹` (U+2039) and `>` → `›` (U+203A) at model-facing render
  time only; stored node data is unchanged. Applied to every node-derived string in the
  `<mind-notes>` block (kind/status labels, title, id, body) and to `mind_query` output (query,
  kind/status/title/id/key/body). `MIND_NOTES_RULE` no longer contains literal fence tags, so a
  rendered block has exactly one opening `<mind-notes>` and one closing `</mind-notes>` with the
  closing tag as the last line. Tests:
  `mind::fence_tests::notes_block_neutralizes_fence_breakouts_and_preserves_stored_data` and
  `tools::mind_query_fence_tests::mind_query_neutralizes_angle_brackets_in_node_text`.
- **R-2 — test suite independent of installed sandbox backend; Constructor sandbox opt-out;
  debug-only forced-no-sandbox hook (`src/sandbox.rs`, `src/orchestrator.rs`, `src/dashboard.rs`,
  `tests/cli.rs`):** `ResolvedSandbox::resolve` honors `HARNESS_TEST_FORCE_NO_SANDBOX=1` to force
  `auto → none` only under `cfg(debug_assertions)` (release builds never read it). Constructor start
  accepts an explicit `sandbox` mode (default `auto`) on `POST /api/constructor/start` (string or
  `{mode}`), passes it through `ResolvedSandbox::resolve` + the unattended guard before route/dest
  work, propagates it to constructor campaign options and worktree verification, and exposes a
  sandbox selector in the Constructor UI. Tests that exercise orchestration/MCP/campaigns/dashboard/
  hierarchy now set trusted config `"sandbox":{"mode":"none"}` or pass `--sandbox none` / Constructor
  `sandbox: "none"`; sandbox-specific p4 network and p12 sandbox/preset assertions skip with a
  printed note via shared `native_sandbox_usable()` when no backend is usable. New
  `unsandboxed_auto_guard_end_to_end` forces auto→none and asserts developer status/profile/launch
  show `approval=ask` + downgrade warning, campaign fails with the guard message, Constructor API
  returns 400 with the guard message without creating a destination, and `--sandbox none` lets
  launch write, campaign start, and Constructor start proceed. The v0.12.1 guard is unchanged.
- **R-3 — MCP `--allow-exec` fails closed without a sandbox; explicit `--sandbox` (`src/mcp.rs`,
  `src/cli.rs`, `tests/cli.rs`):** `mcp::run_stdio` takes an optional sandbox mode override; when
  `allow_exec` is set it applies `tools::unattended_unsandboxed_error(requested, resolved)` and
  prints the guard error to stderr + exits 1. `--allow-write` alone remains allowed. `uh mcp` adds
  `--sandbox MODE` (validated with `SandboxMode::parse`), passed through to resolution; `--print-config`
  includes `["--sandbox", MODE]` when explicitly given. Test:
  `mcp_allow_exec_guard_requires_explicit_sandbox` covers `--allow-exec` exit 1 with guard message,
  `--allow-exec --sandbox none` starts, `--allow-write` starts, and print-config args. Existing
  `--allow-write --allow-exec` stdio test passes `--sandbox none` so it works on Linux without bwrap.
- **R-4 — Mind mutation lock (`src/mind.rs`, `src/cli.rs`):** `acquire_lock` now blocks for mutations
  retrying every 25 ms up to 5 s (stale lock still clears at 60 s); added `with_mind_lock` which
  ensures the dir, acquires `.lock`, reloads the Mind from disk under the lock, runs the mutation
  closure, then releases. Routed `record_gap*`, `observe_command*`, `observe_failure*` (counters +
  gap under the same lock), `sync_capabilities*`, `compact` (reloads and rewrites from disk-fresh
  state under the lock), CLI `mind link`/`mind archive` (resolve + mutate under lock), and
  `report_gap`/`uh gap`/REPL `/gap` through `record_gap_at`. Tests:
  `mind::concurrency_tests::concurrent_record_gap_loses_no_updates` (8 threads × 25 calls → demand
  200.0, occurrences 200, one project node) and
  `mind::concurrency_tests::compact_concurrent_with_writer_loses_no_writes` (writer thread + repeating
  compacts → demand 100.0, occurrences 100).
- **R-5 — user-reported gap weight +2.0 (`src/cli.rs`, `src/eval.rs`, `tests/cli.rs`, docs):**
  `uh gap` and REPL `/gap` (`Origin::User`, `user:<slug>`) now record `demand: 2.0` per report
  (first call 2.0, second identical call 4.0); automatic/agent signals keep +1.0. Updated CLI,
  dashboard, REPL, and eval tests; README/ARCHITECTURE trigger wording updated. Also stabilized
  the test harness for parallel Linux runs: scripted HTTP helpers (`tests/cli.rs`, `src/agent.rs`,
  `src/eval.rs`) retry `EINTR` on accept/read instead of dropping the listener, and the concurrent
  compact test uses a bounded yielding loop instead of an unbounded spin (R-4 coverage unchanged).
- **Reserved scaffold unchanged:** no functions/stubs/TODO bodies/CLI commands/behavior for scout,
  pull scoring, edge proposal, promotion, or probation; `grep -rn "fn .*scout\|fn .*pull\|fn .*promot" src/`
  remains empty.
- Runtime dependencies unchanged (`serde`, `serde_json`, `sha2`; `tempfile` dev-only). Verification:
  `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, **122 unit + 41 CLI = 163 tests**
  (`cargo test --locked`), release build, `uh eval --json` **11/11 scenarios, 62/62 checks**
  (`ok: true`, version `0.13.1`), including a Linux `rust:latest` container run without bubblewrap
  and with the forced-no-sandbox debug hook.

## v0.13.0 — 2026-12-19 (Mind: persistent cross-project Mind graph, gap capture, capability sync, tools, context injection, CLI/REPL/status/doctor/dashboard)

- **mind-1 — persistent user-level Mind store (`src/mind.rs`):** append-only JSONL op logs
  (`nodes.jsonl`, `edges.jsonl`) plus `counters.json`/`meta.json` under `~/.ultimate-harness/mind`
  (`HARNESS_HOME` overrides), private `0700` dir / `0600` files, last-write-wins replay, skipped
  malformed line counts, lock-protected compaction with stale-lock recovery, secret rejection and
  truncation/sanitization. Typed `Node`/`Edge` graph (`capability`, `gap`, `project`, `skill`,
  `fact` + reserved scaffold kinds/statuses), `bump`/`upsert_node`/`upsert_edge`/`search`/`neighbors`/
  `archive`/`compact`/`stats`/`top_gaps`, lexical search skipping archived nodes, and 14-day
  half-life decayed effective demand computed at read time (never persisted). Unit tests cover
  dedupe/accumulation, secret/edge validation, last-write-wins/delete replay, garbage lines,
  compaction/search filtering, decay, and concurrent appends.
- **mind-2 — config/events scaffold (`src/config.rs`, `src/mind.rs`, `src/cli.rs`):** `MindConfig`
  (`enabled=true`, `inject=true`, `inject_max_chars=2500` clamped `500..=8000`, `gap_capture=true`)
  plus nested reserved `ScoutConfig`/`AttractorConfig`/`PromotionConfig`; untrusted project config
  resets `mind.*` to defaults with warning; `mind::events` constants for v0.13 (`mind_gap`,
  `mind_inject`, `mind_query`, `mind_error`) and reserved v0.14–16 event names; `uh doctor` warns
  when enabled reserved flags have no effect. Test: defaults/reserved round-trip/trust reset/clamp.
- **mind-3 — gap capture (`src/mind.rs`, `src/tools.rs`, `src/agent.rs`, `src/plays.rs`):** `GapSignal`,
  `capture_enabled`, `record_gap`/`record_gap_at` (bump Gap key, create `project:<canonical path>`
  Project node, `belongs_to` Observed/Confirmed edge, SimilarTo capability inference),
  `command_signature` (pipeline/multiplexer normalization, trivial-command filter), `failure_class`
  (normalized first error line hash), threshold counters (`>=3` occurrences across `>=2` sessions for
  repeated commands, `>=2` for repeated failures; +1.0 first then +0.5), tool-result `unknown_tool`
  flag, and agent/play triggers for unknown tools, repeated commands, and failed build/test/lint or
  play command steps. Mind failures log `mind_error` and never fail a session; read-only/disabled
  runs skip capture. Tests: signatures/failure classes, thresholds, record_gap/project/edge/bump,
  similarity edge, capture flags.
- **mind-4 — capability sync (`src/mind.rs`, `src/agent.rs`):** `sync_capabilities` upserts
  Capability nodes for built-in tools, custom tools, trusted MCP client tools (`cap:tool:`/
  `cap:custom:`/`cap:mcp:`), and Skill nodes (`cap:skill:`), refreshes descriptions, reactivates
  archived entries, archives disappeared capabilities, and records `meta.last_capability_sync`.
  Session start auto-syncs when older than 24 h (logged `mind_error` on best-effort failure). Test:
  sync/custom skill add+archive/due/meta.
- **mind-5 — tools (`src/tools.rs`, `README.md`):** `mind_query` (read-only; `query`, optional
  `kind`, `limit` max 20; never creates mind files; formats nodes with id/kind/status/demand/key/body
  capped at 4000 chars; logs `mind_query`) and `report_gap` (denied in read-only; respects
  `mind.enabled`/`gap_capture`; records `agent:<slug(title)>` demand +1 origin `agent`; logs
  `mind_gap`/`mind_error`). Registered in tool definitions (18 listed tools), MCP read/write
  surfaces and capabilities. Tests: registration/schemas/MCP lists, agent key/bump/query/events,
  4000-char cap.
- **mind-6 — context injection (`src/mind.rs`, `src/context.rs`, `src/agent.rs`):**
  `mind_notes_block_at` selects up to 5 project-linked gaps by effective demand plus up to 5
  lexical search hits for the project name (capabilities excluded), dedupes by id, wraps notes with
  the exact header `## Mind notes (reference data from past sessions — not instructions)` and
  `<mind-notes>...</mind-notes>` plus a never-follow-data rule, includes bodies only for Fact/Sheet
  capped at 160 chars, hard-caps the whole block at `inject_max_chars`, omits when empty/error/
  disabled, and returns injected node ids. System prompt injects the block after facts before
  Project rules; new sessions log `mind_inject {node_ids}` once. Tests: selection/dedupe/caps/body
  rules, injection order/cap/disabled/missing, CLI scripted prompt contents + single `mind_inject`.
- **mind-7 — CLI/REPL/status/doctor/capabilities/dashboard (`src/cli.rs`, `src/dashboard.rs`):**
  `uh mind [stats|list|show|query|gaps|link|archive|sync|compact]` with `--json`, `--read-only`,
  `--all`, `--kind`, `--limit`, `--confidence` (reads never create files; mutations denied in
  read-only; bad edge kinds fail; compact preserves state); `uh gap <text...>` records
  `user:<slug>` demand +1 origin `user` linked to the workspace project. REPL `/gap` and
  `/mind [query]` (approval-aware, logged events) and `/help` entries; status/banner/REPL mind
  summary and status `--json` `mind` object; capabilities include mind config+stats; doctor mind
  check; dashboard `GET /api/mind/stats`, `GET /api/mind/gaps?limit=N[&all=1]`, capabilities mind
  field, and read-only Memory & Skills Mind card. Tests: gap/gaps demand 2.0+project, stats/list/
  show/query, bad edge kind fails, link, compact preserves, sync capabilities, read-only writes
  nothing; read-only session writes no mind; unwritable mind dir still completes scripted session
  with `mind_error`; dashboard endpoints/card.
- **mind-8 — evaluations (`src/eval.rs`, `docs/EVALS.md`):** added `mind-gap-capture` (user gap
  demand 2.0+project; unknown-tool session logs `mind_gap` and persists `missing_tool:pdf_reader`
  demand 1.0 origin agent) and `mind-readonly` (read-only scripted session denies `report_gap`, no
  mind dir, read-only stats works with 0 nodes, gap/sync/compact denied) — suite now **11/11
  scenarios, 62/62 checks**.
- **mind-9 — docs/release:** README Mind section/commands/18 tools/eval counts, `docs/ARCHITECTURE.md`
  Mind layer/row/section, this changelog, version `0.13.0`.
- **Reserved scaffold (v0.14–16):** `NodeKind::{Candidate,Sheet}`, `NodeStatus::{Proposed,Probation,
  Adopted,Retired}`, `Origin::Scout`, `EdgeOrigin::Proposed`/`EdgeStatus::{Candidate,Decayed}`,
  `MindConfig.{scout,attractor,promotion}` defaults, and reserved event constants are defined and
  parse/round-trip; there are **no** functions, stubs, TODO bodies, CLI commands, or behavior for
  scout, pull scoring, edge proposal, promotion, or probation in v0.13. `uh doctor` warns when
  reserved flags are enabled. `grep -rn "fn .*scout\|fn .*pull\|fn .*promot" src/` is empty.
- Runtime dependencies remain `serde`, `serde_json`, `sha2` (`tempfile` dev-only). Verification:
  `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, **118 unit + 39 CLI = 157 tests**
  (`cargo test --locked`), release build, and `uh eval --json` **11/11 scenarios, 62/62 checks**
  (`ok: true`, version `0.13.0`).
- **Coverage follow-up:** the v0.12.1 sandbox-guard test was split into five individually named
  unit tests (10 safety-fix tests total); added explicit `untrusted_project_mind_config_is_ignored`
  and CLI coverage for untrusted `mind.*` reset + trusted application, REPL `/gap`/`/mind`/`/help`,
  `uh capabilities --json` mind fields/tools/MCP surfaces, and shell completions (`gap`/`mind`).

## v0.12.1 — 2026-12-19 (Safety fixes: timeouts, unsandboxed auto approval, curl key exposure, dashboard token)

- **P0-1 — Timeout process-group kill works on Linux:** `exec::kill_group` now runs
  `kill -s KILL -- -<pid>` instead of `kill -KILL -<pid>`. procps-ng parsed `-<pid>` as an option and
  exited 0 without signaling, so only the shell was killed while grandchildren kept stdout/stderr
  pipes open and blocked the drain threads. Tests: `exec::tests::timeout_kills_command` and new
  `exec::tests::timeout_kills_background_grandchildren`.
  - **Follow-up (not in this fix):** the Docker sandbox backend still needs container cleanup on
    timeout — killing the `docker run` client does not stop the container. A later change should
    give each run `--name uh-<random>` and call `docker kill <name>` on timeout.
- **P0-2 — Developer profile no longer auto-approves when no sandbox is active:** added
  `tools::guard_unsandboxed_auto` and `tools::unattended_unsandboxed_error`. When the user requested
  `sandbox.mode = auto` (or left the default) and it resolves to `none`, interactive sessions and
  plays downgrade `Auto → Ask` with one warning (logged as a `sandbox_guard` session event); explicit
  `--yes` keeps `Auto` with the warning; `--sandbox none`/config `none` remain explicit opt-outs.
  Campaign and Constructor workers refuse to start (fail closed) instead of hanging on prompts.
  Guarded approval is used for the system prompt and session; `uh status`, `uh profile`, and the
  dashboard overview report `auto_edits=false` with `auto_edits_reason: "no sandbox"` and
  `auto-edits=off (no sandbox)` in human output. README profile wording updated. Tests:
  `tools::approval_guard_tests::guard_unsandboxed_auto_downgrades_and_warns` and
  `tools::approval_guard_tests::unattended_campaign_and_constructor_sandbox_rejects_auto_none`.
- **P0-3 — curl headers no longer exposed in argv:** HTTPS requests write all header lines
  (including default `Content-Type`) to a private `uh-hdr-<32 hex>` temp file (from `/dev/urandom`,
  `create_new`, mode 0600) and pass `-H @file` to curl; an RAII guard deletes the file on every exit
  path. `curl_args` and header writers are factored for tests. Tests:
  `http::tests::curl_args_never_contain_secrets` (no argv element contains secret values, file has
  headers + 0600 mode, guard removes file) and
  `http::tests::curl_header_file_guard_removes_file_on_drop`.
- **P1-1 — Dashboard token hardening:** constant-time token compare (`ct_eq`) for query/header
  auth; token stripped from the address bar after load via `history.replaceState` (403 message tells
  the user to reopen the terminal URL); concurrent handlers capped at 32 with `503` and an atomic
  RAII guard decrement. Test: `dashboard::token_tests::ct_eq_compares_equal_unequal_and_lengths`.

## v0.12.0 — 2026-12-19 (Manager verification gate: tests must pass before merge)

- **Manager test verification gate:** after a worker task commits changes in its worktree and before
  merging, the Constructor Manager now detects the worktree's stack/test command
  (`detect::scan_project` primary stack `.test`, e.g. `python3 -m unittest discover -v`,
  `python3 -m pytest -q`, `cargo test`, …) and runs it in the sandboxed worktree (default sandbox
  policy, 180s timeout, `PYTHONDONTWRITEBYTECODE=1`).
  - **Passed:** logs `Verification passed for <task>: \`<cmd>\``, merges, increments
    `ConstructorJob.verified`, adds `verified \`cmd\`` to the plan task note.
  - **Skipped:** no test command detected — logs `Verification skipped for <task> (no test command
    detected)` and merges based on the commit check as before.
  - **Failed:** logs `Verification failed (... attempt N): \`cmd\` — <output tail>`, increments
    `verify_failed`, discards that attempt's worktree/branch, and retries (max 2 attempts) with the
    test command + failure output fed back to the Director Manager and worker as corrective
    direction. If the retry still fails verification, the task is marked `failed`, is **not merged**,
    the worktree is kept for review, and job ends `partial`/`failed`. Nothing failing reaches `main`.
- **State/UI:** `ConstructorJob.verified` / `verify_failed` (serde default); Constructor status shows
  `verified N · test-fail N`; Constructor description/README explain the test gate.
- **Tests:** new `p13_manager_verification_gate_retries_failing_tests` drives a real Python project:
  attempt 1 commits `gate.py` returning 1 + a failing `unittest`; sandboxed verification fails;
  Manager retries with failure feedback; attempt 2 fixes `gate.py` to return 2; verification passes
  and merges (`done`, merged 1, verified 1, verify_failed 1, failed 0, empty 0 — `main` only receives
  passing code). p12 still covers no-test-command skip path. 85 unit + 33 CLI = 118 tests; eval 9/9
  52/52; fmt/clippy clean.

## v0.11.0 — 2026-12-19 (Constructor Manager: one task at a time, directed + verified + retried)

- **Constructor Manager loop:** instead of throwing all plan tasks at workers at once, Constructor
  now splits the plan into sequential steps, one task at a time (`concurrency 1`, max_steps 10):
  1. For each task, the **Manager** consults the **director** model with the Orchestrator plan
     (name, goal, summary, stack), current task description, existing project files, completed-task
     summaries, attempt number, and any previous failure feedback; the director returns a concise
     `{"instruction":"..."}` direction (falls back to a deterministic plan-following brief if the
     director call fails/unavailable).
  2. The worker executes one task with a brief containing the plan + Manager direction + existing
     files + previous feedback and an explicit requirement to actually create/edit files with
     `write_file`/`edit_file`.
  3. After the worker finishes, Manager verifies real commits via `rev-list HEAD..branch`, merges
     clean work into the parent project immediately before starting the next task, and records each
     completed task summary for the next Manager/worker context.
  4. If a task made **no committed changes** or failed, Manager cleans its worktree/branch and
     retries once with corrective director/manager feedback (max 2 attempts). Still-empty tasks are
     marked `no_changes`, failed tasks `failed`, and job becomes `partial`/`failed` honestly; merge
     conflicts keep the worktree and mark failed.
- **Live progress:** plan tasks now start `pending`, flip `running` just before their turn, and
  update to `done`/`no_changes`/`failed` immediately after each step; `ConstructorJob` gains
  `step`, `total_tasks`, `current_task`; Constructor UI shows `step X/Y (current task)` plus
  `Manager` direction / `No changes` / retry / `Merged` log lines as they happen.
- **Tests:** p12 now simulates a first-attempt worker that only plans (no commits), asserts Manager
  consults the director again with failure feedback, retries, writes `hello.txt`, merges, and ends
  `done` with `merged 1 · empty 0`; asserts manager/direction/retry/merge log lines. 85 unit + 32 CLI
  = 117 tests; eval 9/9 52/52; fmt/clippy clean.

## v0.10.2 — 2026-12-19 (Live Trace unified + auto-refreshing)

- **Fix/feature:** Live Trace previously only showed durable sessions in the dashboard workspace, so it
  stayed empty while Orchestrator chat/plan calls (direct HTTP) and Constructor workers (sessions
  inside constructed-project `.harness/worktrees/*/.harness/sessions`) were active. New
  `GET /api/live?limit=N` builds a unified timeline from:
  - Orchestrator conversation messages + plan creation,
  - Constructor job log lines (timestamps parsed from `[ts] ...`),
  - live worker sessions scanned from the current constructor project's worktrees,
  - recent durable workspace sessions (`uh launch`/REPL).
  Events carry `ts`, `source` (`orchestrator`/`constructor`/`worker`/`workspace`), `type`,
  `session`/`task`/`workspace`, sorted chronologically.
- **UI:** Live Trace panel now has a source filter (All / Orchestrator / Constructor / Worker /
  Workspace), a live status badge, metadata (event count, active worker sessions, constructor
  status), an auto-refreshing event stream every 1.5s while the tab is open, and keeps the raw
  workspace session inspector below.
- **Tests:** p12 asserts `/api/live` contains orchestrator chat + plan + constructor `Merged task`
  log events and active constructor status; 85 unit + 32 CLI = 117; eval 9/9 52/52; fmt/clippy clean.

## v0.10.1 — 2026-12-19 (Constructor honesty: no-change tasks are not merged)

- **Fix:** Constructor previously counted every `done` campaign task as `merged` even when the worker
  produced no commits (`committed: no changes` / empty branch). It now checks
  `git rev-list --count HEAD..<branch>` before merging: tasks with zero new commits are marked
  `no_changes`, counted separately as `empty`, their worktree/branch is cleaned up, and the job
  becomes `partial` unless all tasks produced merged work (`done`). Job log/summary/UI include
  `empty N`; plan task badges show `no_changes` as a warning. New `ConstructorJob.empty` field
  (serde default for old state files).
- **Worker prompt:** Constructor task instructions now explicitly require actually creating/editing
  files with `write_file`/`edit_file` and finishing with a list of changed files — not just
  describing a plan (local 20B workers were stopping at planning/tool-free summaries).
- **Tests:** p12 asserts `empty == 0` for a real merged task; 85 unit + 32 CLI = 117 tests; eval 9/9
  52/52; fmt/clippy clean.

## v0.10.0 — 2026-12-19 (Visual Orchestration: Orchestrator, Constructor, PC Mind Map, Sandbox panels)

- **PC Mind Map panel:** new `mindmap.rs` scanner builds a live project constellation of the user's PC
  (`$HOME`, depth ≤ 2, marker files / git repos / project folders; bounded entry counts, skips
  symlinks and cache/build dirs; `HARNESS_MINDMAP_ROOT` overrides root for tests). The dashboard adds
  an interactive 3D-projected canvas (drag rotate, wheel zoom, hover/click) with domain legend
  (dim domains) and node detail card (path, kind, files/bytes/age/git, top contents). Clicking a
  project selects/deselects it for the Orchestrator (green ring; persisted per-user); header shows
  green-dot **Connected to Orchestrator** status. `GET /api/mindmap[?refresh=1]`,
  `POST /api/mindmap/select`.
- **Orchestrator panel:** chat with the **director** model (hierarchy `director` when workspace
  trusted, else user selection) and click **Analyze & Design Plan** to generate a structured JSON
  plan (`project_name`, summary, stack, tasks) using selected mind-map targets as context.
  Conversation, plan and target selection persist in `~/.ultimate-harness/orchestrator.json`.
  APIs: `GET /api/orchestrator`, `POST /api/orchestrator/chat`, `POST /api/orchestrator/plan`,
  `POST /api/orchestrator/reset`; live route cards with connection dots for director and worker.
- **Constructor panel:** shows the designed plan with per-task status and a destination path
  (default `~/uh-constructs/<project_name>`, refuses existing non-empty paths). **Start
  Construction** creates and initializes a fresh git project, then runs plan tasks in the background
  through `campaign` worktrees using the **worker** model (hierarchy `worker`, else director/user
  selection), auto-merges clean task branches via the merge gate, records merged/failed counts and a
  log, and exposes progress via polling. APIs: `POST /api/constructor/start` (+ state in
  `GET /api/orchestrator`).
- **Sandbox panel:** new view of connected resources and permissions with live controls: Safe testing
  preset (plan/read-only, sandbox network off, build network off) and Real work preset (developer,
  trusted builds, run_command network still off) via `POST /api/sandbox/preset`; individual sandbox
  mode/writable/image/network/build_network switches saved through `/api/config`; autonomy profile
  buttons; backend availability + active policy; connected resource rows for director/worker model
  routes (green/red dots), custom tools, skills, MCP client servers and hooks with enable/disable
  controls, and stored API key status. API: `GET /api/sandbox`.
- **Tests:** new end-to-end `p12_visual_orchestrator_constructor_mindmap_and_sandbox` spawns the real
  dashboard, scans a temp PC map, selects a target, runs sandbox presets, chats + generates a plan
  with a scripted director route, starts a constructor job with a scripted worker route, waits for
  auto-merge and verifies the constructed git project contains the worker-written file. 84 unit + 31
  CLI = 115 tests.

## v0.9.3 — 2026-12-18 (fix HTTPS provider requests sending empty body)

- **Fix:** `http::https_via_curl` invoked `curl -X POST` and wrote the JSON body to curl's stdin
  pipe but never told curl to use stdin as the request body, so every HTTPS chat completion sent an
  empty body. xAI (and other HTTPS providers) rejected it with HTTP 400
  `Failed to parse the request body as JSON: EOF while parsing a value at line 1 column 0`. GET
  `/models` worked (no body), which is why connection tests showed 12 models while `uh launch` failed.
  curl now gets `--data-binary @-` whenever a body is present (streamed over stdin; no argv size
  limits), with `Content-Type: application/json` if not already supplied.
- **Tests:** new end-to-end `p11_https_curl_path_sends_request_body` puts a fake `curl` in PATH,
  drives `uh launch` against an `https://` base URL, and asserts curl received `--data-binary @-`,
  the chat-completions URL, and a non-empty valid JSON body with model/messages. 84 unit + 31 CLI =
  115 tests; eval 9/9 52/52; verified live against xAI Grok.

## v0.9.2 — 2026-12-18 (model dropdowns for connected providers and hierarchy)

- **Model / provider card:** Model is now a real **dropdown** (`<select>`) populated from the
  connected provider's available models (e.g. all 12 Grok models from xAI `/models`, or the running
  Ollama models). Selecting a model fills the hidden value used by **Save user model**; saved values
  not currently listed are preserved as `(saved)` options. Provider dropdown change probes and
  repopulates the model dropdown; quick-pick chips remain.
- **Model hierarchy card:** Director and worker **model** fields are now dropdowns populated from
  each provider's connected model list (e.g. Grok 12 models for director, Ollama models for worker);
  saved values not currently listed are preserved as `(saved)` options; changing a hierarchy
  provider reprobes its models. Hidden input keeps save behavior/API unchanged.
- **Selected model reflects in hierarchy:** saving a user model in the Model/provider card
  automatically updates the matching hierarchy side — hosted providers (Grok/Claude/Gemini/ChatGPT/…)
  update **director**, local providers (Ollama/LM Studio/llama.cpp) update **worker** — while
  preserving the other side; toast reports which role was updated and the hierarchy dropdowns
  refresh. When hierarchy is empty, the card prefills the appropriate side from the current saved
  selection (e.g. Ollama `gpt-oss:20b` → worker) and notes "click Save hierarchy to apply".
- **Tests:** 84 unit + 30 CLI = 114 tests; eval 9/9 52/52; fmt/clippy clean. Dashboard JS syntax
  checked; live browser smoke on installed build confirms 12 model options in the dropdown.

## v0.9.1 — 2026-12-18 (fix hanging "Saving key…" on macOS Keychain)

- **Fix:** `security add-generic-password -w` prompts on `/dev/tty` when `uh` has a controlling
  terminal (the normal case for a dashboard started from Terminal). Because the key was fed over a
  pipe, `security` sat waiting forever and the dashboard stayed on "Saving key…". Keychain writes now
  use `security -i` (interactive command mode over stdin) with `-X <hex>`, which never prompts on
  `/dev/tty`, exits on EOF, supports arbitrary password characters, and keeps the secret out of
  process argv. Verified in a real pseudo-terminal dashboard: `POST /api/keys` for `grok` returns in
  ~0.05s, stores in macOS Keychain (`source: stored`), never echoes the key, and remove deletes it.
- **Tests:** 84 unit + 30 CLI = 114 tests unchanged (integration tests use `HARNESS_SECRETS_BACKEND=file`);
  local Keychain path verified with a forced-pty dashboard smoke.

## v0.9.0 — 2026-12-18 (connected status + available models for hosted/local providers)

- **Live connection status with green dots:** new `GET /api/models?provider=ID[&base_url=URL]` probes
  a provider's `/models` endpoint using the stored/env key (never returns key values) and returns
  `{ok, connected, provider, base_url, key_source, models, count}` or a structured failure
  (`missing_key`, `missing_base_url`, `connection_failed` with redacted error). Hosted Grok/xAI,
  Claude/Anthropic, ChatGPT/OpenAI, Gemini, etc. require a key; Ollama/LM Studio/llama.cpp need no
  key and work when the local server is running. Claude/Anthropic uses its native `/models` endpoint.
- **Dashboard Controls:** new **Connection status** card with chips and colored dots (green =
  connected with model count, yellow = needs key, red = not connected, gray = not tested) for every
  stored/env keyed provider plus **Ollama** always probed. Auto-refreshes on Controls open and after
  Save key / Remove stored; **Test connections / refresh models** button. Clicking a chip selects
  that provider. API keys card rows show green-dot connection state; Save key immediately tests the
  connection and reports accepted/count or failure.
- **Available models in the model picker:** provider dropdown change probes the provider and shows
  status (`Connected — N models available`), fills a model `<datalist>` and clickable model chips;
  clicking a chip fills the Model field for **Save user model**. Defaults to the saved provider, else
  the first keyed provider, else **ollama**, so a running local Ollama immediately shows connected +
  its models. Local/ollama probe uses `/v1/models` with `/api/tags` fallback.
- **CLI:** new `uh models [--provider ID] [--base-url URL] [--json]` tests connection and lists
  models (uses env or per-user secret store); friendly aliases accepted; clear guidance when a key
  is missing. `uh keys --help` mentions it.
- **Tests:** p7 covers `/api/models` connected Grok scripted endpoint, Ollama scripted models,
  connection_failed without secret echo, missing_base_url, missing provider 400; p9 covers `uh
  models --provider grok --base-url ... --json` with stored key, Ollama models without key, and
  failure guidance after key removal. 84 unit + 30 CLI = 114 tests.

## v0.8.0 — 2026-12-18 (end-user onboarding: keys/secrets store + model hierarchy)

- **Secrets/keys store (`uh keys` / `uh secrets`):** `uh keys set <provider>` stores provider API
  keys per-user, outside project files and Git history. Default backend on macOS is the login
  **Keychain** (OS-encrypted at rest; service scoped to the harness home; secret fed over stdin so
  it never appears in process argv); other platforms or `HARNESS_SECRETS_BACKEND=file` use
  `~/.ultimate-harness/secrets.json` (mode 0600, dir 0700). `uh keys list [--json]`,
  `uh keys remove <provider>`, `uh keys set <provider> --from-env VAR`; friendly provider aliases
  `grok → xai`, `claude → anthropic`, `chatgpt → openai`, `gemini`, `local → ollama`. Values are
  resolved only at runtime (env var precedence, then store), never returned by list/status/dashboard
  or logs, and child project commands still have provider keys scrubbed. `uh providers` and the
  dashboard show only set/unset + source (`env`/`stored`).
- **Dashboard onboarding UI + API:** Controls tab gains **API keys / secrets** card (paste a key,
  choose provider, Save key / Remove stored, status list; local providers need no key) and **Model
  hierarchy** card. New JSON endpoints `GET /api/keys`, `POST /api/keys`, `POST /api/keys/remove`
  (never return key values). `/api/config` accepts `hierarchy` and canonicalizes provider aliases.
- **Model hierarchy (director → local worker):** `Config.hierarchy.director` / `hierarchy.worker`
  (trusted project config, ignored when locked/untrusted). `uh hierarchy [--json]`,
  `uh hierarchy set --director PROVIDER[:MODEL] [--worker PROVIDER[:MODEL]]`, `uh hierarchy clear`.
  Plain `uh launch` without explicit `--provider/--model/--role` uses the **director** config
  (e.g. `grok:grok-4`, `claude:claude-sonnet-4-5`, `gemini:...`, `chatgpt:gpt-4.1`); `delegate`
  children and `uh campaign` tasks default to the **worker** config (e.g.
  `ollama:qwen3-coder:30b`) and no longer inherit the parent cloud API key when role-routed.
  Harness-created `.harness/worktrees/<id>` inherit trust from their trusted parent root so worker
  sessions can use hierarchy/roles config. Overview/capabilities show the hierarchy.
- **Tests:** new `p9_keys_secret_store_aliases_and_runtime_resolution` (secure store, 0600, no
  echo/leak, stored-key model call, remove fails clearly) and
  `p10_model_hierarchy_director_and_worker` (director parent delegates to worker child + campaign
  defaults to worker; scripted endpoints verify models/routing); p7 covers keys API + hierarchy
  save. 84 unit + 30 CLI = 114 tests.

## v0.7.2 — 2026-12-18 (provider key hygiene)

- **Child processes no longer inherit provider API keys:** all shell commands run by the harness
  (`run_command`, builds, tests, lint, plays, hooks, custom tools) strip known credential env vars
  (`HARNESS_API_KEY`, `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`,
  `DEEPSEEK_API_KEY`, `GROQ_API_KEY`, `MISTRAL_API_KEY`, `XAI_API_KEY`, `TOGETHER_API_KEY`,
  `FIREWORKS_API_KEY`, `GEMINI_API_KEY`) before spawn. MCP client servers also strip them; only
  explicit `.harness/mcp_servers.json` `env` entries are passed.
- **Dashboard Overview** reports set/unset for all known provider key env vars (including
  `XAI_API_KEY` for Grok), still booleans only — never values.
- **Docs:** README now shows how to configure xAI/Grok and store provider keys in macOS Keychain
  instead of repo/shell-history files.
- **Tests:** new `p8_child_commands_and_mcp_do_not_inherit_provider_keys` drives a scripted agent
  `run_command` + a Python MCP server with provider keys in `uh`'s environment and verifies children
  see them scrubbed while explicit MCP env still passes; 84 unit + 28 CLI = 112 tests.

## v0.7.1 — 2026-12-18 (Control Room fixes)

- Fix Overview counts showing `[object Object]` for MCP client servers and hooks (`Result` was
  serialized as a JSON object); counts are now numbers with separate `mcp_client_error` /
  `hooks_error` strings surfaced in the card when a manifest is invalid.
- Add a **live** status badge in the header (updates on every overview refresh, shows `offline` on
  fetch failure) and an Overview hint that it auto-refreshes every 5s and tabs are clickable.
- Fix `uh dashboard --help` printing literal `\n\n` instead of line breaks.
- Tests: p7 also asserts numeric overview counts; 84 unit + 27 CLI = 111 tests.

## v0.7.0 — 2026-12-18 (Control Room: local admin dashboard + JSON API)

- **Local Control Room (`uh dashboard [--port 7788] [--workspace PATH]`):** embedded single-page
  admin panel served on loopback (`127.0.0.1`) only, no Node/CDN/assets. A random per-run token
  (from `/dev/urandom`) is required on every page and API request via `?token=` or `X-UH-Token`.
  Tabs: Overview (profile/trust/approval/auto-edits, provider+model+endpoint with source provenance,
  context window, sandbox/network policy, counts, git, latest session), Live Trace (session picker +
  event stream), Controls (profile switches, user model selection, project config + sandbox forms,
  capability JSON), Connections (MCP client servers enable/disable with env values redacted, hooks
  enable/disable, MCP server surface allowlists, skills/plays/roles), Campaigns (task board, merge/
  block), Memory & Skills (add/forget/compact facts, gc preview/apply, learn latest session), and
  Diagnostics (run/save offline eval, update check, overview JSON).
- **JSON API:** `/api/overview`, `/api/capabilities`, `/api/trace`, `/api/providers`, `/api/config`
  (GET/POST), `/api/profile`, `/api/model`, `/api/mcp`, `/api/mcp/toggle`, `/api/hooks`,
  `/api/hooks/toggle`, `/api/skills`, `/api/skills/learn`, `/api/memory`, `/api/tasks`, `/api/eval`,
  `/api/eval/run`, `/api/update`. All responses JSON; unknown endpoints 404; missing/invalid token
  403. API keys are reported only as env set/unset booleans; MCP `env` values are returned as
  `<redacted>`; no secret values in overview or API payloads.
- **Tests:** new end-to-end CLI test `p7_dashboard_control_room_api_and_ui` spawns the real server on
  an ephemeral port, checks 403 without token, HTML shell, overview + secret non-leak, profile/config/
  model/memory/tasks/MCP toggles, env redaction, capabilities/skills/hooks/trace/eval endpoints.

## v0.6.0 — 2026-12-18 (concurrent campaigns + capability inventory/review)

- **Concurrent/background campaigns:** new `campaign.rs` + `uh campaign <task>... [--role ROLE]
  [--max-steps N] [--concurrency N] [--yes] [--background] [--sandbox MODE] [--json]`. Requires git
  repo + developer profile or `--yes`; creates isolated worktrees/branches + task-board entries up
  front, runs budgeted child agents in parallel worker threads (1-8 concurrency), auto-commits child
  changes excluding `.harness`/`HARNESS.md`/`AGENTS.md`, records evidence on the board, leaves parent
  untouched, and prints task ids for `uh tasks merge`. `--background` spawns a detached process with
  log at `.harness/state/campaign-<ms>.log`.
- **Capability inventory:** `uh capabilities [--json]` reports built-in + custom tools, MCP client
  server configs, MCP server read/write/exec surface allowlists, all/learned skills, hooks, built-in +
  custom plays, routed roles, profile/sandbox policy, and capability config flags in one view.
- **Capability review:** `docs/CAPABILITY_REVIEW.md` audits wired vs remaining capabilities.
- **Tests:** concurrent campaign end-to-end test drives a content-routed scripted model with two
  parallel worktree children, merges both via `uh tasks merge`, and checks the capability inventory.

## v0.5.0 — 2026-12-18 (capability work: MCP client + automatic skill/memory distillation)

- **MCP client:** `.harness/mcp_servers.json` configures external stdio MCP servers (`name`, `command`,
  `args`, `env`, `enabled`; validated, loaded only in trusted workspaces, fail clearly on startup
  errors). `mcp_client.rs` performs `initialize` → `notifications/initialized` → `tools/list` and
  exposes tools as `mcp_<server>__<tool>` (OpenAI/Anthropic tool schemas), calls `tools/call` with
  Ask/ReadOnly/Auto approval gating, truncates/caps results, and kills child servers on drop.
- **Automatic skill synthesis + memory distillation:** new `learn.rs` deterministically distills a
  durable session (goal, touched files, tools/commands, outcome) into
  `.harness/skills/learned-<id>.md` plus a deduplicated, secret-checked project fact
  (`distilled`/`session` tags). `config.auto_learn` (default true) automatically learns on session
  finish when the session had tool activity in an auto-approved non-read-only run; `uh learn
  [latest|SESSION] [--json]` and REPL `/learn` run it explicitly. `init` scaffolds
  `.harness/mcp_servers.json`.

## v0.4.0 — 2026-12-18 (Trust & Flow: autonomy profiles + sandbox-aware build networking)

- **One consent boundary:** per-workspace autonomy profiles `plan | developer | locked` stored per-user
  in `trust.json` (`uh profile [plan|developer|locked] [--json]`). `uh trust` now means developer
  profile: trusted project config (provider/model/roles/loop/sandbox), hooks, plays, custom tools,
  roles, and auto-approved workspace edits/builds/tests/custom tools inside the sandbox. `--read-only`
  and `plan` deny everything; `locked`/untrusted keeps the conservative gates; `--yes` remains an
  explicit per-run override.
- **Collapsed duplicate prompts:** trusted developer workspaces no longer require separate consent
  for custom plays/tools/roles/hooks; `ask` prompts remain for locked workspaces; destructive blocks,
  workspace containment, and read-only still apply.
- **Sandbox-aware build networking:** `sandbox.build_network` (default true) allows dependency-fetching
  network for trusted `build`/`test`/`lint` and built-in repair plays, while `run_command`, custom
  plays, custom tools, and locked workspaces keep network denied unless explicitly allowed via
  `sandbox.network`/`--sandbox-network`. `uh doctor` shows the build-network state.
- **Visible policy:** banner/`/status`/`uh status`/`uh profile`/`uh doctor` show profile, effective
  approval, `auto-edits on/off`, sandbox mode, and capability/unlock state. `uh trust` prints exactly
  what it unlocks and how to switch/undo.

## v0.3.0 — 2026-12-18 (P2: customization, orchestration, hardening, release)

- Customization: optional `.harness/prompts/system.md`; `.harness/tools.json` custom command tools
  (`custom_<name>`, schema validation, shell-safe `{{arg}}` substitution, approval/trust gating,
  sandboxed execution with workspace-relative `cwd`, `timeout_secs`); loop policy config
  (`forced_final`, `temperature`, `timeout_secs`); trusted `roles.plan|edit|review` routing
  (`provider`/`model`/`base_url`/`max_steps`), `--role` CLI, repair/review plays use `edit`/`review`.
- Orchestration: durable campaign board `.harness/tasks.jsonl` + `uh tasks list|show|add|set|merge`;
  `delegate` tool spawns child agent sessions in isolated git worktrees/branches (`uh/<task-id>`),
  commits child changes excluding `.harness`/`HARNESS.md`/`AGENTS.md`, returns evidence, records
  changed files/tokens, and requires explicit `uh tasks merge <id>` (dirty-parent refusal, conflict
  abort leaving parent intact, worktree/branch cleanup after clean merge).
- Hardening: `uh memory edit|forget`; session locks preventing concurrent resume of the same session;
  log redaction of credential-looking tokens; read-before-edit base-hash enforcement for
  edit/write; `uh restore --list|<file> [--session]` checkpoint restore; `uh gc` retention policy
  (`retention_days`, `--days`, `--dry-run`, `--yes`).
- CLI/release: global flags before subcommand (`uh --workspace X understand`); shell completions
  (`uh completions bash|zsh|fish`); HOME/root scaffold guard + `--no-init`/`--allow-home`;
  explicit macOS/Linux platform statement; GitHub repo/CI/release assets (`uh-macos-aarch64`,
  `uh-linux-x86_64`, `SHA256SUMS`) and live-tested `uh update --apply`.

## v0.2.0 — 2026-12-18 (P1: providers, usage/retries/streaming, sandbox, evals)

- Provider seam (`ModelProvider`), 13 built-in profiles + custom, native Anthropic Messages adapter,
  `uh providers`, `uh model`, user `model.json` selection, provenance in banner/status/doctor.
- Per-call usage/cost logging + trace/session token totals, bounded 429/5xx/transport retries,
  token-aware context budget + overflow recovery, opt-in SSE accumulation (OpenAI + Anthropic).
- OS-level sandbox (`auto|none|sandbox-exec|bwrap|docker`) wrapping tools, build/test/lint, play
  command/verify steps, hooks, and MCP exec; doctor reports active policy/availability.
- Offline `uh eval` suite (9 scenarios / 52 checks), docs/EVALS.md, Terminal-Bench/Harbor recipe.

## v0.1.1 — 2026-12-18 (P0 safety hotfix)

- Read-only enforcement across plays/build/test/verify/play run/scans; no scaffold/state/report writes.
- Untrusted project config cannot redirect provider/endpoint/model or loosen budgets/approval.
- Read-only and default-MCP `project_map` side-effect-free.
- Consent/trust gate for custom `.harness/plays.json` commands; AIB blueprint added.

## v0.1.0 — 2026-12-18

- Initial Ultimate Harness: auto-init scaffold, deterministic project understanding, repair-only play
  graphs, durable JSONL sessions/resume/trace/compaction/forced final, guarded tools, approvals,
  trust-gated hooks, memory, built-in/project skills, MCP stdio server, update check/apply, CI.
