# Changelog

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
