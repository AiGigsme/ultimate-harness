# Phase B build plan — skills, trust ladder, goal restatement, adversarial verification

Status: complete — implemented and verified 2026-12-26 (B1–B5); local commit only, no push/tag/release/install
Predecessor: Phase A local commit `310aa5f` (proof contract, weak-test gate, corrections log, `uh audit`)

Verification landed: `cargo fmt --check`; `cargo clippy --all-targets -- -D warnings`; 383 tests
(301 unit + 75 CLI + 1 integration + 6 property); release build; release `uh eval --json`
29/29 scenarios / 166/166 checks; `scripts/uh-e2e-verify.sh` 6/6.

## Review inputs

1. **Phase A landing (verified):** 376 tests, `uh eval` 28 scenarios / 152 checks, warning-free
   `cargo clippy --all-targets -- -D warnings`, release build + E2E 6/6.
2. **Attached thread (OSM open-source AI security agent, "your AI coding agent may have hacked an
   ethical hacker"):**
   - OSM is an offline-capable multi-agent security/bug-bounty agent that runs a deterministic
     scanner plus helper agents, exposes supervision over MCP, and tries to break software built by
     another agent.
   - Strongest takeaway from the thread: **an agent must not mark its own homework.** The thread
     repeatedly lands on separation of duties — one system produces work, another tries to falsify
     it, and a deterministic check or human decides what counts as proof.
   - Blind-spot risk: multiple agents sharing the same model/architecture can converge on the
     same wrong assumption and "agree" with each other. Fresh context or a different verifier
     model helps; deterministic tests/checks get priority over model judgment.
   - A deterministic check can still encode a wrong assumption, so proof needs visible evidence
     and counter-evidence, not just a pass/fail claim.

What we adopt (small, model-agnostic, no new dependencies or model calls):
- Anti-self-certification rule + built-in `redteam` (adversarial verification) skill.
- Deterministic gates stay the oracle (weak-test gate from Phase A, Constructor verify chain, evals).
- Audit suggests a different/fresh verifier model when a workspace's configured roles all share one
  model.
- Document how an external auditor agent (OSM or any MCP tool) can be attached through UH's MCP
  client/`uh mcp`; no hard-coded OSM dependency, no fake preset.

What we do not copy:
- Auto-running offensive/security scans or installing OSM automatically.
- More autonomous agents or extra approval stops; everything below is additive/advisory except
  explicit skill authoring and play streak tracking.

## Loops

### B1 — First-class skill authoring (`when / steps / never / proof`)
- Extend `Skill` with `when`, `steps`, `never`, `proof` (backward-compatible frontmatter parse).
- `skills::save_skill` / `remove_skill`; `.harness/skills/<slug>.md` with frontmatter + `## Steps`.
- `uh skill add <name> --description TEXT --when TEXT --step TEXT ... [--never TEXT] [--proof TEXT]
  [--body TEXT] [--json]`; `uh skill remove <name> [--yes] [--json]`; `uh skill list|show --json`.
- `save_skill` agent tool + MCP write list entry (approval-gated, read-only denied, secret-checked,
  project skill cap 100, duplicate-description warning, overwrite support).
- Add built-in `redteam` skill (adversarial verification) alongside the 7 existing built-ins.
- Prompt guidance: save taught procedures once; don't self-certify; attempt falsification.
- Tests: skill parse/render/save/remove/cap/secret/overlap; tool save/read-only/ask approval;
  builtin `redteam`; prompt contains save_skill + anti-self-certification.

### B2 — Trust ladder (watch → correct → save → let go)
- `.harness/state/trust_ladder.json`: per-play `runs`, `clean_streak`, `last_status`, `last_run`,
  `promoted`; `CLEAN_RUNS_TO_PROMOTE = 3`.
- `run_play` records success/failure best-effort (read-only never writes); failure resets streak.
- Ready plays are surfaced as an audit `Ask` ("schedule or let go?") and a hint after a play run;
  no automatic scheduling.
- `uh ladder [--json] [promote <name>|reset <name>]` to inspect/mark/dismiss.
- Tests: streak increments, failure reset, threshold, read-only no write, CLI/audit surfacing.

### B3 — Goal-restatement intake
- `Plan` adds backward-compatible optional fields: `restatement`, `limits`, `assumptions`.
- Orchestrator `ORCH_SYSTEM` asks the model to restate goal/problem/limits and list assumptions
  before planning; chat guidance asks one clarifying question at a time when unclear.
- Dashboard plan preview shows Restated goal / Limits / Assumptions when present.
- General agent prompt: for multi-step or ambiguous requests, restate Goal/Problem/Limits and ask
  at most one clarifying question before acting; trivial one-line fixes skip the ceremony.
- Tests: plan parse defaults + restatement round-trip; dashboard HTML needles; prompt rule.

### B4 — Adversarial verification (OSM-thread guardrails)
- Built-in `redteam` skill delivered in B1; prompt hard rule forbids self-certification.
- Audit model-diversity advisory: if configured hierarchy director/worker (or manager) resolves to
  the same provider+model, `Noisy`/`Ask` suggests an independent/fresh-context verifier; based on
  effective/trusted config only.
- Docs: how to attach an external audit agent (OSM or another MCP server) via
  `.harness/mcp_servers.json` / `uh mcp --print-config`; remember external tools stay approval-gated.
- Tests: audit same-model advisory, no finding for distinct models or default config.

### B5 — Verification, eval, docs, record
- New offline eval coverage for skill authoring/ladder/redteam/audit; update eval totals.
- README command map + skills section + eval list/counts; docs/ARCHITECTURE; CHANGELOG Unreleased.
- Gates: `cargo fmt --check`; `cargo clippy --all-targets -- -D warnings`; full `cargo test`;
  release build; release `uh eval --json`; `scripts/uh-e2e-verify.sh` 6/6.
- Record outcomes in `tools/results.tsv` and `tools/MEMORY.md`; local commit only (no push/tag/
  release/install). Update this plan's status.

## Non-negotiables (smoothness)

- No new approval prompts in `developer` profile; ask only via existing `approve` semantics.
- No extra model calls for checks; all new scans are deterministic and local.
- All new state is advisory or explicitly user-invoked; nothing auto-schedules, auto-sends, or
  edits user projects without approval.
- Honest limits remain: weak-test scanner covers Python/Rust; audit model-diversity reads trusted
  config only; external auditor integration is documentation, not bundled code.
