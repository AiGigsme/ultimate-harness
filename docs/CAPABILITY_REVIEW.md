# Capability review (v0.6.0)

Audit of every harness layer and reference-project capability (v0.12.0), with what is wired now and
what is deliberately still open. `uh capabilities [--json]` prints the live inventory for a workspace.

## Wired

| Capability | Where / how |
|---|---|
| Bring-your-own models / swap providers | 13 profiles + custom, native Anthropic + OpenAI-compatible, `uh providers`, `uh model` user `model.json`, roles, provenance |
| Agent loop + durable sessions | bounded steps, forced final, resume, locks, trace, token/cost/retries/overflow, SSE accumulation, compaction |
| Context + rules + skills + memory | HARNESS/AGENTS/rules, custom `.harness/prompts/system.md`, built-in/project/learned skills, fact edit/forget/gc/redaction, automatic distillation on finish |
| Tools + approvals + sandbox | 17 built-in tools + `custom_<name>` + `mcp_<server>__<tool>`; Ask/ReadOnly/Auto; `sandbox-exec`/`bwrap`/`docker`/none; trusted build network; read-before-edit hashes; destructive blocks |
| Deterministic plays + verification | understand/build/test/verify/fix/fix-tests/review, custom DAGs, merge-free repair, eval scenarios |
| Project understanding | languages, stacks, commands, entrypoints, symbols, git, tests, risks; snapshot in HARNESS.md |
| MCP server + MCP client | `uh mcp` stdio server (read/write/exec allowlists), `.harness/mcp_servers.json` external stdio client with approval gating |
| Campaign orchestration | `.harness/tasks.jsonl` board, `delegate` worktree child, `uh campaign` concurrent workers + background spawn, `uh tasks merge` conflict-safe gate |
| Autonomy/trust UX | profiles plan/developer/locked, one-boundary `uh trust`, visible policy, `--no-init`/`--allow-home`, global flags before subcommands |
| Packaging/release | single Rust binary, macOS+Linux, signed release assets, SHA256SUMS, live self-update, CI, CHANGELOG, AIB, eval harness, benchmark adapter recipe |
| Secrets + onboarding | `uh keys`/`uh secrets` per-user store (macOS Keychain / 0600 file, env precedence, never in repo/logs/dashboard values); dashboard keys card; provider aliases; `uh hierarchy` director→local worker routing for delegate/campaign |
| Visual Orchestration | **PC Mind Map** (live project constellation, click select/deselect targets, green connected dot), **Orchestrator** (director chat + JSON plan from selected targets), **Constructor Manager** (sequential tasks, director direction, detected test verification gate, feedback retries, auto-merge into fresh git project), **Sandbox** panel (resource status dots + safe-testing/real-work presets + policy/MCP/hook switches) |
| Control Room / admin surface | `uh dashboard`: loopback-only web admin panel + token-protected JSON API — overview, live trace, profile/model/config/sandbox switches, MCP/hooks, campaigns merge gate, memory/skills, eval/update; secrets redacted |

## Remaining capability gaps (honest)

- **External benchmark dataset runs:** `uh eval` is offline/deterministic; Harbor/Terminal-Bench and
  τ²-bench dataset runs need their containers/credentials and are not executed in CI (adapter recipe exists).
- **TUI / editor surface:** `uh dashboard` provides a local web Control Room; still no full-screen terminal TUI or native editor/GUI integration (Forge is a separate project).
- **MCP transports/auth:** stdio client only; no hosted HTTP/SSE MCP transport or OAuth login flow. MCP
  server is stdio only.
- **Remote/cloud sandbox execution (SWE-ReX style):** local OS/Docker sandboxes only; no remote runtime interface.
- **Parallel agent team messaging / mailbox / shared goals:** campaign workers are isolated tasks with board
  evidence, not persistent peer-to-peer agent teams.
- **Semantic compaction / embeddings memory search:** deterministic turn compaction + lexical facts; no summary model
  compaction or vector memory index.
- **Windows:** unsupported (Unix `sh`/process groups).
- **Multimodal / browser / computer-use tools:** text/code only; no image/screenshot/computer-use tool surface.
- **Hosted provider live matrix:** Anthropic/OpenAI adapters covered by scripted wire tests; live keys not exercised.
- **Provider-level budgets:** token/cost are observed and traced, not hard-enforced caps per role/campaign.
