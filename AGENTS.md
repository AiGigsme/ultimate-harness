# AGENTS.md

<!-- ultimate-harness:start -->
## Ultimate Harness (`uh`)

This repository uses Ultimate Harness. Read [`HARNESS.md`](HARNESS.md) before working.

- `uh understand` — refresh the deterministic project map (languages, stacks, commands, symbols, tests).
- `uh build` / `uh test` / `uh verify` — run detected checks; add `--fix` for a guarded agent repair loop.
- `uh launch` (or `uh run "task"`) — durable session with tools, approvals, skills, and memory.
- `uh remember "..."` / `uh recall "..."` — project-scoped durable memory.
- `uh mcp` — expose Ultimate Harness read tools over MCP (add `--allow-write` / `--allow-exec` deliberately).
- `uh play list` — deterministic play graphs; the model is called for decisions, not repeated mechanics.

Harness state lives in `.harness/`; sessions, state, and checkpoints are local and git-ignored.
Project hooks run only after `uh trust`. Never store secrets in memory, rules, or logs.
<!-- ultimate-harness:end -->
