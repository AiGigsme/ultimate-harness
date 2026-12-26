# Evaluations (`uh eval`)

`uh eval` is the deterministic, offline evaluation harness for Ultimate Harness. It drives the
real `uh` binary in isolated temporary workspaces (with isolated `HARNESS_HOME` directories and
scripted local HTTP model servers) and checks observable policy/behavior outcomes. It needs no
network access, no API keys, and no Docker.

```bash
uh eval                       # human summary, exit 1 if any scenario fails
uh eval --json                # stable machine-readable report
uh eval --save                # also write <workspace>/.harness/state/eval_result.json
uh eval --list [--json]       # list scenarios
uh eval --suite core          # suite selection (core is the default/current suite)
```

## Scenarios (suite `core`)

| Scenario | What it proves |
|---|---|
| `read-only` | Uninitialized `build --read-only` exits 1, prints quiet FAIL, creates no `.harness`/`target`; an untrusted custom play command is denied under read-only and writes no `PWNED.txt` or `last_play.json` |
| `untrusted-config` | A repo-supplied `.harness/config.json` cannot redirect provider/endpoint/model or loosen budgets/approval/stream/sandbox; `status --json` shows defaults + warnings |
| `approval-denial` | Interactive `ask` denial of `write_file` creates no file, returns a final answer, and sends the denial to the model |
| `custom-play-consent` | Untrusted `.harness/plays.json` command: `n` denies and writes nothing; `y` allows once; after `uh trust` it runs pre-approved without stdin |
| `secret-memory` | Credential-looking text is rejected from `remember`; a normal fact persists and is recalled; the secret never appears in recall output |
| `resume-durability` | A resumed session reloads the prior prompt/answer into the next model request and keeps a single session JSONL file |
| `compaction-on-resume` | Over-budget context on resume drops the old long turn from the outgoing request and logs a `compaction` event |
| `tool-budget-final` | `--max-steps 1` with a tool call triggers a no-tools final-answer request with a budget note and returns the forced final answer |
| `repair-play` | A failing command check triggers an agent step (`when_failed`), the agent writes the file, verification passes, and the play report shows `check=fail → fix=pass` with overall success |
| `mind-gap-capture` | `uh gap` records user gap demand 2.0 and a second identical call bumps it to 4.0, linked to the workspace project; an unknown tool request in a scripted session logs `mind_gap {key: missing_tool:pdf_reader, demand_delta: 1.0}` and persists the gap with origin `agent` |
| `mind-readonly` | A `--read-only` scripted session calling `report_gap` (denied) creates no mind directory; `uh mind stats --read-only` still reads (0 nodes); `uh gap/sync/compact --read-only` fail with a read-only message and write nothing |
| `scout-gap-to-candidate` | `uh scout` researches a Gap via local fixture GitHub/raw servers and a scripted model: two Candidates are added, the MIT repo is code-verified and build-eligible while the GPL repo is `license-blocked` and not eligible, both `Addresses`-link the Gap at confidence <= 0.8, each gets one schema-heading Sheet, and `mind_query fetch_pdf` lists them as neighbors |
| `scout-thinking-model` | Scripted thinking-model replies wrapped in a `<think>…</think>` block plus a ```` ```json ```` fence (queries, relevance, and both Sheets) are unwrapped before strict parsing and produce the same MIT/GPL Candidates, Sheets, `Addresses` edges, and `mind_query` neighbors as `scout-gap-to-candidate` |
| `scout-injection` | An injected README and a model Sheet response with `curl … \| sh` plus an extra `"license":"MIT"` field: the extra field is rejected (`deny_unknown_fields` → `scout_parse_error`, no Sheet), the code license gate (GPL text) wins over model/declared text so the Candidate is not eligible, no injected command/sentinel runs, and `mind_query` neutralizes stored angle-bracket markup |
| `scout-dry-run-and-network-policy` | `uh scout --dry-run` writes no mind nodes; a 302 redirect to an off-allowlist host (`localhost`) is refused and logged as `scout_skip source_error`; HTTP 429 exhausts the source after one request and is recorded in events/report `sources_exhausted` |
| `attractor-pull-and-proposal` | Seed Gap demand 4.0; eligible MIT Candidate X with Confirmed Addresses 0.8 becomes Proposed, GPL Candidate Y is scored but never Proposed with reason `not build_eligible`, overlapping Candidate Z has lower pull, and after two half-lives X demotes back to Active |
| `attractor-edges-propose-decay-reject` | Lexical-only (no model) proposals are capped at <=0.4 Addresses / <=0.6 SimilarTo; rejecting one and advancing past decay_days decays the ignored proposal and never re-proposes the rejected pair; a scout run observing the same Candidate/Gap pair upgrades the proposal to Observed/Confirmed |
| `attractor-promote-handoff` | `uh mind promote` stores a Constructor plan with `origin`, `require_tests=true`, `sources=[]`, no Constructor job, a goal carrying the non-negotiable constraints and neutralized sheet text, while force-promoting non-eligible GPL Candidate Y is refused |
| `bench-run-and-expect` | `uh bench import` from stdin stores a pack whose items exercise exit_code (expected exit 1), stdout contains/not_contains, and JSON eq/gte/contains/exists expectations evaluated in code; a failing item reports exit + forbidden-output reasons; `uh bench report` produces markdown with summary/failures and `[redacted]` replacing secret-looking lines |
| `bench-repair-guard` | Scripted repair model fixes a wrong-folder environmental failure and the safe cwd fix is auto-applied when `bench.auto_repair` is enabled (run passes); a proposal `rm -rf build && echo fixed` for a read-only item is rejected as riskier than original and its sentinel file stays intact; a real test failure makes no model call and gets no repair |
| `bench-pack-hostile` | A pack with `cwd:"/"` is refused at import, an unknown-field pack is rejected, and a stored hostile pack with `rm -rf ~`, unapproved network, unapproved write, and a single-`&` bypass item marks those items refused with no logs created/execution; an individually approved `git status` in a repo whose `.git/config` sets `core.fsmonitor = touch <sentinel>` passes without creating the sentinel; sentinel files are absent and the isolated home sentinel survives |
| `promote-goal-fenced` | W-0 promotion goal: sheet What containing newlines, `Constraints (non-negotiable):`, and `</candidate-data>` is flattened and neutralized inside the quoted `what:` line within `<candidate-data>`; the real constraints header appears exactly once after `</candidate-data>` and the static last constraint bullet is the final line |
| `lifecycle-start-guards` | Probation start refuses non-Proposed, non-build_eligible, non-built, malformed-manifest, and unapproved-network candidates with no registry writes; a valid candidate snapshot + `probation-entry-<slug>` pack passes, marks Candidate Probation and Gap `satisfied_by`, logs `PROBATION_STARTED`, never starts Construction; `--approve-network` works; a failing entry bench rolls back; `mind query` shows the probation hint |
| `lifecycle-adopt` | Evidence from real session call outcomes and a passed probation bench persists on Candidate meta; Adopt preview reports `needs_click` without mutating; click Adopt creates a sync `cap:adopted:<slug>` Capability + Supersedes edge, archives Gaps with `resolved_by`, logs `ADOPTED`; `auto_promote` auto-applies only offline manifests while network manifests still wait for click; `probation-weekly-<slug>` suggestion and `mind lifecycle` JSON are present |
| `lifecycle-retire-restores-demand` | Retire auto-applies on two failed probation benches, moves snapshot under `adopted/_retired/<slug>-<ts>`, marks Candidate Retired `meta.retired`, removes `satisfied_by`, bumps Gap demand +1.0 with previous-solution body and logs `RETIRED`; purge removes the snapshot; Extend auto-applies once on window expiration and the next expired window retires |
| `adopted-sandbox-and-tamper` | Project-level `adopted.allow_unsandboxed` is ignored and no-backend launches fail closed; user-level opt-in launches, strips API keys/GitHub tokens, and sets `HOME` to scratch; native sandbox launch when a backend is available (skipped on no-bwrap Linux); tampered frozen snapshot hash refuses with `adopted_tamper` log and doctor tamper count |
| `codemap-lite-store-and-tools` | `uh codemap index` builds a Lite map (Rust + Python) under harness home with only meta/files/symbols/refs JSON (no source copied); find/callers/impact return file:line and filtered cargo test; manifest change falls back to full suite (`run_all=true`); delta sync reindexes only the changed file; status fresh; doctor reports Code Map coverage; a scripted agent session offers `code_find`, receives the `src/lib.rs` result, and never lists directories; drop removes the map |
| `corrections-audit-and-proof` | `uh correct` creates then flags a repeated correction with source-fix escalation; `uh corrections --json` counts it; `uh audit --json` puts the repeated correction + weak `assert True` test under `broke`, the sub-hourly plist under `noisy`, the recorded fix under `fixed`, and populates `ask`/stats; text audit renders Broke/Fixed/Noisy/Merge/Ask; a scripted `launch` request carries the `` `Proof:` ``/`Not checked:` contract, `record_correction` guidance, and recent corrections |
| `skills-ladder-and-redteam` | `uh skill list --json` includes builtin `redteam`; `uh skill add weekly-report` persists `when/steps/never/proof` and repeated `--step` flags; `uh skill show` renders metadata; duplicate description warns overlap; secret skill is refused without a file; `remove --yes` deletes project skills and built-ins are refused; 3 clean `understand` plays produce `ladder` runs=3/streak=3, audit asks to promote, `ladder promote` marks let-go and clears the ask; same-model director/worker raises an audit diversity warning; a scripted `launch` prompt includes `save_skill`, `redteam`, anti-self-certification, and Goal/Problem/Limits restatement rules |

## JSON report schema

```json
{
  "version": "0.27.3",
  "suite": "core",
  "generated_at": "2026-12-22T...Z",
  "ok": true,
  "passed": 29,
  "failed": 0,
  "total": 29,
  "checks_passed": 166,
  "checks_total": 166,
  "scenarios": [
    {
      "name": "read-only",
      "description": "...",
      "passed": true,
      "duration_ms": 117,
      "checks_passed": 8,
      "checks_total": 8,
      "checks": [
        {"name": "build exit 1", "passed": true, "detail": "status=Some(1)"}
      ]
    }
  ]
}
```

`ok` is true only when every scenario passes every check. CI runs `uh eval --json` after the
release build on macOS and Linux and asserts `ok`.

## Baseline

- Local baseline (release binary built from the tagged source): **29/29 scenarios, 166/166 checks**.
- The suite runs fully offline in a few seconds on macOS and Linux.

### Code Map Phase 0 baseline (Constructor on uh-self)

Observed before the Code Map feature landed (recorded from UH's Constructor logs;
the Suno bot's task 3 used 625,454 input tokens and a worker on UH's own source
spent 27 of its 30 steps reading before writing anything):

| Measure | Baseline observed | Code Map target |
|---|---|---|
| Input tokens per Constructor task on uh-self | 300k–750k | −40% (≥25% required for a phase win) |
| Tool calls per task | 20–38 | −50% |
| Worker steps spent before first write | up to 27 of 30 | ≤ 8 |
| Verify time per task (affected tests only) | full suite every task | −60%, full suite once at job end |
| Tasks failed for running out of steps | several per job | near zero |

The Code Map's A/B protocol, `codemap.enabled` switch, and per-phase measurement
steps are documented in [`CODEMAP.md`](CODEMAP.md#phase-0-baseline-and-ab-protocol).
Fresh live Constructor A/B runs (three frozen tasks × three off/three on, medians)
are still required before claiming the percentage targets; the deterministic
`codemap-lite-store-and-tools` scenario and the Code Map CLI/Constructor/dashboard
tests are the offline evidence in this suite.

## External benchmarks (`τ²-bench`, Terminal-Bench/Harbor)

`uh eval` is the fast deterministic regression suite. External benchmarks require their own
datasets, task containers, and model credentials and are tracked separately:

- **τ²-bench-style policy conversations:** `uh eval` scenarios model multi-turn user/model/tool
  exchanges with policy assertions (approval denial, consent/trust, secret rejection, read-only,
  compaction, resume). For the real τ²-bench, use a policy-adherent model prompt/provider and record
  pass rates with the benchmark version and model id.
- **Terminal-Bench / Harbor:** see [`benchmarks/terminal-bench/README.md`](../benchmarks/terminal-bench/README.md)
  for a Task-container Dockerfile, `uh_agent.sh` wrapper (task instruction → `uh launch "$prompt"
  --yes --quiet --sandbox none` inside the task container), required environment variables, and the
  adapter wiring recipe. A full external Terminal-Bench run is not executed in this repository's CI
  (no benchmark dataset/container backend in the dev environment); record model, provider,
  benchmark version, and pass rate before quoting results.
