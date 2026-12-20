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

## JSON report schema

```json
{
  "version": "0.2.0",
  "suite": "core",
  "generated_at": "2026-12-18T...Z",
  "ok": true,
  "passed": 11,
  "failed": 0,
  "total": 11,
  "checks_passed": 62,
  "checks_total": 62,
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

- Local baseline (release binary built from the tagged source): **11/11 scenarios, 62/62 checks**.
- The suite runs fully offline in a few seconds on macOS and Linux.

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
