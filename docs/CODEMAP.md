# Code Map

UH Code Map is a local code graph: a graph of symbols, references, callers,
blast radius, and covering tests stored in `~/.ultimate-harness/codemap/<repo-id>/`.
It is a sovereign, local-first take on SpannerCG-style code graphs: no new crates,
no cloud dependency, and no source text copied into the store. Agents, the
Constructor, the Orchestrator, the dashboard, and `uh mcp` all read the same map.

## Graph and store

| Store file | Holds |
|---|---|
| `meta.json` | repo root, indexed git HEAD, indexer per language, counts, built time, verified share, SCIP notes |
| `files.jsonl` | path, language, line count, SHA-256 content hash, mtime/size (drive delta syncs) |
| `symbols.jsonl` | id, name, kind, file, start/end line, container, signature, first doc line, `is_test` |
| `refs.jsonl` | from symbol, to symbol, kind (`calls`, `imports`, `implements`, `contains`, `references`, ...), file, line, `verified` |

Details:

- The store path is `$HARNESS_HOME/codemap/<sha256(canonical-root)[..16]>/`; it is
  never inside the project and is owner-only (`0700` dir, `0600` files).
- `symbols.jsonl` IDs are stable `file::kind::container::name` (a `#n` suffix is
  added only on collision), so references in unchanged files survive delta syncs.
- Snippets are read from the project at query time. The map never stores source
  text, secrets, or build artifacts.
- Source scan skips `.git`, `.harness`, `target`, `node_modules`, virtualenvs,
  caches, `dist`/`build`, and files over 2 MiB.

## Indexers

Two indexers feed one store; the best available wins per language.

1. **Lite (always works).** A fast line-level indexer for Rust, Python,
   TypeScript/JavaScript and Go. It finds functions, methods, structs/classes,
   traits/interfaces, modules, and name references. Lite edges are unverified
   (`verified: false`).
2. **SCIP (compiler-verified, optional).** UH runs the language's SCIP indexer
   when installed:
   - Rust: `rust-analyzer scip --output <file> <root>`
   - Python: `scip-python index --output <file>`
   - TypeScript/JavaScript: `scip-typescript index --output <file>`
   - Go: `scip-go --output <file>`

   The `.scip` Protobuf is decoded by a hand-written reader in
   `src/codemap/scip.rs` (no new crates). SCIP occurrences create verified edges
   and replace Lite guesses for the same symbol pair; when SCIP covers a file it
   is the authoritative edge source for that file. `contains` edges are
   structural symbol nesting and are excluded from the verified-share
   denominator.

`uh codemap status --json` reports the indexer per language, counts, and the
verified share. Set `HARNESS_CODEMAP_NO_SCIP=1` (or pass `--no-scip`, or
`codemap.scip=false` in trusted config) to force Lite only — the offline test
suites use this so they never invoke a slow indexer.

## Queries

The same five queries are available as CLI commands, agent tools, and MCP tools:

| CLI | Agent tool | Answers |
|---|---|---|
| `uh codemap find <q>` | `code_find` | ranked symbols matching a name/keyword with `file:line` and signature |
| `uh codemap explore <symbol>` | `code_explore` | definition snippet, callers, callees, blast radius, covering tests |
| `uh codemap callers <symbol> [--hops N]` | `code_callers` | callers up to N reverse hops (default 2, max 6) with verified flags |
| `uh codemap impact <symbol\|file> [--depth N]` | `code_impact` | dependents by hop plus affected tests and a filtered test command |
| `uh codemap tests <symbol\|file...>` | `code_tests` | covering tests and the command to run only those |

Index lifecycle commands:

```bash
uh codemap index [--json] [--no-scip]     # build/refresh the map
uh codemap sync [--json] [--no-scip]      # delta sync changed files only
uh codemap status [--json]                # counts, indexers, verified share, staleness
uh codemap drop [--json]                  # delete this repo's map
```

All commands accept `--workspace PATH`/`-C PATH`. Queries auto-index when the
map is missing and lazily sync when files or git HEAD changed; a failed sync
returns the older map with a warning. `--json` prints stable machine-readable
objects.

### Freshness and delta sync

The map is keyed to git HEAD plus file metadata and content hashes. `sync`
re-reads only changed/new files with Lite, rebuilds `contains` edges, prunes
refs from removed files or vanished symbols, and reruns SCIP only for languages
whose files changed. Queries warn when files changed since the last sync.

## Agent tools, context packs, and Constructor

When the map is enabled (default), every session gets `code_find`,
`code_explore`, `code_callers`, `code_impact`, and `code_tests` as read-only
tools, including sandboxed workers: the query runs inside UH's process, not
inside the worker sandbox. The system prompt tells agents to start with
`code_find`/`code_explore` and open files only for lines they change.

Constructor integration (`src/orchestrator.rs`):

- **Context pack:** before each task the worker brief gets a bounded Code Map
  context pack (`codemap.max_context_tokens`, default 3000, clamped 500–8000):
  symbols named or implied by the task, signatures, one-hop callers, and
  covering tests. The pack is capped; when none is available the brief is unchanged.
- **Sync after merge:** every successful task merge triggers a best-effort sync
  of the destination map so the next task sees fresh code. Updates/Fix jobs
  reuse the build's existing map synced to the current HEAD.
- **Affected-tests verification:** on non-final tasks the verify chain replaces
  the detected test command with the filtered command selected by `code_tests`.
  It falls back to the full suite whenever the map cannot decide: manifest/build
  files (`Cargo.toml`, `Cargo.lock`, `package.json`, `pyproject.toml`,
  `setup.py`, `go.mod`, `Makefile`, `build.rs`, `.cargo/config.toml`, SQL/proto/
  migrations), new/unknown files, no mapped symbols, no covering tests, or a
  command shape the filter cannot express. The final task / final merge gate
  always enforces the full verify chain and origin manifest check.

## Surfaces

- **CLI:** `uh codemap ...` (see above), plus `uh doctor` reports Code Map
  coverage and staleness, and `uh capabilities` includes Code Map status.
- **MCP:** `uh mcp` exposes all five queries as read-only tools by default
  (`code_find`, `code_explore`, `code_callers`, `code_impact`, `code_tests`) so
  Claude Code, Codex, or any MCP agent can query UH's map. `uh mcp --print-config`
  emits the client snippet.
- **Dashboard:** Overview has a **Code Map** card (files, symbols, references,
  verified share, indexed time, staleness, indexers, **Rebuild**); Builds cards
  show each build's map status; PC Mind Map project details show map stats.
  APIs: `GET /api/codemap` (status), `POST /api/codemap/rebuild` (sync/rebuild).
- **Orchestrator:** plan tasks get a `blast_radius` estimate from the selected
  target's map, shown as a `blast N` badge; plan JSON stays backward-compatible.
- **Self-improve:** the self copy is indexed at init, synced after `self sync`,
  at the start of research, and before proposal build handoff. Research
  proposals get a blast-radius note from the self copy's map; a `small effort`
  proposal with at least 20 dependent symbols is downgraded to `medium`.
- **Builds:** a new Constructor build is indexed after the first merge and
  synced after every later merge; the Builds page shows map status.

## Automatic onboarding and off switch

Every project gets a map lazily when a Code Map tool/query runs, when the
Constructor prepares a worker brief, when a merge completes, when the
dashboard/Builds/Mind Map reads status, or when self-improve initializes/syncs/
researches its self copy. No project has to be indexed by hand.

`codemap.enabled` is the per-workspace off switch:

```json
{
  "version": 1,
  "codemap": {
    "enabled": true,
    "scip": true,
    "max_context_tokens": 3000
  }
}
```

In `.harness/config.json`:

- When `enabled` is `false`, `code_*` tools are hidden from the model and
  automatic context packs/syncs are skipped; `uh codemap` CLI commands still
  work manually.
- `scip` toggles SCIP indexers (Lite still works).
- `max_context_tokens` clamps to 500–8000.
- Project config is honored only in trusted workspaces; untrusted project
  config is ignored and defaults apply (`uh trust` to opt in).

## Phase 0 baseline and A/B protocol

The Code Map ships only if it beats the baseline on UH's own code with the same
models and tasks. The baseline observed before this feature (recorded in
[`EVALS.md`](EVALS.md)):

| Measure | Baseline (observed on uh-self / Constructor) | Target |
|---|---|---|
| Input tokens per Constructor task | 300k–750k observed (Suno bot task 3: 625,454) | −40% |
| Tool calls per task | 20–38 observed | −50% |
| Worker steps before first write | up to 27 of 30 | ≤ 8 |
| Verify time per task | full suite every task | −60%, full suite once at job end |
| Tasks failed for running out of steps | several per job | near zero |

To run the A/B (the `codemap.enabled` switch keeps it honest):

1. Freeze three repeatable uh-self tasks (one small fix, one new function + test,
   one change touching 3+ files), the worker model, the director model, and
   `worker_max_steps`.
2. Run each task three times with `codemap.enabled=false` and three times with
   `codemap.enabled=true` on the same uh-self commit.
3. Record per run: input tokens, output tokens, tool calls, steps before first
   write, verify seconds, and pass/fail.
4. Compare medians; a phase counts as a win when tokens fall at least 25% and
   the pass rate does not drop.
5. Repeat after Phases 2, 3, 4, and 5 to attribute each phase's share.

The deterministic offline evidence for this sprint is the
`codemap-lite-store-and-tools` eval scenario plus the Code Map CLI/Constructor/
dashboard integration tests; a live model A/B run is still required before
claiming the percentage targets in production.

## Optional SpannerCG bridge (Phase 7)

When a team already runs a SpannerCG index, UH remains local-first but can add
SpannerCG's MCP tool next to its own Code Map tools. Nothing is required when no
team index exists.

- Dashboard: **Connections** → *MCP client servers* → **Add preset** (SpannerCG
  bridge) writes `{"name":"spannercg","command":"spannercg","args":["serve","--mcp"],"enabled":true}`
  to `.harness/mcp_servers.json` via `POST /api/mcp/add-preset {"preset":"spannercg"}`.
- Or edit `.harness/mcp_servers.json` directly:

```json
{
  "servers": [
    {
      "name": "spannercg",
      "command": "spannercg",
      "args": ["serve", "--mcp"],
      "enabled": true
    }
  ]
}
```

In a trusted/developer workspace, `spannercg_explore` then appears alongside
`code_find`/`code_explore` etc. UH's own maps stay the default, local, sovereign
path; SpannerCG is a connection rather than a dependency (its Spanner backend
requirement does not fit a local-first stack).

## Verification

- Unit tests: Lite indexing for Rust/Python/TS/Go, delta sync, SCIP Protobuf
  decode (including the checked-in `tests/fixtures/codemap/sample.scip`) and
  verified-edge replacement, Rust SCIP method/field name parsing, context packs,
  symbol-level covering-test selection vs manifest fallback, blast-radius
  estimation, Orchestrator plan blast-radius attachment, and constructor
  filtered-command/manifest fallback.
- CLI/integration: `uh codemap` index/sync/status/find/explore/callers/impact/
  tests/drop, agent tool visibility and off switch, scripted worker `code_find`
  → `read_file` → `edit_file` without directory listing, Constructor context
  pack + post-merge sync + store, dashboard `/api/codemap*`, SpannerCG preset.
- Offline eval: `codemap-lite-store-and-tools` (27 scenarios / 143 checks total).
- E2E: `scripts/uh-e2e-verify.sh codemap` (six isolated suites total).
- Live SCIP check on UH's own repo: `rust-analyzer scip` indexed all 56 Rust
  files; `uh codemap status` reported **100% verified share** for Rust
  (17,591 verified refs out of 17,831 total refs; the remaining 240 are
  structural `contains` edges excluded from the denominator). `uh codemap
  callers run_site_tool` lists the agent dispatch path (`run_mcp_tool` →
  `run_tool_call`).
