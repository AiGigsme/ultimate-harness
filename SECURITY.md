# Security Policy

## Supported versions

| Version | Supported |
|---|---|
| `0.30.x` (latest release) | ✅ |
| `main` branch | ✅ (development) |
| older releases | ❌ — please upgrade with `uh update --apply` |

## Reporting a vulnerability

Please **do not open a public issue** for security problems or paste API keys, tokens, or private
repository contents into issues, discussions, or logs.

Report privately through GitHub Security Advisories:

<https://github.com/AiGigsme/ultimate-harness/security/advisories/new>

Include:

- affected version (`uh --version`) and OS/architecture,
- a minimal reproduction or description of the impact,
- whether the issue involves the harness itself, the sandbox boundary, the Control Room dashboard,
  the MCP client/server, the update path, or credential handling,
- any suggested mitigation (optional).

Maintainers will acknowledge reports on a best-effort basis and coordinate a fix and disclosure.

## Security model summary

- **Keys & secrets:** provider credentials can be stored per-user with `uh keys set <provider>`
  (macOS login Keychain by default; other platforms `~/.ultimate-harness/secrets.json` with mode
  `0600` in a `0700` directory) or supplied via environment variables. They are never written to
  project files, memory, logs, or dashboard responses; `uh providers`, `uh keys list`, `uh status`,
  and the dashboard expose only set/unset + source. Child project commands (`run_command`, builds,
  tests, plays, hooks, custom tools) and MCP client servers inherit only an allowlist of ordinary
  environment variables; add others from your own shell with `HARNESS_ENV_PASSTHROUGH` (provider
  keys are never passed). MCP servers receive only their explicit manifest `env`.
- **Trust boundary:** untrusted workspaces ignore project config (provider/model/base_url, roles,
  hierarchy, budgets, sandbox policy, auto approval) and never launch repo-configured hooks, custom
  plays/tools, roles, MCP servers, or auto edits until `uh trust` (developer profile). `uh profile
  plan|developer|locked` controls this per workspace; `--read-only` always forces read-only.
- **Approvals & containment:** mutating tools/commands are approval-gated unless the workspace is
  trusted in developer profile or `--yes` is passed; `--read-only` denies writes/commands. Paths are
  confined to the workspace with symlink-escape refusal; destructive commands hit a blocklist;
  memory rejects secret-looking text heuristically.
- **OS sandbox:** commands run under `sandbox-exec` (macOS) or `bubblewrap`/Docker (Linux) by
  default, with network denied unless you opt in (`sandbox.build_network` for trusted
  build/test/lint, default `false`; `sandbox.network` or `--sandbox-network` for everything). The sandbox is **not a VM boundary** — build/test commands
  execute project-defined code, and `--sandbox none` or an auto-fallback with no usable backend runs
  commands with your user permissions. Only build/run projects you trust.
- **Control Room dashboard:** binds to `127.0.0.1` only and requires a random per-run token on every
  page/API request; secrets are never returned (MCP `env` is redacted). Dashboard mutations change
  config/profile/model/hierarchy/keys in the user's environment.
- **Constructor Manager:** worker changes are made in isolated worktrees, verified by the detected
  test command in a sandboxed worktree before merge, and merged only through the merge gate; failing
  verification is not merged (worktree kept for review).
- **Company add-on (`uh company`):** agents change company data only through claim-checked tools with
  a per-run key; writes are audited and credentials in agent settings are redacted from tool output
  and the dashboard. `process` agents run in the OS sandbox at their task folder with the company home
  hidden. `claude_local`/`codex_local` run the vendor CLI **outside** the UH sandbox and need
  `allowUnsandboxed: true`; with that, or with `sandbox: "none"`, an agent has your user permissions
  and can reach company data.
- **Self-update:** `uh update --apply` verifies SHA-256 against the release `SHA256SUMS` before
  atomically replacing the binary (unless `--force`); HTTPS downloads and model calls use system
  `curl` (no bundled TLS stack).
- **Honest limits:** HTTPS relies on `curl` and the system trust store; Docker sandbox requires a
  working daemon/image; Windows is unsupported; heuristic secret detection is not a guarantee.

See the **Security model and honest limits** section of the [README](README.md#security-model-and-honest-limits)
for full details.
