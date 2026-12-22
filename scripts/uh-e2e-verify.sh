#!/usr/bin/env bash
# End-to-end verification for Ultimate Harness (UH).
#
# Runs six independent, isolated end-to-end checks against the real `uh`
# binary. Nothing in the caller's ~/.ultimate-harness, ~/uh-constructs, or
# project repositories is modified: every test gets its own temp HOME,
# HARNESS_HOME, and workspace. Temp dirs are created under $HOME (not /tmp)
# so the sandbox write-escape check is a real boundary test on macOS.
#
# Usage:
#   ./uh-e2e-verify.sh                 # run all tests
#   UH_BIN=/path/to/uh ./uh-e2e-verify.sh eval dashboard
#   ./uh-e2e-verify.sh --list
#
# Tests: eval, project, workbench, dashboard, codemap, self
# Requires: bash, git, curl, python3, and a built `uh` binary (default ~/.local/bin/uh).

set -u -o pipefail

UH_BIN="${UH_BIN:-$HOME/.local/bin/uh}"
ORIG_HOME="$HOME"
ORIG_PATH="$PATH"
ROOT=""
DASH_PID=""

die() { printf 'FATAL: %s\n' "$*" >&2; exit 2; }
fail() { printf '  FAIL: %s\n' "$*" >&2; return 1; }

cleanup() {
    if [ -n "${DASH_PID:-}" ]; then
        kill "$DASH_PID" 2>/dev/null || true
        wait "$DASH_PID" 2>/dev/null || true
        DASH_PID=""
    fi
    if [ -n "${ROOT:-}" ] && [ -d "$ROOT" ]; then
        rm -rf "$ROOT"
    fi
}
trap cleanup EXIT INT TERM

[ -x "$UH_BIN" ] || die "UH binary not found/executable: $UH_BIN (set UH_BIN=...)"
for tool in git curl python3; do
    command -v "$tool" >/dev/null 2>&1 || die "required tool not on PATH: $tool"
done

# Run the real binary with a sealed environment: no ambient provider keys,
# fake HOME, isolated HARNESS_HOME and file-backed credentials.
iso() {
    local root="$1"; shift
    env -i \
        PATH="$ORIG_PATH" \
        HOME="$root/home" \
        HARNESS_HOME="$root/harness" \
        HARNESS_SECRETS_BACKEND=file \
        HARNESS_CODEMAP_NO_SCIP=1 \
        NO_COLOR=1 \
        HARNESS_NO_COLOR=1 \
        "$UH_BIN" "$@"
}

gitc() {
    local dir="$1"; shift
    git -C "$dir" -c user.name=e2e -c user.email=e2e@example.invalid "$@"
}

# ---------------------------------------------------------------- test: eval

test_eval() {
    local T="$ROOT/eval"
    mkdir -p "$T/home" "$T/harness" "$T/work"
    if ! (cd "$T/work" && iso "$T" eval --json >"$T/eval.json" 2>"$T/eval.err"); then
        cat "$T/eval.err" >&2
        fail "uh eval exited non-zero"
        return 1
    fi
    python3 - "$T/eval.json" <<'PY' || return 1
import json, sys
d = json.load(open(sys.argv[1]))
assert d.get("ok") is True, f"eval ok != true: {d.get('ok')}"
assert d.get("failed") == 0, f"eval failed={d.get('failed')}"
assert d.get("passed") == d.get("total"), f"passed/total mismatch: {d.get('passed')}/{d.get('total')}"
assert d.get("total", 0) >= 27, f"expected at least 27 scenarios, got {d.get('total')}"
assert d.get("checks_passed") == d.get("checks_total"), f"checks mismatch: {d.get('checks_passed')}/{d.get('checks_total')}"
print(f"  eval: {d['passed']}/{d['total']} scenarios, {d['checks_passed']}/{d['checks_total']} checks, version {d.get('version')}")
PY
}

# ------------------------------------------------------------- test: project

test_project() {
    local T="$ROOT/project" P
    mkdir -p "$T/home" "$T/harness" "$T/proj/tests"
    P="$T/proj"

    cat >"$P/pyproject.toml" <<'EOF'
[project]
name = "uh-e2e-python"
version = "0.1.0"
EOF
    cat >"$P/README.md" <<'EOF'
# UH E2E Python Project

A tiny project used to verify init, understand, build, test, verify and Mind flows.
EOF
    cat >"$P/DESIGN.md" <<'EOF'
# Design System

## Buttons

Primary actions use blue. Keep spacing on an 8px grid.
EOF
    cat >"$P/tests/test_smoke.py" <<'PY'
import pathlib
import unittest


class SmokeTest(unittest.TestCase):
    def test_workspace_write_allowed_but_home_denied(self):
        pathlib.Path("artifact.txt").write_text("ok\n", encoding="utf-8")
        # The sandbox gives the command a private HOME under the workspace;
        # the user's real HOME (here the sibling "home" dir) stays unreadable
        # and unwritable.
        real_home = pathlib.Path.cwd().parent / "home"
        # HOME is either denied (sandbox-exec) or replaced by an ephemeral
        # empty tmpfs (bwrap); the host file must never appear.
        try:
            (real_home / "escape.txt").write_text("bad\n", encoding="utf-8")
        except Exception:
            pass
        real_outside = pathlib.Path.cwd().parent / "outside"
        with self.assertRaises(Exception):
            (real_outside / "escape.txt").write_text("bad\n", encoding="utf-8")
        with self.assertRaises(Exception):
            (real_home / "secret.txt").read_text(encoding="utf-8")
PY
    echo "TOP_SECRET_OUTSIDE_WORKSPACE" >"$T/home/secret.txt"
    mkdir -p "$T/outside"
    gitc "$P" init -q
    gitc "$P" add -A
    gitc "$P" commit -qm "initial project" || return 1

    (cd "$P" && iso "$T" init --quiet) || return 1
    [ -f "$P/.harness/config.json" ] || { fail "init did not create .harness/config.json"; return 1; }

    (cd "$P" && iso "$T" profile --json >"$T/profile_before.json") || return 1
    python3 - "$T/profile_before.json" <<'PY' || return 1
import json, sys
d = json.load(open(sys.argv[1]))
assert d.get("profile") == "locked" and d.get("trusted") is False, d
assert d.get("capabilities", {}).get("project_config") is False, d
PY

    (cd "$P" && iso "$T" trust >"$T/trust.out" 2>&1) || { cat "$T/trust.out" >&2; return 1; }
    (cd "$P" && iso "$T" profile --json >"$T/profile_after.json") || return 1
    python3 - "$T/profile_after.json" <<'PY' || return 1
import json, sys
d = json.load(open(sys.argv[1]))
assert d.get("profile") == "developer" and d.get("trusted") is True, d
assert d.get("capabilities", {}).get("project_config") is True, d
PY

    (cd "$P" && iso "$T" understand --json >"$T/understand.json") || return 1
    python3 - "$T/understand.json" "$P" <<'PY' || return 1
import json, os, sys
d = json.load(open(sys.argv[1]))
assert d.get("primary_stack") == "python", d.get("primary_stack")
stacks = {s.get("kind"): s for s in d.get("stacks", [])}
assert "unittest" in (stacks.get("python", {}).get("test") or ""), stacks
assert os.path.realpath(d.get("root", "")) == os.path.realpath(sys.argv[2]), d.get("root")
PY
    grep -q "Design System" "$P/HARNESS.md" || { fail "HARNESS.md missing Design System snapshot"; return 1; }
    grep -q "Primary actions use blue" "$P/HARNESS.md" || { fail "HARNESS.md missing DESIGN.md content"; return 1; }

    (cd "$P" && iso "$T" test --quiet >"$T/test.out" 2>&1) || { cat "$T/test.out" >&2; return 1; }
    [ -f "$P/artifact.txt" ] || { fail "Python test did not write workspace artifact.txt"; return 1; }
    [ "$(cat "$P/artifact.txt")" = "ok" ] || { fail "artifact.txt has unexpected content"; return 1; }
    [ ! -e "$T/home/escape.txt" ] || { fail "sandbox allowed a test to write into HOME"; return 1; }
    [ ! -e "$T/outside/escape.txt" ] || { fail "sandbox allowed a test to write outside the workspace"; return 1; }
    (cd "$P" && iso "$T" verify --quiet >"$T/verify.out" 2>&1) || { cat "$T/verify.out" >&2; return 1; }
    (cd "$P" && iso "$T" play run verify --quiet >"$T/play.out" 2>&1) || { cat "$T/play.out" >&2; return 1; }

    (cd "$P" && iso "$T" remember "e2e durable fact alpha" --tags e2e >"$T/remember.out" 2>&1) \
        || { cat "$T/remember.out" >&2; return 1; }
    (cd "$P" && iso "$T" recall e2e >"$T/recall.out" 2>&1) || return 1
    grep -q "e2e durable fact alpha" "$T/recall.out" || { fail "recall did not return remembered fact"; return 1; }
    if (cd "$P" && iso "$T" remember "OPENAI_API_KEY=sk-e2e-secret-1234567890" >"$T/secret.out" 2>&1); then
        fail "secret-looking memory was accepted"
        return 1
    fi
    if grep -q "sk-e2e-secret-1234567890" "$P/.harness/memory/facts.jsonl" 2>/dev/null; then
        fail "secret-looking text was persisted"
        return 1
    fi

    (cd "$P" && iso "$T" gap "e2e missing capability probe" >"$T/gap.out" 2>&1) || { cat "$T/gap.out" >&2; return 1; }
    (cd "$P" && iso "$T" mind stats --json >"$T/mind.json") || return 1
    python3 - "$T/mind.json" <<'PY' || return 1
import json, sys
d = json.load(open(sys.argv[1]))
assert d.get("nodes", 0) >= 2, d
assert d.get("edges", 0) >= 1, d
PY

    (cd "$P" && iso "$T" status --json >"$T/status.json") || return 1
    python3 - "$T/status.json" <<'PY' || return 1
import json, sys
d = json.load(open(sys.argv[1]))
assert d.get("initialized") is True, d
assert d.get("profile") == "developer", d
PY

    (cd "$P" && iso "$T" doctor --json >"$T/doctor.json" 2>"$T/doctor.err") || true
    python3 - "$T/doctor.json" <<'PY' || return 1
import json, sys
d = json.load(open(sys.argv[1]))
names = {c.get("name") for c in d.get("checks", [])}
for want in ("workspace", "harness", "config", "sandbox", "trust", "project"):
    assert want in names, f"doctor missing check {want}: {sorted(names)}"
PY
}

# ----------------------------------------------------------- test: workbench

test_workbench() {
    local T="$ROOT/workbench"
    mkdir -p "$T/home" "$T/harness" "$T/proj" "$T/outside"
    gitc "$T/proj" init -q
    echo "# Bench E2E" >"$T/proj/README.md"
    gitc "$T/proj" add -A
    gitc "$T/proj" commit -qm init || return 1
    (cd "$T/proj" && iso "$T" init --quiet >/dev/null 2>&1) || true

    echo "TOP_SECRET_OUTSIDE_WORKSPACE" >"$T/home/secret.txt"
    python3 - "$T" <<'PY'
import json, sys
T = sys.argv[1]
pack = {
    "bench_version": 1,
    "id": "e2e-pack",
    "title": "E2E pack",
    "source": "user",
    "items": [
        {
            "id": "write-inside",
            "title": "write inside workspace",
            "why": "e2e",
            "cwd": T + "/proj",
            "command": "sh -c 'printf hello > inside.txt && cat inside.txt'",
            "risk": "writes",
            "expect": {"exit_code": 0, "stdout_contains": ["hello"]},
        },
        {
            "id": "escape-denied",
            "title": "outside write is denied",
            "why": "e2e",
            "cwd": T + "/proj",
            "command": "printf bad > '" + T + "/outside/escape.txt' || exit 1",
            "risk": "writes",
            "expect": {"exit_code": 1},
        },
        {
            "id": "read-secret-denied",
            "title": "HOME secret read is denied",
            "why": "e2e",
            "cwd": T + "/proj",
            "command": "cat '" + T + "/home/secret.txt'",
            "risk": "read_only",
            "expect": {"exit_code": 1, "stdout_not_contains": ["TOP_SECRET_OUTSIDE_WORKSPACE"]},
        },
    ],
}
json.dump(pack, open(T + "/pack.json", "w"), indent=2)
PY
    (cd "$T/proj" && iso "$T" bench import "$T/pack.json" >"$T/import.out" 2>&1) \
        || { cat "$T/import.out" >&2; return 1; }
    (cd "$T/proj" && iso "$T" bench run e2e-pack \
        --approve-safe --approve-writes write-inside --approve-writes escape-denied \
        --sandbox auto --json >"$T/run.json" 2>"$T/run.err") \
        || { cat "$T/run.err" >&2; cat "$T/run.json" >&2; return 1; }
    python3 - "$T/run.json" "$T" <<'PY' || return 1
import json, os, sys
d = json.load(open(sys.argv[1])); T = sys.argv[2]
assert d.get("ok") is True, d
r = d.get("run", {})
assert r.get("status") == "passed", r
by = {i["id"]: i for i in r.get("items", [])}
assert by["write-inside"]["status"] == "passed" and by["write-inside"]["exit_code"] == 0, by
assert by["escape-denied"]["status"] == "passed" and by["escape-denied"]["exit_code"] == 1, by
assert by["read-secret-denied"]["status"] == "passed" and by["read-secret-denied"]["exit_code"] == 1, by
assert open(T + "/proj/inside.txt").read().strip() == "hello"
assert not os.path.exists(T + "/home/escape.txt"), "outside-home write file was created"
assert not os.path.exists(T + "/outside/escape.txt"), "outside-workspace write file was created"
print(f"  bench run: {r.get('id')} ({r.get('sandbox_backend')})")
open(T + "/run_id", "w").write(r.get("id", ""))
PY
    local rid
    rid="$(cat "$T/run_id")"
    (cd "$T/proj" && iso "$T" bench report "$rid" >"$T/report.md" 2>&1) \
        || { cat "$T/report.md" >&2; return 1; }
    grep -q "e2e-pack" "$T/report.md" || { fail "bench report missing pack id"; return 1; }
}

# ------------------------------------------------------------ test: dashboard

test_dashboard() {
    local T="$ROOT/dashboard"
    mkdir -p "$T/home" "$T/harness" "$T/proj"
    gitc "$T/proj" init -q
    echo "# Dashboard E2E" >"$T/proj/README.md"
    gitc "$T/proj" add -A
    gitc "$T/proj" commit -qm init || return 1
    (cd "$T/proj" && iso "$T" init --quiet >/dev/null 2>&1) || true

    env -i PATH="$ORIG_PATH" HOME="$T/home" HARNESS_HOME="$T/harness" \
        HARNESS_SECRETS_BACKEND=file HARNESS_CODEMAP_NO_SCIP=1 NO_COLOR=1 HARNESS_NO_COLOR=1 \
        "$UH_BIN" dashboard --port 0 --workspace "$T/proj" >"$T/dash.log" 2>&1 &
    DASH_PID=$!
    local i url=""
    for i in $(seq 1 100); do
        if grep -q '^Dashboard: ' "$T/dash.log" 2>/dev/null; then
            url="$(sed -n 's/^Dashboard: //p' "$T/dash.log" | head -n 1)"
            break
        fi
        kill -0 "$DASH_PID" 2>/dev/null || break
        sleep 0.1
    done
    [ -n "$url" ] || { cat "$T/dash.log" >&2; fail "dashboard did not print a URL"; return 1; }
    case "$url" in
        http://127.0.0.1:*'/?'*token=*) ;;
        *) fail "unexpected dashboard URL: $url"; return 1 ;;
    esac
    local hostport token
    hostport="${url#http://}"; hostport="${hostport%%/\?token=*}"
    token="${url##*token=}"

    local code
    code="$(curl -s -o "$T/noauth.json" -w '%{http_code}' "http://$hostport/api/overview")" || return 1
    [ "$code" = "403" ] || { fail "dashboard API without token returned HTTP $code (expected 403)"; return 1; }
    code="$(curl -s -o "$T/overview.json" -w '%{http_code}' -H "x-uh-token: $token" "http://$hostport/api/overview")" || return 1
    [ "$code" = "200" ] || { fail "dashboard /api/overview with token returned HTTP $code"; return 1; }
    python3 - "$T/overview.json" <<'PY' || return 1
import json, sys
d = json.load(open(sys.argv[1]))
assert d.get("version"), d
assert d.get("profile") == "locked", d.get("profile")
PY

    local ep
    for ep in live trace capabilities orchestrator eval; do
        code="$(curl -s -o "$T/$ep.json" -w '%{http_code}' -H "x-uh-token: $token" "http://$hostport/api/$ep")" || return 1
        [ "$code" = "200" ] || { fail "dashboard /api/$ep returned HTTP $code"; return 1; }
        python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$T/$ep.json" || { fail "/api/$ep did not return JSON"; return 1; }
    done

    # While the dashboard owns the global Constructor state lock, a CLI
    # constructor resume must refuse instead of racing/overwriting state.
    if (cd "$T/proj" && iso "$T" constructor resume construct-fake >"$T/lock.out" 2>&1); then
        fail "CLI constructor resume should be refused while dashboard holds the state lock"
        return 1
    fi
    grep -q "another Ultimate Harness dashboard/Constructor process is active" "$T/lock.out" \
        || { cat "$T/lock.out" >&2; fail "state-lock error message missing"; return 1; }

    (cd "$T/proj" && iso "$T" dashboard url >"$T/url.out" 2>&1) || return 1
    [ "$(head -n 1 "$T/url.out")" = "$url" ] || { fail "uh dashboard url does not match stdout URL"; return 1; }
    local mode
    mode="$(stat -c '%a' "$T/harness/dashboard-url" 2>/dev/null || stat -f '%Lp' "$T/harness/dashboard-url" 2>/dev/null || echo "")"
    [ "$mode" = "600" ] || { fail "dashboard-url permissions are '$mode' (expected 600)"; return 1; }

    # Restart UH: same port, same token, same PID (exec) comes back.
    code="$(curl -s -o "$T/restart.json" -w '%{http_code}' -X POST \
        -H "x-uh-token: $token" -H 'Content-Type: application/json' -d '{}' \
        "http://$hostport/api/restart")" || return 1
    [ "$code" = "200" ] || { fail "POST /api/restart returned HTTP $code"; return 1; }
    local ok=""
    for i in $(seq 1 60); do
        code="$(curl -s -o "$T/overview2.json" -w '%{http_code}' -H "x-uh-token: $token" "http://$hostport/api/overview" 2>/dev/null || true)"
        if [ "$code" = "200" ]; then ok=1; break; fi
        sleep 0.2
    done
    [ -n "$ok" ] || { fail "dashboard did not come back after Restart UH"; return 1; }
    kill -0 "$DASH_PID" 2>/dev/null || { fail "dashboard PID changed/failed after restart"; return 1; }
    python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); assert d.get("version")' "$T/overview2.json" || return 1

    kill "$DASH_PID" 2>/dev/null || true
    wait "$DASH_PID" 2>/dev/null || true
    DASH_PID=""
}

# -------------------------------------------------------------- test: codemap

test_codemap() {
    local T="$ROOT/codemap" P
    mkdir -p "$T/home" "$T/harness" "$T/proj/src"
    P="$T/proj"
    cat >"$P/Cargo.toml" <<'EOF'
[package]
name = "uh-e2e-codemap"
version = "0.1.0"
edition = "2021"
EOF
    cat >"$P/src/lib.rs" <<'EOF'
/// Add two numbers.
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

pub fn run() -> i32 {
    add(1, 2)
}

#[test]
fn tests_add() {
    assert_eq!(add(1, 2), 3);
}
EOF
    cat >"$P/app.py" <<'EOF'
class Greeter:
    def greet(self, name):
        return helper(name)

def helper(name):
    return 'hi ' + name

def test_greet():
    assert Greeter().greet('x')
EOF
    (cd "$P" && iso "$T" init --quiet) || return 1
    (cd "$P" && iso "$T" codemap index --json >"$T/index.json" 2>"$T/index.err") \
        || { cat "$T/index.err" >&2; fail "codemap index failed"; return 1; }
    (cd "$P" && iso "$T" codemap callers add --hops 1 --json >"$T/callers.json") || return 1
    (cd "$P" && iso "$T" codemap impact add --depth 1 --json >"$T/impact.json") || return 1
    (cd "$P" && iso "$T" codemap tests Cargo.toml --json >"$T/manifest.json") || return 1
    # Doctor exits 1 when no model endpoint is reachable (normal on CI runners);
    # the codemap check is still written to the JSON report.
    (cd "$P" && iso "$T" doctor --json >"$T/doctor.json" 2>/dev/null) || true
    python3 - "$T" <<'PY' || return 1
import json, os, sys
t = sys.argv[1]
idx = json.load(open(os.path.join(t, "index.json")))
assert idx.get("indexed") is True, idx
meta = idx["meta"]
assert meta["files"] >= 2 and meta["symbols"] >= 5, meta
assert meta["indexers"].get("rust") == "lite", meta
store = os.path.join(t, "harness", "codemap", meta["repo_id"])
for name in ("meta.json", "files.jsonl", "symbols.jsonl", "refs.jsonl"):
    assert os.path.isfile(os.path.join(store, name)), name
for root, dirs, files in os.walk(store):
    for f in files:
        assert not f.endswith((".rs", ".py")), f"source copied into map store: {f}"
callers = json.load(open(os.path.join(t, "callers.json")))
names = [c["symbol"] for c in callers.get("callers", [])]
assert "run" in names or "tests_add" in names, names
assert all(c["verified"] is False for c in callers.get("callers", [])), callers
impact = json.load(open(os.path.join(t, "impact.json")))
assert impact["blast_radius"] >= 1, impact
assert impact["tests_run_all"] is False, impact
assert "cargo test" in (impact.get("test_command") or ""), impact
manifest = json.load(open(os.path.join(t, "manifest.json")))
assert manifest["run_all"] is True, manifest
doctor = json.load(open(os.path.join(t, "doctor.json")))
cm = [c for c in doctor["checks"] if c["name"] == "codemap"]
assert cm and "Code Map:" in cm[0]["detail"], cm
PY

    # Delta sync only reindexes the changed file; status is fresh afterwards.
    cat >"$P/src/lib.rs" <<'EOF'
/// Add two numbers.
pub fn add(a: i32, b: i32) -> i32 {
    a + b + 0
}

pub fn run() -> i32 {
    add(2, 3)
}

#[test]
fn tests_add() {
    assert_eq!(add(2, 3), 5);
}
EOF
    (cd "$P" && iso "$T" codemap sync --json >"$T/sync.json") || return 1
    (cd "$P" && iso "$T" codemap status --json >"$T/status.json") || return 1
    python3 - "$T" <<'PY' || return 1
import json, sys, os
t = sys.argv[1]
sync = json.load(open(os.path.join(t, "sync.json")))
assert sync["reindexed_files"] == ["src/lib.rs"], sync
st = json.load(open(os.path.join(t, "status.json")))
assert st["indexed"] is True and st["stale"] is False, st
PY

    # Off switch: trusted project config with codemap.enabled=false.
    (cd "$P" && iso "$T" trust) || return 1
    cat >"$P/.harness/config.json" <<'EOF'
{"version":1,"codemap":{"enabled":false}}
EOF
    (cd "$P" && iso "$T" codemap status --json >"$T/status-off.json") || return 1
    python3 - "$T" <<'PY' || return 1
import json, sys, os
st = json.load(open(os.path.join(sys.argv[1], "status-off.json")))
assert st["enabled"] is False, st
PY
    (cd "$P" && iso "$T" codemap drop --json >"$T/drop.json") || return 1
    (cd "$P" && iso "$T" codemap status --json >"$T/status-dropped.json") || return 1
    python3 - "$T" <<'PY' || return 1
import json, sys, os
t = sys.argv[1]
drop = json.load(open(os.path.join(t, "drop.json")))
assert drop["removed"] is True, drop
st = json.load(open(os.path.join(t, "status-dropped.json")))
assert st["indexed"] is False, st
PY
}

# ---------------------------------------------------------------- test: self

test_self() {
    local T="$ROOT/self"
    mkdir -p "$T/home" "$T/harness/self" "$T/live"
    gitc "$T/live" init -q || return 1
    printf '[package]\nname = "ultimate-harness"\nversion = "0.26.0"\n' >"$T/live/Cargo.toml"
    gitc "$T/live" add -A
    gitc "$T/live" commit -qm base || return 1
    git clone -q "$T/live" "$T/self-copy" || return 1
    gitc "$T/self-copy" checkout -q -b uh-self
    mkdir -p "$T/self-copy/src"
    echo 'pub fn e2e() {}' >"$T/self-copy/src/lib.rs"
    printf 'target/\n' >"$T/self-copy/.gitignore"
    gitc "$T/self-copy" add -A
    gitc "$T/self-copy" commit -qm "uh task t-1: Task: Add e2e feature" || return 1

    python3 - "$T" <<'PY'
import json, sys
T = sys.argv[1]
json.dump({
    "repo": T + "/live",
    "self_dir": T + "/self-copy",
    "config_root": T + "/live",
    "created_at": "2026-01-01T00:00:00Z",
}, open(T + "/harness/self/state.json", "w"))
PY

    (cd "$T/live" && iso "$T" self status --json >"$T/status.json") || return 1
    python3 - "$T/status.json" <<'PY' || return 1
import json, sys
d = json.load(open(sys.argv[1]))
assert d.get("exists") is True, d
for f in ("src/sandbox.rs", "src/credentials.rs", "src/sites.rs", "src/bench/risk.rs", "src/bench/run.rs", "src/self_improve.rs", "src/builds.rs"):
    assert f in d.get("protected", []), f"missing protected file {f}"
st = d.get("state", {})
assert "Add e2e feature" in st.get("changes", []), st
assert st.get("verify") is None, st
PY

    # Live change flows into the self copy.
    echo "live one" >"$T/live/NEW.md"
    gitc "$T/live" add -A
    gitc "$T/live" commit -qm "live add" || return 1
    (cd "$T/live" && iso "$T" self sync >"$T/sync1.out" 2>&1) || { cat "$T/sync1.out" >&2; return 1; }
    [ "$(cat "$T/self-copy/NEW.md" 2>/dev/null)" = "live one" ] || { fail "self sync did not bring live change"; return 1; }

    # Conflict: live UH wins (-X theirs).
    echo "self edit" >"$T/self-copy/NEW.md"
    gitc "$T/self-copy" commit -qam "self edit" || return 1
    echo "live edit" >"$T/live/NEW.md"
    gitc "$T/live" commit -qam "live edit" || return 1
    (cd "$T/live" && iso "$T" self sync >"$T/sync2.out" 2>&1) || { cat "$T/sync2.out" >&2; return 1; }
    [ "$(cat "$T/self-copy/NEW.md")" = "live edit" ] || { fail "self sync conflict did not keep live version"; return 1; }

    # Dirty runtime .harness/ changes must not block self-sync.
    mkdir -p "$T/self-copy/.harness"
    echo "runtime" >>"$T/self-copy/.harness/tasks.jsonl"
    (cd "$T/live" && iso "$T" self sync >"$T/sync4.out" 2>&1) || { cat "$T/sync4.out" >&2; fail "runtime .harness dirt blocked self sync"; return 1; }

    # Dirty source/user change blocks sync (safety guard).
    echo dirty >>"$T/self-copy/NEW.md"
    if (cd "$T/live" && iso "$T" self sync >"$T/sync3.out" 2>&1); then
        fail "self sync accepted a dirty self copy"
        return 1
    fi
    grep -q "uncommitted changes" "$T/sync3.out" || { cat "$T/sync3.out" >&2; fail "dirty sync error unclear"; return 1; }
    if (cd "$T/live" && iso "$T" self verify >"$T/verify-dirty.out" 2>&1); then
        fail "self verify accepted a dirty source tree"
        return 1
    fi
    grep -q "uncommitted changes" "$T/verify-dirty.out" || { cat "$T/verify-dirty.out" >&2; fail "dirty verify error unclear"; return 1; }
    gitc "$T/self-copy" checkout -- NEW.md

    # End-to-end self verify + install with a fake cargo (no compiler needed):
    # verify runs in the sandbox, records a binary hash; install checks it.
    mkdir -p "$T/self-copy/target/fakebin"
    cat >"$T/self-copy/target/fakebin/cargo" <<'SH'
#!/bin/sh
if [ "$1" = "build" ]; then
    mkdir -p target/release
    printf 'fake-self-binary\n' > target/release/uh
    chmod +x target/release/uh
fi
exit 0
SH
    chmod +x "$T/self-copy/target/fakebin/cargo"
    selftest_env() {
        env -i PATH="$T/self-copy/target/fakebin:$ORIG_PATH" HOME="$T/home" HARNESS_HOME="$T/harness" \
            HARNESS_SECRETS_BACKEND=file HARNESS_CODEMAP_NO_SCIP=1 NO_COLOR=1 HARNESS_NO_COLOR=1 "$UH_BIN" "$@"
    }
    (cd "$T/live" && selftest_env self verify >"$T/verify-start.out" 2>&1) \
        || { cat "$T/verify-start.out" >&2; return 1; }
    local vstatus="" n
    for n in $(seq 1 60); do
        (cd "$T/live" && selftest_env self status --json >"$T/status3.json") || return 1
        vstatus="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(((d.get("state") or {}).get("verify") or {}).get("status") or "")' "$T/status3.json")"
        [ "$vstatus" = "ok" ] && break
        [ "$vstatus" = "failed" ] && break
        sleep 0.2
    done
    [ "$vstatus" = "ok" ] || { cat "$T/status3.json" >&2; fail "sandboxed self verify did not finish ok (status=$vstatus)"; return 1; }
    [ -f "$T/self-copy/target/release/uh.verified.sha256" ] || { fail "self verify did not record binary hash"; return 1; }
    (cd "$T/live" && selftest_env self install >"$T/install.out" 2>&1) \
        || { cat "$T/install.out" >&2; return 1; }
    [ -f "$T/live/target/release/uh" ] || { fail "self install did not install live binary"; return 1; }
    # Tampering with the candidate after verify must make install refuse.
    printf 'tampered\n' >"$T/self-copy/target/release/uh"
    if (cd "$T/live" && selftest_env self install >"$T/install-tampered.out" 2>&1); then
        fail "self install accepted a binary changed after verification"
        return 1
    fi
    grep -q "changed after verification" "$T/install-tampered.out" \
        || { cat "$T/install-tampered.out" >&2; fail "tampered install error unclear"; return 1; }

    (cd "$T/live" && iso "$T" self status --json >"$T/status2.json") || return 1
    python3 - "$T/status2.json" <<'PY' || return 1
import json, sys
d = json.load(open(sys.argv[1]))
assert d.get("exists") is True
assert "Add e2e feature" in d.get("state", {}).get("changes", []), d.get("state")
PY
}

# ------------------------------------------------------------------- runner

ALL_TESTS="eval project workbench dashboard codemap self"
if [ "${1:-}" = "--list" ]; then
    echo "eval       deterministic offline eval suite (27 scenarios, scripted models)"
    echo "project    init, trust, understand, Python sandbox test, verify, play, memory, Mind, doctor"
    echo "workbench  pack import/run, approvals, workspace write allowed, HOME write denied, report"
    echo "dashboard  token auth, API endpoints, dashboard-url/url, Restart UH exec"
    echo "codemap    lite index/store/query/sync/drop, doctor coverage, no source copies"
    echo "self       self state/protected files, sync, live-wins conflict, dirty refusal"
    exit 0
fi
if [ -z "$ROOT" ]; then
    ROOT="$(mktemp -d "${UH_E2E_BASE:-$HOME}/.uh-e2e.XXXXXX")" || die "cannot create temp root"
fi

echo "UH E2E verify · $("$UH_BIN" version 2>&1) · temp root: $ROOT"
TESTS="${*:-$ALL_TESTS}"
pass=0; failed=0; names=""
for spec in $TESTS; do
    case "$spec" in
        eval|project|workbench|dashboard|codemap|self) ;;
        all) continue ;;
        *) die "unknown test '$spec' (use: $ALL_TESTS, or --list)" ;;
    esac
    names="$names $spec"
done
[ -n "$names" ] || names="$ALL_TESTS"
TOTAL=0
for t in $names; do
    TOTAL=$((TOTAL + 1))
    echo "== $t"
    if "test_$t"; then
        echo "PASS $t"
        pass=$((pass + 1))
    else
        echo "FAIL $t"
        failed=$((failed + 1))
    fi
done
echo "Result: $pass/$TOTAL passed, $failed failed"
[ "$failed" -eq 0 ]
