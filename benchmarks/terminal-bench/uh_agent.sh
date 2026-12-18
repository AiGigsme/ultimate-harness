#!/usr/bin/env bash
# Minimal Harbor/Terminal-Bench agent wrapper for Ultimate Harness (`uh`).
# Usage: uh_agent.sh "<task instruction>"   (or pipe the instruction on stdin)
set -euo pipefail
prompt="${1:-$(cat)}"
: "${HARNESS_HOME:=/root/.ultimate-harness}"
: "${UH_SANDBOX_MODE:=none}"
: "${HARNESS_MODEL:?set HARNESS_MODEL (plus provider/base URL/API key) for the model under test}"
exec uh launch "$prompt" --yes --quiet --sandbox "$UH_SANDBOX_MODE"
