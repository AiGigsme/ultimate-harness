//! Data model for the `uh company` add-on (M0).
//!
//! Ported semantically from Flywheel's schema (`packages/db/src/schema.ts`) into
//! serde structs stored in one locked JSON state file per company.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

fn one() -> u32 {
    1
}
fn default_concurrency() -> u32 {
    5
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    Agent,
    #[default]
    User,
    System,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Actor {
    pub kind: ActorKind,
    pub id: String,
}

impl Actor {
    pub fn agent(id: &str) -> Self {
        Self {
            kind: ActorKind::Agent,
            id: id.to_string(),
        }
    }
    pub fn user(id: &str) -> Self {
        Self {
            kind: ActorKind::User,
            id: id.to_string(),
        }
    }
    pub fn label(&self) -> String {
        match self.kind {
            ActorKind::Agent => format!("agent:{}", self.id),
            ActorKind::User => format!("user:{}", self.id),
            ActorKind::System => "system".to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    #[default]
    Active,
    Paused,
    Retired,
    PendingApproval,
}

impl AgentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentStatus::Active => "active",
            AgentStatus::Paused => "paused",
            AgentStatus::Retired => "retired",
            AgentStatus::PendingApproval => "pending_approval",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrustPreset {
    #[default]
    Standard,
    LowTrustReview,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AgentHarness {
    pub kind: String,
    pub config: Value,
}

impl Default for AgentHarness {
    fn default() -> Self {
        Self {
            kind: "uh_local".to_string(),
            config: json!({}),
        }
    }
}

impl AgentHarness {
    pub fn str_config(&self, key: &str) -> Option<&str> {
        self.config.get(key).and_then(|v| v.as_str())
    }
    pub fn bool_config(&self, key: &str) -> Option<bool> {
        self.config.get(key).and_then(|v| v.as_bool())
    }
    pub fn u64_config(&self, key: &str) -> Option<u64> {
        self.config.get(key).and_then(|v| v.as_u64())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Heartbeat {
    pub enabled: bool,
    pub interval_sec: u64,
    pub wake_on_demand: bool,
    pub max_concurrent_runs: u32,
    pub skip_timer_when_no_actionable_work: bool,
    pub max_daily_runs: Option<u32>,
    pub max_daily_cost_cents: Option<f64>,
}

impl Default for Heartbeat {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_sec: 0,
            wake_on_demand: true,
            max_concurrent_runs: default_concurrency(),
            skip_timer_when_no_actionable_work: true,
            max_daily_runs: None,
            max_daily_cost_cents: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub role: String,
    pub title: String,
    pub charter: String,
    pub status: AgentStatus,
    pub harness: AgentHarness,
    pub heartbeat: Heartbeat,
    pub trust_preset: TrustPreset,
    pub claims: Vec<String>,
    pub pause_reason: Option<String>,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub created_ms: u64,
}

impl Default for Agent {
    fn default() -> Self {
        let now = crate::util::utc_now_iso();
        Self {
            id: String::new(),
            name: String::new(),
            role: "general".to_string(),
            title: String::new(),
            charter: String::new(),
            status: AgentStatus::Active,
            harness: AgentHarness::default(),
            heartbeat: Heartbeat::default(),
            trust_preset: TrustPreset::Standard,
            claims: crate::company::claims::standard_claims(),
            pause_reason: None,
            last_error: None,
            created_at: now.clone(),
            updated_at: now,
            created_ms: crate::company::ids::now_ms(),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Triage,
    Backlog,
    Scheduled,
    #[default]
    Todo,
    InProgress,
    InReview,
    Blocked,
    Done,
    Cancelled,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Triage => "triage",
            TaskStatus::Backlog => "backlog",
            TaskStatus::Scheduled => "scheduled",
            TaskStatus::Todo => "todo",
            TaskStatus::InProgress => "in_progress",
            TaskStatus::InReview => "in_review",
            TaskStatus::Blocked => "blocked",
            TaskStatus::Done => "done",
            TaskStatus::Cancelled => "cancelled",
        }
    }
    pub fn parse(s: &str) -> Result<Self, String> {
        Ok(match s.trim() {
            "triage" => TaskStatus::Triage,
            "backlog" => TaskStatus::Backlog,
            "scheduled" => TaskStatus::Scheduled,
            "todo" => TaskStatus::Todo,
            "in_progress" => TaskStatus::InProgress,
            "in_review" => TaskStatus::InReview,
            "blocked" => TaskStatus::Blocked,
            "done" => TaskStatus::Done,
            "cancelled" | "canceled" => TaskStatus::Cancelled,
            other => return Err(format!("unknown task status `{other}`")),
        })
    }
    pub fn is_open(self) -> bool {
        !matches!(self, TaskStatus::Done | TaskStatus::Cancelled)
    }
    pub fn is_actionable(self) -> bool {
        matches!(self, TaskStatus::Todo | TaskStatus::InProgress)
    }
}

impl std::fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Checkout {
    pub agent_id: String,
    pub since_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Task {
    pub id: String,
    pub identifier: String,
    pub title: String,
    pub description: String,
    pub status: TaskStatus,
    pub priority: u8,
    pub assignee: Option<Actor>,
    pub parent_task_id: Option<String>,
    pub work_product_id: Option<String>,
    pub stage_key: Option<String>,
    pub blocked_by_task_ids: Vec<String>,
    pub blocked_reason: Option<String>,
    pub review_of_task_id: Option<String>,
    pub review_summary: Option<String>,
    pub review_decision: Option<String>,
    pub routine_id: Option<String>,
    pub resolution: Option<String>,
    pub checkout: Option<Checkout>,
    pub skill: Option<String>,
    pub document_ids: Vec<String>,
    pub starts_at_ms: Option<u64>,
    pub created_by: Actor,
    pub created_at: String,
    pub updated_at: String,
    pub created_ms: u64,
    pub updated_ms: u64,
}

impl Default for Task {
    fn default() -> Self {
        let now = crate::util::utc_now_iso();
        Self {
            id: String::new(),
            identifier: String::new(),
            title: String::new(),
            description: String::new(),
            status: TaskStatus::Todo,
            priority: 0,
            assignee: None,
            parent_task_id: None,
            work_product_id: None,
            stage_key: None,
            blocked_by_task_ids: Vec::new(),
            blocked_reason: None,
            review_of_task_id: None,
            review_summary: None,
            review_decision: None,
            routine_id: None,
            resolution: None,
            checkout: None,
            skill: None,
            document_ids: Vec::new(),
            starts_at_ms: None,
            created_by: Actor::user("operator"),
            created_at: now.clone(),
            updated_at: now,
            created_ms: crate::company::ids::now_ms(),
            updated_ms: crate::company::ids::now_ms(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Comment {
    pub id: String,
    pub task_id: String,
    pub run_id: Option<String>,
    pub author: Actor,
    pub body: String,
    pub created_at: String,
    pub created_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Activity {
    pub id: String,
    pub task_id: Option<String>,
    pub run_id: Option<String>,
    pub actor: Actor,
    pub kind: String,
    pub data: Value,
    pub created_at: String,
    pub created_ms: u64,
}

impl Default for Actor {
    fn default() -> Self {
        Actor::user("operator")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct FieldDef {
    pub key: String,
    pub name: String,
    pub kind: String,
    pub required: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct StageDef {
    pub key: String,
    pub name: String,
    pub description: String,
    pub owner_agent_id: Option<String>,
    pub skill: Option<String>,
    pub next: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WorkProductType {
    pub id: String,
    pub key: String,
    pub name: String,
    pub description: String,
    pub fields: Vec<FieldDef>,
    pub stages: Vec<StageDef>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum WpStatus {
    #[default]
    Open,
    Done,
    Stopped,
}

impl WpStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            WpStatus::Open => "open",
            WpStatus::Done => "done",
            WpStatus::Stopped => "stopped",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WpHistoryEvent {
    pub at: String,
    pub kind: String,
    pub note: String,
    pub actor: Actor,
    pub run_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkProduct {
    pub id: String,
    pub type_id: String,
    pub title: String,
    pub fields: Value,
    pub stage_key: String,
    pub status: WpStatus,
    pub history: Vec<WpHistoryEvent>,
    pub created_at: String,
    pub updated_at: String,
    pub created_ms: u64,
    pub updated_ms: u64,
}

impl Default for WorkProduct {
    fn default() -> Self {
        let now = crate::util::utc_now_iso();
        Self {
            id: String::new(),
            type_id: String::new(),
            title: String::new(),
            fields: json!({}),
            stage_key: String::new(),
            status: WpStatus::Open,
            history: Vec::new(),
            created_at: now.clone(),
            updated_at: now,
            created_ms: crate::company::ids::now_ms(),
            updated_ms: crate::company::ids::now_ms(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DocRevision {
    pub id: String,
    pub revision: u32,
    pub title: String,
    pub body: String,
    pub note: String,
    pub created_at: String,
    pub created_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Document {
    pub id: String,
    pub owner_kind: String,
    pub owner_id: String,
    pub key: String,
    pub title: String,
    pub body: String,
    pub revision: u32,
    pub revision_id: String,
    pub revisions: Vec<DocRevision>,
    pub last_operation_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub created_ms: u64,
    pub updated_ms: u64,
}

impl Default for Document {
    fn default() -> Self {
        let now = crate::util::utc_now_iso();
        Self {
            id: String::new(),
            owner_kind: "task".to_string(),
            owner_id: String::new(),
            key: String::new(),
            title: String::new(),
            body: String::new(),
            revision: 0,
            revision_id: String::new(),
            revisions: Vec::new(),
            last_operation_id: None,
            created_at: now.clone(),
            updated_at: now,
            created_ms: crate::company::ids::now_ms(),
            updated_ms: crate::company::ids::now_ms(),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum InteractionKind {
    #[default]
    Question,
    Approval,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum InteractionStatus {
    #[default]
    Pending,
    Answered,
    Approved,
    Denied,
    Withdrawn,
}

impl InteractionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            InteractionStatus::Pending => "pending",
            InteractionStatus::Answered => "answered",
            InteractionStatus::Approved => "approved",
            InteractionStatus::Denied => "denied",
            InteractionStatus::Withdrawn => "withdrawn",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct InboxMessage {
    pub id: String,
    pub author: Actor,
    pub body: String,
    pub created_at: String,
    pub created_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct InboxInteraction {
    pub id: String,
    pub kind: InteractionKind,
    pub agent_id: String,
    pub task_id: Option<String>,
    pub run_id: Option<String>,
    pub title: String,
    pub body: String,
    pub questions: Option<Value>,
    pub messages: Vec<InboxMessage>,
    pub status: InteractionStatus,
    pub answer: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub created_ms: u64,
    pub answered_ms: Option<u64>,
}

impl Default for InboxInteraction {
    fn default() -> Self {
        let now = crate::util::utc_now_iso();
        Self {
            id: String::new(),
            kind: InteractionKind::Question,
            agent_id: String::new(),
            task_id: None,
            run_id: None,
            title: String::new(),
            body: String::new(),
            questions: None,
            messages: Vec::new(),
            status: InteractionStatus::Pending,
            answer: None,
            created_at: now.clone(),
            updated_at: now,
            created_ms: crate::company::ids::now_ms(),
            answered_ms: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum WakeStatus {
    #[default]
    Pending,
    Deferred,
    Claimed,
    Done,
    Refused,
    Dropped,
}

impl WakeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            WakeStatus::Pending => "pending",
            WakeStatus::Deferred => "deferred",
            WakeStatus::Claimed => "claimed",
            WakeStatus::Done => "done",
            WakeStatus::Refused => "refused",
            WakeStatus::Dropped => "dropped",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Wake {
    pub id: String,
    pub agent_id: String,
    pub task_id: Option<String>,
    pub reason: String,
    pub status: WakeStatus,
    pub idempotency_key: String,
    pub note: Option<String>,
    pub not_before_ms: Option<u64>,
    pub created_at: String,
    pub updated_at: String,
    pub created_ms: u64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    #[default]
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            RunStatus::Queued => "queued",
            RunStatus::Running => "running",
            RunStatus::Completed => "completed",
            RunStatus::Failed => "failed",
            RunStatus::Cancelled => "cancelled",
        }
    }
    pub fn is_active(self) -> bool {
        matches!(self, RunStatus::Queued | RunStatus::Running)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RunUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub cache_write_tokens: u64,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub billing: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Run {
    pub id: String,
    pub agent_id: String,
    pub task_id: Option<String>,
    pub wake_id: Option<String>,
    pub wake_reason: String,
    pub status: RunStatus,
    pub outcome: Option<String>,
    pub harness: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub session_id: Option<String>,
    pub usage: RunUsage,
    pub cost_cents: f64,
    pub billed_cents: f64,
    pub cost_status: Option<String>,
    pub summary: Option<String>,
    pub failure_code: Option<String>,
    pub failure_message: Option<String>,
    pub key_hash: Option<String>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub created_ms: u64,
    pub started_ms: Option<u64>,
    pub finished_ms: Option<u64>,
}

impl Default for Run {
    fn default() -> Self {
        let now = crate::util::utc_now_iso();
        Self {
            id: String::new(),
            agent_id: String::new(),
            task_id: None,
            wake_id: None,
            wake_reason: "manual".to_string(),
            status: RunStatus::Queued,
            outcome: None,
            harness: "uh_local".to_string(),
            provider: None,
            model: None,
            session_id: None,
            usage: RunUsage::default(),
            cost_cents: 0.0,
            billed_cents: 0.0,
            cost_status: None,
            summary: None,
            failure_code: None,
            failure_message: None,
            key_hash: None,
            created_at: now,
            started_at: None,
            finished_at: None,
            created_ms: crate::company::ids::now_ms(),
            started_ms: None,
            finished_ms: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CostEvent {
    pub id: String,
    pub run_id: Option<String>,
    pub agent_id: Option<String>,
    pub task_id: Option<String>,
    pub provider: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub cache_write_tokens: u64,
    pub cost_cents: f64,
    pub billed_cents: f64,
    pub status: String,
    pub occurred_at: String,
    pub occurred_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct BudgetPolicy {
    pub id: String,
    pub scope: String,
    pub window: String,
    pub limit_cents: f64,
    pub hard_stop: bool,
    pub active: bool,
}

impl Default for BudgetPolicy {
    fn default() -> Self {
        Self {
            id: String::new(),
            scope: "company".to_string(),
            window: "month".to_string(),
            limit_cents: 2500.0,
            hard_stop: true,
            active: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Skill {
    pub slug: String,
    pub description: String,
    pub body: String,
    pub version: u32,
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    pub id: String,
    pub text: String,
    pub active: bool,
    pub created_at: String,
}

impl Default for Rule {
    fn default() -> Self {
        Self {
            id: String::new(),
            text: String::new(),
            active: true,
            created_at: crate::util::utc_now_iso(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Company {
    pub name: String,
    pub slug: String,
    pub task_key: String,
    pub next_task_number: u64,
    pub created_at: String,
    pub updated_at: String,
}

impl Default for Company {
    fn default() -> Self {
        let now = crate::util::utc_now_iso();
        Self {
            name: "My company".to_string(),
            slug: "default".to_string(),
            task_key: "COMPANY".to_string(),
            next_task_number: 1,
            created_at: now.clone(),
            updated_at: now,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Measure {
    pub id: String,
    pub key: String,
    pub name: String,
    pub unit: String,
    pub better: String,
    pub description: String,
    pub source: String,
    pub created_at: String,
    pub created_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct NorthStar {
    pub id: String,
    pub statement: String,
    pub body: String,
    pub measure_keys: Vec<String>,
    pub active: bool,
    pub created_at: String,
    pub updated_at: String,
    pub created_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Reading {
    pub id: String,
    pub measure_key: String,
    pub value: f64,
    pub read_at: String,
    pub read_at_ms: u64,
    pub task_id: Option<String>,
    pub work_product_id: Option<String>,
    pub choice_value: Option<String>,
    pub sample_size: Option<u64>,
    pub run_id: Option<String>,
    pub agent_id: Option<String>,
    pub created_at: String,
    pub created_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Goal {
    pub id: String,
    pub measure_key: String,
    pub title: String,
    pub start_value: Option<f64>,
    pub target: f64,
    pub start_on: String,
    pub end_on: String,
    pub approach: String,
    pub reason: String,
    pub status: String,
    pub created_by_agent_id: Option<String>,
    pub decision_reason: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub decided_at: Option<String>,
    pub created_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Experiment {
    pub id: String,
    pub question: String,
    pub choice_field: String,
    pub values: Vec<String>,
    pub measure_key: String,
    pub expected: String,
    pub review_on: String,
    pub started_at: String,
    pub started_ms: u64,
    pub owner_agent_id: String,
    pub status: String,
    pub decision_result: Option<String>,
    pub chosen_value: Option<String>,
    pub decided_at: Option<String>,
    pub review_task_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub created_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Routine {
    pub id: String,
    pub name: String,
    pub instructions: String,
    pub agent_id: String,
    pub task_title: Option<String>,
    pub enabled: bool,
    pub trigger_kind: String,
    pub interval_seconds: u64,
    pub cron: String,
    pub timezone: String,
    pub skills: Vec<String>,
    pub document_ids: Vec<String>,
    pub next_run_ms: u64,
    pub last_run_ms: Option<u64>,
    pub last_task_id: Option<String>,
    pub reason: String,
    pub created_by: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub created_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RoutineRun {
    pub id: String,
    pub routine_id: String,
    pub task_id: Option<String>,
    pub outcome: String,
    pub reason: String,
    pub created_at: String,
    pub created_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct CompanyState {
    #[serde(default = "one")]
    pub version: u32,
    pub company: Company,
    pub agents: Vec<Agent>,
    pub tasks: Vec<Task>,
    pub comments: Vec<Comment>,
    pub activities: Vec<Activity>,
    pub work_product_types: Vec<WorkProductType>,
    pub work_products: Vec<WorkProduct>,
    pub documents: Vec<Document>,
    pub inbox: Vec<InboxInteraction>,
    pub wakes: Vec<Wake>,
    pub runs: Vec<Run>,
    pub cost_events: Vec<CostEvent>,
    pub budgets: Vec<BudgetPolicy>,
    pub skills: Vec<Skill>,
    pub rules: Vec<Rule>,
    pub measures: Vec<Measure>,
    pub readings: Vec<Reading>,
    pub north_stars: Vec<NorthStar>,
    pub goals: Vec<Goal>,
    pub experiments: Vec<Experiment>,
    pub routines: Vec<Routine>,
    pub routine_runs: Vec<RoutineRun>,
}

impl Default for CompanyState {
    fn default() -> Self {
        Self {
            version: 1,
            company: Company::default(),
            agents: Vec::new(),
            tasks: Vec::new(),
            comments: Vec::new(),
            activities: Vec::new(),
            work_product_types: Vec::new(),
            work_products: Vec::new(),
            documents: Vec::new(),
            inbox: Vec::new(),
            wakes: Vec::new(),
            runs: Vec::new(),
            cost_events: Vec::new(),
            budgets: Vec::new(),
            skills: Vec::new(),
            rules: Vec::new(),
            measures: Vec::new(),
            readings: Vec::new(),
            north_stars: Vec::new(),
            goals: Vec::new(),
            experiments: Vec::new(),
            routines: Vec::new(),
            routine_runs: Vec::new(),
        }
    }
}

impl CompanyState {
    pub fn agent(&self, id: &str) -> Option<&Agent> {
        self.agents
            .iter()
            .find(|a| a.id == id || a.name.eq_ignore_ascii_case(id))
    }
    pub fn agent_mut(&mut self, id: &str) -> Option<&mut Agent> {
        self.agents
            .iter_mut()
            .find(|a| a.id == id || a.name.eq_ignore_ascii_case(id))
    }
    pub fn task(&self, id: &str) -> Option<&Task> {
        self.tasks
            .iter()
            .find(|t| t.id == id || t.identifier.eq_ignore_ascii_case(id))
    }
    pub fn task_mut(&mut self, id: &str) -> Option<&mut Task> {
        self.tasks
            .iter_mut()
            .find(|t| t.id == id || t.identifier.eq_ignore_ascii_case(id))
    }
    pub fn work_product(&self, id: &str) -> Option<&WorkProduct> {
        self.work_products.iter().find(|w| w.id == id)
    }
    pub fn work_product_mut(&mut self, id: &str) -> Option<&mut WorkProduct> {
        self.work_products.iter_mut().find(|w| w.id == id)
    }
    pub fn wp_type(&self, key_or_id: &str) -> Option<&WorkProductType> {
        self.work_product_types
            .iter()
            .find(|t| t.id == key_or_id || t.key == key_or_id)
    }
    pub fn document(&self, id: &str) -> Option<&Document> {
        self.documents.iter().find(|d| d.id == id)
    }
    pub fn document_mut(&mut self, id: &str) -> Option<&mut Document> {
        self.documents.iter_mut().find(|d| d.id == id)
    }
    pub fn measure(&self, key_or_id: &str) -> Option<&Measure> {
        self.measures
            .iter()
            .find(|m| m.key == key_or_id || m.id == key_or_id)
    }
    pub fn active_north_star(&self) -> Option<&NorthStar> {
        self.north_stars.iter().rev().find(|n| n.active)
    }
}

/// Seed state for a freshly initialized company.
pub fn seed_state(name: &str, slug: &str, task_key: &str) -> CompanyState {
    let mut st = CompanyState::default();
    st.company.name = name.to_string();
    st.company.slug = slug.to_string();
    st.company.task_key = task_key.to_string();
    st.budgets.push(BudgetPolicy {
        id: crate::company::ids::new_id("bgt"),
        scope: "company".to_string(),
        window: "month".to_string(),
        limit_cents: 2500.0,
        hard_stop: true,
        active: true,
    });
    st.work_product_types.push(WorkProductType {
        id: crate::company::ids::new_id("wpt"),
        key: "deliverable".to_string(),
        name: "Deliverable".to_string(),
        description: "A finished piece of work with a draft and final stage.".to_string(),
        fields: Vec::new(),
        stages: vec![
            StageDef {
                key: "draft".to_string(),
                name: "Draft".to_string(),
                description: "Write the deliverable.".to_string(),
                owner_agent_id: None,
                skill: None,
                next: vec!["final".to_string()],
            },
            StageDef {
                key: "final".to_string(),
                name: "Final".to_string(),
                description: "Finalize and deliver.".to_string(),
                owner_agent_id: None,
                skill: None,
                next: Vec::new(),
            },
        ],
    });
    st.skills.push(Skill {
        slug: "starting-and-ending-a-task".to_string(),
        description: "How to start a task, report progress and finish it cleanly.".to_string(),
        body: "Read the task and its context before acting. Check out the task when you start. Post short progress comments for work that takes more than one step. When the work is done, call flywheel_update_task with status done and a one-sentence resolution. If blocked, call flywheel_block_task or comment what is missing.".to_string(),
        version: 1,
        updated_at: crate::util::utc_now_iso(),
    });
    st.skills.push(Skill {
        slug: "handing-work-to-another-agent".to_string(),
        description: "When and how to delegate work with create_task.".to_string(),
        body: "Use flywheel_create_task for work that belongs to another agent or that is a separate step. Give a clear title and description with acceptance criteria. Assign it with assigneeAgentId when another agent should own it; the server wakes that agent. Prefer one well-scoped task over many vague ones.".to_string(),
        version: 1,
        updated_at: crate::util::utc_now_iso(),
    });
    st.skills.push(Skill {
        slug: "memory-protocol".to_string(),
        description: "How to write documents and deliverables the team can find later.".to_string(),
        body: "Keep durable findings in documents (flywheel_upsert_document / flywheel_edit_document) under a stable key. Put the actual deliverable in the work product deliverable with flywheel_write_deliverable. Write facts the next agent needs, not a transcript. Update an existing document instead of creating duplicates.".to_string(),
        version: 1,
        updated_at: crate::util::utc_now_iso(),
    });
    st
}
