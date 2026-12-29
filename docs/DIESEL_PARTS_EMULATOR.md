# Diesel.parts emulator — end-to-end loop test app

`examples/diesel_parts_emulator.rs` is a Rust test app that runs the real `uh company` loop
against a simulated outside world for a startup diesel-parts store, `diesel.parts`.

```bash
cargo run --release --example diesel_parts_emulator
cargo test --test diesel_parts_emulator   # regression test calling the same simulation
```

It needs no network, API keys, or real LLM: the example starts a scripted OpenAI-compatible model
server on `127.0.0.1` and lets the real `uh_local` harness consume it through the real executor,
tools, routines, readings, experiments, goals, reviews and scheduler ticks.

## Simulated company

- Company `Diesel Parts Co` (task key `DIESEL`) in a temporary state directory
  (`DIESEL_EMULATOR_HOME` overrides the location; the path is printed).
- Agents:
  - **Maya** (CEO): daily growth standup — reads the `external-feedback` company document via
    `list_documents` / `get_document`, reads north star/progress, sets the sustainable profit goal,
    creates fix tasks for Devon, reviews storefront changes, starts and decides the headline
    experiment, and closes the goal only when profitability is sustained.
  - **Devon** (engineer): fixes incidents by reading the `diesel-site-spec` document, writing
    updated specs, requesting review for storefront changes, addressing review feedback and
    deploying checkout hotfixes.
  - **Ada** (analyst): daily pulse — reads the feedback document, authors the
    `outside-world-reporting` skill on the first day, records `engaged-sessions`, `orders`,
    `revenue-usd`, `net-profit-usd` and `cumulative-net-usd` readings (including the active
    experiment `choiceValue`), then closes the routine task.
- North star: **Make diesel.parts a profitable direct store for diesel parts** with measures
  `net-profit-usd`, `orders` and `cumulative-net-usd`.
- Routines: `Daily pulse` (Ada) and `Daily growth standup` (Maya), due once per simulated day.
- Goal: **Reach sustainable daily net profit** ($150/day), met only with:
  - daily net profit ≥ $150,
  - at least **3 consecutive profitable days** (`profitable_streak ≥ 3`),
  - cumulative net profit ≥ $0 (startup losses recovered), and
  - no running experiment.

## Simulated outside world

The world starts as the real problem: `diesel.parts` redirects every visitor to another site
(`redirect_enabled=true`, no storefront, no products, no checkout) → zero engaged sessions, zero
orders, daily net profit `-$200` overhead.

The emulator computes each simulated day's metrics from the site spec document the agents publish,
writes an `external-feedback` company document with structured fields and a signal, resets daily
routines to due, updates experiment review dates, and calls the real scheduler tick. The scripted
model server no longer receives the world state directly: it only sees the company state and the
tool responses it actually requested, and parses the persisted feedback/site-spec documents.

Deterministic economics (see `compute_metrics` in the example):

- Deterministic daily demand noise ±5% seeded by simulation day (`day_noise`).
- Visitors = `(420 + min(seo_pages, 8) * 30) * noise`
- Conversion = `0.8% * catalog * checkout * trust(1.15) * contact(1.03) * seo * shipping(1.06 if
  free shipping ≤ $200) * headline(1.25 for the winning headline)`
- Orders = `round(visitors * conversion)`; avg price $119, avg cost $68, shipping $6/order,
  overhead $200/day; cumulative net profit tracks the running total.
- **Checkout draft review:** Devon's first complete-storefront spec adds checkout but misses trust
  signals, SEO pages and free shipping; Maya requests changes and Devon revises before approval.
- **Payment-provider outage:** on day 8 checkout release 1 starts returning HTTP 500 (only for
  stores already in checkout). Orders drop to 0 and daily net profit is `-$200` until Devon ships
  `checkout_release: 2` (day 9 tick; metrics recover on day 10). The outage days still produce
  experiment readings with 0 orders, so the team must rely on medians and enough samples.
- **Headline experiment:** A/B alternates for 6 days (3 samples per variant); the review job is due
  after 6 days and requires at least 3 readings per value. A median is 7 orders, B median is 9
  orders; the review task keeps B (`Diesel Parts In Stock`).

## The loop demonstrated (16 simulated days)

| Day | What happens | Orders | Net profit | Cumulative |
|---:|---|---:|---:|---:|
| 1 | Site redirects; Ada reads feedback, writes reporting skill, records measures; Maya sets the goal and creates "Fix diesel.parts redirect" for Devon | 0 | -$200 | -$200 |
| 2 | Devon publishes a basic catalog storefront (no checkout) | 0 | -$200 | -$400 |
| 3 | Storefront live without checkout; Maya creates "Complete diesel.parts storefront" | 0 | -$200 | -$600 |
| 4 | Devon publishes a checkout draft and requests review; Maya later requests changes (trust, SEO, free shipping) | 0 | -$200 | -$800 |
| 5 | Review requests changes; Ada records the draft's 4 orders; Devon's revision is queued | 4 | -$20 | -$820 |
| 6 | Devon addresses changes: full storefront (trust, 6 SEO pages, free shipping) and re-requests review | 4 | -$20 | -$840 |
| 7 | Maya approves the storefront; full site live with 7 orders; Maya starts the headline experiment | 7 | $115 | -$725 |
| 8 | Payment-provider outage: checkout returns HTTP 500; 0 orders; Maya creates checkout outage fix; experiment sample A = 0 | 0 | -$200 | -$925 |
| 9 | Outage continues; Devon ships checkout release 2; experiment sample B = 0 (outage zeros stay in the data) | 0 | -$200 | -$1,125 |
| 10 | Release 2 checkout live; experiment sample A = 7 orders | 7 | $115 | -$1,010 |
| 11 | Sample B = 9 orders; first profitable day in the new streak | 9 | $205 | -$805 |
| 12 | Sample A = 7 orders; streak resets | 7 | $115 | -$690 |
| 13 | Sample B = 9; review job creates "Decide the test": medians A=7 (n=3) vs B=9 (n=3) → keep B | 9 | $205 | -$485 |
| 14 | Winning headline applied: 9 orders; streak 2 | 9 | $205 | -$280 |
| 15 | Winning headline: streak 3; cumulative still negative | 9 | $205 | -$75 |
| 16 | Winning headline: streak 4, cumulative positive $130 ≥ $0; Maya decides the goal `met`; success | 9 | **$205** | **$130** |

The run exits non-zero if profitability is not reached within 30 simulated days.

## What this exercises

- Real `tick_once` scheduler with routine materialization, assigned wakes, task creation,
  stale/overlap handling, review-task creation and experiment review-day task creation.
- Real `uh_local` `AgentSession` loop, prompt builder, 55-tool catalog (only the tools the scripted
  team calls), candidate tool schema/JSON handling, audit, run events/costs.
- Tool-driven world feedback: `list_documents` + `get_document` for both `external-feedback` and
  `diesel-site-spec`, `write_skill` skill authoring, `request_review` +
  `request_task_changes` + review approval loop, `upsert_document` revisions, `record_reading`
  including experiment `choiceValue`, `start_experiment`/`list_experiments`/`decide_experiment`,
  `set_goal`/`decide_goal`, task creation/completion and audit.
- Company docs/revisions (`diesel-site-spec`, `external-feedback`), readings, experiments and
  medians, goal set/decide, activity/outcomes, and state persistence under the lock.
- Regression handling: draft review rejection, checkout outage detection and hotfix, noisy daily
  demand, contaminated experiment samples that still resolve by median, and sustained profitability
  + cumulative-loss recovery as goal criteria.

The emulator is deterministic and fast (seconds in release); `tests/diesel_parts_emulator.rs` runs
the same simulation in `cargo test` and asserts day ≤ 20 success, cumulative profit ≥ 0, profitable
streak ≥ 3, goal met, winning headline kept, outage days ≥ 2, review changes requested ≥ 1, skill
written ≥ 1, readings ≥ 75, all tasks done. Implemented in
`examples/support/diesel_parts_emulator.rs`. It is an example/test app, so the "team brain" is a
scripted model server rather than a real LLM; the world model and scripted policy live in the
single Rust file and can be edited to test other site fixes, prices, experiments, outages or
stronger requirements (e.g. ads, inventory, support tickets, multi-product pricing).
