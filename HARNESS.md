# Ultimate Harness — ultimate-harness

This repository is wired for **Ultimate Harness** (`uh`), a universal agent harness.
`uh` wraps any model with durable sessions, project understanding, deterministic
play graphs, skills, memory, hooks, guarded tools, and verification.

## Operating rules

- Read this file before working. Edit it freely; `uh init` never overwrites it.
- Prefer deterministic checks (`uh understand`, `uh build`, `uh verify`) before spending model tokens.
- Inspect files before editing. Make the smallest change that fixes the real cause.
- Never claim success without running the relevant build/test/lint and reading the result.
- Use `uh remember "durable fact"` for lasting project knowledge; never store secrets or credentials.
- Destructive or risky commands need explicit approval. Tools stay inside the workspace and refuse symlink escapes.
- Keep commits focused; do not revert unrelated user changes.
- Use `todo_write` for multi-step work and `load_skill` for repeatable procedures.

## Quick commands

| Goal | Command |
|---|---|
| Refresh this project map | `uh understand` |
| Build the project | `uh build` (agent repair: `uh build --fix`) |
| Run tests | `uh test` (agent repair: `uh test --fix`) |
| Build + test + lint | `uh verify` |
| Launch the interactive agent | `uh launch` (resume: `uh launch --resume`) |
| One-shot task | `uh launch "fix the failing tests"` |
| Inspect/run play graphs | `uh play list` / `uh play run <name>` |
| Add/search project memory | `uh remember "..."` / `uh recall "..."` |
| Expose tools to other agents via MCP | `uh mcp` |
| Enable trusted project hooks | `uh trust` |

The `.harness/` directory holds config, skills, memory, hooks, custom plays, and local
sessions/state. Local run state is git-ignored. Hooks in `.harness/hooks.json` run only
after the workspace is explicitly trusted (`uh trust`).

<!-- uh:snapshot:start -->
> Auto-managed snapshot — refreshed 2026-12-22T03:24:57Z by `uh understand`. Keep your own rules outside this block.

Project: ultimate-harness (/Users/mackbook/uh-constructs/uh-self)
Git: uh-self @ 4ed9120, 7 dirty file(s)
Languages: Rust (51 files), Markdown (13 files), JSON (7 files), YAML (3 files), Shell (1 files)
Stack: rust (ultimate-harness), manifest Cargo.toml
  build: cargo build
  test: cargo test
  lint: cargo clippy --all-targets -- -D warnings
  run: cargo run
Entry points: src/main.rs, src/lib.rs
Structure: src/ (49 files), tests/ (13 files), .github/ (6 files), benchmarks/ (3 files), docs/ (3 files), . (10 files)
Key files:
  - src/lib.rs (43 lines): mod adopted, mod agent, mod bench, mod builds, mod campaign, mod cli
  - src/main.rs (5 lines): fn main
  - src/agent.rs (2519 lines): struct FunctionCall, struct ToolCall, fn default_tool_type, struct Usage, struct Message, impl Message
  - src/builds.rs (1532 lines): struct Build, struct BuildsFile, fn builds_path, fn load_at, fn save_at, fn build_id
  - src/campaign.rs (263 lines): struct CampaignOptions, struct CampaignOutcome, fn run_campaign, fn resolved_sandbox_label
  - src/config.rs (1237 lines): enum AutonomyProfile, impl AutonomyProfile, fn parse, fn label, fn default_version, fn default_base_url
  - src/context.rs (429 lines): fn strip_managed_block, fn load_rules_bundle, fn load_context_project, fn recent_facts_block, fn default_mind_dir, fn build_system_prompt
  - src/credentials.rs (279 lines): struct SecretFile, enum Backend, impl Backend, fn label, fn backend, fn secrets_path
Tests: detected (2 test files)
README: Ultimate Harness — **One binary that turns any project into an agent-ready workspace.**
<!-- uh:snapshot:end -->

## Project-specific rules

- Add conventions, architecture notes, and pitfalls here. This section is yours.
