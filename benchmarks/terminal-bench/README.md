# Terminal-Bench / Harbor adapter recipe

`uh` is a normal CLI coding agent: it runs in a task container and operates on the current
working directory. This directory gives a minimal adapter recipe plus a local Dockerfile for
turning a release binary into a task image. Harbor/Terminal-Bench agent-adapter APIs change
quickly; keep the wrapper below as the stable seam and wire it to the current adapter interface.

## 1. Build `uh`

```bash
cargo build --release --locked
cp target/release/uh benchmarks/terminal-bench/uh
```

## 2. Agent wrapper

`uh_agent.sh` takes the task instruction as its first argument (or stdin) and runs one durable
`uh` session in the task workspace. Inside a benchmark container the container is the isolation
boundary, so the wrapper defaults to `--sandbox none`; set `UH_SANDBOX_MODE=sandbox-exec|bwrap`
only when the task container supports nesting it.

```bash
#!/usr/bin/env bash
set -euo pipefail
prompt="${1:-$(cat)}"
: "${HARNESS_HOME:=/root/.ultimate-harness}"
: "${UH_SANDBOX_MODE:=none}"
: "${HARNESS_MODEL:?set HARNESS_MODEL (and provider/base URL/API key) for the model under test}"
exec uh launch "$prompt" --yes --quiet --sandbox "$UH_SANDBOX_MODE"
```

Environment the harness needs inside the task container:

| Variable | Purpose |
|---|---|
| `HARNESS_PROVIDER` | `ollama`, `openai`, `anthropic`, `openrouter`, `deepseek`, `groq`, `mistral`, `xai`, `together`, `fireworks`, `gemini`, `custom` |
| `HARNESS_MODEL` | Model id under test |
| `HARNESS_BASE_URL` | Override endpoint (for a sidecar Ollama/LM Studio or gateway) |
| Provider key / `HARNESS_API_KEY` | Bearer/x-api-key for hosted providers (env only, never stored) |
| `HARNESS_HOME` | Writable per-user state inside the container (`/root/.ultimate-harness`) |
| `UH_SANDBOX_MODE` | `none` inside task container (default) or nested native backend |
| `HARNESS_STREAM=1` | Optional SSE streaming |

## 3. Single-task smoke with Docker

```bash
cd benchmarks/terminal-bench
docker build -t uh-agent:local .
docker run --rm -it \
  -e HARNESS_PROVIDER=ollama \
  -e HARNESS_MODEL=qwen3-coder:30b \
  -e HARNESS_BASE_URL=http://host.docker.internal:11434/v1 \
  -v "$PWD/uh:/usr/local/bin/uh:ro" \
  uh-agent:local "Inspect this workspace, run the tests, and report what passes."
```

For the real benchmark, register `uh_agent.sh` as a custom Harbor / Terminal-Bench agent command
and pass task instructions through it. Do not bake API keys into the image; inject them at run time.

## 4. Baseline status

The deterministic offline baseline is `uh eval --json` (see `docs/EVALS.md`). A full external
Terminal-Bench/Harbor task run requires the benchmark dataset and a working Docker/remote backend;
that external run is **not** included in this repository's automated tests and should be recorded
separately with the model, provider, benchmark version, and pass rate before making performance
claims.
