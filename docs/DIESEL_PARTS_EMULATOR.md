# Diesel.parts emulator — end-to-end loop test app (v0.30.0)

`examples/diesel_parts_emulator.rs` is a Rust test app that runs the real `uh company` loop
against a simulated outside world for a startup diesel-parts store, `diesel.parts`.

```bash
cargo run --release --example diesel_parts_emulator
cargo test --test diesel_parts_emulator   # regression test calling the same simulation
```

It needs no network, API keys, or real LLM: the example starts a scripted
OpenAI-compatible model server on `127.0.0.1` and lets the real `uh_local` harness consume it
through the real executor, tools, routines, readings, experiments, goals and review tasks.

## Simulated company

- Company `Diesel Parts Co` (task key `DIESEL`) in a temporary state directory
  (`DIESEL_EMULATOR_HOME` overrides the location; the path is printed).
- Agents:
  - **Maya** (CEO): daily growth standup — reads north star/progress, sets the profit goal,
    creates fix tasks for Devon, starts the headline experiment, decides the goal when profitable.
  - **Devon** (engineer): turns `diesel.parts` from a redirect into a storefront by writing the
    `diesel-site-spec` document (basic catalog first, then checkout/trust/SEO/free shipping).
  - **Ada** (analyst): daily pulse — records `engaged-sessions`, `orders`, `revenue-usd` and
    `net-profit-usd` readings from the simulated world, including the active experiment's
    `choiceValue` on orders.
- North star: **Make diesel.parts a profitable direct store for diesel parts** with measures
  `net-profit-usd` and `orders`.
- Routines: `Daily pulse` (Ada) and `Daily growth standup` (Maya), due once per simulated day.
- Goal: reach **$150/day net profit**, set by Maya on day 1.

## Simulated outside world

The world starts as the real problem: `diesel.parts` redirects every visitor to another site
(`redirect_enabled=true`, no storefront, no products, no checkout) → zero engaged sessions, zero
orders, daily net profit `-$200` overhead.

The emulator computes each simulated day's metrics from the site spec document the agents publish,
writes an `external-feedback` company document with the signal/quote, resets daily routines to due,
updates experiment review dates, and calls the real scheduler tick.

Deterministic economics (see `compute_metrics` in the example):

- Visitors = `420 + min(seo_pages, 8) * 30`
- Conversion = `0.8% * catalog * checkout * trust(1.15) * contact(1.03) * seo *
  shipping(1.06 if free shipping ≤ $200) * headline(1.25 for the winning headline)`
- Orders = `round(visitors * conversion)`; avg price $119, avg cost $68, shipping $6/order,
  overhead $200/day.
- Experiment variant alternates A/B on the four days before review: A yields 7 orders / $115 net,
  B yields 9 orders / $205 net; the review task keeps the better median value.

## The loop demonstrated (10 simulated days)

| Day | What happens | Net profit |
|---:|---|---:|
| 1 | Site redirects; Ada records `-200`, 0 engaged; Maya sets goal and creates "Fix diesel.parts redirect" for Devon | -$200 |
| 2 | Devon writes basic storefront spec (redirect off, catalog, no checkout) | -$200 |
| 3 | Basic storefront sees 420 engaged visitors but 0 orders (no checkout); Maya creates "Complete diesel.parts storefront" | -$200 |
| 4 | Devon publishes full storefront (checkout, trust, 6 SEO pages, free shipping) | -$200 |
| 5 | Full storefront live: 600 visitors, 7 orders, $833 revenue; Maya starts headline A/B experiment | $115 |
| 6–9 | Ada records daily orders with `choiceValue` alternating A/B; on day 9 the scheduler's experiment review job creates "Decide the test"; Maya (reviewer) reads medians A=7, B=9 and keeps B; a `review_resolved` wake follows | $115/$205 |
| 10 | Winning headline applied: 9 orders, $1,071 revenue, **$205 net**; Maya closes the goal as `met`; loop succeeds | **$205** |

The run exits non-zero if profitability is not reached within 30 simulated days.

## What this exercises

- Real `tick_once` scheduler with routine materialization, assigned wakes, task creation,
  stale/overlap handling and experiment review-day task creation.
- Real `uh_local` `AgentSession` loop, prompt builder, 55-tool catalog (only the tools the scripted
  team calls), candidate tool schema/JSON handling, audit, run events/costs.
- Company docs/revisions (`diesel-site-spec`, `external-feedback`), readings, experiments and
  medians, goal set/decide, activity/outcomes, and state persistence under the lock.

The emulator is deterministic and fast (seconds); `tests/diesel_parts_emulator.rs` runs the same
simulation in `cargo test` and asserts the day-10 success, goal met, headline kept, task/reading
counts. Implemented in `examples/support/diesel_parts_emulator.rs`. It is an example/test app, so the "team brain"
is a scripted model server rather than a real LLM; the world model and scripted policy live in the
single Rust file and can be edited to test other site fixes, prices, experiments or stronger
requirements (e.g., multi-day profitability, more products, ads, support tickets).
