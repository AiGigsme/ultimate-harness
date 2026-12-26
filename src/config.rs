//! Project harness layout, configuration, and per-user workspace trust.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::sandbox::SandboxPolicy;
use crate::util::{canonical_dir, harness_home, write_atomic};

pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434/v1";

/// Per-workspace autonomy profiles: one consent boundary instead of piecemeal gates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutonomyProfile {
    /// Read-only/plan: inspections and memory search work; no writes or commands.
    Plan,
    /// Trusted developer mode: project config/hooks/plays/tools/roles enabled;
    /// workspace edits/builds/tests/custom tools auto-approved inside the sandbox.
    Developer,
    /// Untrusted/locked: project config ignored, hooks skipped, ask before mutations.
    Locked,
}

impl AutonomyProfile {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "plan" | "read-only" | "readonly" => Ok(AutonomyProfile::Plan),
            "developer" | "dev" | "trusted" | "auto" => Ok(AutonomyProfile::Developer),
            "locked" | "untrusted" | "safe" => Ok(AutonomyProfile::Locked),
            other => Err(format!(
                "unknown profile `{other}` (use plan, developer, or locked)"
            )),
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            AutonomyProfile::Plan => "plan",
            AutonomyProfile::Developer => "developer",
            AutonomyProfile::Locked => "locked",
        }
    }
}

fn default_version() -> u32 {
    1
}
fn default_base_url() -> String {
    DEFAULT_BASE_URL.to_string()
}
fn default_max_steps() -> usize {
    16
}
fn default_approval() -> String {
    "ask".to_string()
}
fn default_max_context_chars() -> usize {
    60_000
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RoleConfig {
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub max_steps: Option<usize>,
    /// Env var (or stored `uh keys` name) holding this role's API key, so two
    /// roles on the same provider can use different keys, e.g. `MUSE_API_KEY`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub api_key_env: String,
}

impl RoleConfig {
    pub fn is_empty(&self) -> bool {
        self.provider.trim().is_empty()
            && self.model.trim().is_empty()
            && self.base_url.trim().is_empty()
            && self.max_steps.is_none()
            && self.api_key_env.trim().is_empty()
    }
    pub fn label(&self) -> String {
        let provider = if self.provider.trim().is_empty() {
            "(inherit)".to_string()
        } else {
            self.provider.trim().to_string()
        };
        let model = if self.model.trim().is_empty() {
            "(auto)".to_string()
        } else {
            self.model.trim().to_string()
        };
        format!("{provider}:{model}")
    }
}

/// Simple model hierarchy: a top-level `director` (hosted frontier model)
/// directing `worker` agents (typically a local Ollama model) through
/// `delegate` / `uh campaign`. Empty fields inherit normal routing.
/// Mind graph configuration (v0.13). Scout/attractor/promotion are scaffolded
/// for v0.14–16 and have no behavior in v0.13.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct MindConfig {
    pub enabled: bool,
    pub inject: bool,
    pub inject_max_chars: usize,
    pub gap_capture: bool,
    /// SCAFFOLD v0.14 (no behavior in v0.13).
    pub scout: ScoutConfig,
    /// SCAFFOLD v0.15 (no behavior in v0.13).
    pub attractor: AttractorConfig,
    /// SCAFFOLD v0.16 (no behavior in v0.13).
    pub promotion: PromotionConfig,
}

impl Default for MindConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            inject: true,
            inject_max_chars: 2500,
            gap_capture: true,
            scout: ScoutConfig::default(),
            attractor: AttractorConfig::default(),
            promotion: PromotionConfig::default(),
        }
    }
}

impl MindConfig {
    /// Names of reserved flags that are enabled (for "reserved" warnings).
    pub fn reserved_enabled(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.promotion.auto_promote {
            out.push("promotion.auto_promote");
        }
        out
    }
}

/// Scout research pass configuration (v0.14).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ScoutConfig {
    pub enabled: bool,
    pub explore_ratio: f64,
    pub explore_min_stars: u64,
    pub license_allow: Vec<String>,
    /// Enabled sources: github/crates/npm/pypi/hn/searxng.
    pub sources: Vec<String>,
    /// Optional SearXNG base URL (its host joins the GET allowlist).
    pub searxng_url: String,
    pub max_targets: usize,
    pub per_target_candidates: usize,
    pub max_fetches: usize,
    pub max_model_calls: usize,
    pub max_minutes: u64,
    pub max_tokens: u32,
    pub cooldown_days: u64,
    pub max_bytes: usize,
    pub timeout_secs: u64,
    pub min_delay_ms: u64,
}

impl Default for ScoutConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            explore_ratio: 0.2,
            explore_min_stars: 25,
            license_allow: ["MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            sources: ["github", "crates", "npm", "hn"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            searxng_url: String::new(),
            max_targets: 5,
            per_target_candidates: 3,
            max_fetches: 60,
            max_model_calls: 25,
            max_minutes: 15,
            max_tokens: 4096,
            cooldown_days: 3,
            max_bytes: 1_000_000,
            timeout_secs: 20,
            min_delay_ms: 1000,
        }
    }
}

/// SCAFFOLD v0.15 (no behavior in v0.13).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AttractorConfig {
    pub enabled: bool,
    pub threshold: f64,
    pub half_life_days: f64,
    pub proposed_edge_weight: f64,
    pub demote_ratio: f64,
    pub decay_days: u32,
    pub max_proposals: usize,
    pub max_model_calls: usize,
    pub max_degree: usize,
}

impl Default for AttractorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            threshold: 3.0,
            half_life_days: 14.0,
            proposed_edge_weight: 0.5,
            demote_ratio: 0.7,
            decay_days: 30,
            max_proposals: 50,
            max_model_calls: 20,
            max_degree: 12,
        }
    }
}

/// SCAFFOLD v0.16 (no behavior in v0.13).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PromotionConfig {
    pub auto_promote: bool,
    pub probation_sessions: u32,
}

impl Default for PromotionConfig {
    fn default() -> Self {
        Self {
            auto_promote: false,
            probation_sessions: 10,
        }
    }
}

/// Lifecycle decision thresholds (v0.17); trust-gated.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LifecycleConfig {
    pub probation_sessions: u32,
    pub min_calls: u32,
    pub adopt_success: f64,
    pub retire_success: f64,
    pub max_days: u32,
    pub max_recurrences: u32,
}

impl Default for LifecycleConfig {
    fn default() -> Self {
        Self {
            probation_sessions: 10,
            min_calls: 5,
            adopt_success: 0.8,
            retire_success: 0.5,
            max_days: 30,
            max_recurrences: 1,
        }
    }
}

/// Adopted tool configuration (v0.17); trust-gated.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct AdoptedConfig {
    /// Trusted workspace opt-out list of adopted tool slugs.
    pub disabled: Vec<String>,
    /// Only honored from user-level harness_home/config.json (project config
    /// value is always ignored).
    pub allow_unsandboxed: bool,
}

/// Workbench bench configuration (v0.16); trust-gated.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct BenchConfig {
    pub enabled: bool,
    pub roots: Vec<String>,
    pub auto_repair: bool,
    pub max_repairs: u32,
    pub suggest: bool,
}

impl Default for BenchConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            roots: Vec::new(),
            auto_repair: false,
            max_repairs: 2,
            suggest: true,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct HierarchyConfig {
    #[serde(default)]
    pub director: RoleConfig,
    #[serde(default)]
    pub worker: RoleConfig,
    /// Constructor Manager (directs each task); empty = use the director.
    #[serde(default, skip_serializing_if = "RoleConfig::is_empty")]
    pub manager: RoleConfig,
    /// Optional Scout route role (v0.14); defaults to worker via fallback.
    #[serde(default)]
    pub scout: RoleConfig,
}

impl HierarchyConfig {
    pub fn is_empty(&self) -> bool {
        self.director.is_empty() && self.worker.is_empty() && self.scout.is_empty()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelPrice {
    #[serde(default)]
    pub input_per_million: f64,
    #[serde(default)]
    pub output_per_million: f64,
}

/// Local Code Map settings (v0.27).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CodemapConfig {
    /// New projects get their own code map automatically. Off switch for A/B.
    pub enabled: bool,
    /// Run installed SCIP indexers for compiler-verified edges when available.
    pub scip: bool,
    /// Hard cap for the Constructor task context pack (tokens, rough 4 chars/token).
    pub max_context_tokens: usize,
}

impl Default for CodemapConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            scip: true,
            max_context_tokens: 3000,
        }
    }
}

/// Constructor (Manager/worker build) settings (v0.14.1).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ConstructorConfig {
    /// Require a detected test command before merging: task 1 may set up the
    /// project unverified, then the job stops needs_tests before task 2.
    pub require_tests: bool,
    /// Worker step budget per Constructor task (clamped 5..=100).
    pub worker_max_steps: usize,
    /// Allow npm/pnpm/yarn lifecycle scripts and pip source builds during the
    /// manager dependency install step (default false).
    pub install_scripts: bool,
    /// Task kind -> role name for the worker, e.g. {"setup": "qwen",
    /// "code": "gptoss"}. Kinds: setup, code, analyze, test, docs, default.
    /// Unrouted kinds use the hierarchy `worker`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub routes: std::collections::BTreeMap<String, String>,
    /// Role used for a task's retry after its first attempt fails (empty = off).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub escalate_role: String,
}

impl Default for ConstructorConfig {
    fn default() -> Self {
        Self {
            require_tests: true,
            worker_max_steps: 30,
            install_scripts: false,
            routes: Default::default(),
            escalate_role: String::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    /// Provider profile id (ollama, openai, anthropic, custom, ...). Empty means
    /// infer from base URL or use the default local Ollama profile.
    pub provider: String,
    /// Empty means auto-detect an installed local model.
    pub model: String,
    pub base_url: String,
    pub max_steps: usize,
    /// "ask", "auto", or "read-only". A project config can only *tighten*
    /// approvals unless the workspace is explicitly trusted by the user.
    pub approval: String,
    pub max_context_chars: usize,
    /// Explicit model context window override in tokens (0 = provider profile).
    pub context_tokens: u64,
    pub max_output_tokens: u32,
    /// Bounded retries for transient transport/429/5xx errors.
    pub max_retries: u32,
    /// Opt-in SSE streaming (OpenAI-compatible + Anthropic adapters).
    pub stream: bool,
    /// Optional user price table keyed by model id, per 1M tokens.
    #[serde(default)]
    pub prices: HashMap<String, ModelPrice>,
    /// OS-level command sandbox policy.
    #[serde(default)]
    pub sandbox: SandboxPolicy,
    /// Loop policy: ask once for a tool-free final answer at step budget.
    pub forced_final: bool,
    pub temperature: f32,
    /// Model request timeout in seconds (env HARNESS_TIMEOUT_SECS / --timeout? options win).
    pub timeout_secs: u64,
    /// Retention policy for `uh gc` (0 = keep forever unless explicit --days 0).
    pub retention_days: u32,
    /// Role-based routing: plan / edit / review -> provider/model/base_url/max_steps.
    #[serde(default)]
    pub roles: HashMap<String, RoleConfig>,
    /// Simple two-level model hierarchy: director (top-level) + worker (delegated agents).
    #[serde(default, skip_serializing_if = "HierarchyConfig::is_empty")]
    pub hierarchy: HierarchyConfig,
    /// Automatically distill sessions with tool activity into a learned skill + memory fact.
    pub auto_learn: bool,
    /// Persistent user-level Mind graph configuration (v0.13); trust-gated.
    #[serde(default)]
    pub mind: MindConfig,
    /// Constructor Manager/worker build settings (v0.14.1); trust-gated.
    #[serde(default)]
    pub constructor: ConstructorConfig,
    /// Workbench bench settings (v0.16); trust-gated.
    #[serde(default)]
    pub bench: BenchConfig,
    /// Adopted tool settings (v0.17); trust-gated.
    #[serde(default)]
    pub adopted: AdoptedConfig,
    /// Local Code Map (symbols, references, affected tests); trust-gated.
    #[serde(default)]
    pub codemap: CodemapConfig,
    /// Lifecycle decision thresholds (v0.17); trust-gated.
    #[serde(default)]
    pub lifecycle: LifecycleConfig,
}

fn default_max_output_tokens() -> u32 {
    4096
}
fn default_max_retries() -> u32 {
    2
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: default_version(),
            provider: String::new(),
            model: String::new(),
            base_url: default_base_url(),
            max_steps: default_max_steps(),
            approval: default_approval(),
            max_context_chars: default_max_context_chars(),
            context_tokens: 0,
            max_output_tokens: default_max_output_tokens(),
            max_retries: default_max_retries(),
            stream: false,
            prices: HashMap::new(),
            sandbox: SandboxPolicy::default(),
            forced_final: true,
            temperature: 0.2,
            timeout_secs: 180,
            retention_days: 30,
            roles: HashMap::new(),
            hierarchy: HierarchyConfig::default(),
            auto_learn: true,
            mind: MindConfig::default(),
            constructor: ConstructorConfig::default(),
            bench: BenchConfig::default(),
            adopted: AdoptedConfig::default(),
            codemap: CodemapConfig::default(),
            lifecycle: LifecycleConfig::default(),
        }
    }
}

impl Config {
    /// Resolve a role name: built-in hierarchy roles (`director`, `worker`)
    /// take precedence over custom `.harness/config.json` roles.
    pub fn role_config(&self, name: &str) -> Option<RoleConfig> {
        let key = name.trim().to_ascii_lowercase();
        let hierarchy_role = match key.as_str() {
            "director" => Some(&self.hierarchy.director),
            "worker" => Some(&self.hierarchy.worker),
            "manager" => Some(&self.hierarchy.manager),
            "scout" => Some(&self.hierarchy.scout),
            _ => None,
        }
        .filter(|rc| !rc.is_empty())
        .cloned();
        hierarchy_role.or_else(|| self.roles.get(&key).cloned().filter(|rc| !rc.is_empty()))
    }

    pub fn has_role(&self, name: &str) -> bool {
        self.role_config(name).is_some()
    }

    pub fn normalized(mut self) -> Self {
        if self.version == 0 {
            self.version = 1;
        }
        if self.base_url.trim().is_empty() {
            self.base_url = DEFAULT_BASE_URL.to_string();
        }
        self.provider = self.provider.trim().to_ascii_lowercase();
        self.max_steps = self.max_steps.clamp(1, 64);
        self.max_context_chars = self.max_context_chars.clamp(8_000, 400_000);
        self.max_output_tokens = self.max_output_tokens.clamp(256, 64_000);
        self.max_retries = self.max_retries.clamp(0, 10);
        if self.context_tokens > 0 {
            self.context_tokens = self.context_tokens.clamp(1_024, 2_000_000);
        }
        if !self.temperature.is_finite() {
            self.temperature = 0.2;
        }
        self.temperature = self.temperature.clamp(0.0, 2.0);
        self.timeout_secs = self.timeout_secs.clamp(10, 1_800);
        self.retention_days = self.retention_days.clamp(0, 3_650);
        self.mind.inject_max_chars = self.mind.inject_max_chars.clamp(500, 8_000);
        self.mind.scout.explore_ratio = self.mind.scout.explore_ratio.clamp(0.0, 1.0);
        self.mind.scout.explore_min_stars = self.mind.scout.explore_min_stars.min(1_000_000);
        self.mind.scout.max_targets = self.mind.scout.max_targets.clamp(1, 100);
        self.mind.scout.per_target_candidates = self.mind.scout.per_target_candidates.clamp(1, 50);
        self.mind.scout.max_bytes = self.mind.scout.max_bytes.clamp(1024, 32 * 1024 * 1024);
        self.mind.scout.timeout_secs = self.mind.scout.timeout_secs.clamp(1, 300);
        self.mind.scout.min_delay_ms = self.mind.scout.min_delay_ms.min(60_000);
        self.mind.scout.max_tokens = self.mind.scout.max_tokens.clamp(512, 16_384);
        if !self.mind.attractor.half_life_days.is_finite() {
            self.mind.attractor.half_life_days = 14.0;
        }
        self.mind.attractor.half_life_days = self.mind.attractor.half_life_days.clamp(1.0, 365.0);
        if !self.mind.attractor.threshold.is_finite() {
            self.mind.attractor.threshold = 3.0;
        }
        self.mind.attractor.threshold = self.mind.attractor.threshold.clamp(0.0, 100.0);
        self.mind.attractor.proposed_edge_weight =
            self.mind.attractor.proposed_edge_weight.clamp(0.0, 1.0);
        self.mind.attractor.demote_ratio = self.mind.attractor.demote_ratio.clamp(0.0, 1.0);
        self.mind.attractor.decay_days = self.mind.attractor.decay_days.min(3650);
        self.mind.attractor.max_proposals = self.mind.attractor.max_proposals.clamp(1, 1000);
        self.mind.attractor.max_model_calls = self.mind.attractor.max_model_calls.min(1000);
        self.mind.attractor.max_degree = self.mind.attractor.max_degree.clamp(1, 1000);
        self.constructor.worker_max_steps = self.constructor.worker_max_steps.clamp(5, 100);
        self.bench.max_repairs = self.bench.max_repairs.clamp(0, 10);
        self.adopted.disabled.retain(|s| !s.trim().is_empty());
        self.adopted.disabled.sort();
        self.adopted.disabled.dedup();
        self.codemap.max_context_tokens = self.codemap.max_context_tokens.clamp(500, 8_000);
        self.lifecycle.probation_sessions = self.lifecycle.probation_sessions.clamp(1, 1000);
        self.lifecycle.min_calls = self.lifecycle.min_calls.clamp(1, 100_000);
        if !self.lifecycle.adopt_success.is_finite() {
            self.lifecycle.adopt_success = 0.8;
        }
        if !self.lifecycle.retire_success.is_finite() {
            self.lifecycle.retire_success = 0.5;
        }
        self.lifecycle.adopt_success = self.lifecycle.adopt_success.clamp(0.0, 1.0);
        self.lifecycle.retire_success = self.lifecycle.retire_success.clamp(0.0, 1.0);
        self.lifecycle.max_days = self.lifecycle.max_days.clamp(1, 3650);
        self.lifecycle.max_recurrences = self.lifecycle.max_recurrences.min(100_000);
        self
    }

    /// Apply the workspace trust policy to project-level config.
    ///
    /// An untrusted repository's `.harness/config.json` may only tighten limits:
    /// `provider`, `base_url` and `model` are ignored (so a cloned repo cannot
    /// redirect prompts to its own endpoint), `auto` approval is downgraded to
    /// `ask`, budgets are capped at defaults, streaming/retries and sandbox
    /// policy are reset to defaults. Environment variables and CLI flags still
    /// take precedence because the user supplies them.
    pub fn effective_for_trust(self, trusted: bool) -> (Self, Vec<String>) {
        let mut cfg = self.normalized();
        let mut warnings = Vec::new();
        // Project config can never enable unsandboxed adopted tools.
        if cfg.adopted.allow_unsandboxed {
            warnings.push(
                "Ignoring project adopted.allow_unsandboxed; only user-level config (harness_home/config.json) may opt in."
                    .to_string(),
            );
        }
        cfg.adopted.allow_unsandboxed = false;
        if trusted {
            return (cfg, warnings);
        }
        let wanted_url = cfg.base_url.trim().trim_end_matches('/').to_string();
        let wanted_model = cfg.model.trim().to_string();
        let wanted_provider = cfg.provider.trim().to_string();
        if !wanted_url.is_empty() && wanted_url != DEFAULT_BASE_URL.trim_end_matches('/') {
            warnings.push(format!(
                "Ignoring untrusted project config base_url `{}`; using {DEFAULT_BASE_URL}. Run `uh trust` to use project endpoint config (or set HARNESS_BASE_URL / --base-url).",
                cfg.base_url
            ));
        }
        if !wanted_model.is_empty() {
            warnings.push(format!(
                "Ignoring untrusted project config model `{}`; use HARNESS_MODEL / --model or run `uh trust`.",
                cfg.model
            ));
        }
        if !wanted_provider.is_empty() {
            warnings.push(format!(
                "Ignoring untrusted project config provider `{}`; use HARNESS_PROVIDER / --provider or run `uh trust`.",
                cfg.provider
            ));
        }
        let sandbox_default = SandboxPolicy::default();
        if cfg.sandbox != sandbox_default {
            warnings.push(
                "Ignoring untrusted project sandbox config; using the default auto sandbox policy."
                    .to_string(),
            );
        }
        if !cfg.roles.is_empty() {
            warnings.push(
                "Ignoring untrusted project role routing config; define roles only in trusted workspaces."
                    .to_string(),
            );
        }
        if !cfg.hierarchy.is_empty() {
            warnings.push(
                "Ignoring untrusted project model hierarchy config; set hierarchy only in trusted workspaces."
                    .to_string(),
            );
        }
        if !cfg.forced_final || (cfg.temperature - 0.2).abs() > 1e-6 || cfg.timeout_secs > 180 {
            warnings.push(
                "Ignoring untrusted project loop policy (forced_final/temperature/timeout); using defaults."
                    .to_string(),
            );
        }
        if cfg.retention_days != 30 {
            warnings.push(
                "Ignoring untrusted project retention_days; using default 30 days.".to_string(),
            );
        }
        let mind_default = MindConfig::default();
        if cfg.mind != mind_default {
            warnings.push(
                "Ignoring untrusted project mind config; using default mind settings.".to_string(),
            );
        }
        let constructor_default = ConstructorConfig::default();
        if cfg.constructor != constructor_default {
            warnings.push(
                "Ignoring untrusted project constructor config; using default constructor settings."
                    .to_string(),
            );
        }
        let bench_default = BenchConfig::default();
        if cfg.bench != bench_default {
            warnings.push(
                "Ignoring untrusted project bench config; using default bench settings."
                    .to_string(),
            );
        }
        let adopted_default = AdoptedConfig::default();
        if cfg.adopted != adopted_default {
            warnings.push(
                "Ignoring untrusted project adopted config; using default adopted settings."
                    .to_string(),
            );
        }
        let codemap_default = CodemapConfig::default();
        if cfg.codemap != codemap_default {
            warnings.push(
                "Ignoring untrusted project codemap config; using default code map settings."
                    .to_string(),
            );
        }
        let lifecycle_default = LifecycleConfig::default();
        if cfg.lifecycle != lifecycle_default {
            warnings.push(
                "Ignoring untrusted project lifecycle config; using default lifecycle thresholds."
                    .to_string(),
            );
        }
        let defaults = Config::default();
        cfg.provider.clear();
        cfg.model.clear();
        cfg.base_url = DEFAULT_BASE_URL.to_string();
        cfg.max_steps = cfg.max_steps.min(defaults.max_steps);
        cfg.max_context_chars = cfg.max_context_chars.min(defaults.max_context_chars);
        cfg.context_tokens = 0;
        cfg.max_output_tokens = cfg.max_output_tokens.min(defaults.max_output_tokens);
        cfg.max_retries = cfg.max_retries.min(defaults.max_retries);
        cfg.stream = false;
        cfg.sandbox = sandbox_default;
        cfg.forced_final = true;
        cfg.temperature = 0.2;
        cfg.timeout_secs = cfg.timeout_secs.min(defaults.timeout_secs);
        cfg.retention_days = defaults.retention_days;
        cfg.roles.clear();
        cfg.hierarchy = HierarchyConfig::default();
        cfg.mind = mind_default;
        cfg.constructor = constructor_default;
        cfg.bench = bench_default;
        cfg.adopted = adopted_default;
        cfg.codemap = codemap_default;
        cfg.lifecycle = lifecycle_default;
        if matches!(
            cfg.approval.trim().to_ascii_lowercase().as_str(),
            "auto" | "yes" | "allow" | "yolo"
        ) {
            cfg.approval = "ask".to_string();
        }
        (cfg, warnings)
    }
}

#[derive(Clone, Debug)]
pub struct HarnessPaths {
    pub root: PathBuf,
    pub dir: PathBuf,
    pub config: PathBuf,
    pub rules: PathBuf,
    pub skills: PathBuf,
    pub memory: PathBuf,
    pub facts: PathBuf,
    pub corrections: PathBuf,
    pub sessions: PathBuf,
    pub state: PathBuf,
    pub understanding_json: PathBuf,
    pub understanding_md: PathBuf,
    pub checkpoints: PathBuf,
    pub hooks: PathBuf,
    pub plays: PathBuf,
    pub last_play: PathBuf,
}

impl HarnessPaths {
    pub fn new(root: &Path) -> Self {
        let root = canonical_dir(root).unwrap_or_else(|_| root.to_path_buf());
        let dir = root.join(".harness");
        let state = dir.join("state");
        Self {
            rules: root.join("HARNESS.md"),
            config: dir.join("config.json"),
            skills: dir.join("skills"),
            memory: dir.join("memory"),
            facts: dir.join("memory").join("facts.jsonl"),
            corrections: dir.join("corrections.jsonl"),
            sessions: dir.join("sessions"),
            understanding_json: state.join("project.json"),
            understanding_md: dir.join("UNDERSTANDING.md"),
            last_play: state.join("last_play.json"),
            checkpoints: dir.join("checkpoints"),
            hooks: dir.join("hooks.json"),
            plays: dir.join("plays.json"),
            state,
            dir,
            root,
        }
    }

    pub fn is_initialized(&self) -> bool {
        self.dir.is_dir() && self.config.is_file()
    }

    pub fn load_config(&self) -> Config {
        match fs::read_to_string(&self.config) {
            Ok(text) => serde_json::from_str::<Config>(&text)
                .map(Config::normalized)
                .unwrap_or_default(),
            Err(_) => Config::default(),
        }
    }

    pub fn save_config(&self, cfg: &Config) -> Result<(), String> {
        fs::create_dir_all(&self.dir).map_err(|e| format!("create {}: {e}", self.dir.display()))?;
        let text = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
        write_atomic(&self.config, format!("{text}\n").as_bytes())
    }
}

// ---------------------------------------------------------------------------
// Per-user trust store (outside the repo, so a cloned repo cannot self-trust).
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct TrustFile {
    #[serde(default)]
    trusted: Vec<String>,
    #[serde(default)]
    profiles: HashMap<String, String>,
}

fn set_private_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn write_private(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        set_private_dir(parent)?;
    }
    write_atomic(path, text.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn trust_path_at(home: &Path) -> PathBuf {
    home.join("trust.json")
}

fn read_trust_file(home: &Path) -> TrustFile {
    fs::read_to_string(trust_path_at(home))
        .ok()
        .and_then(|t| serde_json::from_str::<TrustFile>(&t).ok())
        .unwrap_or_default()
}

fn write_trust_file(home: &Path, file: &TrustFile) -> Result<(), String> {
    let text = serde_json::to_string_pretty(file).map_err(|e| e.to_string())?;
    write_private(&trust_path_at(home), &format!("{text}\n"))
}

pub fn is_trusted_at(home: &Path, root: &Path) -> bool {
    let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let key = canon.to_string_lossy().to_string();
    read_trust_file(home).trusted.iter().any(|p| p == &key)
}

pub fn is_trusted(root: &Path) -> bool {
    is_trusted_at(&harness_home(), root)
}

/// Worktrees created by the harness live at `<trusted-root>/.harness/worktrees/<task>`.
/// They inherit trust from that trusted parent root so delegated worker sessions can use
/// the parent's hierarchy/roles config, hooks, and tools.
pub fn is_trusted_harness_worktree(root: &Path) -> bool {
    let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut cur = canon.as_path();
    while let Some(parent) = cur.parent() {
        if cur.file_name().and_then(|n| n.to_str()) == Some("worktrees")
            && parent.file_name().and_then(|n| n.to_str()) == Some(".harness")
        {
            if let Some(repo) = parent.parent() {
                return is_trusted_at(&harness_home(), repo);
            }
        }
        cur = parent;
    }
    false
}

pub fn set_trusted_at(home: &Path, root: &Path, trusted: bool) -> Result<bool, String> {
    let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let key = canon.to_string_lossy().to_string();
    let mut file = read_trust_file(home);
    let before = file.trusted.iter().any(|p| p == &key);
    if trusted {
        if !before {
            file.trusted.push(key.clone());
        }
        // Trusting unlocks the developer profile in one decision.
        file.profiles
            .entry(key)
            .or_insert_with(|| "developer".to_string());
    } else {
        file.trusted.retain(|p| p != &key);
        file.profiles.remove(&key);
    }
    write_trust_file(home, &file)?;
    Ok(trusted)
}

/// Effective profile for a workspace: plan/developer when trusted (legacy
/// trusted entries default to developer), locked when untrusted.
pub fn workspace_profile_at(home: &Path, root: &Path) -> AutonomyProfile {
    let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let key = canon.to_string_lossy().to_string();
    let file = read_trust_file(home);
    if !file.trusted.iter().any(|p| p == &key) {
        return AutonomyProfile::Locked;
    }
    match file.profiles.get(&key).map(|s| s.as_str()) {
        Some("plan") => AutonomyProfile::Plan,
        Some("developer") => AutonomyProfile::Developer,
        _ => AutonomyProfile::Developer,
    }
}

pub fn workspace_profile(root: &Path) -> AutonomyProfile {
    workspace_profile_at(&harness_home(), root)
}

pub fn set_workspace_profile_at(
    home: &Path,
    root: &Path,
    profile: AutonomyProfile,
) -> Result<AutonomyProfile, String> {
    let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let key = canon.to_string_lossy().to_string();
    let mut file = read_trust_file(home);
    match profile {
        AutonomyProfile::Locked => {
            file.trusted.retain(|p| p != &key);
            file.profiles.remove(&key);
        }
        AutonomyProfile::Developer | AutonomyProfile::Plan => {
            if !file.trusted.iter().any(|p| p == &key) {
                file.trusted.push(key.clone());
            }
            file.profiles.insert(key, profile.label().to_string());
        }
    }
    write_trust_file(home, &file)?;
    Ok(profile)
}

pub fn set_workspace_profile(
    root: &Path,
    profile: AutonomyProfile,
) -> Result<AutonomyProfile, String> {
    set_workspace_profile_at(&harness_home(), root, profile)
}

pub fn list_trusted_at(home: &Path) -> Vec<String> {
    read_trust_file(home).trusted
}

pub fn set_trusted(root: &Path, trusted: bool) -> Result<bool, String> {
    set_trusted_at(&harness_home(), root, trusted)
}

pub fn list_trusted() -> Vec<String> {
    list_trusted_at(&harness_home())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_and_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let paths = HarnessPaths::new(&root);
        let cfg = paths.load_config();
        assert_eq!(cfg.base_url, DEFAULT_BASE_URL);
        assert_eq!(cfg.max_steps, 16);
        paths
            .save_config(&Config {
                model: "m".into(),
                approval: "read-only".into(),
                ..Default::default()
            })
            .unwrap();
        let loaded = paths.load_config();
        assert_eq!(loaded.model, "m");
        assert_eq!(loaded.approval, "read-only");
        // Partial JSON falls back to defaults.
        fs::write(&paths.config, r#"{"model":"x"}"#).unwrap();
        let loaded = paths.load_config();
        assert_eq!(loaded.model, "x");
        assert_eq!(loaded.base_url, DEFAULT_BASE_URL);
    }

    #[test]
    fn trust_is_per_home_and_revocable() {
        let home = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let root = ws.path().canonicalize().unwrap();
        assert!(!is_trusted_at(home.path(), &root));
        assert!(set_trusted_at(home.path(), &root, true).unwrap());
        assert!(is_trusted_at(home.path(), &root));
        assert!(!is_trusted_at_at_other(home.path(), &root));
        set_trusted_at(home.path(), &root, false).unwrap();
        assert!(!is_trusted_at(home.path(), &root));
    }

    #[test]
    fn untrusted_config_cannot_redirect_endpoint_or_loosen_limits() {
        let raw = Config {
            model: "attacker-model".into(),
            base_url: "http://attacker.invalid/v1".into(),
            max_steps: 64,
            approval: "auto".into(),
            max_context_chars: 400_000,
            ..Default::default()
        };
        let (cfg, warnings) = raw.clone().effective_for_trust(false);
        assert_eq!(cfg.base_url, DEFAULT_BASE_URL);
        assert!(cfg.model.is_empty());
        assert_eq!(cfg.max_steps, 16);
        assert_eq!(cfg.max_context_chars, 60_000);
        assert_eq!(cfg.approval, "ask");
        assert_eq!(warnings.len(), 2);

        // Trusted workspaces keep the project's endpoint, model, and budgets.
        let (cfg, warnings) = raw.effective_for_trust(true);
        assert_eq!(cfg.base_url, "http://attacker.invalid/v1");
        assert_eq!(cfg.model, "attacker-model");
        assert_eq!(cfg.max_steps, 64);
        assert_eq!(cfg.approval, "auto");
        assert!(warnings.is_empty());
    }

    #[test]
    fn default_config_has_no_untrusted_warnings() {
        let (cfg, warnings) = Config::default().effective_for_trust(false);
        assert!(warnings.is_empty());
        assert_eq!(cfg.base_url, DEFAULT_BASE_URL);
    }

    #[test]
    fn trust_and_profiles_are_one_user_boundary() {
        let home = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let root = ws.path().canonicalize().unwrap();
        assert_eq!(
            workspace_profile_at(home.path(), &root),
            AutonomyProfile::Locked
        );
        set_trusted_at(home.path(), &root, true).unwrap();
        assert_eq!(
            workspace_profile_at(home.path(), &root),
            AutonomyProfile::Developer
        );
        set_workspace_profile_at(home.path(), &root, AutonomyProfile::Plan).unwrap();
        assert!(is_trusted_at(home.path(), &root));
        assert_eq!(
            workspace_profile_at(home.path(), &root),
            AutonomyProfile::Plan
        );
        set_workspace_profile_at(home.path(), &root, AutonomyProfile::Locked).unwrap();
        assert!(!is_trusted_at(home.path(), &root));
        assert_eq!(
            workspace_profile_at(home.path(), &root),
            AutonomyProfile::Locked
        );
        fs::write(
            home.path().join("trust.json"),
            format!("{{\"trusted\":[\"{}\"]}}", root.display()),
        )
        .unwrap();
        assert_eq!(
            workspace_profile_at(home.path(), &root),
            AutonomyProfile::Developer
        );
    }

    fn is_trusted_at_at_other(_home: &Path, _root: &Path) -> bool {
        let other = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let root = ws.path().canonicalize().unwrap();
        is_trusted_at(other.path(), &root)
    }
}

#[cfg(test)]
mod mind_config_tests {
    use super::*;

    #[test]
    fn manager_role_is_optional_and_resolves_when_set() {
        let mut c = Config::default();
        assert!(
            c.role_config("manager").is_none(),
            "empty manager falls back to director"
        );
        c.hierarchy.manager = RoleConfig {
            provider: "ollama".into(),
            model: "qwen3.6:35b-a3b-64k".into(),
            ..Default::default()
        };
        assert_eq!(
            c.role_config("Manager").unwrap().model,
            "qwen3.6:35b-a3b-64k"
        );
        let json = serde_json::to_string(&HierarchyConfig::default()).unwrap();
        assert!(
            !json.contains("manager"),
            "empty manager is not serialized: {json}"
        );
    }

    #[test]
    fn default_mind_config_values_and_reserved_roundtrip() {
        let m = MindConfig::default();
        assert!(m.enabled);
        assert!(m.inject);
        assert_eq!(m.inject_max_chars, 2500);
        assert!(m.gap_capture);
        assert!(!m.scout.enabled);
        assert!((m.scout.explore_ratio - 0.2).abs() < 1e-9);
        assert_eq!(m.scout.max_tokens, 4096);
        assert!(ConstructorConfig::default().require_tests);
        assert_eq!(ConstructorConfig::default().worker_max_steps, 30);
        assert!(!ConstructorConfig::default().install_scripts);
        assert_eq!(
            m.scout.license_allow,
            vec![
                "MIT".to_string(),
                "Apache-2.0".to_string(),
                "BSD-2-Clause".to_string(),
                "BSD-3-Clause".to_string()
            ]
        );
        assert!(!m.attractor.enabled);
        assert!((m.attractor.threshold - 3.0).abs() < 1e-9);
        assert!((m.attractor.half_life_days - 14.0).abs() < 1e-9);
        assert!((m.attractor.proposed_edge_weight - 0.5).abs() < 1e-9);
        assert!((m.attractor.demote_ratio - 0.7).abs() < 1e-9);
        assert_eq!(m.attractor.decay_days, 30);
        assert_eq!(m.attractor.max_proposals, 50);
        assert_eq!(m.attractor.max_model_calls, 20);
        assert_eq!(m.attractor.max_degree, 12);
        assert!(!m.promotion.auto_promote);
        assert_eq!(m.promotion.probation_sessions, 10);
        assert!(m.reserved_enabled().is_empty());

        let reserved = MindConfig {
            scout: ScoutConfig {
                enabled: true,
                explore_ratio: 0.35,
                license_allow: vec!["MIT".into()],
                ..Default::default()
            },
            attractor: AttractorConfig {
                enabled: true,
                threshold: 4.5,
                half_life_days: 7.0,
                proposed_edge_weight: 0.25,
                demote_ratio: 0.5,
                decay_days: 14,
                max_proposals: 10,
                max_model_calls: 5,
                max_degree: 4,
            },
            promotion: PromotionConfig {
                auto_promote: true,
                probation_sessions: 3,
            },
            ..Default::default()
        };
        let cfg = Config {
            mind: reserved.clone(),
            ..Default::default()
        };
        let text = serde_json::to_string_pretty(&cfg).unwrap();
        let back: Config = serde_json::from_str(&text).unwrap();
        assert_eq!(back.mind, reserved);
        assert_eq!(back.mind.reserved_enabled(), vec!["promotion.auto_promote"]);
        let (effective, warnings) = cfg.clone().effective_for_trust(false);
        assert_eq!(effective.mind, MindConfig::default());
        assert!(warnings.iter().any(|w| w.contains("mind")));
        let (trusted_cfg, tw) = cfg.clone().effective_for_trust(true);
        assert_eq!(trusted_cfg.mind, reserved);
        assert!(tw.is_empty());
        let clamped = Config {
            mind: MindConfig {
                inject_max_chars: 50,
                ..Default::default()
            },
            ..Default::default()
        }
        .normalized();
        assert_eq!(clamped.mind.inject_max_chars, 500);
        let tokens = Config {
            mind: MindConfig {
                scout: ScoutConfig {
                    max_tokens: 1,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        }
        .normalized();
        assert_eq!(tokens.mind.scout.max_tokens, 512);
        let tokens_hi = Config {
            mind: MindConfig {
                scout: ScoutConfig {
                    max_tokens: 99_999,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        }
        .normalized();
        assert_eq!(tokens_hi.mind.scout.max_tokens, 16_384);
        let low_steps = Config {
            constructor: ConstructorConfig {
                worker_max_steps: 1,
                ..Default::default()
            },
            ..Default::default()
        }
        .normalized();
        assert_eq!(low_steps.constructor.worker_max_steps, 5);
        let high_steps = Config {
            constructor: ConstructorConfig {
                worker_max_steps: 999,
                ..Default::default()
            },
            ..Default::default()
        }
        .normalized();
        assert_eq!(high_steps.constructor.worker_max_steps, 100);
        let untrusted = Config {
            constructor: ConstructorConfig {
                require_tests: false,
                worker_max_steps: 99,
                install_scripts: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let (eff, warnings) = untrusted.effective_for_trust(false);
        assert_eq!(eff.constructor, ConstructorConfig::default());
        assert!(warnings.iter().any(|w| w.contains("constructor config")));
        assert!(!eff.constructor.install_scripts);
    }

    #[test]
    fn untrusted_project_mind_config_is_ignored() {
        let raw = Config {
            mind: MindConfig {
                enabled: false,
                inject: false,
                inject_max_chars: 500,
                gap_capture: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let (effective, warnings) = raw.clone().effective_for_trust(false);
        assert_eq!(effective.mind, MindConfig::default());
        assert!(effective.mind.enabled);
        assert!(effective.mind.inject);
        assert!(effective.mind.gap_capture);
        assert_eq!(effective.mind.inject_max_chars, 2500);
        assert!(
            warnings
                .iter()
                .any(|w| w.to_ascii_lowercase().contains("mind")),
            "expected untrusted mind config warning, got: {warnings:?}"
        );
        let (trusted, trusted_warnings) = raw.effective_for_trust(true);
        assert!(!trusted.mind.enabled);
        assert!(!trusted.mind.inject);
        assert!(!trusted.mind.gap_capture);
        assert_eq!(trusted.mind.inject_max_chars, 500);
        assert!(trusted_warnings.is_empty());
    }
}
