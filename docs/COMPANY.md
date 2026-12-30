# Company add-on (`uh company`) — M0 + M1a + M1b + M1 external harnesses

`uh company` is a standalone, Rust-native team orchestration layer for Ultimate Harness, ported
semantically from [Hindsight Flywheel](https://github.com/hindsightai/flywheel) (MIT). It adds a
durable **company** (organization) of agents, tasks, work products, documents, inbox requests,
wake queue, admission gates, scheduler, claim-filtered company tools and a local run executor.

M0 focuses on the core loop and the **standalone harness**: `uh_local` runs agents with UH's own
provider seam and `AgentSession` loop (Ollama, Anthropic, OpenAI, xAI, OpenRouter, ...), so the
company engine works without Claude Code or Codex subscriptions. M1a adds the 8 Tier-1 loop tools
and their wake/transition machinery (`schedule_wake`, `block_task`, `request_review`,
`request_task_changes`, `hand_over`, `reassign_task`, `reply_to_request`, `read_progress`) so
agents can continue, wait, review, hand off and report without a human starting every run. M1b
adds recurring routines, skill authoring, measures/readings/north star, goals and experiments with
review-day tasks (55 tools total). M1 adds external harness adapters (`claude_local`, `codex_local`,
`process`, `http`) alongside the built-in `uh_local` loop.

## Quick start (standalone, local model)

```bash
# 1. Create a company (state in ~/.ultimate-harness/companies/<slug>/ or --home PATH)
uh company init "Acme Inc" --key ACME
uh company agent hire engineer --name Ada \
  --provider ollama --model gpt-oss:20b --max-steps 8

# 2. Create a task assigned to the agent (enqueues an `assigned` wake)
uh company task create "Write the launch note" \
  --description "Write a 3-bullet launch note into the deliverable, then mark the task done." \
  --assignee Ada --json

# 3. Run one scheduler tick (or `uh company run wake Ada --task <id>`)
uh company run tick --json
uh company task show ACME-1 --json
uh company run list --json
```

Open the read-only company dashboard (M0):

```bash
uh company serve --port 7790
# prints http://127.0.0.1:7790/?token=<token> (token stored 0600 in <home>/dashboard.token)
```

Every command supports `--home PATH` (or `--company SLUG` → `~/.ultimate-harness/companies/<slug>/`)
and `--json`. Run `uh company help` for the full command list.

## Architecture (M0 + M1a + M1b)

| Module | Responsibility |
|---|---|
| `src/company/model.rs` | serde model: Company, Agent, Task, Comment/Activity, WorkProduct/Type/Stage, Document/Revision, InboxInteraction, Wake, Run, CostEvent, BudgetPolicy, Skill, Rule |
| `src/company/store.rs` | `CompanyStore`: `state.json` atomic snapshot under a `flock` state lock, `audit.jsonl`, per-run dirs (`prompt.txt`, `meta.json`, `key` 0600, `events.jsonl`, `owner.lock`), private dirs/files (0700/0600) |
| `src/company/claims.rs` | 21 claims, `standard` and `low_trust_review` presets, `effective_claims`, `cap_claims` |
| `src/company/wakes.rs` | durable wake queue: refused → duplicate → deferred (agent running on same task) → coalesced (pending same agent+task) → pending; deferred drain after run |
| `src/company/admission.rs` | pure `decide_admission` in Flywheel gate order: draining, WIP wait, agent status/lastError/harness, task closed/not-started/assignment/stage/checkout/running/blockers/children, timer actionable, daily caps (person wakes skip), budget, concurrency, no-progress cooldown |
| `src/company/executor.rs` | scheduler tick (crash recovery of runs whose owner process is gone, promote scheduled tasks, due timers, claim+admit pending wakes), `uh_local` run executor through `AgentSession` with `company_tools_only=true` plus dispatch to external harness adapters, outcome/effects, bounded failure retries, subscription/fallback cost accounting, continuation wakes (max 2), run cancel, run event log |
| `src/company/harness.rs` | external harness adapters: `claude_local` (Claude Code stream-json, per-run MCP config, resume, usage/billing), `codex_local` (Codex exec JSONL, MCP overrides, sandbox, resume, login-status billing), `process` (command/stdin/env), `http` (webhook request/response), availability checks, env allowlist, async stdin + process-group timeout/background cleanup |
| `src/company/prompt.rs` | ordered prompt sections: title, wake, agent/claims, task (+subtasks/blockers), work product stage, rules, skills, tools, comments, documents, this-run instructions, open tasks |
| `src/company/tools.rs` | 55 `flywheel_*` tools (31 M0 P0 + 8 M1a loop + 16 M1b routine/skill/metric tools), claims-filtered, JSON schemas, in-process dispatch, audit of every write (including refusals), task/work-product/document/inbox/loop/metric logic; agent tool outputs redact harness secrets (`env`, `headers`, key/token fields) |
| `src/company/schedule.rs` | minimal five-field UTC cron validation and next-time calculation (timezone stored only in M1b) |
| `src/company/routine.rs` | due-routine firing: materialize task + assigned wake, `skip` overlap policy (abandoned tasks are closed first), refuse paused/missing agents, `routine_runs` log |
| `src/company/mcp.rs` | `uh company mcp --run <id>` stdio MCP server: per-run sha256 key validation, claim-filtered `tools/list`, `tools/call` errors as text (`isError`); per-run Unix-socket broker for sandboxed `process` agents |
| `src/company/agents.rs` | hire/pause/resume/retire, role defaults, charters, heartbeat, harness config validation |
| `src/company/cli.rs` | `uh company` CLI + read-only loopback `serve` dashboard/API |
| `src/company/service.rs` | OS scheduler service management for `run loop`: macOS launchd LaunchAgent plist + `launchctl` bootstrap/bootout, Linux systemd user unit (`systemctl --user`), status, `--print` dry-run |
| `src/agent.rs` | integration seam: `company: Option<AgentBinding>` adds company tools to `AgentSession`; `company_tools_only` removes workspace/shell/MCP tools for company runs |

State layout:

```
~/.ultimate-harness/companies/<slug>/      (or --home PATH)
  state.json          # all company entities (atomic replace, 0600)
  state.lock          # flock for mutations
  audit.jsonl         # every agent write tool call (ok/refused/arguments), 0600
  runs/<run-id>/      # prompt.txt, meta.json, key (0600), events.jsonl, owner.lock (held while the run executes), cancelled
                      # (cancel marker), mcp.json (external Claude runs)
  work/<task-id>/     # per-task agent workdir (AgentSession session logs live under .harness)
  dashboard.token     # generated by `uh company serve` (0600)
```

Each run creates a per-run company API key (`uh_ak_...`), stores only its sha256 on the run and the
plaintext in `runs/<id>/key` (0600). `mcp` validates `--key` / `UH_COMPANY_API_KEY` /
`FLYWHEEL_API_KEY` against the hash. Writes are audited even when a claim or handler refuses them.

## Tool catalog (55 tools: M0 31 + M1a 8 + M1b 16, names `flywheel_<name>`)

Read: `me`, `inbox`, `list_agents`, `get_agent`, `list_tasks`, `get_task`, `get_task_context`,
`list_comments`, `list_documents`, `get_document`, `list_work_products`, `get_work_product`,
`read_deliverable`, `list_skills`, `get_skill`.

Write: `create_task`, `update_task`, `cancel_task`, `checkout_task`, `release_task`, `add_comment`,
`report_progress`, `upsert_document`, `edit_document`, `create_work_product`, `move_work_product`,
`update_work_product`, `write_deliverable`, `use_skill`, `ask_user_questions`, `request_approval`.

Behavior implemented in M0:
- Tasks: identifier `KEY-n`, statuses, assignee (agent), parent/subtasks, blockers (`blockedByTaskIds`),
  priority, resolution, checkout/release, work-product stage link, documents. `update_task` refuses
  `in_review` from agents; `done` requires a resolution; done on the last open task of a stage
  advances the work product when the stage has exactly one next stage (or completes it at a terminal
  stage).
- Work products: declared types + fields + stages with transitions; create/default `deliverable`
  type (`draft -> final`); move forward requires a transition; send-back/same-stage requires a note;
  optional stage task creation assigned to stage owner or the acting agent; fields merge on update;
  history events.
- Deliverables: per-work-product `deliverable` document with revision history; `read_deliverable`
  by revision; `write_deliverable` enforces `baseRevisionId` on non-first writes and replays an
  `operationId`.
- Documents: owner kind `task|agent|company`, stable key, revisions, outline (headings), section
  extraction, `edit_document` unique replace or append only.
- Inbox: `ask_user_questions` / `request_approval` create pending interactions; CLI
  `inbox answer --text|--approve|--deny` answers and enqueues `question_answered`/`approval_approved`.
- Skills: three seeded skills (`starting-and-ending-a-task`, `handing-work-to-another-agent`,
  `memory-protocol`), list/get/use_skill.
- Costs: one cost event per run with tokens/usage, `included|reported|estimated|unpriced` status.
  Reported harness costs keep `reported`; subscription runs (`billing: "subscription"` or Claude
  `apiKeySource: none`/Codex login status) keep any equivalent value in `cost_cents` but bill `0`
  with `included`. Price tables from user-level `<harness_home>/config.json` (and trusted project
  `.harness/config.json` at the launch directory, overriding user prices) are loaded into company
  runs: `uh_local` uses them directly, and external harness token usage without a reported cost is
  priced from them. Models without a price entry get the conservative fallback estimate `$1/M`
  input + `$4/M` output (`100`/`400` cents per million tokens) as `estimated`/billed so budgets
  work without a price table. Company budgets (default monthly 2500 cents hard stop) check billed
  cents in admission; legacy unpriced events with tokens are also counted via fallback; no pre-run
  reservation yet.
- Loop safety: the process executing a run holds `runs/<id>/owner.lock` for as long as it lives (the
  kernel releases it on any exit). Each `run tick` recovers `queued`/`running` runs **whose owner is
  gone** as failed `interrupted`, releases claimed wakes/checkouts and queues a `retry` wake for open
  tasks; live runs are left alone, so `run tick`/`run wake` are safe next to `run loop`. After 4
  crashes in a row on one task retries stop: the task is `blocked` with a reason (a routine task is
  cancelled). `run cancel <runId> [--reason R] [--retry]` stops the worker: a program is killed
  within a second, a `uh_local` agent stops after its current model call and an `http` request is
  not interrupted. The run stays `cancelled`, its cost is still booked, and a retry waits until the
  worker has stopped. Non-configuration failures retry up to 3
  times (4 attempts); after exhaustion a routine task is auto-cancelled so overlap policy does not
  wedge. `uh company run loop [--interval SECS] [--max-ticks N] [--json]` is the built-in scheduler
  loop (aliases `daemon`/`watch`); an unbounded loop logs transient tick errors and continues,
  while `--max-ticks` bounded runs return the error. `uh company run service
  install|uninstall|status [--interval SECS] [--print] [--json]` manages an OS service (macOS
  LaunchAgent via launchd with KeepAlive, Linux systemd user unit with Restart=always), logging to
  `<company-home>/logs/loop.log`; `--print` shows the generated plist/unit without installing.
- Claims: standard preset has 11 claims (no `governance:approvals:decide`, no `company:admin`);
  `low_trust_review` is empty and receives **no tools**. Tool lists and calls are claim-filtered;
  request_approval requires `governance:approvals:request`.

### M1a loop tools (8)

- `schedule_wake` — timed check wake (`delaySec` 1..604800, optional `waitForTaskIds` with cycle
  rejection and task blocking). Scheduler holds it until `not_before_ms`; repeated scheduling for the
  same agent+task updates the pending scheduled wake.
- `block_task` — sets `blocked`, `blocked_reason`, and `blockedByTaskIds`; optional `needsPerson`
  with `draft` creates an inbox question. Closing the last blocker clears the block, sets `todo`,
  and wakes the assignee with `dependency_cleared`.
- `request_review` — moves the task to `in_review` and stores the summary. With `reviewerAgentId`
  creates (or reopens) a review task assigned to that agent (`review_of_task_id` + assigned wake);
  otherwise wakes the parent task's agent if present.
- `request_task_changes` — reviewer sends the author task back to `in_progress`, posts a comment
  with the instructions, wakes the author (`reassigned`), and closes the review task as
  `changes_requested`. Completing a review task approves the author task (`done`, resolution from
  the review) and wakes the author with `review_resolved`.
- `hand_over` — records a task/work-product attachment document and, for a work product, optionally
  writes a new deliverable revision (base-revision check + operation replay). `path` reads a file
  inside the task workdir only (relative paths, no `..`/absolute).
- `reassign_task` — claim `delegation:tasks:assign`; moves an open task to another active agent with
  reason, clears checkout, and wakes the new assignee. Refuses the task bound to the current run.
- `reply_to_request` — appends an agent message to an inbox thread; follow-up resets it to `pending`
  for a person to answer again, `disposition: answered|withdrawn` closes it.
- `read_progress` — read-only company snapshot: task/work-product counts by status, open/blocked
  tasks, per-agent run/cost stats, recent runs/activity, pending inbox and wakes, optional date
  filters.

Loop-closing behavior added with M1a: dependency-cleared wakes, `children_completed` wake for a
parent task's assignee when the last open child closes, review approval/changes wakes, scheduled
wake due promotion, inbox thread messages, and `needs_followup` outcomes for in-review tasks.

### M1b routine, skill and feedback tools (16)

- **Routines (4):** `create_routine` (interval seconds / everyMinutes or `schedule.cron` + timezone
  stored; `assignTo`/`agentId`, `skills`, `documentIds`, `taskTitle` with `{date}`, reason),
  `list_routines`, `update_routine` (name/instructions/schedule/assignee/skills/docs/enabled),
  `delete_routine`. Scheduler tick materializes one task per due routine, logs
  `routine_runs` (`materialised`/`skipped`/`refused`), refuses paused/retired agents, and skips
  while an earlier routine task is open (`skip` overlap). An open task that nothing will pick up
  again (no run, wake, open subtask, blocker or inbox question, and no agent heartbeat) is closed as
  `cancelled` when the routine is next due, so an agent that forgets to close its task cannot stop
  the routine. Blocked and in-review tasks still hold it.
- **Skills (2):** `write_skill` (files with `SKILL.md` frontmatter or body+description; creates or
  bumps version), `edit_skill` (unique `find` replace, whole replace, or append on `SKILL.md`).
- **Measures & north star (3):** `declare_measure` (key/name/unit/better/description/source),
  `record_reading` (measureKey/value/ISO readAt/task/workProduct/choiceValue/sampleSize; copies a
  work-product field matching an experiment choice field when choiceValue is omitted),
  `read_north_star` (active north star + current/trend + latest reading for each measure).
- **Goals (4):** `set_goal` (measureKey/target/startOn/endOn validation, startValue from reading
  on/before start day), `list_goals` (current + latestReading), `change_goal` (target/endOn/approach),
  `decide_goal` (met/missed/dropped + reason).
- **Experiments (3):** `start_experiment` (question/choiceField/values[2]/measureKey/expected/
  reviewOn), `list_experiments` (median + sample size per value from start time),
  `decide_experiment` (`kept` with winning value, `dropped`, or `extended` with new reviewOn).
  The scheduler tick creates a `Decide the test: <question>` task for the experiment owner when
  `review_on` arrives and no open review task exists; deciding closes the review task.
- **CLI/operator:** `uh company northstar set --statement ... --measures k1,k2 | show`,
  `routine create/list/delete`, `measure list/declare`, `goal list`, `experiment list`.
  Prompt includes north star, active goals and running experiments.

### M1 external harness adapters

`src/company/harness.rs` runs non-`uh_local` agents; config is stored on `agent.harness.config` and
validated at hire time. All external adapters receive the allowlisted base env (`PATH`, `HOME`,
`TMPDIR`, `LANG`, `XDG_*`, ...; provider API keys are removed unless explicitly set in
`config.env`) plus company identity: `UH_COMPANY_HOME`, `UH_COMPANY_ID`, `UH_COMPANY_AGENT_ID`,
`UH_COMPANY_RUN_ID`, `UH_COMPANY_WAKE_REASON`, `UH_COMPANY_AGENT_CLAIMS`, `UH_COMPANY_API_KEY`,
`UH_COMPANY_TASK_ID`, optional `UH_COMPANY_API_URL`, and matching `FLYWHEEL_*` aliases. The per-run
API key is validated by `uh company mcp` via its sha256 hash on the run.

- **`claude_local` / `codex_local` trust gate:** both spawn vendor CLIs outside UH's OS sandbox and now require explicit `config.allowUnsandboxed: true` (validated at hire; otherwise the agent is refused with `allowUnsandboxed` in the error). Their own permission modes/sandbox flags still apply.
- **`claude_local`:** resolves `config.command`, `~/.claude/local/claude` or `claude` on PATH.
  Args: `-p --output-format stream-json --verbose`, `--append-system-prompt <charter>` (fresh runs;
  resumed runs use `--resume <session_id>`), `--permission-mode` (`acceptEdits` default; adds
  `--dangerously-skip-permissions` only for `bypassPermissions`), optional `--model`, `--effort`,
  `--max-turns`, `--max-budget-usd`, `--allowedTools mcp__flywheel` (plus `Bash,Read,Edit,Write,
  Glob,Grep` when `config.codeAccess`), `--disallowedTools Bash` (plus `toolsDenied`),
  `--mcp-config <run>/mcp.json --strict-mcp-config --setting-sources project`, and filtered
  `extraArgs`. The per-run `mcp.json` (0600) launches `uh company mcp --run <id> --home <home>` with
  `UH_COMPANY_API_KEY`. Parses stream-json records for `session_id`, model, `apiKeySource`
  (`none` → subscription, otherwise api), assistant usage deduped by message id, result usage, and
  `total_cost_usd` (`reported` cents). Resume uses the previous completed session for the same task;
  if resume exits non-zero with no records it retries fresh.
- **`codex_local`:** resolves `config.command` or `codex` on PATH. Args: `exec --json
  --skip-git-repo-check --ignore-user-config -C <workdir> -c approval_policy="never"`, sandbox
  `workspace-write` (default) or `read-only`, network via
  `sandbox_workspace_write.network_access=true`, shared company writable root, `--dangerously-
  bypass-approvals-and-sandbox` when `bypassApprovalsAndSandbox`, optional `-m <model>`,
  `model_reasoning_effort` from `reasoningEffort`/`effort` (or medium for `gpt-6-astra`),
  `-c mcp_servers.flywheel.command/args/env` pointing at the per-run company MCP, `resume <id>`
  when a previous completed session exists for the task, and `-` (stdin prompt). Parses JSONL for
  `thread_id`/`session_id`, agent messages, errors and `turn.completed` usage; detects
  subscription vs API billing by probing `codex login status`.
- **`process`:** runs `config.command` on PATH with `args` (array or whitespace-separated string) in
  the task workdir (optional relative `cwd`; absolute/`..` refused), prompt on stdin, per-agent
  `env`, timeout `timeoutSec`/`timeout_secs` (0 or unset = 24h). It runs inside the UH OS sandbox
  (`ResolvedSandbox`) rooted at the task workdir: it can write there and to the shared dir, while the
  rest of the company home (state, budgets, other agents' keys) and HOME stay hidden. **Company
  changes go through the company tools:** `uh company mcp --run "$UH_COMPANY_RUN_ID"` works inside the
  sandbox by relaying to UH over the per-run socket in `UH_COMPANY_SOCKET` (run key and claims are
  checked as usual); other `uh company` commands do not. Defaults to
  `sandbox: "auto"` (network denied unless `network: true`); optional `sandbox`/`sandboxMode`
  (`auto`, `none`, `bwrap`, `sandbox-exec`, `docker`), `network`/`sandboxNetwork`,
  `sandboxWritable` paths. `auto` resolving to `none` fails closed unless `sandbox: "none"` or
  `allowUnsandboxed: true` is explicitly set. The current `uh` binary and command parent dirs are
  exposed read-only (only the file itself when its folder contains hidden data). Non-zero exit returns `adapter_failed` with
  stderr's first line; success returns the last 2000 chars of stdout as summary.
- **`http`:** POST/PUT JSON `{runId, companyId, agentId, taskId, prompt, systemPrompt, api: {url,
  key, runIdHeader: "x-uh-company-run-id"}}` to `config.url` with `Content-Type: application/json`
  and custom `headers`, timeout `timeoutSec`/`timeout_secs` (default 600). Response handling: 429 →
  `provider_quota` (retry-after), 5xx → `transient_upstream`, other non-2xx → `adapter_failed`,
  malformed JSON/shape → `adapter_failed`; valid object accepts `summary`, `usage.{inputTokens,
  outputTokens,cachedInputTokens}`, `costCents` (`reported`) and optional object `result`, provider
  `http`.
- **Availability/executor:** `is_configured` checks config validity and resolves commands on PATH
  (or direct path); a missing/unconfigured harness refuses assignment at task creation and blocks
  admission (`no_harness`). `execute_run` dispatches non-`uh_local` kinds to `run_adapter`, records
  provider/model/session/usage/billing, maps `costCents` → `reported`, subscription billing with no
  reported cost → `included`, and otherwise `unpriced`; failures keep normalized codes
  (`adapter_failed`, `configuration`, `deadline`, `provider_quota`, `transient_upstream`).
- **CLI:** `uh company agent hire --harness <kind>` with `--harness-config JSON`, `--command`,
  `--args` (JSON array or whitespace string), `--cwd`, `--url`, `--method`, `--headers JSON`,
  `--permission-mode`, `--code-access`, `--sandbox` in addition to `--model`, `--provider`,
  `--base-url`, `--max-steps`, `--timeout`, `--billing`.
- **Timeouts/background jobs:** child stdin is written on a separate thread (a command that ignores
  a large prompt cannot block the timer), children run in their own process group, timeouts kill the
  whole group, and background processes holding output pipes are stopped after a short grace period.
- **Secret handling:** `me` / `list_agents` / `get_agent` redact `env` and `headers` values and
  secret-like config keys (`api_key`, token, secret, password, credential) before returning agents
  to models.

### Loop emulator/test app

- `examples/diesel_parts_emulator.rs` + `examples/support/diesel_parts_emulator.rs` +
  `docs/DIESEL_PARTS_EMULATOR.md`: simulated `diesel.parts` startup starting as a redirect; the real
  company scheduler/routines/`uh_local` runs/tools/readings/experiments/review job/incident fixes
  drive it through a reviewed storefront, a 2-day payment checkout outage, noisy demand,
  contaminated-but-resolved A/B medians, and operational realism: initial inventory (32 units) with
  low-stock alerts and a stockout (day 12, 6 lost orders) + purchase-order restock delivery (240
  units, lead time), refunds/support tickets with returns-policy and support-center fixes, a
  supplier price shock (Midwest 1.35x) with switch to `northstar-parts` + 10% catalog reprice, and
  paid ads with diminishing returns ($160/day ROAS 3.27 cut to $60/day ROAS 6.55). Goal met on day
  19 (`$276.14/day`, 6-day streak, cumulative `$219.88`); final totals 48/48 tasks, 95 readings,
  3 documents, $119 refunds, 7 support tickets, $440 ad spend. The scripted model only consumes
  company state/documents via tools, never hidden world struct. Optional external APIs:
  `DIESEL_EMULATOR_DIRECTOR_URL` receives a per-day world/company snapshot and returns shock events
  (demand/cost/ads/refunds/support/inventory/outage); `DIESEL_EMULATOR_LLM_BASE_URL` points the
  agents at a real model API instead of the scripted server. `tests/diesel_parts_emulator.rs` has 2
  tests covering the deterministic run and a local challenge-director shock.

## Verification (v0.30.0 + external harness adapters on main)

- `cargo fmt --check`
- `cargo clippy --all-targets -- -D warnings`
- `cargo test --locked` — 482 tests on main: 373 unit (64 company), 75 CLI, 25 company end-to-end (scripted local
  model HTTP server, MCP stdio, multi-run review→changes→approval loop, scheduled-wake due timing,
  routine create+fire, process harness env/stdin/args + key hash, no-harness gate + process failure
  + HTTP webhook, fake Claude CLI updating a task through MCP, fake Codex CLI args/usage/billing,
  crash recovery + run cancel, failed-run retry + routine recovery, unpriced-token budget cutoff,
  run loop, process-harness timeout kill, process-harness sandbox write confinement, vendor
  `allowUnsandboxed` gate, user price-table pricing, `run service --print`/status, live runs left
  alone by other schedulers, crash-retry limit, cancel stopping the worker, process agents reaching
  company data only through the tools, abandoned routine tasks, dashboard redaction),
  2 diesel.parts emulator, 1 integration, 6 property.
  Company unit coverage includes cron next-time, routine overlap/paused refusal, experiment
  review-job creation, skills versions/edit, measures/readings/north star/goals, experiment
  medians/decisions, harness validation/args/stream parsers/env identity/availability/timeout
  process-group kills, agent config redaction.
- Live standalone smoke: `uh company` with `uh_local` + Ollama `gpt-oss:20b` created company
  `Local Co`, hired LocalBot, ran task `LOCAL-1` in one tick (~8.5s): `flywheel_add_comment`
  → `"hello from uh_local"`, `flywheel_update_task` done → resolution `"local run completed"`,
  run status `completed`, outcome `completed`, 15,567 input / 336 output tokens.
- Merged with the reviewed `fix/v0.28.3-core-safety` commit (`4d1502f`) on macOS:
  the review branch alone passed 391 tests, release eval 29/29 (166 checks), E2E 6/6 with
  `sandbox-exec`, and the explicit sandbox/env/compaction/timeout/self-improve safety tests; merged
  main passes 428 tests, release eval 29/29, E2E 6/6, and the live standalone company smoke again.
  `HARNESS_ENV_PASSTHROUGH` (v0.28.3) applies to child commands spawned by UH; company `uh_local`
  runs call company tools in-process.

## Not yet implemented (next milestones, see the port blueprint)

- **M1b simplifications:** cron evaluated in UTC (timezone stored only), skills flat `SKILL.md`
  only (no extra skill files/agent assignment), experiments group by `choiceValue`/copied
  work-product field, no hypotheses entity yet, routines fire once per scheduler tick.
- **M1 external harness limitations:** resume reuses the previous completed session for the same
  task (no charter-diff marker beyond fresh vs resumed prompt), external CLI approval flows rely on
  vendor permission modes/sandbox flags, real Claude/Codex CLI smoke tests are not part of CI
  (fake CLI scripts cover args/env/parsing/MCP wiring), and the `http` adapter expects a
  synchronous JSON response (no polling/webhook callbacks). Remaining P1: plans, rules, threading,
  attachments, hires/teams/functions, external MCP integration via real CLI.
- **M2:** memory bank (native retain/recall/reflect + optional Hindsight HTTP), lookbacks, feedback
  decisions, full skills catalog, routines/cron/public triggers, P2 tools.
- **M3:** strategy loop (measures/facts/KPIs/north star/hypotheses/goals/experiments/team tests,
  review jobs), P3 tools, richer dashboard tabs.
- **M4:** P4 tools, full work-product evidence/delivery/publication, document review, access and
  credential requests, dynamic connector tools + tool policies, catalog install.
- Other M0 simplifications: single-writer JSON state (no Postgres/multi-worker leases), no
  cross-run session resume/held-prompt fingerprints, no rule holds/approval-committed acts, no
  stage-owner/transition guards beyond the checks above, no pre-run budget reservation or rate-card
  table (unpriced tokens use the conservative fallback estimate above),
  no dynamic connectors/browser/media, `serve` dashboard is read-only JSON/HTML only.
