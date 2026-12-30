//! Diesel.parts emulator/test app for the `uh company` loop.
//!
//! Run: `cargo run --release --example diesel_parts_emulator`
//!
//! The example runs a real `uh company` instance (real wakes, routines, runs,
//! tool calls, readings, experiments, goals and review tasks) against a
//! simulated outside world for `diesel.parts`:
//!
//! - The site starts as a redirect to another site (no engagement, no orders).
//! - A scripted local model plays three agents (Maya/CEO, Devon/engineer,
//!   Ada/analyst). They record daily metrics, diagnose the redirect, publish a
//!   storefront, launch and decide a headline experiment, and close the goal
//!   when daily net profit reaches the target.
//! - The emulator computes daily traffic/orders/profit from the site spec the
//!   agents write to a company document, writes an `external-feedback` doc,
//!   and feeds readings through the normal company tools.
//!
//! No network or real LLM is required: the scripted model server speaks the
//! OpenAI-compatible HTTP protocol on 127.0.0.1 and is consumed by the real
//! `uh_local` harness inside the company executor.

use harness::company::agents::hire_agent;
use harness::company::claims::standard_claims;
use harness::company::executor::tick_once;
use harness::company::model::{CompanyState, Heartbeat, NorthStar, TaskStatus, TrustPreset};
use harness::company::store::CompanyStore;
use harness::company::tools::{AgentBinding, dispatch};
use harness::util::{today_utc, utc_now_iso};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const GOAL_TARGET_NET_PROFIT: f64 = 150.0;
const GOAL_TARGET_CUMULATIVE_PROFIT: f64 = 0.0;
const PROFITABLE_STREAK_REQUIRED: u32 = 3;
const EXPERIMENT_DAYS: u32 = 6;
const EXPERIMENT_MIN_SAMPLES: u64 = 3;
const OUTAGE_START_DAY: u32 = 8;
const CHECKOUT_RELEASE_FIXED: u32 = 2;
const DAILY_OVERHEAD: f64 = 200.0;
const INITIAL_INVENTORY_UNITS: u32 = 32;
const REORDER_THRESHOLD: u32 = 12;
const RESTOCK_UNITS: u32 = 240;
const SUPPLIER_PRICE_CHANGE_DAY: u32 = 12;
const DEFAULT_SUPPLIER: &str = "midwest-diesel";
const ALT_SUPPLIER: &str = "northstar-parts";
const MIDWEST_LEAD_DAYS: u32 = 2;
const NORTHSTAR_LEAD_DAYS: u32 = 3;
const AD_VISITORS_PER_SQRT_DOLLAR: f64 = 25.0;
const AD_INITIAL_BUDGET: f64 = 160.0;
const AD_TUNED_BUDGET: f64 = 60.0;
const AD_ROAS_CUT_THRESHOLD: f64 = 3.5;
const SUPPORT_COST_PER_TICKET: f64 = 6.0;
const REFUND_FEE_USD: f64 = 8.0;
const BASE_AVG_PRICE: f64 = 119.0;
static EMULATOR_RUN_COUNTER: AtomicU64 = AtomicU64::new(0);
const HEADLINE_A: &str = "Shop Diesel Parts";
const HEADLINE_B: &str = "Diesel Parts In Stock";

fn default_supplier() -> String {
    DEFAULT_SUPPLIER.to_string()
}

fn supplier_lead_days(supplier: &str) -> u32 {
    if supplier == ALT_SUPPLIER {
        NORTHSTAR_LEAD_DAYS
    } else {
        MIDWEST_LEAD_DAYS
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct Product {
    sku: String,
    name: String,
    price_cents: u64,
    cost_cents: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct SiteSpec {
    redirect_enabled: bool,
    redirect_target: String,
    storefront_enabled: bool,
    products: Vec<Product>,
    checkout_enabled: bool,
    trust_signals: bool,
    contact_enabled: bool,
    headline: String,
    seo_pages: u32,
    free_shipping_over_cents: Option<u64>,
    #[serde(default)]
    checkout_release: u32,
    #[serde(default)]
    returns_policy_enabled: bool,
    #[serde(default)]
    support_center_enabled: bool,
    #[serde(default)]
    ad_daily_budget_usd: f64,
    #[serde(default = "default_supplier")]
    supplier: String,
}

impl SiteSpec {
    fn initial_redirect() -> Self {
        Self {
            redirect_enabled: true,
            redirect_target: "https://other-diesel-reseller.example".to_string(),
            storefront_enabled: false,
            products: Vec::new(),
            checkout_enabled: false,
            trust_signals: false,
            contact_enabled: false,
            headline: String::new(),
            seo_pages: 0,
            free_shipping_over_cents: None,
            returns_policy_enabled: false,
            support_center_enabled: false,
            ad_daily_budget_usd: 0.0,
            supplier: default_supplier(),
            checkout_release: 0,
        }
    }

    fn basic_storefront() -> Self {
        Self {
            redirect_enabled: false,
            redirect_target: String::new(),
            storefront_enabled: true,
            products: product_catalog(),
            checkout_enabled: false,
            trust_signals: false,
            contact_enabled: true,
            headline: HEADLINE_A.to_string(),
            seo_pages: 0,
            free_shipping_over_cents: None,
            returns_policy_enabled: false,
            support_center_enabled: false,
            ad_daily_budget_usd: 0.0,
            supplier: default_supplier(),
            checkout_release: 0,
        }
    }

    fn draft_storefront() -> Self {
        Self {
            redirect_enabled: false,
            redirect_target: String::new(),
            storefront_enabled: true,
            products: product_catalog(),
            checkout_enabled: true,
            trust_signals: false,
            contact_enabled: true,
            headline: HEADLINE_A.to_string(),
            seo_pages: 2,
            free_shipping_over_cents: None,
            returns_policy_enabled: false,
            support_center_enabled: false,
            ad_daily_budget_usd: 0.0,
            supplier: default_supplier(),
            checkout_release: 1,
        }
    }

    fn full_storefront() -> Self {
        Self {
            redirect_enabled: false,
            redirect_target: String::new(),
            storefront_enabled: true,
            products: product_catalog(),
            checkout_enabled: true,
            trust_signals: true,
            contact_enabled: true,
            headline: HEADLINE_A.to_string(),
            seo_pages: 6,
            free_shipping_over_cents: Some(15_000),
            checkout_release: 1,
            returns_policy_enabled: false,
            support_center_enabled: false,
            ad_daily_budget_usd: 0.0,
            supplier: default_supplier(),
        }
    }
}

fn product_catalog() -> Vec<Product> {
    vec![
        Product {
            sku: "F250-INJ-01".into(),
            name: "F-250 Fuel Injector Set".into(),
            price_cents: 18_900,
            cost_cents: 11_200,
        },
        Product {
            sku: "CUM-FLT-67".into(),
            name: "6.7L Cummins Fuel Filter Kit".into(),
            price_cents: 7_900,
            cost_cents: 4_200,
        },
        Product {
            sku: "DMAX-GLP-03".into(),
            name: "Duramax Glow Plug Set".into(),
            price_cents: 11_900,
            cost_cents: 6_800,
        },
        Product {
            sku: "TURBO-SOL-04".into(),
            name: "Turbo Boost Solenoid".into(),
            price_cents: 14_900,
            cost_cents: 8_800,
        },
        Product {
            sku: "DEF-FLT-05".into(),
            name: "Diesel Exhaust Fluid Filter".into(),
            price_cents: 5_900,
            cost_cents: 3_000,
        },
    ]
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct DailyMetrics {
    day: u32,
    visitors: f64,
    engaged_sessions: f64,
    orders: f64,
    revenue_usd: f64,
    cogs_usd: f64,
    shipping_usd: f64,
    net_profit_usd: f64,
    cumulative_net_usd: f64,
    profitable_streak: u32,
    outage_active: bool,
    noise_factor: f64,
    redirect_enabled: bool,
    storefront_enabled: bool,
    products: usize,
    checkout_enabled: bool,
    trust_signals: bool,
    seo_pages: u32,
    checkout_release: u32,
    inventory_units: u32,
    pending_inventory_units: u32,
    pending_inventory_arrival_day: u32,
    stockout_lost_orders: f64,
    low_stock: bool,
    stockout: bool,
    refunded_orders: u32,
    refunds_usd: f64,
    support_tickets: u32,
    support_cost_usd: f64,
    ad_budget_usd: f64,
    ad_spend_usd: f64,
    paid_visitors: f64,
    paid_orders: f64,
    ad_revenue_usd: f64,
    ad_roas: f64,
    ad_contribution_usd: f64,
    supplier_cost_multiplier: f64,
    supplier: String,
    returns_policy_enabled: bool,
    support_center_enabled: bool,
    shock_note: Option<String>,
    choice: Option<String>,
    winning_headline: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct HistoryRow {
    day: u32,
    engaged_sessions: f64,
    orders: f64,
    revenue_usd: f64,
    net_profit_usd: f64,
    cumulative_net_usd: f64,
    streak: u32,
    outage: bool,
    inventory: u32,
    stockout_lost: f64,
    refunds_usd: f64,
    support_tickets: u32,
    ad_spend_usd: f64,
    ad_roas: f64,
    redirect: bool,
    products: usize,
    checkout: bool,
    trust: bool,
    seo_pages: u32,
    experiment: String,
    goal: String,
}

#[derive(Clone, Debug, Default)]
pub struct EmulatorOptions {
    pub home: Option<PathBuf>,
    pub max_days: Option<u32>,
    pub director_url: Option<String>,
    pub director_api_key: Option<String>,
    pub llm_base_url: Option<String>,
    pub llm_model: Option<String>,
    pub llm_provider: Option<String>,
}

impl EmulatorOptions {
    pub fn from_env() -> Self {
        let env = |key: &str| {
            std::env::var(key)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        Self {
            home: env("DIESEL_EMULATOR_HOME").map(PathBuf::from),
            max_days: env("DIESEL_EMULATOR_MAX_DAYS").and_then(|v| v.parse().ok()),
            director_url: env("DIESEL_EMULATOR_DIRECTOR_URL"),
            director_api_key: env("DIESEL_EMULATOR_DIRECTOR_API_KEY"),
            llm_base_url: env("DIESEL_EMULATOR_LLM_BASE_URL"),
            llm_model: env("DIESEL_EMULATOR_LLM_MODEL"),
            llm_provider: env("DIESEL_EMULATOR_LLM_PROVIDER"),
        }
    }
}

fn default_days() -> u32 {
    1
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ChallengeEvent {
    DemandShock {
        pct: f64,
        #[serde(default = "default_days")]
        days: u32,
        #[serde(default)]
        note: String,
    },
    CostShock {
        multiplier: f64,
        #[serde(default = "default_days")]
        days: u32,
        #[serde(default)]
        note: String,
    },
    AdEfficiency {
        multiplier: f64,
        #[serde(default = "default_days")]
        days: u32,
        #[serde(default)]
        note: String,
    },
    RefundWave {
        delta: f64,
        #[serde(default = "default_days")]
        days: u32,
        #[serde(default)]
        note: String,
    },
    SupportWave {
        tickets: u32,
        #[serde(default = "default_days")]
        days: u32,
        #[serde(default)]
        note: String,
    },
    InventoryLoss {
        units: u32,
        #[serde(default)]
        note: String,
    },
    CheckoutOutage {
        days: u32,
        #[serde(default)]
        note: String,
    },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ActiveShock {
    kind: String,
    amount: f64,
    tickets: u32,
    from_day: u32,
    until_day: u32,
    note: String,
}

#[derive(Clone, Debug)]
struct DirectorClient {
    url: String,
    api_key: Option<String>,
}

impl DirectorClient {
    fn from_options(opts: &EmulatorOptions) -> Option<Self> {
        opts.director_url.as_ref().map(|url| Self {
            url: url.clone(),
            api_key: opts.director_api_key.clone(),
        })
    }

    fn fetch(&self, payload: &Value) -> Result<Vec<ChallengeEvent>, String> {
        let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        if let Some(key) = &self.api_key {
            headers.push(("Authorization".to_string(), format!("Bearer {key}")));
        }
        let response = harness::http::post_json(
            &self.url,
            &headers,
            &payload.to_string(),
            Duration::from_secs(15),
        )?;
        if !(200..300).contains(&response.status) {
            return Err(format!("director API answered HTTP {}", response.status));
        }
        let value: Value = serde_json::from_str(&response.body)
            .map_err(|e| format!("director API returned invalid JSON: {e}"))?;
        let events = if value.is_array() {
            value
        } else {
            value.get("events").cloned().ok_or_else(|| {
                "director API response must be an array or {\"events\": [...]}".to_string()
            })?
        };
        let array = events
            .as_array()
            .ok_or_else(|| "director API events must be an array".to_string())?
            .clone();
        serde_json::from_value::<Vec<ChallengeEvent>>(Value::Array(array))
            .map_err(|e| format!("director API returned an invalid event: {e}"))
    }
}

#[derive(Clone, Debug)]
pub struct EmulatorReport {
    pub success: bool,
    pub day: u32,
    pub final_net_profit_usd: f64,
    pub cumulative_net_profit_usd: f64,
    pub profitable_streak: u32,
    pub goal_target_usd: f64,
    pub goal_status: String,
    pub chosen_headline: Option<String>,
    pub tasks_total: usize,
    pub tasks_done: usize,
    pub readings: usize,
    pub experiments: usize,
    pub checkout_outage_days: u32,
    pub review_changes_requested: usize,
    pub skills_written: usize,
    pub stockout_days: u32,
    pub stockout_lost_orders: f64,
    pub restock_orders: u32,
    pub refunds_usd_total: f64,
    pub support_tickets_total: u32,
    pub ad_spend_total_usd: f64,
    pub final_ad_budget_usd: f64,
    pub final_supplier: String,
    pub repriced: bool,
    pub final_inventory_units: u32,
    pub director_events: usize,
    pub home: PathBuf,
}

#[derive(Clone, Debug, Default)]
struct PendingPo {
    units: u32,
    arrival_day: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct InventoryOrder {
    po_id: String,
    units: u32,
    supplier: String,
}

#[derive(Clone, Debug, Default)]
struct World {
    day: u32,
    site: SiteSpec,
    today: DailyMetrics,
    history: Vec<HistoryRow>,
    experiment_created_day: HashMap<String, u32>,
    current_choice: Option<String>,
    winning_headline: Option<String>,
    cumulative_net_usd: f64,
    profitable_streak: u32,
    max_profitable_streak: u32,
    outage_days: u32,
    inventory_units: u32,
    inventory_initialized: bool,
    pending_po: Vec<PendingPo>,
    last_po_id: Option<String>,
    restock_orders_seen: u32,
    stockout_days: u32,
    total_stockout_lost_orders: f64,
    total_refunds_usd: f64,
    total_support_tickets: u32,
    total_ad_spend_usd: f64,
    shocks: Vec<ActiveShock>,
}

impl World {
    fn new() -> Self {
        Self {
            day: 1,
            site: SiteSpec::initial_redirect(),
            ..Default::default()
        }
    }
}

#[derive(Clone)]
struct ServerCtx {
    home: PathBuf,
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn day_noise(day: u32) -> f64 {
    let mixed = u64::from(day)
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    let bucket = (mixed >> 33) % 11;
    0.95 + bucket as f64 * 0.01
}

fn compute_metrics(day: u32, world: &mut World) -> DailyMetrics {
    let spec = world.site.clone();
    let noise = day_noise(day);
    let day_shocks: Vec<ActiveShock> = world
        .shocks
        .iter()
        .filter(|s| s.from_day <= day && day <= s.until_day)
        .cloned()
        .collect();
    let demand_multiplier: f64 = day_shocks
        .iter()
        .filter(|s| s.kind == "demand")
        .map(|s| (1.0 + s.amount).max(0.0))
        .product();
    let cost_shock_multiplier: f64 = day_shocks
        .iter()
        .filter(|s| s.kind == "cost")
        .map(|s| s.amount.max(0.0))
        .product();
    let ad_efficiency_multiplier: f64 = day_shocks
        .iter()
        .filter(|s| s.kind == "ad")
        .map(|s| s.amount.max(0.0))
        .product();
    let refund_delta: f64 = day_shocks
        .iter()
        .filter(|s| s.kind == "refund")
        .map(|s| s.amount)
        .sum();
    let support_extra: u32 = day_shocks
        .iter()
        .filter(|s| s.kind == "support")
        .map(|s| s.tickets)
        .sum();
    let forced_outage = day_shocks.iter().any(|s| s.kind == "outage");
    let shock_note = if day_shocks.is_empty() {
        None
    } else {
        Some(
            day_shocks
                .iter()
                .map(|s| {
                    if s.note.trim().is_empty() {
                        s.kind.clone()
                    } else {
                        format!("{} ({})", s.kind, s.note)
                    }
                })
                .collect::<Vec<_>>()
                .join(", "),
        )
    };
    let storefront_live = !spec.redirect_enabled && spec.storefront_enabled;
    let ad_budget = spec.ad_daily_budget_usd.max(0.0);
    let base_visitors =
        (420.0 + f64::from(spec.seo_pages.min(8)) * 30.0) * noise * demand_multiplier;
    let paid_visitors = if storefront_live {
        AD_VISITORS_PER_SQRT_DOLLAR
            * ad_efficiency_multiplier
            * ad_budget.sqrt()
            * noise
            * demand_multiplier
    } else {
        0.0
    };
    let visitors = base_visitors + paid_visitors;
    let outage_active = storefront_live
        && ((spec.checkout_enabled
            && day >= OUTAGE_START_DAY
            && spec.checkout_release < CHECKOUT_RELEASE_FIXED)
            || forced_outage);
    let supplier_base_multiplier = if day >= SUPPLIER_PRICE_CHANGE_DAY {
        if spec.supplier == ALT_SUPPLIER {
            1.12
        } else {
            1.35
        }
    } else {
        1.0
    };
    let supplier_cost_multiplier = supplier_base_multiplier * cost_shock_multiplier;
    let mut engaged_sessions = 0.0;
    let mut orders = 0.0;
    let mut revenue = 0.0;
    let mut cogs = 0.0;
    let mut shipping = 0.0;
    let mut avg_price = 0.0;
    let mut avg_cost = 0.0;
    let mut paid_orders = 0.0;
    let mut ad_revenue = 0.0;
    let mut stockout_lost = 0.0;
    let mut stockout = false;
    let mut low_stock = false;
    let mut refunded_orders = 0u32;
    let mut refunds_usd = 0.0;
    let mut support_tickets = 0u32;
    let mut support_cost = 0.0;
    let ad_spend = if storefront_live { ad_budget } else { 0.0 };

    if storefront_live {
        engaged_sessions = visitors.round();
        let n = spec.products.len() as f64;
        let catalog_factor = if n == 0.0 {
            0.0
        } else {
            (0.4 + 0.15 * n).min(1.0)
        };
        let checkout_factor = if spec.checkout_enabled && !outage_active {
            1.0
        } else {
            0.0
        };
        let trust_factor = if spec.trust_signals { 1.15 } else { 1.0 };
        let contact_factor = if spec.contact_enabled { 1.03 } else { 1.0 };
        let seo_factor = 1.0 + f64::from(spec.seo_pages.min(8)) * 0.03;
        let shipping_factor = match spec.free_shipping_over_cents {
            Some(t) if t <= 20_000 => 1.06,
            Some(_) => 1.0,
            None => 0.94,
        };
        let headline_factor = match &world.current_choice {
            Some(v) if v == HEADLINE_B => 1.25,
            Some(_) => 1.0,
            None => {
                if world.winning_headline.as_deref() == Some(HEADLINE_B) {
                    1.25
                } else {
                    1.0
                }
            }
        };
        if n > 0.0 {
            avg_price = spec
                .products
                .iter()
                .map(|p| p.price_cents as f64 / 100.0)
                .sum::<f64>()
                / n;
            avg_cost = spec
                .products
                .iter()
                .map(|p| p.cost_cents as f64 / 100.0)
                .sum::<f64>()
                / n
                * supplier_cost_multiplier;
        }
        let price_factor = if avg_price > 0.0 {
            (BASE_AVG_PRICE / avg_price).clamp(0.6, 1.2).powf(1.3)
        } else {
            1.0
        };
        let conversion = 0.008
            * catalog_factor
            * checkout_factor
            * trust_factor
            * contact_factor
            * seo_factor
            * shipping_factor
            * headline_factor
            * price_factor;
        let base_demand = if checkout_factor > 0.0 && n > 0.0 && avg_price > 0.0 {
            (base_visitors * conversion).round().max(0.0)
        } else {
            0.0
        };
        let paid_demand = if checkout_factor > 0.0 && n > 0.0 && avg_price > 0.0 {
            (paid_visitors * conversion).round().max(0.0)
        } else {
            0.0
        };
        let total_demand = base_demand + paid_demand;
        let available = world.inventory_units;
        let fulfilled = total_demand.min(available as f64);
        stockout_lost = total_demand - fulfilled;
        world.inventory_units = available.saturating_sub(fulfilled as u32);
        if stockout_lost > 0.0 {
            stockout = true;
            world.stockout_days += 1;
            world.total_stockout_lost_orders += stockout_lost;
        }
        low_stock = storefront_live && world.inventory_units <= REORDER_THRESHOLD;
        orders = fulfilled;
        if orders > 0.0 && avg_price > 0.0 {
            revenue = orders * avg_price;
            cogs = orders * avg_cost;
            shipping = orders * 6.0;
        }
        let paid_ratio = if total_demand > 0.0 {
            fulfilled / total_demand
        } else {
            0.0
        };
        paid_orders = paid_demand * paid_ratio;
        ad_revenue = paid_orders * avg_price;
        let refund_rate = (if spec.returns_policy_enabled && spec.trust_signals {
            0.03
        } else {
            0.10
        }) + refund_delta;
        refunded_orders = if orders > 0.0 {
            (orders * refund_rate + 0.5).floor() as u32
        } else {
            0
        };
        refunds_usd = refunded_orders as f64 * avg_price;
        let support_rate = if spec.support_center_enabled {
            0.03
        } else {
            0.08
        };
        let order_tickets = if orders > 0.0 {
            (orders * support_rate + 0.5).floor() as u32
        } else {
            0
        };
        let extra_tickets =
            if stockout_lost > 0.0 { 2 } else { 0 } + if outage_active { 2 } else { 0 };
        support_tickets = order_tickets + extra_tickets + support_extra;
        support_cost = support_tickets as f64 * SUPPORT_COST_PER_TICKET;
    }
    let net = revenue
        - refunds_usd
        - refunded_orders as f64 * REFUND_FEE_USD
        - cogs
        - shipping
        - support_cost
        - ad_spend
        - DAILY_OVERHEAD;
    world.cumulative_net_usd = round2(world.cumulative_net_usd + net);
    if net >= GOAL_TARGET_NET_PROFIT {
        world.profitable_streak += 1;
        world.max_profitable_streak = world.max_profitable_streak.max(world.profitable_streak);
    } else {
        world.profitable_streak = 0;
    }
    if outage_active {
        world.outage_days += 1;
    }
    world.total_refunds_usd += refunds_usd;
    world.total_support_tickets += support_tickets;
    world.total_ad_spend_usd += ad_spend;
    let pending_units: u32 = world.pending_po.iter().map(|p| p.units).sum();
    let pending_arrival = world
        .pending_po
        .iter()
        .map(|p| p.arrival_day)
        .min()
        .unwrap_or(0);
    let ad_roas = if ad_spend > 0.0 {
        round2(ad_revenue / ad_spend)
    } else {
        0.0
    };
    let ad_contribution = paid_orders * (avg_price - avg_cost - 6.0) - ad_spend;
    world.shocks.retain(|s| s.until_day > day);
    DailyMetrics {
        day,
        visitors,
        engaged_sessions,
        orders,
        revenue_usd: round2(revenue),
        cogs_usd: round2(cogs),
        shipping_usd: round2(shipping),
        net_profit_usd: round2(net),
        cumulative_net_usd: world.cumulative_net_usd,
        profitable_streak: world.profitable_streak,
        outage_active,
        noise_factor: noise,
        redirect_enabled: spec.redirect_enabled,
        storefront_enabled: spec.storefront_enabled,
        products: spec.products.len(),
        checkout_enabled: spec.checkout_enabled,
        trust_signals: spec.trust_signals,
        seo_pages: spec.seo_pages,
        checkout_release: spec.checkout_release,
        inventory_units: world.inventory_units,
        pending_inventory_units: pending_units,
        pending_inventory_arrival_day: pending_arrival,
        stockout_lost_orders: round2(stockout_lost),
        low_stock,
        stockout,
        refunded_orders,
        refunds_usd: round2(refunds_usd),
        support_tickets,
        support_cost_usd: round2(support_cost),
        ad_budget_usd: ad_budget,
        ad_spend_usd: round2(ad_spend),
        paid_visitors,
        paid_orders,
        ad_revenue_usd: round2(ad_revenue),
        ad_roas,
        ad_contribution_usd: round2(ad_contribution),
        supplier_cost_multiplier,
        supplier: spec.supplier.clone(),
        returns_policy_enabled: spec.returns_policy_enabled,
        support_center_enabled: spec.support_center_enabled,
        shock_note,
        choice: world.current_choice.clone(),
        winning_headline: world.winning_headline.clone(),
    }
}

fn feedback_body(m: &DailyMetrics) -> String {
    let mut signals: Vec<String> = Vec::new();
    if let Some(note) = &m.shock_note {
        signals.push(format!("External director shock active: {note}."));
    }
    if m.outage_active {
        signals.push("Payment provider outage: checkout returns HTTP 500 and no orders can complete. Fix the checkout release.".to_string());
    }
    if m.redirect_enabled {
        signals.push("Visitors report landing on diesel.parts and being forwarded to another site before they can shop.".to_string());
    } else if !m.checkout_enabled {
        signals.push(format!(
            "{} visitors reached the catalog, but there is no checkout — browsers leave without ordering.",
            m.engaged_sessions
        ));
    }
    if m.stockout_lost_orders > 0.0 {
        signals.push(format!(
            "STOCKOUT: {:.0} orders could not be fulfilled because inventory hit zero; place a restock purchase order.",
            m.stockout_lost_orders
        ));
    } else if m.low_stock {
        signals.push(format!(
            "Low inventory: {} units left (reorder threshold {}). Place a purchase order before the next sales day.",
            m.inventory_units, REORDER_THRESHOLD
        ));
    }
    if m.pending_inventory_units > 0 {
        signals.push(format!(
            "Restock in transit: {} units arriving on simulated day {}.",
            m.pending_inventory_units, m.pending_inventory_arrival_day
        ));
    }
    if m.supplier_cost_multiplier > 1.2 {
        signals.push(format!(
            "Supplier price increase: {} parts cost multiplier is {:.2} (up from 1.00); margins are compressed. Consider switching to {} or repricing.",
            m.supplier, m.supplier_cost_multiplier, ALT_SUPPLIER
        ));
    }
    if !m.returns_policy_enabled || !m.support_center_enabled {
        signals.push(format!(
            "Refunds and support load: {} refunded order(s) costing ${:.2} plus {} support ticket(s) costing ${:.2}; returns policy={}, support center={}.",
            m.refunded_orders, m.refunds_usd, m.support_tickets, m.support_cost_usd,
            m.returns_policy_enabled, m.support_center_enabled
        ));
    }
    if m.ad_spend_usd > 0.0 && m.ad_roas > 0.0 && m.ad_roas < AD_ROAS_CUT_THRESHOLD {
        signals.push(format!(
            "Paid ads show diminishing returns: ${:.2}/day spend produced {:.1} paid orders and ${:.2} revenue (ROAS {:.2}). Consider lowering the daily budget.",
            m.ad_spend_usd, m.paid_orders, m.ad_revenue_usd, m.ad_roas
        ));
    }
    if m.orders == 0.0 && signals.is_empty() {
        signals
            .push("Traffic reached the storefront but no orders were completed today.".to_string());
    }
    if signals.is_empty() {
        if m.net_profit_usd < GOAL_TARGET_NET_PROFIT {
            signals.push(format!(
                "{} orders arrived; customers like the catalog but the site still misses the profit goal. Current headline variant: {:?}.",
                m.orders, m.choice
            ));
        } else if m.cumulative_net_usd < GOAL_TARGET_CUMULATIVE_PROFIT {
            signals.push(format!(
                "Daily net profit is ${:.2} (above target ${:.2}) but cumulative profit is still ${:.2}; keep the profitable streak going to recover startup losses.",
                m.net_profit_usd, GOAL_TARGET_NET_PROFIT, m.cumulative_net_usd
            ));
        } else if m.profitable_streak < PROFITABLE_STREAK_REQUIRED {
            signals.push(format!(
                "Daily net profit is ${:.2} for {} consecutive day(s); sustain at least {} profitable days before closing the goal.",
                m.net_profit_usd, m.profitable_streak, PROFITABLE_STREAK_REQUIRED
            ));
        } else {
            signals.push(format!(
                "{} orders closed today and daily net profit is ${:.2} (streak {} day(s), cumulative ${:.2}). Customers say the store finally feels trustworthy.",
                m.orders, m.net_profit_usd, m.profitable_streak, m.cumulative_net_usd
            ));
        }
    }
    let signal_lines = signals
        .iter()
        .map(|s| format!("- {s}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Simulated outside-world feedback — day {}\n\nexternal_shocks: {}\nredirect: {}\nstorefront: {}\nproducts: {}\ncheckout: {}\ntrust_signals: {}\nseo_pages: {}\ncheckout_release: {}\nreturns_policy_enabled: {}\nsupport_center_enabled: {}\nheadline: {}\nchoice: {}\nwinning_headline: {}\nvisitors: {:.2}\nengaged_sessions: {:.0}\norders: {:.0}\nrevenue_usd: {:.2}\ncogs_usd: {:.2}\nshipping_usd: {:.2}\nrefunded_orders: {}\nrefunds_usd: {:.2}\nsupport_tickets: {}\nsupport_cost_usd: {:.2}\nad_budget_usd: {:.2}\nad_spend_usd: {:.2}\npaid_visitors: {:.0}\npaid_orders: {:.1}\nad_revenue_usd: {:.2}\nad_roas: {:.2}\nad_contribution_usd: {:.2}\ninventory_units: {}\npending_inventory_units: {}\npending_inventory_arrival_day: {}\nstockout: {}\nstockout_lost_orders: {:.2}\nlow_stock: {}\nsupplier: {}\nsupplier_cost_multiplier: {:.2}\nnet_profit_usd: {:.2}\ncumulative_net_usd: {:.2}\nprofitable_streak: {}\noutage: {}\n\nSignal:\n{}",
        m.day,
        m.shock_note.as_deref().unwrap_or("-"),
        m.redirect_enabled,
        m.storefront_enabled,
        m.products,
        m.checkout_enabled,
        m.trust_signals,
        m.seo_pages,
        m.checkout_release,
        m.returns_policy_enabled,
        m.support_center_enabled,
        m.headline_or_unknown(),
        m.choice.as_deref().unwrap_or("-"),
        m.winning_headline.as_deref().unwrap_or("-"),
        m.visitors,
        m.engaged_sessions,
        m.orders,
        m.revenue_usd,
        m.cogs_usd,
        m.shipping_usd,
        m.refunded_orders,
        m.refunds_usd,
        m.support_tickets,
        m.support_cost_usd,
        m.ad_budget_usd,
        m.ad_spend_usd,
        m.paid_visitors,
        m.paid_orders,
        m.ad_revenue_usd,
        m.ad_roas,
        m.ad_contribution_usd,
        m.inventory_units,
        m.pending_inventory_units,
        m.pending_inventory_arrival_day,
        m.stockout,
        m.stockout_lost_orders,
        m.low_stock,
        m.supplier,
        m.supplier_cost_multiplier,
        m.net_profit_usd,
        m.cumulative_net_usd,
        m.profitable_streak,
        m.outage_active,
        signal_lines
    )
}

impl DailyMetrics {
    fn headline_or_unknown(&self) -> &str {
        if self.winning_headline.is_some() || self.choice.is_some() {
            self.winning_headline.as_deref().unwrap_or(HEADLINE_A)
        } else {
            "unknown"
        }
    }
}

#[derive(Clone, Debug, Default)]
struct Feedback {
    redirect_enabled: bool,
    storefront_enabled: bool,
    products: usize,
    checkout_enabled: bool,
    trust_signals: bool,
    seo_pages: u32,
    choice: Option<String>,
    engaged_sessions: f64,
    orders: f64,
    revenue_usd: f64,
    net_profit_usd: f64,
    cumulative_net_usd: f64,
    profitable_streak: u32,
    outage_active: bool,
    inventory_units: u32,
    pending_inventory_units: u32,
    stockout_lost_orders: f64,
    low_stock: bool,
    stockout: bool,
    returns_policy_enabled: bool,
    support_center_enabled: bool,
    refunds_usd: f64,
    support_tickets: u32,
    ad_spend_usd: f64,
    ad_roas: f64,
    ad_contribution_usd: f64,
    supplier: String,
    supplier_cost_multiplier: f64,
}

fn feedback_field<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    body.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        (k.trim() == key).then(|| v.trim())
    })
}

fn parse_feedback(body: &str) -> Option<Feedback> {
    let bool_field = |key: &str| feedback_field(body, key) == Some("true");
    let parse_f64 = |key: &str| feedback_field(body, key)?.parse::<f64>().ok();
    let parse_u32 = |key: &str| feedback_field(body, key)?.parse::<u32>().ok();
    let parse_usize = |key: &str| feedback_field(body, key)?.parse::<usize>().ok();
    let choice = feedback_field(body, "choice")
        .filter(|v| !v.is_empty() && *v != "-")
        .map(str::to_string);
    Some(Feedback {
        redirect_enabled: bool_field("redirect"),
        storefront_enabled: bool_field("storefront"),
        products: parse_usize("products")?,
        checkout_enabled: bool_field("checkout"),
        trust_signals: bool_field("trust_signals"),
        seo_pages: parse_u32("seo_pages")?,
        choice,
        engaged_sessions: parse_f64("engaged_sessions")?,
        orders: parse_f64("orders")?,
        revenue_usd: parse_f64("revenue_usd")?,
        net_profit_usd: parse_f64("net_profit_usd")?,
        cumulative_net_usd: parse_f64("cumulative_net_usd")?,
        profitable_streak: parse_u32("profitable_streak")?,
        outage_active: bool_field("outage"),
        inventory_units: parse_u32("inventory_units")?,
        pending_inventory_units: parse_u32("pending_inventory_units")?,
        stockout_lost_orders: parse_f64("stockout_lost_orders")?,
        low_stock: bool_field("low_stock"),
        stockout: bool_field("stockout"),
        returns_policy_enabled: bool_field("returns_policy_enabled"),
        support_center_enabled: bool_field("support_center_enabled"),
        refunds_usd: parse_f64("refunds_usd")?,
        support_tickets: parse_u32("support_tickets")?,
        ad_spend_usd: parse_f64("ad_spend_usd")?,
        ad_roas: parse_f64("ad_roas")?,
        ad_contribution_usd: parse_f64("ad_contribution_usd")?,
        supplier: feedback_field(body, "supplier")
            .unwrap_or(DEFAULT_SUPPLIER)
            .to_string(),
        supplier_cost_multiplier: parse_f64("supplier_cost_multiplier")?,
    })
}

fn begin_day(
    store: &CompanyStore,
    world: &Arc<Mutex<World>>,
    day: u32,
) -> Result<DailyMetrics, String> {
    let today = today_utc();
    let state = store.load()?;
    let spec_from_doc = state
        .documents
        .iter()
        .rev()
        .find(|d| d.owner_kind == "company" && d.key == "diesel-site-spec")
        .and_then(|d| serde_json::from_str::<SiteSpec>(&d.body).ok());
    let inventory_order = state
        .documents
        .iter()
        .rev()
        .find(|d| d.owner_kind == "company" && d.key == "inventory-order")
        .and_then(|d| serde_json::from_str::<InventoryOrder>(&d.body).ok());
    let mut desired_review: Vec<(String, String)> = Vec::new();
    let (metrics, feedback) = {
        let mut w = world
            .lock()
            .map_err(|_| "world lock poisoned".to_string())?;
        w.day = day;
        if let Some(spec) = spec_from_doc {
            w.site = spec;
        }
        if w.site.storefront_enabled && !w.inventory_initialized {
            w.inventory_units = INITIAL_INVENTORY_UNITS;
            w.inventory_initialized = true;
        }
        if let Some(order) = &inventory_order {
            if w.last_po_id.as_deref() != Some(order.po_id.as_str()) {
                let lead = supplier_lead_days(&w.site.supplier);
                w.pending_po.push(PendingPo {
                    units: order.units,
                    arrival_day: day + lead.saturating_sub(1),
                });
                w.last_po_id = Some(order.po_id.clone());
                w.restock_orders_seen += 1;
            }
        }
        let arrived: u32 = w
            .pending_po
            .iter()
            .filter(|p| p.arrival_day <= day)
            .map(|p| p.units)
            .sum();
        if arrived > 0 {
            w.inventory_units = w.inventory_units.saturating_add(arrived);
            w.pending_po.retain(|p| p.arrival_day > day);
        }
        let running: Vec<_> = state
            .experiments
            .iter()
            .filter(|e| e.status == "running")
            .cloned()
            .collect();
        for exp in &state.experiments {
            if exp.status == "kept" {
                if let Some(value) = &exp.chosen_value {
                    w.winning_headline = Some(value.clone());
                }
            }
        }
        if let Some(exp) = running.first() {
            let created = *w
                .experiment_created_day
                .entry(exp.id.clone())
                .or_insert_with(|| day.saturating_sub(1));
            if day > created && day <= created + EXPERIMENT_DAYS {
                let variant = if (day - created) % 2 == 1 {
                    HEADLINE_A
                } else {
                    HEADLINE_B
                };
                w.current_choice = Some(variant.to_string());
            } else {
                w.current_choice = None;
            }
            let due = day >= created + EXPERIMENT_DAYS;
            desired_review.push((
                exp.id.clone(),
                if due {
                    today.clone()
                } else {
                    "2099-01-01".to_string()
                },
            ));
        } else {
            w.current_choice = None;
        }
        let m = compute_metrics(day, &mut w);
        w.today = m.clone();
        let fb = feedback_body(&m);
        (m, fb)
    };
    let world_binding = AgentBinding {
        home: store.home.clone(),
        run_id: "outside-world".into(),
        agent_id: "outside-world".into(),
        task_id: None,
        claims: standard_claims(),
    };
    store.with_state(|st| {
        for (eid, on) in &desired_review {
            if let Some(e) = st.experiments.iter_mut().find(|e| e.id == *eid) {
                e.review_on = on.clone();
                e.updated_at = utc_now_iso();
            }
        }
        dispatch(
            st,
            &world_binding,
            "upsert_document",
            &json!({
                "ownerKind": "company",
                "ownerId": "company",
                "key": "external-feedback",
                "title": format!("Outside world feedback — day {day}"),
                "body": feedback,
                "summary": format!("day {day} world feedback"),
            }),
        )?;
        for r in &mut st.routines {
            if r.enabled {
                r.next_run_ms = 0;
            }
        }
        Ok(())
    })?;
    Ok(metrics)
}

fn setup_company(
    store: &CompanyStore,
    base_url: &str,
    provider: &str,
    model: &str,
) -> Result<(), String> {
    store.init("Diesel Parts Co", Some("DIESEL"))?;
    let cfg = json!({
        "provider": provider,
        "model": model,
        "base_url": base_url,
        "max_steps": 20,
        "timeout_secs": 30
    });
    let charter_maya = "You are the founder/CEO. Read the outside-world feedback document, the north star and progress. Set a measurable goal, remove blockers by creating clear tasks for Devon, review his site changes, start a measured headline experiment, and close the goal only when daily net profit is sustainably above target and startup losses are recovered.";
    let charter_dev = "You are the engineer who owns diesel.parts. Read the current site spec before changing it. When a task asks you to fix the redirect, complete the storefront or fix a checkout outage, write the updated site specification document, request review for storefront changes, and address review feedback.";
    let charter_ada = "You are the analyst. Read the outside-world feedback document each day, record its metrics as readings on the declared measures (including the active experiment choice on orders), write/maintain a reporting skill, and mark the task done.";
    let operator = AgentBinding {
        home: store.home.clone(),
        run_id: "setup".into(),
        agent_id: "founder".into(),
        task_id: None,
        claims: standard_claims(),
    };
    store.with_state(|st| {
        let maya = hire_agent(
            st,
            "Maya",
            "ceo",
            Some("Founder / CEO"),
            Some(charter_maya),
            "uh_local",
            cfg.clone(),
            TrustPreset::Standard,
            Heartbeat::default(),
        )?;
        let devon = hire_agent(
            st,
            "Devon",
            "engineer",
            Some("Site Engineer"),
            Some(charter_dev),
            "uh_local",
            cfg.clone(),
            TrustPreset::Standard,
            Heartbeat::default(),
        )?;
        let ada = hire_agent(
            st,
            "Ada",
            "researcher",
            Some("Growth Analyst"),
            Some(charter_ada),
            "uh_local",
            cfg.clone(),
            TrustPreset::Standard,
            Heartbeat::default(),
        )?;
        for (key, name, unit, desc) in [
            ("engaged-sessions", "Engaged sessions", "sessions", "Visitors who see diesel.parts instead of a redirect"),
            ("orders", "Orders", "count", "Completed diesel parts orders"),
            ("revenue-usd", "Revenue", "usd", "Gross order revenue in USD"),
            ("net-profit-usd", "Daily net profit", "usd", "Revenue less parts cost, shipping and daily overhead"),
            ("cumulative-net-usd", "Cumulative net profit", "usd", "Lifetime net profit after startup losses"),
        ] {
            dispatch(
                st,
                &operator,
                "declare_measure",
                &json!({"key": key, "name": name, "unit": unit, "better": "higher", "description": desc}),
            )?;
        }
        let now = utc_now_iso();
        st.north_stars.push(NorthStar {
            id: harness::company::ids::new_id("ns"),
            statement: "Make diesel.parts a profitable direct store for diesel parts".into(),
            body: "Replace the redirect with a real storefront, build trust, test the headline, and grow daily net profit.".into(),
            measure_keys: vec![
                "net-profit-usd".into(),
                "orders".into(),
                "cumulative-net-usd".into(),
            ],
            active: true,
            created_at: now.clone(),
            updated_at: now,
            created_ms: harness::company::ids::now_ms(),
        });
        let maya_binding = AgentBinding {
            home: store.home.clone(),
            run_id: "setup".into(),
            agent_id: maya.id.clone(),
            task_id: None,
            claims: standard_claims(),
        };
        dispatch(
            st,
            &maya_binding,
            "create_routine",
            &json!({
                "name": "Daily pulse",
                "instructions": "Read the external-feedback document and record today's engaged-sessions, orders (with the active experiment choice), revenue-usd, net-profit-usd and cumulative-net-usd readings, then mark this task done.",
                "assignTo": ada.id,
                "intervalSeconds": 86400,
                "reason": "Daily feedback from the outside world"
            }),
        )?;
        dispatch(
            st,
            &maya_binding,
            "create_routine",
            &json!({
                "name": "Daily growth standup",
                "instructions": "Read the external-feedback document, north star and progress; fix blockers with tasks, set the profit goal, start the headline experiment, and decide the goal when profitable and stable.",
                "assignTo": maya.id,
                "intervalSeconds": 86400,
                "reason": "Daily operating loop"
            }),
        )?;
        let _ = devon;
        Ok(())
    })
}

// ---------------------------- scripted model server ----------------------------

fn read_http_body(stream: &mut TcpStream) -> Option<String> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end;
    loop {
        match stream.read(&mut buf) {
            Ok(0) => return None,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = pos;
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
    let cl = head
        .lines()
        .find_map(|l| {
            l.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
        })
        .unwrap_or(0);
    while raw.len() < header_end + 4 + cl {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    Some(String::from_utf8_lossy(&raw[header_end + 4..]).to_string())
}

fn write_http_json(stream: &mut TcpStream, body: &str) {
    let out = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(out.as_bytes());
    let _ = stream.flush();
}

fn serve_scripted(listener: TcpListener, ctx: ServerCtx) {
    for stream in listener.incoming().flatten() {
        let mut stream = stream;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let Some(body) = read_http_body(&mut stream) else {
            continue;
        };
        let resp = handle_model_request(&body, &ctx);
        write_http_json(&mut stream, &resp.to_string());
    }
}

fn handle_model_request(body: &str, ctx: &ServerCtx) -> Value {
    let Ok(req) = serde_json::from_str::<Value>(body) else {
        return final_response("bad request");
    };
    let messages = req
        .get("messages")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let store = CompanyStore::new(ctx.home.clone());
    let Ok(state) = store.load() else {
        return final_response("no company state yet");
    };
    decide_brain(&messages, &state)
}

fn called_names(messages: &[Value]) -> Vec<String> {
    let mut names = Vec::new();
    for m in messages {
        if m.get("role").and_then(|v| v.as_str()) == Some("assistant") {
            if let Some(calls) = m.get("tool_calls").and_then(|v| v.as_array()) {
                for c in calls {
                    if let Some(n) = c
                        .get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(|n| n.as_str())
                    {
                        names.push(n.to_string());
                    }
                }
            }
        }
    }
    names
}

fn called(called: &[String], name: &str) -> bool {
    called.iter().any(|n| n == name)
}

fn count_called(called: &[String], name: &str) -> usize {
    called.iter().filter(|n| *n == name).count()
}

fn tool_response(messages: &[Value], name: &str, args: Value) -> Value {
    let idx = messages.len();
    json!({
        "id": "emulator",
        "object": "chat.completion",
        "created": 0,
        "model": "emulator-brain",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": format!("call_{idx}"),
                    "type": "function",
                    "function": {"name": name, "arguments": args.to_string()}
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 120, "completion_tokens": 24, "total_tokens": 144}
    })
}

fn final_response(text: &str) -> Value {
    json!({
        "id": "emulator",
        "object": "chat.completion",
        "created": 0,
        "model": "emulator-brain",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": text},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 120, "completion_tokens": 12, "total_tokens": 132}
    })
}

fn last_tool_json(messages: &[Value]) -> Option<Value> {
    for m in messages.iter().rev() {
        if m.get("role").and_then(|v| v.as_str()) == Some("tool") {
            if let Some(content) = m.get("content").and_then(|v| v.as_str()) {
                if let Ok(v) = serde_json::from_str::<Value>(content) {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn find_run_id(prompt: &str) -> Option<String> {
    for line in prompt.lines() {
        if let Some(pos) = line.find(" — run ") {
            return Some(line[pos + " — run ".len()..].trim().to_string());
        }
    }
    None
}

enum FeedbackStep {
    Tool(Value),
    Ready(Feedback),
}

fn find_doc_id(state: &CompanyState, key: &str) -> Option<String> {
    state
        .documents
        .iter()
        .rev()
        .find(|d| d.owner_kind == "company" && d.key == key)
        .map(|d| d.id.clone())
}

fn feedback_from_messages(messages: &[Value]) -> Option<Feedback> {
    for m in messages.iter().rev() {
        if m.get("role").and_then(|v| v.as_str()) != Some("tool") {
            continue;
        }
        let Some(content) = m.get("content").and_then(|v| v.as_str()) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(content) else {
            continue;
        };
        let Some(body) = v.get("body").and_then(|v| v.as_str()) else {
            continue;
        };
        if !body.starts_with("Simulated outside-world feedback") {
            continue;
        }
        if let Some(fb) = parse_feedback(body) {
            return Some(fb);
        }
    }
    None
}

fn feedback_step(
    messages: &[Value],
    called_tools: &[String],
    state: &CompanyState,
) -> FeedbackStep {
    if !called(called_tools, "flywheel_list_documents") {
        return FeedbackStep::Tool(tool_response(
            messages,
            "flywheel_list_documents",
            json!({"ownerKind": "company"}),
        ));
    }
    if !called(called_tools, "flywheel_get_document") {
        if let Some(id) = find_doc_id(state, "external-feedback") {
            return FeedbackStep::Tool(tool_response(
                messages,
                "flywheel_get_document",
                json!({"documentId": id}),
            ));
        }
    }
    let fallback = state
        .documents
        .iter()
        .rev()
        .find(|d| d.owner_kind == "company" && d.key == "external-feedback")
        .and_then(|d| parse_feedback(&d.body));
    FeedbackStep::Ready(
        feedback_from_messages(messages)
            .or(fallback)
            .unwrap_or_default(),
    )
}

fn current_site_spec(state: &CompanyState) -> Option<SiteSpec> {
    state
        .documents
        .iter()
        .rev()
        .find(|d| d.owner_kind == "company" && d.key == "diesel-site-spec")
        .and_then(|d| serde_json::from_str::<SiteSpec>(&d.body).ok())
}

fn site_spec_from_messages(messages: &[Value]) -> Option<SiteSpec> {
    for m in messages.iter().rev() {
        if m.get("role").and_then(|v| v.as_str()) != Some("tool") {
            continue;
        }
        let Some(content) = m.get("content").and_then(|v| v.as_str()) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(content) else {
            continue;
        };
        let Some(body) = v.get("body").and_then(|v| v.as_str()) else {
            continue;
        };
        if let Ok(spec) = serde_json::from_str::<SiteSpec>(body) {
            return Some(spec);
        }
    }
    None
}

fn site_spec_step(
    messages: &[Value],
    called_tools: &[String],
    state: &CompanyState,
) -> Option<Value> {
    if !called(called_tools, "flywheel_get_document") {
        if let Some(id) = find_doc_id(state, "diesel-site-spec") {
            return Some(tool_response(
                messages,
                "flywheel_get_document",
                json!({"documentId": id}),
            ));
        }
    }
    None
}

fn parse_dollar_amount(text: &str) -> Option<f64> {
    let idx = text.find('$')?;
    let rest = &text[idx + 1..];
    let digits: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    digits.parse::<f64>().ok()
}

fn decide_brain(messages: &[Value], state: &CompanyState) -> Value {
    let called_tools = called_names(messages);
    let prompt = messages
        .iter()
        .find(|m| m.get("role").and_then(|v| v.as_str()) == Some("user"))
        .and_then(|m| m.get("content").and_then(|v| v.as_str()))
        .unwrap_or("");
    let Some(run_id) = find_run_id(prompt) else {
        return final_response("No run id in prompt.");
    };
    let Some(run) = state.runs.iter().find(|r| r.id == run_id) else {
        return final_response("Run not found.");
    };
    let Some(task) = run.task_id.as_deref().and_then(|id| state.task(id)) else {
        return final_response("No task bound.");
    };
    let title = task.title.as_str();

    if title.starts_with("Daily pulse") {
        let fb = match feedback_step(messages, &called_tools, state) {
            FeedbackStep::Tool(v) => return v,
            FeedbackStep::Ready(fb) => fb,
        };
        let skill_exists = state
            .skills
            .iter()
            .any(|s| s.slug == "outside-world-reporting");
        if !skill_exists && !called(&called_tools, "flywheel_write_skill") {
            return tool_response(
                messages,
                "flywheel_write_skill",
                json!({
                    "slug": "outside-world-reporting",
                    "description": "Read outside-world feedback and record daily measures accurately",
                    "body": "## Outside-world reporting\n\n1. Read the company external-feedback document with flywheel_list_documents and flywheel_get_document before recording numbers.\n2. Record engaged-sessions, orders, revenue-usd, net-profit-usd and cumulative-net-usd readings.\n3. When an experiment is running, pass the active choice on the orders reading as choiceValue.\n4. Never invent a metric that the feedback document does not contain.",
                    "reason": "Standardize daily metric collection from outside-world feedback"
                }),
            );
        }
        let values: [(&str, f64); 5] = [
            ("engaged-sessions", fb.engaged_sessions),
            ("orders", fb.orders),
            ("revenue-usd", fb.revenue_usd),
            ("net-profit-usd", fb.net_profit_usd),
            ("cumulative-net-usd", fb.cumulative_net_usd),
        ];
        let done = count_called(&called_tools, "flywheel_record_reading");
        if done < values.len() {
            let (key, value) = values[done];
            let mut args = json!({
                "measureKey": key,
                "value": value,
            });
            if key == "orders" {
                if let Some(choice) = &fb.choice {
                    args["choiceValue"] = json!(choice);
                }
            }
            return tool_response(messages, "flywheel_record_reading", args);
        }
        if !called(&called_tools, "flywheel_update_task") {
            return tool_response(
                messages,
                "flywheel_update_task",
                json!({"status": "done", "resolution": "Recorded daily outside-world metrics"}),
            );
        }
        return final_response("Daily metrics recorded from outside-world feedback.");
    }

    if title.starts_with("Daily growth standup") {
        let fb = match feedback_step(messages, &called_tools, state) {
            FeedbackStep::Tool(v) => return v,
            FeedbackStep::Ready(fb) => fb,
        };
        if !called(&called_tools, "flywheel_read_north_star") {
            return tool_response(messages, "flywheel_read_north_star", json!({}));
        }
        if !called(&called_tools, "flywheel_read_progress") {
            return tool_response(messages, "flywheel_read_progress", json!({}));
        }
        let active_goal = state.goals.iter().find(|g| g.status == "active").cloned();
        if state.goals.is_empty() && !called(&called_tools, "flywheel_set_goal") {
            let today = today_utc();
            return tool_response(
                messages,
                "flywheel_set_goal",
                json!({
                    "measureKey": "net-profit-usd",
                    "target": GOAL_TARGET_NET_PROFIT,
                    "startOn": today,
                    "endOn": "2099-12-31",
                    "approach": "Read outside-world feedback, fix the redirect and checkout regressions, launch a reviewed storefront, run a headline experiment, and sustain profitable days until startup losses are recovered.",
                    "title": "Reach sustainable daily net profit",
                    "reason": "Make diesel.parts a durable profitable store."
                }),
            );
        }
        let running_experiment = state.experiments.iter().any(|e| e.status == "running");
        if let Some(goal) = &active_goal {
            if !running_experiment
                && fb.net_profit_usd >= goal.target
                && fb.profitable_streak >= PROFITABLE_STREAK_REQUIRED
                && fb.cumulative_net_usd >= GOAL_TARGET_CUMULATIVE_PROFIT
                && !called(&called_tools, "flywheel_decide_goal")
            {
                return tool_response(
                    messages,
                    "flywheel_decide_goal",
                    json!({
                        "goalId": goal.id,
                        "status": "met",
                        "reason": format!(
                            "Daily net profit ${:.2} >= target ${:.2} for {} consecutive days; cumulative net profit ${:.2} recovered startup losses.",
                            fb.net_profit_usd, goal.target, fb.profitable_streak, fb.cumulative_net_usd
                        )
                    }),
                );
            }
        }
        let dev_id = state
            .agents
            .iter()
            .find(|a| a.name == "Devon")
            .map(|a| a.id.clone());
        let has_task = |title: &str| state.tasks.iter().any(|t| t.title == title);
        let site_complete = !fb.redirect_enabled
            && fb.storefront_enabled
            && fb.checkout_enabled
            && fb.trust_signals
            && fb.products >= 4
            && fb.seo_pages >= 4
            && !fb.outage_active;
        if fb.outage_active && !has_task("Fix diesel.parts checkout outage") {
            if let Some(dev) = &dev_id {
                return tool_response(
                    messages,
                    "flywheel_create_task",
                    json!({
                        "title": "Fix diesel.parts checkout outage",
                        "description": "Checkout is returning HTTP 500 from the payment provider. Read the site spec, ship checkout release 2 with a backup payment provider, and publish the updated spec.",
                        "assigneeAgentId": dev,
                        "parentTaskId": null,
                        "priority": 4
                    }),
                );
            }
        }
        if !fb.redirect_enabled
            && fb.storefront_enabled
            && fb.checkout_enabled
            && fb.trust_signals
            && (!fb.returns_policy_enabled || !fb.support_center_enabled)
            && (fb.refunds_usd > 0.0 || fb.support_tickets > 0)
            && !has_task("Improve diesel.parts support and returns")
        {
            if let Some(dev) = &dev_id {
                return tool_response(
                    messages,
                    "flywheel_create_task",
                    json!({
                        "title": "Improve diesel.parts support and returns",
                        "description": "Customers are filing refunds and support tickets. Add a returns policy and a support center to the diesel.parts site spec to cut refunds and ticket volume.",
                        "assigneeAgentId": dev,
                        "parentTaskId": null
                    }),
                );
            }
        }
        if (fb.low_stock || fb.stockout || fb.stockout_lost_orders > 0.0)
            && fb.pending_inventory_units == 0
            && !has_task("Restock diesel.parts inventory")
        {
            if let Some(dev) = &dev_id {
                return tool_response(
                    messages,
                    "flywheel_create_task",
                    json!({
                        "title": "Restock diesel.parts inventory",
                        "description": format!(
                            "Inventory is {} units and {:.0} orders were lost to stockouts. Place a purchase order for {} units with the current supplier and publish the inventory order document.",
                            fb.inventory_units, fb.stockout_lost_orders, RESTOCK_UNITS
                        ),
                        "assigneeAgentId": dev,
                        "parentTaskId": null,
                        "priority": 3
                    }),
                );
            }
        }
        if fb.supplier != ALT_SUPPLIER
            && fb.supplier_cost_multiplier > 1.2
            && !has_task("Switch diesel.parts supplier to Northstar and reprice")
        {
            if let Some(dev) = &dev_id {
                return tool_response(
                    messages,
                    "flywheel_create_task",
                    json!({
                        "title": "Switch diesel.parts supplier to Northstar and reprice",
                        "description": format!(
                            "Supplier {} raised parts costs to {:.2}x. Switch to {} and raise catalog prices 10% to protect margin.",
                            fb.supplier, fb.supplier_cost_multiplier, ALT_SUPPLIER
                        ),
                        "assigneeAgentId": dev,
                        "parentTaskId": null
                    }),
                );
            }
        }
        if fb.redirect_enabled && !has_task("Fix diesel.parts redirect") {
            if let Some(dev) = &dev_id {
                return tool_response(
                    messages,
                    "flywheel_create_task",
                    json!({
                        "title": "Fix diesel.parts redirect",
                        "description": "Replace the redirect on diesel.parts with a basic catalog storefront and publish the site spec document.",
                        "assigneeAgentId": dev,
                        "parentTaskId": null
                    }),
                );
            }
        }
        if !fb.redirect_enabled
            && (!fb.checkout_enabled || fb.products < 4)
            && !has_task("Complete diesel.parts storefront")
        {
            if let Some(dev) = &dev_id {
                return tool_response(
                    messages,
                    "flywheel_create_task",
                    json!({
                        "title": "Complete diesel.parts storefront",
                        "description": "Add checkout, five products, trust signals, SEO pages and free shipping threshold to the diesel.parts site spec. Request review from Maya before marking done.",
                        "assigneeAgentId": dev,
                        "parentTaskId": null
                    }),
                );
            }
        }
        let running_experiment = state.experiments.iter().any(|e| e.status == "running");
        let experiment_kept = state.experiments.iter().any(|e| e.status == "kept");
        if site_complete && !fb.outage_active && !running_experiment && experiment_kept {
            let current_ad = current_site_spec(state)
                .map(|s| s.ad_daily_budget_usd)
                .unwrap_or(0.0);
            let desired_ad = if fb.ad_spend_usd <= 0.0 && current_ad <= 0.0 {
                Some(AD_INITIAL_BUDGET)
            } else if current_ad > AD_TUNED_BUDGET
                && fb.ad_spend_usd > 0.0
                && (fb.ad_roas < AD_ROAS_CUT_THRESHOLD || fb.ad_contribution_usd < 0.0)
            {
                Some(AD_TUNED_BUDGET)
            } else {
                None
            };
            if let Some(target) = desired_ad {
                let title = format!("Adjust diesel.parts ad spend to ${}", target as u32);
                if !has_task(&title) {
                    if let Some(dev) = &dev_id {
                        return tool_response(
                            messages,
                            "flywheel_create_task",
                            json!({
                                "title": title,
                                "description": format!(
                                    "Review ROAS in external-feedback and set the daily ad budget to ${target:.0}. Paid traffic has diminishing returns; cut spend if ROAS falls below {:.1}.",
                                    AD_ROAS_CUT_THRESHOLD
                                ),
                                "assigneeAgentId": dev,
                                "parentTaskId": null
                            }),
                        );
                    }
                }
            }
        }
        if site_complete
            && state.experiments.is_empty()
            && !called(&called_tools, "flywheel_start_experiment")
        {
            return tool_response(
                messages,
                "flywheel_start_experiment",
                json!({
                    "question": "Which homepage headline sells more diesel parts?",
                    "choiceField": "headline",
                    "values": [HEADLINE_A, HEADLINE_B],
                    "measureKey": "orders",
                    "expected": "Diesel Parts In Stock converts better",
                    "reviewOn": "2099-01-01"
                }),
            );
        }
        if !called(&called_tools, "flywheel_update_task") {
            return tool_response(
                messages,
                "flywheel_update_task",
                json!({"status": "done", "resolution": "Growth standup complete"}),
            );
        }
        return final_response("Standup complete.");
    }

    if title.starts_with("Fix diesel.parts checkout outage") {
        if let Some(v) = site_spec_step(messages, &called_tools, state) {
            return v;
        }
        if !called(&called_tools, "flywheel_upsert_document") {
            let mut spec = site_spec_from_messages(messages)
                .or_else(|| current_site_spec(state))
                .unwrap_or_else(SiteSpec::full_storefront);
            spec.checkout_release = CHECKOUT_RELEASE_FIXED;
            let body = serde_json::to_string(&spec).unwrap_or_else(|_| "{}".into());
            return tool_response(
                messages,
                "flywheel_upsert_document",
                json!({
                    "ownerKind": "company",
                    "ownerId": "company",
                    "key": "diesel-site-spec",
                    "title": "diesel.parts site spec",
                    "body": body,
                    "summary": "deploy checkout release 2 with backup payment provider"
                }),
            );
        }
        if !called(&called_tools, "flywheel_update_task") {
            return tool_response(
                messages,
                "flywheel_update_task",
                json!({
                    "status": "done",
                    "resolution": "Deployed checkout release 2 with backup payment provider; payment outage resolved."
                }),
            );
        }
        return final_response("Checkout hotfix deployed.");
    }

    if title.starts_with("Improve diesel.parts support and returns") {
        if let Some(v) = site_spec_step(messages, &called_tools, state) {
            return v;
        }
        if !called(&called_tools, "flywheel_upsert_document") {
            let mut spec = site_spec_from_messages(messages)
                .or_else(|| current_site_spec(state))
                .unwrap_or_else(SiteSpec::full_storefront);
            spec.returns_policy_enabled = true;
            spec.support_center_enabled = true;
            let body = serde_json::to_string(&spec).unwrap_or_else(|_| "{}".into());
            return tool_response(
                messages,
                "flywheel_upsert_document",
                json!({
                    "ownerKind": "company",
                    "ownerId": "company",
                    "key": "diesel-site-spec",
                    "title": "diesel.parts site spec",
                    "body": body,
                    "summary": "add returns policy and support center"
                }),
            );
        }
        if !called(&called_tools, "flywheel_update_task") {
            return tool_response(
                messages,
                "flywheel_update_task",
                json!({
                    "status": "done",
                    "resolution": "Added a 30-day returns policy and support center to reduce refunds and ticket volume."
                }),
            );
        }
        return final_response("Support and returns policies published.");
    }

    if title.starts_with("Restock diesel.parts inventory") {
        if let Some(v) = site_spec_step(messages, &called_tools, state) {
            return v;
        }
        if !called(&called_tools, "flywheel_upsert_document") {
            let spec = site_spec_from_messages(messages)
                .or_else(|| current_site_spec(state))
                .unwrap_or_else(SiteSpec::full_storefront);
            let order = InventoryOrder {
                po_id: format!("PO-{}", task.identifier),
                units: RESTOCK_UNITS,
                supplier: spec.supplier.clone(),
            };
            let body = serde_json::to_string(&order).unwrap_or_else(|_| "{}".into());
            return tool_response(
                messages,
                "flywheel_upsert_document",
                json!({
                    "ownerKind": "company",
                    "ownerId": "company",
                    "key": "inventory-order",
                    "title": "diesel.parts inventory purchase order",
                    "body": body,
                    "summary": format!(
                        "purchase order {} for {} units with {}",
                        order.po_id, order.units, order.supplier
                    )
                }),
            );
        }
        if !called(&called_tools, "flywheel_update_task") {
            return tool_response(
                messages,
                "flywheel_update_task",
                json!({
                    "status": "done",
                    "resolution": format!(
                        "Placed purchase order {} for {} units with supplier {} (lead time {} days).",
                        format!("PO-{}", task.identifier),
                        RESTOCK_UNITS,
                        site_spec_from_messages(messages)
                            .or_else(|| current_site_spec(state))
                            .map(|s| s.supplier)
                            .unwrap_or_else(default_supplier),
                        supplier_lead_days(
                            &site_spec_from_messages(messages)
                                .or_else(|| current_site_spec(state))
                                .map(|s| s.supplier)
                                .unwrap_or_else(default_supplier)
                        )
                    )
                }),
            );
        }
        return final_response("Inventory purchase order placed.");
    }

    if title.starts_with("Switch diesel.parts supplier") {
        if let Some(v) = site_spec_step(messages, &called_tools, state) {
            return v;
        }
        if !called(&called_tools, "flywheel_upsert_document") {
            let mut spec = site_spec_from_messages(messages)
                .or_else(|| current_site_spec(state))
                .unwrap_or_else(SiteSpec::full_storefront);
            spec.supplier = ALT_SUPPLIER.to_string();
            let base_catalog = product_catalog();
            for product in &mut spec.products {
                if let Some(base) = base_catalog.iter().find(|b| b.sku == product.sku) {
                    product.price_cents = (base.price_cents as f64 * 1.10).round() as u64;
                }
            }
            let body = serde_json::to_string(&spec).unwrap_or_else(|_| "{}".into());
            return tool_response(
                messages,
                "flywheel_upsert_document",
                json!({
                    "ownerKind": "company",
                    "ownerId": "company",
                    "key": "diesel-site-spec",
                    "title": "diesel.parts site spec",
                    "body": body,
                    "summary": "switch to northstar-parts and raise catalog prices 10%"
                }),
            );
        }
        if !called(&called_tools, "flywheel_update_task") {
            return tool_response(
                messages,
                "flywheel_update_task",
                json!({
                    "status": "done",
                    "resolution": "Switched to northstar-parts supply contract and repriced catalog +10%."
                }),
            );
        }
        return final_response("Supplier switched and catalog repriced.");
    }

    if title.starts_with("Adjust diesel.parts ad spend") {
        if let Some(v) = site_spec_step(messages, &called_tools, state) {
            return v;
        }
        let target = parse_dollar_amount(title).unwrap_or(AD_TUNED_BUDGET);
        if !called(&called_tools, "flywheel_upsert_document") {
            let mut spec = site_spec_from_messages(messages)
                .or_else(|| current_site_spec(state))
                .unwrap_or_else(SiteSpec::full_storefront);
            spec.ad_daily_budget_usd = target;
            let body = serde_json::to_string(&spec).unwrap_or_else(|_| "{}".into());
            return tool_response(
                messages,
                "flywheel_upsert_document",
                json!({
                    "ownerKind": "company",
                    "ownerId": "company",
                    "key": "diesel-site-spec",
                    "title": "diesel.parts site spec",
                    "body": body,
                    "summary": format!("set daily ad budget to ${target:.0}")
                }),
            );
        }
        if !called(&called_tools, "flywheel_update_task") {
            return tool_response(
                messages,
                "flywheel_update_task",
                json!({
                    "status": "done",
                    "resolution": format!("Set daily ad budget to ${target:.0} based on ROAS feedback.")
                }),
            );
        }
        return final_response("Ad budget updated.");
    }

    if title.starts_with("Fix diesel.parts redirect") {
        if !called(&called_tools, "flywheel_upsert_document") {
            let body = serde_json::to_string(&SiteSpec::basic_storefront())
                .unwrap_or_else(|_| "{}".into());
            return tool_response(
                messages,
                "flywheel_upsert_document",
                json!({
                    "ownerKind": "company",
                    "ownerId": "company",
                    "key": "diesel-site-spec",
                    "title": "diesel.parts site spec",
                    "body": body,
                    "summary": "replace redirect with basic catalog storefront"
                }),
            );
        }
        if !called(&called_tools, "flywheel_update_task") {
            return tool_response(
                messages,
                "flywheel_update_task",
                json!({"status": "done", "resolution": "Removed redirect and published basic diesel.parts catalog"}),
            );
        }
        return final_response("Redirect removed; basic storefront published.");
    }

    if title.starts_with("Complete diesel.parts storefront") {
        if let Some(v) = site_spec_step(messages, &called_tools, state) {
            return v;
        }
        if !called(&called_tools, "flywheel_upsert_document") {
            let current = site_spec_from_messages(messages)
                .or_else(|| current_site_spec(state))
                .unwrap_or_else(SiteSpec::basic_storefront);
            let revision = current.checkout_enabled && !current.trust_signals;
            let target = if revision {
                SiteSpec::full_storefront()
            } else {
                SiteSpec::draft_storefront()
            };
            let summary = if revision {
                "address review: add trust signals, SEO pages and free shipping threshold"
            } else {
                "publish checkout draft for review"
            };
            let body = serde_json::to_string(&target).unwrap_or_else(|_| "{}".into());
            return tool_response(
                messages,
                "flywheel_upsert_document",
                json!({
                    "ownerKind": "company",
                    "ownerId": "company",
                    "key": "diesel-site-spec",
                    "title": "diesel.parts site spec",
                    "body": body,
                    "summary": summary
                }),
            );
        }
        if !called(&called_tools, "flywheel_request_review") {
            let current = site_spec_from_messages(messages)
                .or_else(|| current_site_spec(state))
                .unwrap_or_default();
            let summary = if current.trust_signals {
                "Storefront updated with trust signals, 6 SEO pages and free shipping; please re-review."
            } else {
                "Draft storefront ready for review; check checkout, trust signals, SEO and shipping."
            };
            let mut args = json!({"summary": summary});
            if let Some(maya) = state.agents.iter().find(|a| a.name == "Maya") {
                args["reviewerAgentId"] = json!(maya.id);
            }
            return tool_response(messages, "flywheel_request_review", args);
        }
        return final_response("Storefront submitted for review.");
    }

    if title.starts_with("Review ") {
        if let Some(v) = site_spec_step(messages, &called_tools, state) {
            return v;
        }
        if !called(&called_tools, "flywheel_update_task")
            && !called(&called_tools, "flywheel_request_task_changes")
        {
            let spec = site_spec_from_messages(messages)
                .or_else(|| current_site_spec(state))
                .unwrap_or_default();
            let approved = spec.checkout_enabled
                && spec.trust_signals
                && spec.seo_pages >= 4
                && spec.free_shipping_over_cents.is_some();
            if approved {
                return tool_response(
                    messages,
                    "flywheel_update_task",
                    json!({
                        "status": "done",
                        "resolution": "Approved: checkout, trust signals, at least 4 SEO pages and free shipping are in place."
                    }),
                );
            }
            let author_id = task.review_of_task_id.clone().unwrap_or_default();
            return tool_response(
                messages,
                "flywheel_request_task_changes",
                json!({
                    "authorTaskId": author_id,
                    "reviewTaskId": task.id,
                    "instructions": "Add trust signals, at least 4 SEO pages and a free shipping threshold under $200 before launch."
                }),
            );
        }
        return final_response("Storefront reviewed.");
    }

    if title.starts_with("Decide the test:") {
        if !called(&called_tools, "flywheel_list_experiments") {
            return tool_response(messages, "flywheel_list_experiments", json!({}));
        }
        if !called(&called_tools, "flywheel_decide_experiment") {
            if let Some(data) = last_tool_json(messages) {
                if let Some(exp) = data
                    .get("items")
                    .and_then(|v| v.as_array())
                    .and_then(|items| {
                        items
                            .iter()
                            .find(|e| e.get("status").and_then(|s| s.as_str()) == Some("running"))
                    })
                {
                    let exp_id = exp.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let medians: Vec<(String, f64, u64)> = exp
                        .get("medians")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|m| {
                                    Some((
                                        m.get("value")?.as_str()?.to_string(),
                                        m.get("median")?.as_f64()?,
                                        m.get("sampleSize")?.as_u64()?,
                                    ))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    if medians.len() == 2
                        && medians.iter().all(|(_, _, n)| *n >= EXPERIMENT_MIN_SAMPLES)
                    {
                        let mut sorted = medians.clone();
                        sorted.sort_by(|a, b| b.1.total_cmp(&a.1));
                        let best = &sorted[0];
                        let other = &sorted[1];
                        if best.1 > other.1 {
                            return tool_response(
                                messages,
                                "flywheel_decide_experiment",
                                json!({
                                    "experimentId": exp_id,
                                    "decision": "kept",
                                    "value": best.0,
                                    "result": format!(
                                        "{} median {:.1} (n={}) vs {} median {:.1} (n={})",
                                        best.0, best.1, best.2, other.0, other.1, other.2
                                    )
                                }),
                            );
                        }
                    }
                    return tool_response(
                        messages,
                        "flywheel_decide_experiment",
                        json!({
                            "experimentId": exp_id,
                            "decision": "extended",
                            "result": "Need at least three readings per value and a clear median winner",
                            "reviewOn": "2099-01-01"
                        }),
                    );
                }
            }
        }
        return final_response("Decided the test.");
    }

    if !called(&called_tools, "flywheel_update_task") {
        return tool_response(
            messages,
            "flywheel_update_task",
            json!({"status": "done", "resolution": "No action needed"}),
        );
    }
    final_response("Done.")
}

// ---------------------------------- main ----------------------------------

fn clamp_shock_days(days: u32) -> u32 {
    days.clamp(1, 30)
}

fn apply_challenge_events(
    world: &Arc<Mutex<World>>,
    day: u32,
    events: &[ChallengeEvent],
) -> Result<(), String> {
    let mut w = world
        .lock()
        .map_err(|_| "world lock poisoned".to_string())?;
    for event in events {
        match event {
            ChallengeEvent::DemandShock { pct, days, note } => {
                let days = clamp_shock_days(*days);
                w.shocks.push(ActiveShock {
                    kind: "demand".into(),
                    amount: (*pct / 100.0).clamp(-1.0, 3.0),
                    tickets: 0,
                    from_day: day,
                    until_day: day.saturating_add(days.saturating_sub(1)),
                    note: note.clone(),
                });
            }
            ChallengeEvent::CostShock {
                multiplier,
                days,
                note,
            } => {
                let days = clamp_shock_days(*days);
                w.shocks.push(ActiveShock {
                    kind: "cost".into(),
                    amount: multiplier.clamp(0.0, 10.0),
                    tickets: 0,
                    from_day: day,
                    until_day: day.saturating_add(days.saturating_sub(1)),
                    note: note.clone(),
                });
            }
            ChallengeEvent::AdEfficiency {
                multiplier,
                days,
                note,
            } => {
                let days = clamp_shock_days(*days);
                w.shocks.push(ActiveShock {
                    kind: "ad".into(),
                    amount: multiplier.clamp(0.0, 10.0),
                    tickets: 0,
                    from_day: day,
                    until_day: day.saturating_add(days.saturating_sub(1)),
                    note: note.clone(),
                });
            }
            ChallengeEvent::RefundWave { delta, days, note } => {
                let days = clamp_shock_days(*days);
                w.shocks.push(ActiveShock {
                    kind: "refund".into(),
                    amount: delta.clamp(-0.5, 1.0),
                    tickets: 0,
                    from_day: day,
                    until_day: day.saturating_add(days.saturating_sub(1)),
                    note: note.clone(),
                });
            }
            ChallengeEvent::SupportWave {
                tickets,
                days,
                note,
            } => {
                let days = clamp_shock_days(*days);
                w.shocks.push(ActiveShock {
                    kind: "support".into(),
                    amount: 0.0,
                    tickets: *tickets,
                    from_day: day,
                    until_day: day.saturating_add(days.saturating_sub(1)),
                    note: note.clone(),
                });
            }
            ChallengeEvent::InventoryLoss { units, note } => {
                w.inventory_units = w.inventory_units.saturating_sub(*units);
                w.shocks.push(ActiveShock {
                    kind: "inventory_loss".into(),
                    amount: f64::from(*units),
                    tickets: 0,
                    from_day: day,
                    until_day: day,
                    note: note.clone(),
                });
            }
            ChallengeEvent::CheckoutOutage { days, note } => {
                let days = clamp_shock_days(*days);
                w.shocks.push(ActiveShock {
                    kind: "outage".into(),
                    amount: 0.0,
                    tickets: 0,
                    from_day: day,
                    until_day: day.saturating_add(days.saturating_sub(1)),
                    note: note.clone(),
                });
            }
        }
    }
    Ok(())
}

fn director_payload(
    day: u32,
    max_days: u32,
    store: &CompanyStore,
    world: &Arc<Mutex<World>>,
) -> Result<Value, String> {
    let state = store.load()?;
    let w = world
        .lock()
        .map_err(|_| "world lock poisoned".to_string())?;
    let tasks_done = state
        .tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Done)
        .count();
    let feedback_revision = state
        .documents
        .iter()
        .find(|d| d.owner_kind == "company" && d.key == "external-feedback")
        .map(|d| d.revision)
        .unwrap_or(0);
    Ok(json!({
        "day": day,
        "max_days": max_days,
        "instructions": "You are the outside-world challenge director for a diesel-parts store simulation. Return JSON {\"events\":[...]} with zero or more events for today. Event kinds: demand_shock{pct,days,note}; cost_shock{multiplier,days,note}; ad_efficiency{multiplier,days,note}; refund_wave{delta,days,note}; support_wave{tickets,days,note}; inventory_loss{units,note}; checkout_outage{days,note}. Use {\"events\":[]} for no extra challenge.",
        "world": {
            "inventory_units": w.inventory_units,
            "pending_inventory_units": w.pending_po.iter().map(|p| p.units).sum::<u32>(),
            "cumulative_net_usd": w.cumulative_net_usd,
            "profitable_streak": w.profitable_streak,
            "site": w.site,
            "today": w.today,
            "history": w.history,
        },
        "company": {
            "tasks_total": state.tasks.len(),
            "tasks_done": tasks_done,
            "goals": state.goals.iter().map(|g| json!({
                "id": g.id,
                "title": g.title,
                "status": g.status,
                "measureKey": g.measure_key,
                "target": g.target,
                "decisionReason": g.decision_reason,
            })).collect::<Vec<_>>(),
            "experiments": state.experiments.iter().map(|e| json!({
                "id": e.id,
                "status": e.status,
                "reviewOn": e.review_on,
                "chosenValue": e.chosen_value,
            })).collect::<Vec<_>>(),
            "feedback_revision": feedback_revision,
        }
    }))
}

pub fn run_diesel_parts_emulator() -> Result<EmulatorReport, String> {
    run_diesel_parts_emulator_with_options(EmulatorOptions::from_env())
}

pub fn run_diesel_parts_emulator_with_options(
    opts: EmulatorOptions,
) -> Result<EmulatorReport, String> {
    let sequence = EMULATOR_RUN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let unique = format!(
        "uh-diesel-emulator-{}-{}-{}",
        std::process::id(),
        harness::util::unix_millis(),
        sequence
    );
    let home = opts
        .home
        .clone()
        .or_else(|| {
            std::env::var("DIESEL_EMULATOR_HOME")
                .ok()
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| std::env::temp_dir().join(unique));
    if home.exists() {
        std::fs::remove_dir_all(&home).map_err(|e| format!("reset {}: {e}", home.display()))?;
    }
    std::fs::create_dir_all(&home).map_err(|e| format!("create {}: {e}", home.display()))?;
    let store = CompanyStore::new(home.clone());
    let world = Arc::new(Mutex::new(World::new()));
    let (base_url, provider, model) = if let Some(url) = opts.llm_base_url.clone() {
        (
            url,
            opts.llm_provider
                .clone()
                .unwrap_or_else(|| "ollama".to_string()),
            opts.llm_model
                .clone()
                .unwrap_or_else(|| "emulator-brain".to_string()),
        )
    } else {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("bind scripted model server: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("scripted model address: {e}"))?;
        let ctx = ServerCtx { home: home.clone() };
        thread::spawn(move || serve_scripted(listener, ctx));
        (
            format!("http://{addr}/v1"),
            "ollama".to_string(),
            "emulator-brain".to_string(),
        )
    };
    setup_company(&store, &base_url, &provider, &model)?;
    let director = DirectorClient::from_options(&opts);
    println!("diesel.parts emulator — home {}", home.display());
    if director.is_some() {
        println!("challenge director API: enabled");
    }
    if opts.llm_base_url.is_some() {
        println!("external model API: {base_url} (provider {provider}, model {model})");
    }
    println!(
        "day | redir | prod | chk | rel | trust | seo | choice | inv | stock | orders | revenue | refunds | tix | ads | roas | net | cum | strk | supplier | out | runs | experiment | goal"
    );
    let max_days = opts.max_days.unwrap_or(30).clamp(1, 365);
    let mut succeeded = false;
    let mut director_events = 0usize;
    for day in 1..=max_days {
        if let Some(client) = &director {
            let payload = director_payload(day, max_days, &store, &world)?;
            let events = client
                .fetch(&payload)
                .map_err(|e| format!("director API error on day {day}: {e}"))?;
            if !events.is_empty() {
                director_events += events.len();
                apply_challenge_events(&world, day, &events)?;
            }
        }
        let m = begin_day(&store, &world, day)?;
        let report = tick_once(&store, None)?;
        let state = store.load()?;
        let experiment_status = state
            .experiments
            .iter()
            .map(|e| {
                if e.status == "running" {
                    format!("running(review {})", e.review_on)
                } else {
                    format!(
                        "{}{}",
                        e.status,
                        e.chosen_value
                            .as_deref()
                            .map(|v| format!(":{v}"))
                            .unwrap_or_default()
                    )
                }
            })
            .collect::<Vec<_>>()
            .join(",");
        let goal_status = state
            .goals
            .iter()
            .map(|g| format!("{} ({})", g.status, g.target))
            .collect::<Vec<_>>()
            .join(",");
        println!(
            "{:>3} | {:<5} | {:>4} | {:<3} | {:>3} | {:<5} | {:>3} | {:<6} | {:>3} | {:<5} | {:>6.0} | ${:>7.2} | ${:>6.2} | {:>3} | ${:>5.2} | {:>4.2} | ${:>7.2} | ${:>8.2} | {:>4} | {:<8} | {:<3} | {:>4} | {} | {}",
            day,
            m.redirect_enabled.to_string(),
            m.products,
            m.checkout_enabled.to_string(),
            m.checkout_release,
            m.trust_signals.to_string(),
            m.seo_pages,
            m.choice.as_deref().unwrap_or("-"),
            m.inventory_units,
            if m.stockout_lost_orders > 0.0 {
                format!("-{:.0}", m.stockout_lost_orders)
            } else {
                "-".to_string()
            },
            m.orders,
            m.revenue_usd,
            m.refunds_usd,
            m.support_tickets,
            m.ad_spend_usd,
            m.ad_roas,
            m.net_profit_usd,
            m.cumulative_net_usd,
            m.profitable_streak,
            if m.supplier == ALT_SUPPLIER {
                "northstar"
            } else {
                "midwest"
            },
            if m.outage_active { "yes" } else { "-" },
            report.runs.len(),
            if experiment_status.is_empty() {
                "-".to_string()
            } else {
                experiment_status.clone()
            },
            if goal_status.is_empty() {
                "-".to_string()
            } else {
                goal_status.clone()
            },
        );
        for r in &report.runs {
            let agent = state
                .agent(&r.agent_id)
                .map(|a| a.name.clone())
                .unwrap_or_else(|| r.agent_id.clone());
            let summary = r
                .summary
                .as_deref()
                .and_then(|s| s.lines().next())
                .unwrap_or("(no summary)");
            println!(
                "      run {} [{}/{}] {}: {}",
                r.id,
                r.status.as_str(),
                r.outcome.clone().unwrap_or_else(|| "-".into()),
                agent,
                summary
            );
        }
        for note in &report.notes {
            println!("      note: {note}");
        }
        let running = state.experiments.iter().any(|e| e.status == "running");
        let goal_met = state.goals.iter().any(|g| g.status == "met");
        let row = HistoryRow {
            day,
            engaged_sessions: m.engaged_sessions,
            orders: m.orders,
            revenue_usd: m.revenue_usd,
            net_profit_usd: m.net_profit_usd,
            cumulative_net_usd: m.cumulative_net_usd,
            streak: m.profitable_streak,
            outage: m.outage_active,
            inventory: m.inventory_units,
            stockout_lost: m.stockout_lost_orders,
            refunds_usd: m.refunds_usd,
            support_tickets: m.support_tickets,
            ad_spend_usd: m.ad_spend_usd,
            ad_roas: m.ad_roas,
            redirect: m.redirect_enabled,
            products: m.products,
            checkout: m.checkout_enabled,
            trust: m.trust_signals,
            seo_pages: m.seo_pages,
            experiment: experiment_status,
            goal: goal_status,
        };
        world
            .lock()
            .map_err(|_| "world lock poisoned".to_string())?
            .history
            .push(row);
        if goal_met
            && !running
            && m.net_profit_usd >= GOAL_TARGET_NET_PROFIT
            && m.profitable_streak >= PROFITABLE_STREAK_REQUIRED
            && m.cumulative_net_usd >= GOAL_TARGET_CUMULATIVE_PROFIT
        {
            println!(
                "\nSUCCESS on simulated day {day}: diesel.parts is sustainably profitable — daily net profit ${:.2} ≥ target ${:.2} for {} consecutive days, cumulative ${:.2}, goal met.",
                m.net_profit_usd, GOAL_TARGET_NET_PROFIT, m.profitable_streak, m.cumulative_net_usd
            );
            succeeded = true;
            break;
        }
    }
    if !succeeded {
        return Err(format!(
            "diesel.parts did not reach profitability within {max_days} simulated days (state: {})",
            store.home.display()
        ));
    }
    let state = store.load()?;
    println!("\nFinal company summary:");
    println!("  agents: {}", state.agents.len());
    println!("  tasks: {}", state.tasks.len());
    println!(
        "  tasks done: {}",
        state
            .tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Done)
            .count()
    );
    println!("  documents: {}", state.documents.len());
    println!("  readings: {}", state.readings.len());
    println!("  experiments: {}", state.experiments.len());
    println!("  goals: {}", state.goals.len());
    let review_changes_requested = state
        .activities
        .iter()
        .filter(|a| a.kind == "changes_requested")
        .count();
    let skills_written = state
        .activities
        .iter()
        .filter(|a| a.kind == "skill_written")
        .count();
    println!(
        "  final goal: {}",
        state
            .goals
            .iter()
            .map(|g| format!(
                "{} ({}) — {}",
                g.title,
                g.status,
                g.decision_reason.clone().unwrap_or_default()
            ))
            .collect::<Vec<_>>()
            .join("; ")
    );
    let world_snapshot = world
        .lock()
        .map_err(|_| "world lock poisoned".to_string())?
        .clone();
    println!("  checkout outage days: {}", world_snapshot.outage_days);
    println!("  director events injected: {director_events}");
    println!("  review changes requested: {review_changes_requested}");
    println!("  skills written: {skills_written}");
    println!(
        "  stockout days: {} · lost orders: {:.0} · restock orders: {}",
        world_snapshot.stockout_days,
        world_snapshot.total_stockout_lost_orders,
        world_snapshot.restock_orders_seen
    );
    println!(
        "  refunds: ${:.2} · support tickets: {} · ad spend: ${:.2}",
        world_snapshot.total_refunds_usd,
        world_snapshot.total_support_tickets,
        world_snapshot.total_ad_spend_usd
    );
    println!(
        "  cumulative net profit: ${:.2} · profitable streak: {}",
        world_snapshot.today.cumulative_net_usd, world_snapshot.today.profitable_streak
    );
    let feedback = state
        .documents
        .iter()
        .find(|d| d.owner_kind == "company" && d.key == "external-feedback");
    if let Some(doc) = feedback {
        println!(
            "  external feedback: {} ({} chars, revision {})",
            doc.title,
            doc.body.chars().count(),
            doc.revision
        );
    }
    println!("  state directory: {}", home.display());
    let final_net = world_snapshot.today.net_profit_usd;
    let cumulative_net = world_snapshot.today.cumulative_net_usd;
    let profitable_streak = world_snapshot.today.profitable_streak;
    let checkout_outage_days = world_snapshot.outage_days;
    let final_day = world_snapshot.day;
    let stockout_days = world_snapshot.stockout_days;
    let stockout_lost_orders = round2(world_snapshot.total_stockout_lost_orders);
    let restock_orders = world_snapshot.restock_orders_seen;
    let refunds_usd_total = round2(world_snapshot.total_refunds_usd);
    let support_tickets_total = world_snapshot.total_support_tickets;
    let ad_spend_total_usd = round2(world_snapshot.total_ad_spend_usd);
    let final_inventory_units = world_snapshot.inventory_units;
    let final_spec = current_site_spec(&state);
    let final_ad_budget_usd = final_spec
        .as_ref()
        .map(|s| s.ad_daily_budget_usd)
        .unwrap_or(0.0);
    let final_supplier = final_spec
        .as_ref()
        .map(|s| s.supplier.clone())
        .unwrap_or_else(default_supplier);
    let base_catalog = product_catalog();
    let repriced = final_spec.as_ref().is_some_and(|s| {
        s.products.iter().any(|p| {
            base_catalog
                .iter()
                .find(|b| b.sku == p.sku)
                .is_some_and(|b| p.price_cents > b.price_cents)
        })
    });
    let goal_status = state
        .goals
        .first()
        .map(|g| g.status.clone())
        .unwrap_or_else(|| "none".to_string());
    let chosen_headline = state
        .experiments
        .iter()
        .find(|e| e.chosen_value.is_some())
        .and_then(|e| e.chosen_value.clone());
    let tasks_total = state.tasks.len();
    let tasks_done = state
        .tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Done)
        .count();
    Ok(EmulatorReport {
        success: true,
        day: final_day,
        final_net_profit_usd: final_net,
        cumulative_net_profit_usd: cumulative_net,
        profitable_streak,
        goal_target_usd: GOAL_TARGET_NET_PROFIT,
        goal_status,
        chosen_headline,
        tasks_total,
        tasks_done,
        readings: state.readings.len(),
        experiments: state.experiments.len(),
        checkout_outage_days,
        review_changes_requested,
        skills_written,
        stockout_days,
        stockout_lost_orders,
        restock_orders,
        refunds_usd_total,
        support_tickets_total,
        ad_spend_total_usd,
        final_ad_budget_usd,
        final_supplier,
        repriced,
        final_inventory_units,
        director_events,
        home,
    })
}
