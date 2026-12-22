# ultimate-harness — Project Understanding

- Root: `/Users/mackbook/uh-constructs/uh-self`
- Generated: 2026-12-22T03:36:18Z by Ultimate Harness v0.23.1
- Git: `uh-self` @ `d03259f` — 2 dirty file(s) — last: Merge uh task t-1797909903780-14558-0: Task: Add design_md_summary to detect::Project
- README: Ultimate Harness — **One binary that turns any project into an agent-ready workspace.**
- Files: 86 total, 52 source, 3.1 MiB — test signal: 2 test file(s)

## Languages

- Rust — 51 file(s), 2.7 MiB
- Markdown — 15 file(s), 374.9 KiB
- JSON — 7 file(s), 3.4 KiB
- YAML — 3 file(s), 3.2 KiB
- Shell — 1 file(s), 454 B
- TOML — 1 file(s), 666 B

## Build & Verification

- rust — `ultimate-harness` (Cargo.toml)
  - build: `cargo build`
  - test: `cargo test`
  - lint: `cargo clippy --all-targets -- -D warnings`
  - format: `cargo fmt --check`
  - run: `cargo run`

Primary stack: `rust`

## Entry Points

- `src/main.rs`
- `src/lib.rs`

## Structure

- `src/` — 49 file(s)
- `tests/` — 13 file(s)
- `.github/` — 6 file(s)
- `benchmarks/` — 3 file(s)
- `docs/` — 3 file(s)
- `.` — 12 file(s)

## Key Files & Symbols

- `src/lib.rs` — 43 lines (Rust): mod adopted, mod agent, mod bench, mod builds, mod campaign, mod cli, mod config, mod context, mod credentials, mod dashboard
- `src/main.rs` — 5 lines (Rust): fn main
- `src/agent.rs` — 2519 lines (Rust): struct FunctionCall, struct ToolCall, fn default_tool_type, struct Usage, struct Message, impl Message, fn user, fn assistant, fn tool, struct AgentOptions
- `src/builds.rs` — 1532 lines (Rust): struct Build, struct BuildsFile, fn builds_path, fn load_at, fn save_at, fn build_id, fn is_uh_build, fn record_at, fn readme_text, fn readme_blurb
- `src/campaign.rs` — 263 lines (Rust): struct CampaignOptions, struct CampaignOutcome, fn run_campaign, fn resolved_sandbox_label
- `src/config.rs` — 1237 lines (Rust): enum AutonomyProfile, impl AutonomyProfile, fn parse, fn label, fn default_version, fn default_base_url, fn default_max_steps, fn default_approval, fn default_max_context_chars, struct RoleConfig
- `src/context.rs` — 429 lines (Rust): fn strip_managed_block, fn load_rules_bundle, fn load_context_project, fn recent_facts_block, fn default_mind_dir, fn build_system_prompt, fn build_system_prompt_tracked, fn build_system_prompt_with_mind, mod tests, fn managed_block_is_stripped_but_custom_agents_rules_kept
- `src/credentials.rs` — 279 lines (Rust): struct SecretFile, enum Backend, impl Backend, fn label, fn backend, fn secrets_path, fn keychain_service, fn keychain_get, fn keychain_set, fn keychain_remove
- `src/detect.rs` — 1593 lines (Rust): struct GitInfo, struct LanguageStat, struct StackInfo, struct DirSummary, struct Symbol, struct KeyFile, struct ProjectInfo, impl ProjectInfo, fn primary, fn design_md_summary
- `src/eval.rs` — 4824 lines (Rust): struct CheckResult, struct ScenarioResult, struct EvalReport, fn check, fn read_http_request, struct ScriptedServer, impl ScriptedServer, fn start, fn next_request, fn final_msg

## Instructions Found

- HARNESS.md, AGENTS.md, CONTRIBUTING.md
