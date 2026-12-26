# UH quick tests — three copy-paste checks

Run these in a fresh temp directory each. They need no API key or network; they use the installed
`uh` (v0.28.1+). Expected key lines are shown for each check.

## 1. Corrections log + Monday audit

```bash
cd "$(mktemp -d)" && uh init --quiet
uh correct "Wrong date format" --fix "Use ISO dates"
uh correct "wrong date format!" --fix "Format every date with ISO 8601"
uh corrections --json | python3 -c 'import sys,json; d=json.load(sys.stdin); print("repeated=", d["repeated"], "count=", d["count"])'
uh audit --json | python3 -c 'import sys,json; d=json.load(sys.stdin); print("broke_has_repeat=", any("Correction repeated" in x for x in d["broke"])); print("ask=", len(d["ask"]))'
```

Expected:
- The second `uh correct` prints `Correction repeated (2×)` and the `fix the source` escalation.
- `repeated= 1 count= 1`
- `broke_has_repeat= True`
- `ask= 1` (at least one decision for repeated correction)

## 2. Structured skill authoring (+ built-in `redteam`)

```bash
cd "$(mktemp -d)" && uh init --quiet
uh skill add weekly-report \
  --description "Friday weekly metrics report" \
  --when "Friday 16:00" \
  --step "Pull numbers from the sheet" \
  --step "Show draft, then send" \
  --never "Never guess a missing number" \
  --proof "Link to sheet + sent message"
uh skill show weekly-report
uh skill list | grep -E "redteam|weekly-report"
```

Expected:
- `Saved skill weekly-report` (file under `.harness/skills/weekly-report.md`)
- `uh skill show` prints `When: Friday 16:00`, `Never: Never guess a missing number`,
  `Proof: Link to sheet + sent message`, and `## Steps` with both numbered steps.
- `uh skill list` includes `redteam [builtin]` and `weekly-report [project]`.

## 3. Trust ladder + audit Ask

```bash
cd "$(mktemp -d)" && uh init --quiet
for i in 1 2 3; do uh play run understand --quiet; done
uh ladder
uh audit --json | python3 -c 'import sys,json; d=json.load(sys.stdin); print("plays_ready=", d["stats"]["plays_ready"]); print([a for a in d["ask"] if a.startswith("Play")])'
```

Expected:
- `uh ladder` shows `understand: runs 3 · clean streak 3/3 ... · ready (watch → correct → save → let go)`.
- `plays_ready= 1`
- The Ask list contains `Play \`understand\` has 3 clean runs in a row — schedule/let go or keep watching?`
