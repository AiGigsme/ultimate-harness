# Contributing to Ultimate Harness

Thanks for helping improve `uh`! This project is a single-binary Rust agent harness with no runtime
dependencies. Contributions of bug fixes, tests, docs, provider adapters, and focused features are
welcome.

## Development setup

Requirements: Rust 1.85+ (stable), `git`, and `curl` (for HTTPS endpoints/self-update). Linux
sandbox work optionally uses `bubblewrap`; Docker sandboxing needs a working Docker daemon.

```bash
git clone https://github.com/AiGigsme/ultimate-harness
cd ultimate-harness
cargo build --locked
cargo test --locked
```

## Checks (must pass before a PR)

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
./target/release/uh eval --json
./target/release/uh --version
```

CI runs these on Ubuntu and macOS. All tests and `uh eval` are **offline** — they use local scripted
HTTP model servers and temp workspaces, so no API keys or network access are needed. Never add tests
that require live provider credentials or external network access.

## Code layout

- `src/agent.rs` — model/tool loop, sessions, retries, context compaction.
- `src/provider.rs`, `src/http.rs` — providers, Anthropic/OpenAI adapters, model listing, HTTPS via curl.
- `src/credentials.rs` — per-user secret store (macOS Keychain / 0600 file) + env precedence.
- `src/tools.rs`, `src/sandbox.rs`, `src/exec.rs` — guarded tools, approvals, sandboxed command execution.
- `src/config.rs` — config, trust/profiles, roles, hierarchy; trust gate for project config.
- `src/plays.rs`, `src/detect.rs`, `src/context.rs`, `src/skills.rs`, `src/memory.rs`, `src/learn.rs`.
- `src/mcp.rs`, `src/mcp_client.rs` — MCP stdio server and external MCP stdio client.
- `src/tasks.rs`, `src/campaign.rs`, `src/orchestrator.rs`, `src/mindmap.rs` — worktrees, campaigns,
  Control Room Orchestrator/Constructor Manager, PC Mind Map scanner.
- `src/dashboard.rs` — embedded Control Room HTTP server + single-page UI + JSON APIs.
- `src/update.rs`, `src/eval.rs`, `src/cli.rs` — self-update, offline eval suite, CLI.
- `tests/cli.rs` — end-to-end tests driving the real `uh` binary (tests named `p2_…`, `p4_…`, …, `p13…`).

## Testing conventions

- Unit tests live beside modules (`#[cfg(test)] mod tests`).
- End-to-end CLI tests use `TestEnv` in `tests/cli.rs`: temp workspace + temp `HARNESS_HOME`,
  `HARNESS_SECRETS_BACKEND=file`, scripted local HTTP servers (`scripted_server`,
  `scripted_raw_server`), and `Command::new(bin())`. They exercise real binary behavior end-to-end.
- Tests must not touch the real user Keystore/keychain, real home directory, or network. Use temp
  dirs and env overrides (`HARNESS_HOME`, `HARNESS_MINDMAP_ROOT`, etc.).
- New user-visible features need: unit tests where practical, an end-to-end CLI test when behavior
  spans processes/UI/APIs, README/docs updates, `CHANGELOG.md` entry, and `AIB.md` status notes.
- When changing constructor/manager or dashboard behavior, extend `p12_visual_orchestrator_constructor_mindmap_and_sandbox`
  or `p13_manager_verification_gate_retries_failing_tests` (or add a new `pXX` test) and verify JS
  syntax for `src/dashboard.rs` with `node --check` on the extracted `<script>` if you edit the UI.
- Never commit real API keys, tokens, private data, `.harness/` state, or `target/`.

## Pull request checklist

- [ ] `cargo fmt --check` clean
- [ ] `cargo clippy --all-targets -- -D warnings` clean
- [ ] `cargo test --locked` passes
- [ ] `./target/release/uh eval --json` passes (29/29 scenarios, 166/166 checks)
- [ ] Docs/CHANGELOG/AIB updated for user-visible changes
- [ ] No secrets or personal machine paths in code/docs/tests
- [ ] PR description explains the change, motivation, and tests run

## Release process (maintainers)

1. Bump `version` in `Cargo.toml`; update `Cargo.lock` if needed (`cargo check`).
2. Update `CHANGELOG.md`, `README.md` status, `AIB.md` notes.
3. Run the checks above; commit to `main` and wait for CI green on Ubuntu + macOS.
4. Build `cargo build --release --locked`; sign macOS asset with Developer ID + hardened runtime and
   timestamp; download the CI-built `uh-linux-x86_64` artifact from the green run.
5. Generate `SHA256SUMS` for `uh-macos-aarch64` and `uh-linux-x86_64`, create tag `vX.Y.Z`, and
   publish a GitHub release with release notes + both assets + `SHA256SUMS`.
6. Verify live self-update with `uh update --apply --json` and `uh eval --json`.
7. Record release evidence (CI run, hashes, update check) in `AIB.md`/notes.
