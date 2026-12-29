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
    creates fix/restock/supplier/ad/policy tasks for Devon, reviews storefront changes, starts and
    decides the headline experiment, and closes the goal only when profitability is sustained.
  - **Devon** (engineer): executes operational fixes by reading the `diesel-site-spec` and
    `inventory-order` documents, writing updated specs/orders, requesting review for storefront
    changes, addressing review feedback, hotfixing checkout, enabling returns/support policies,
    placing restock purchase orders, switching suppliers and repricing, and tuning ad budget.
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

The emulator computes each simulated day's metrics from the site spec and inventory-order documents
the agents publish, writes an `external-feedback` company document with structured fields and
signals, resets daily routines to due, updates experiment review dates, and calls the real scheduler
tick. The scripted model server does not receive world state directly: it only sees the company
state and the tool responses it requested, and parses the persisted feedback/site-spec documents.

Deterministic economics (`compute_metrics`):

- **Demand noise:** deterministic ±5% daily variation seeded by simulation day (`day_noise`).
- **Organic traffic:** `(420 + min(seo_pages, 8) * 30) * noise` visitors.
- **Paid traffic with diminishing returns:** `25 * sqrt(ad_daily_budget_usd) * noise` extra
  visitors; ad spend is charged whenever the storefront is live. At $160/day ROAS is ~3.27; at
  $60/day ROAS rises to ~6.55, so the scripted team cuts the budget after feedback warns about
  diminishing returns.
- **Conversion:** `0.8% * catalog * checkout * trust(1.15) * contact(1.03) * seo * shipping(1.06 if
  free shipping ≤ $200) * headline(1.25 for the winning headline) * price_factor`, where
  `price_factor = (119 / avg_price)^1.3` (price elasticity) and `trust_signals` plus checkout/contact
  are required. Base and paid demand are computed separately so paid orders and ROAS are
  attributable.
- **Inventory / stockouts:** the store starts with **32 units**; order fulfillment is capped by
  available inventory. End-of-day inventory ≤ 12 triggers a low-stock signal; 0 inventory creates
  lost orders (`stockout_lost_orders`), extra support tickets, and a stockout signal. A restock PO
  (`inventory-order` JSON document with `poId`, `units`, `supplier`) adds 240 units after supplier
  lead time (2 days Midwest, 3 days Northstar). The team places one PO in time for delivery on day
  13 after a one-day stockout on day 12.
- **Refunds / support tickets:** refund rate is **10%** of fulfilled orders without a returns
  policy (3% with returns policy + trust signals); each refund reverses average order revenue and
  adds an $8 processing fee. Support tickets are **8%** of orders without a support center (3% with
  it), plus 2 tickets on stockout and 2 on outage; each ticket costs $6. Devon publishes returns
  policy + support center on day 8 after day 7's refund/ticket signal.
- **Supplier price shock:** on day 12 the default Midwest supplier raises parts costs to **1.35x**
  (Northstar is 1.12x). Feedback flags the margin squeeze; Devon switches to Northstar and raises
  catalog prices 10% on day 13, with price elasticity reducing orders from 9 to 8.
- **Checkout outage:** on day 8 checkout release 1 returns HTTP 500 (2-day outage day 8–9); Devon
  ships checkout release 2 on day 9 and orders return on day 10.
- **Headline experiment:** A/B alternates for 6 days (3 samples per variant); review is due after 6
  days and requires at least 3 readings per value. Outage and stockout days still produce readings
  (0 orders and 1 order respectively), so medians are contaminated but still resolve: A median 1 vs
  B median 9; the review keeps `Diesel Parts In Stock`.

## The loop demonstrated (19 simulated days)

| Day | What happens | Inv | Orders | Refunds | Tickets | Ads | Net | Cumulative |
|---:|---|---:|---:|---:|---:|---:|---:|---:|
| 1 | Redirect; Ada reads feedback, writes reporting skill, records measures; Maya sets goal + "Fix diesel.parts redirect" | 0 | 0 | $0 | 0 | $0 | -$200 | -$200 |
| 2 | Devon publishes basic catalog storefront (no checkout) | 0 | 0 | $0 | 0 | $0 | -$200 | -$400 |
| 3 | Basic storefront live; Maya creates "Complete diesel.parts storefront" | 32 | 0 | $0 | 0 | $0 | -$200 | -$600 |
| 4 | Devon publishes checkout draft and requests review | 32 | 0 | $0 | 0 | $0 | -$200 | -$800 |
| 5 | Maya requests changes (trust, SEO, free shipping); Ada records draft's 4 orders | 28 | 4 | $0 | 0 | $0 | -$20 | -$820 |
| 6 | Devon adds trust/SEO/free shipping and re-requests review | 24 | 4 | $0 | 0 | $0 | -$20 | -$840 |
| 7 | Maya approves storefront; full site 7 orders; creates support/returns task; starts headline experiment | 17 | 7 | $119 | 1 | $0 | -$18 | -$858 |
| 8 | Checkout outage day 1; Devon enables returns/support policies; Maya creates outage fix task | 17 | 0 | $0 | 2 | $0 | -$212 | -$1,070 |
| 9 | Outage day 2; Devon ships checkout release 2; experiment sample B = 0 | 17 | 0 | $0 | 2 | $0 | -$212 | -$1,282 |
| 10 | Release 2 live; sample A = 7; low stock signal; Maya creates restock task | 10 | 7 | $0 | 0 | $0 | $115 | -$1,167 |
| 11 | Sample B = 9; Devon places PO for 240 units; first profitable day | 1 | 9 | $0 | 0 | $0 | $205 | -$962 |
| 12 | Stockout: 6 orders lost, 1 fulfilled; supplier price shock (Midwest 1.35x); Maya creates supplier switch task | 0 | 1 | $0 | 2 | $0 | -$190.80 | -$1,152.80 |
| 13 | PO delivers 240 units; old supplier cost still high; Devon switches to Northstar + reprices 10%; review job keeps B (A median 1 vs B median 9) | 231 | 9 | $0 | 0 | $0 | -$9.20 | -$1,162 |
| 14 | Northstar + 10% prices live; 8 orders; Maya creates ad-budget task ($160) | 223 | 8 | $0 | 0 | $0 | $189.92 | -$972.08 |
| 15 | Devon sets daily ad budget to $160; 8 orders | 215 | 8 | $0 | 0 | $0 | $189.92 | -$782.16 |
| 16 | Ads live: 12 orders, $160 ad spend, ROAS 3.27 (< 3.5 threshold); Maya creates task to cut ad budget to $60 | 203 | 12 | $0 | 0 | $160 | $224.88 | -$557.28 |
| 17 | Devon cuts ad budget to $60 during tick; day still on $160 spend; 12 orders | 191 | 12 | $0 | 0 | $160 | $224.88 | -$332.40 |
| 18 | $60 ads: 11 orders, ROAS 6.55; streak 5 | 180 | 11 | $0 | 0 | $60 | $276.14 | -$56.26 |
| 19 | $60 ads: 11 orders; streak 6; cumulative +$219.88 ≥ $0; Maya closes goal `met`; success | 169 | 11 | $0 | 0 | $60 | **$276.14** | **$219.88** |

The run exits non-zero if the goal is not reached within 30 simulated days.

Final totals: 48/48 tasks done, 95 readings, 3 company documents (`diesel-site-spec`,
`external-feedback`, `inventory-order`), 2 checkout outage days, 1 stockout day with 6 lost orders,
1 restock PO, $119 refunds, 7 support tickets, $440 total ad spend (final $60/day), supplier
`northstar-parts` with repriced catalog, final inventory 169 units, approved headline
`Diesel Parts In Stock`.


## External APIs (optional)

The default run is fully offline and deterministic. Two optional API hooks let you make the loop
less predictable and harder:

### Challenge director API

Set `DIESEL_EMULATOR_DIRECTOR_URL` (optional bearer key in `DIESEL_EMULATOR_DIRECTOR_API_KEY`)
and the emulator POSTs a snapshot at the start of every simulated day, before that day's metrics
are computed:

```json
{
  "day": 10,
  "max_days": 30,
  "instructions": "Return JSON {\"events\":[...]}; event kinds: ...",
  "world": {"inventory_units": 10, "cumulative_net_usd": -1167, "site": {...}, "today": {...}, "history": [...]},
  "company": {"tasks_total": 24, "tasks_done": 20, "goals": [...], "experiments": [...], "feedback_revision": 10}
}
```

The endpoint returns `{"events":[...]}` (or a bare array). Each event is applied to the day/world:

| Event | Fields | Effect |
|---|---|---|
| `demand_shock` | `pct`, `days`, `note` | multiplies organic + paid traffic by `1 + pct/100` for `days` days (e.g. `-25` for competitor price war) |
| `cost_shock` | `multiplier`, `days`, `note` | multiplies parts cost for `days` days |
| `ad_efficiency` | `multiplier`, `days`, `note` | scales paid-ad traffic efficiency (e.g. `0.6` for ad platform inflation) |
| `refund_wave` | `delta`, `days`, `note` | adds to the refund rate (e.g. `0.08`) |
| `support_wave` | `tickets`, `days`, `note` | adds support tickets per day |
| `inventory_loss` | `units`, `note` | immediately removes units from inventory |
| `checkout_outage` | `days`, `note` | forces checkout outage for `days` days |

Events appear in the `external-feedback` document (`external_shocks:` plus a Signal line) so the
team sees them like any other outside-world signal. A failed/invalid director response fails the
run with the day and error; the report exposes `director_events` as the number injected. The
regression test `diesel_parts_emulator_accepts_external_director_shock` runs the loop with a local
director server injecting a day-10 competitor demand shock.

You can point the director at any service, including an LLM wrapper that reads the snapshot and
returns JSON events. The API is pull-based (one POST per simulated day), so no inbound port or
callback is required.

### External model API

By default the three agents use the local scripted model server. To let a real model drive the
company, set:

```bash
DIESEL_EMULATOR_LLM_BASE_URL=http://127.0.0.1:11434/v1  # or hosted OpenAI-compatible base URL
DIESEL_EMULATOR_LLM_MODEL=gpt-oss:20b
DIESEL_EMULATOR_LLM_PROVIDER=ollama                     # provider id understood by uh_local
DIESEL_EMULATOR_MAX_DAYS=45
cargo run --release --example diesel_parts_emulator
```

When `DIESEL_EMULATOR_LLM_BASE_URL` is set, the emulator skips its scripted model server and points
the real `uh_local` agents at that endpoint (configure provider keys with `uh keys` or standard
environment credentials). The world, tool catalog, feedback documents and director hooks stay the
same; the model's choices are no longer scripted, so runs can fail, wander or take longer — use
`DIESEL_EMULATOR_MAX_DAYS` to bound them.

### Environment variables

| Variable | Purpose |
|---|---|
| `DIESEL_EMULATOR_HOME` | Override persistent state directory |
| `DIESEL_EMULATOR_MAX_DAYS` | Simulated day cap (default 30) |
| `DIESEL_EMULATOR_DIRECTOR_URL` | Enable per-day challenge API POSTs |
| `DIESEL_EMULATOR_DIRECTOR_API_KEY` | Optional bearer token for the director API |
| `DIESEL_EMULATOR_LLM_BASE_URL` | Use an external OpenAI-compatible/Ollama API instead of the scripted model |
| `DIESEL_EMULATOR_LLM_MODEL` | Model id for the external API |
| `DIESEL_EMULATOR_LLM_PROVIDER` | UH provider id for the external API (default `ollama`) |

## What this exercises

- Real `tick_once` scheduler with routine materialization, assigned wakes, task creation,
  review-task creation and experiment review-day task creation.
- Real `uh_local` `AgentSession` loop, prompt builder, 55-tool catalog, candidate tool schemas,
  audit, run events/costs.
- Document-driven operations through real tools: `list_documents` / `get_document` for
  `external-feedback`, `diesel-site-spec`, `inventory-order`; `write_skill`,
  `request_review` / `request_task_changes` / approval; `upsert_document` revisions;
  `record_reading` with experiment `choiceValue`; `start_experiment` / `list_experiments` /
  `decide_experiment`; `set_goal` / `decide_goal`; task creation/completion.
- Operational realism: stockout detection and lead-time restocking; diminishing ad returns with
  ROAS-driven budget cut; refunds/support tickets with policy fixes; supplier price shock with
  supplier switch + catalog reprice; checkout outage hotfix; noisy demand; contaminated experiment
  medians; sustained profitability + cumulative loss recovery.
- Regression tests (`tests/diesel_parts_emulator.rs`, 2 tests): the deterministic run asserts day
  ≤ 20, net ≥ target, cumulative ≥ 0, streak ≥ 3, goal met, headline B, outage days ≥ 2, review
  changes ≥ 1, skill ≥ 1, stockout days ≥ 1, lost orders ≥ 1, restock orders ≥ 1, refunds > 0,
  support tickets ≥ 1, ad spend > 0, final ad budget ≤ $100, supplier `northstar-parts`, repriced,
  final inventory > 0, readings ≥ 90, tasks ≥ 45 all done; the director test injects a day-10
  demand shock through a local challenge API and asserts it still reaches the goal by day 25 with
  `director_events == 1`.

The default emulator is deterministic and fast (seconds in release); API hooks are optional. Implemented in
`examples/support/diesel_parts_emulator.rs`; the world model and scripted policy live in that single
Rust file and can be edited to test other site fixes, prices, experiments, outages or stronger
requirements (e.g. multi-SKU inventory, ad channels, more supplier tiers).
