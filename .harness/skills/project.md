---
name: project
description: Project-specific map, commands, and verification flow for this repository
---

Use this skill when you need a quick orientation for this repository or its verification commands.

## Project snapshot

```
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
```

## Verification workflow

1. Build: `cargo build` (or call `run_build`)
2. Test: `cargo test` (or call `run_test`)
3. After edits, report exact commands run and their results. Never claim unverified success.
