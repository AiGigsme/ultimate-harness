//! P0 company tool catalog (Flywheel names) and in-process dispatch.
//!
//! Tools are exposed to models as `flywheel_<name>` and to MCP clients with the
//! same names, matching Flywheel's `<prefix>_<tool>` convention. Every handler
//! validates claims, mutates the company store under its lock, and records an
//! audit entry for writes (including refusals).

use crate::company::claims::holds_claims;
use crate::company::model::{
    Actor, ActorKind, Agent, AgentStatus, CompanyState, DocRevision, Document, Experiment, Goal,
    InboxInteraction, InboxMessage, InteractionKind, InteractionStatus, Measure, Reading, Routine,
    StageDef, Task, TaskStatus, WorkProduct, WorkProductType, WpHistoryEvent, WpStatus,
};
use crate::company::store::CompanyStore;
use crate::tools::{ToolDefinition, ToolResult};
use crate::util::{utc_now_iso, write_atomic};
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct AgentBinding {
    pub home: PathBuf,
    pub run_id: String,
    pub agent_id: String,
    pub task_id: Option<String>,
    pub claims: Vec<String>,
}

#[derive(Clone, Copy, Debug)]
pub struct ToolSpec {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub side_effect: &'static str,
    pub claims: &'static [&'static str],
}

fn obj(props: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": props,
        "required": required,
    })
}

const NO_CLAIMS: &[&str] = &[];
const DISCOVERY_AGENTS: &[&str] = &["discovery:agents:read"];
const DISCOVERY_TASKS: &[&str] = &["discovery:tasks:read"];
const APPROVAL_REQUEST: &[&str] = &["governance:approvals:request"];
const DELEGATION_ASSIGN: &[&str] = &["delegation:tasks:assign"];

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "me",
            title: "Who am I",
            description: "Who you are: your name, charter, run, task and claims.",
            side_effect: "read",
            claims: DISCOVERY_AGENTS,
        },
        ToolSpec {
            name: "inbox",
            title: "My inbox",
            description: "Your assigned todo and in-progress tasks with blockers.",
            side_effect: "read",
            claims: DISCOVERY_TASKS,
        },
        ToolSpec {
            name: "list_agents",
            title: "List agents",
            description: "Everyone in the company.",
            side_effect: "read",
            claims: DISCOVERY_AGENTS,
        },
        ToolSpec {
            name: "get_agent",
            title: "Get agent",
            description: "One agent by id.",
            side_effect: "read",
            claims: DISCOVERY_AGENTS,
        },
        ToolSpec {
            name: "list_tasks",
            title: "List tasks",
            description: "Tasks with optional status, assignee, parent, text and blocked filters.",
            side_effect: "read",
            claims: DISCOVERY_TASKS,
        },
        ToolSpec {
            name: "get_task",
            title: "Get task",
            description: "A task with its subtasks, blockers and checkout.",
            side_effect: "read",
            claims: DISCOVERY_TASKS,
        },
        ToolSpec {
            name: "get_task_context",
            title: "Task context",
            description: "The bound task in one read: task, thread, documents and work product details.",
            side_effect: "read",
            claims: DISCOVERY_TASKS,
        },
        ToolSpec {
            name: "list_comments",
            title: "List comments",
            description: "The task's thread: comments and activity, oldest first.",
            side_effect: "read",
            claims: DISCOVERY_TASKS,
        },
        ToolSpec {
            name: "list_documents",
            title: "List documents",
            description: "Documents on a task, agent or the company (no bodies).",
            side_effect: "read",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "get_document",
            title: "Get document",
            description: "A document with its body, or outline/section.",
            side_effect: "read",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "create_task",
            title: "Create task",
            description: "Create a task (subtask of your task by default), optionally assigned to another agent; wakes that agent.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "update_task",
            title: "Update task",
            description: "Change a task's title, description, status (todo, in_progress, done, cancelled), priority or resolution.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "cancel_task",
            title: "Cancel a task",
            description: "Cancel an open task with a reason.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "checkout_task",
            title: "Check out task",
            description: "Claim a task for this run: it becomes yours and moves to in progress.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "release_task",
            title: "Release task",
            description: "Give a task back: in progress returns to todo and the assignee is cleared.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "add_comment",
            title: "Add comment",
            description: "Post a comment on a task's thread.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "report_progress",
            title: "Report progress",
            description: "Post a short progress update on the task.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "upsert_document",
            title: "Write document",
            description: "Create or revise a document by owner kind, owner id and key.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "edit_document",
            title: "Change 1 part of a document",
            description: "Change one part of a document (unique replace or append) as a new revision with a note.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "create_work_product",
            title: "Create work product",
            description: "Create a work product of a type, starting in its first stage; optionally create the first stage task.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "move_work_product",
            title: "Move work product",
            description: "Move a work product to another stage; send-backs need a note; optionally create the stage task.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "list_work_products",
            title: "List work products",
            description: "The company's work products, newest first, with stage and task counts.",
            side_effect: "read",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "get_work_product",
            title: "Get work product",
            description: "One work product with type, fields, stages, owners and tasks.",
            side_effect: "read",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "update_work_product",
            title: "Update work product",
            description: "Change a work product's title or merge field values.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "read_deliverable",
            title: "Read deliverable",
            description: "Read the work product's deliverable document, newest or a chosen revision.",
            side_effect: "read",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "write_deliverable",
            title: "Write deliverable",
            description: "Write a new version of the work product's deliverable with a note.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "list_skills",
            title: "List skills",
            description: "The company's skills with versions.",
            side_effect: "read",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "get_skill",
            title: "Read a skill",
            description: "One skill's full instructions.",
            side_effect: "read",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "use_skill",
            title: "Set the skill of a task",
            description: "Set which skill this task uses.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "ask_user_questions",
            title: "Ask the boss",
            description: "Put a question for a person in the inbox, optionally with choices.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "request_approval",
            title: "Ask for approval",
            description: "Ask a person to approve a decision or output.",
            side_effect: "write",
            claims: APPROVAL_REQUEST,
        },
        ToolSpec {
            name: "schedule_wake",
            title: "Schedule a wake",
            description: "Schedule a timed check on this task (or yourself) after a delay; optionally wait for tasks first.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "block_task",
            title: "Block task",
            description: "Block a task on other tasks or on a person; the block clears and wakes the assignee when resumable.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "request_review",
            title: "Request review",
            description: "Move a task into review; optionally assign a reviewer agent a review task.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "request_task_changes",
            title: "Request task changes",
            description: "Send a reviewed task back to its author with instructions and wake the author.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "hand_over",
            title: "Hand over a deliverable",
            description: "Hand over text, a document or a workspace file to a task and/or work-product deliverable.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "reassign_task",
            title: "Reassign task",
            description: "Hand a task to another agent with a reason; wakes the new assignee.",
            side_effect: "write",
            claims: DELEGATION_ASSIGN,
        },
        ToolSpec {
            name: "reply_to_request",
            title: "Reply in the request conversation",
            description: "Post a follow-up message in an inbox request thread, optionally closing it as answered or withdrawn.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "read_progress",
            title: "Read progress",
            description: "Read task, work-product, agent and run progress with recent activity for deciding what to do next.",
            side_effect: "read",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "create_routine",
            title: "Create a routine",
            description: "Create recurring work on an interval or cron schedule for an agent.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "list_routines",
            title: "List routines",
            description: "Every routine with its agent, schedule, enabled flag and last/next run.",
            side_effect: "read",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "update_routine",
            title: "Change a routine",
            description: "Change a routine's name, instructions, schedule, assignee, skills, documents or enabled flag.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "delete_routine",
            title: "Delete a routine",
            description: "Delete a routine by id.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "write_skill",
            title: "Write a skill",
            description: "Write a new skill or a new version of one (files with SKILL.md frontmatter).",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "edit_skill",
            title: "Change 1 part of a skill",
            description: "Replace or append one part of a skill as a new version.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "read_north_star",
            title: "Read the north star",
            description: "Read the company north star, its measures and current values/trends.",
            side_effect: "read",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "declare_measure",
            title: "Declare a number",
            description: "Declare a measure (key, label, unit, better direction) that readings and goals use.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "record_reading",
            title: "Record a reading",
            description: "Record one value of a measure, optionally tied to a task/work product and choice value.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "set_goal",
            title: "Set a goal",
            description: "Set a measurable goal for a measure between two days.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "list_goals",
            title: "List the goals",
            description: "List goals with their current measure value and latest reading.",
            side_effect: "read",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "change_goal",
            title: "Change a goal",
            description: "Change a goal's target, end day or approach.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "decide_goal",
            title: "End a goal",
            description: "End an active goal as met, missed or dropped with a reason.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "start_experiment",
            title: "Start a test",
            description: "Start a two-value experiment on a choice field against one measure with a review day.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "list_experiments",
            title: "List tests",
            description: "List experiments with median and sample size per value from the start day.",
            side_effect: "read",
            claims: NO_CLAIMS,
        },
        ToolSpec {
            name: "decide_experiment",
            title: "Decide a test",
            description: "Decide a running experiment: kept (with winning value), dropped or extended to a new review day.",
            side_effect: "write",
            claims: NO_CLAIMS,
        },
    ]
}

pub fn spec_for(short_name: &str) -> Option<ToolSpec> {
    specs().into_iter().find(|s| s.name == short_name)
}

fn schema_for(short_name: &str) -> Value {
    let s = |desc: &str| json!({"type": "string", "description": desc});
    let b = |desc: &str| json!({"type": "boolean", "description": desc});
    match short_name {
        "me" | "inbox" | "list_agents" | "list_skills" => obj(json!({}), &[]),
        "get_agent" => obj(json!({"agentId": s("Agent id or name")}), &["agentId"]),
        "get_task" | "cancel_task" => obj(
            json!({
                "taskId": s("Task id or identifier (default: your bound task)"),
                "reason": s("Why the task is cancelled"),
            }),
            if short_name == "cancel_task" {
                &["reason"]
            } else {
                &[]
            },
        ),
        "get_task_context" | "list_comments" | "release_task" | "list_documents" => obj(
            json!({
                "taskId": s("Task id or identifier (default: your bound task)"),
                "ownerKind": s("task, agent or company"),
                "ownerId": s("Owner id"),
            }),
            &[],
        ),
        "list_tasks" => obj(
            json!({
                "status": {"type": "array", "items": {"type": "string"}, "description": "Statuses to keep"},
                "assignee": s("agent:<id> or <id>"),
                "parentTaskId": s("Parent task id"),
                "q": s("Text search in title/description"),
                "blocked": b("Only tasks with open blockers"),
            }),
            &[],
        ),
        "get_document" => obj(
            json!({
                "documentId": s("Document id"),
                "outline": b("Return headings only"),
                "section": s("Heading text to return its section"),
            }),
            &["documentId"],
        ),
        "create_task" => obj(
            json!({
                "title": s("Task title"),
                "description": s("What to do"),
                "assigneeAgentId": s("Agent id to assign and wake"),
                "parentTaskId": {"type": ["string", "null"], "description": "Parent task id; null for top-level"},
                "priority": {"type": "integer", "minimum": 0, "maximum": 4},
                "blockedByTaskIds": {"type": "array", "items": {"type": "string"}},
                "workProductId": s("Work product this task is a step of"),
                "stageKey": s("Stage key of the work product"),
                "documentIds": {"type": "array", "items": {"type": "string"}},
            }),
            &["title"],
        ),
        "update_task" => obj(
            json!({
                "taskId": s("Task id (default: your bound task)"),
                "title": s("New title"),
                "description": s("New description"),
                "status": s("todo, in_progress, done or cancelled"),
                "priority": {"type": "integer", "minimum": 0, "maximum": 4},
                "resolution": s("One-sentence resolution, required with done"),
                "documentIds": {"type": "array", "items": {"type": "string"}},
            }),
            &[],
        ),
        "checkout_task" | "use_skill" => obj(
            json!({
                "taskId": s("Task id (default: your bound task)"),
                "skill": s("Skill slug"),
            }),
            if short_name == "use_skill" {
                &["skill"]
            } else {
                &[]
            },
        ),
        "add_comment" | "report_progress" => obj(
            json!({
                "taskId": s("Task id (default: your bound task)"),
                "body": s("Comment text"),
                "clearsBlock": b("Whether this comment resolves a block"),
            }),
            &["body"],
        ),
        "upsert_document" => obj(
            json!({
                "ownerKind": s("task, agent or company (default task)"),
                "ownerId": s("Owner id (default: your task/agent/company)"),
                "key": s("Stable document key"),
                "title": s("Document title"),
                "body": s("Markdown body"),
                "baseRevisionId": {"type": ["string", "null"]},
                "summary": s("Short note for this revision"),
            }),
            &["key", "title"],
        ),
        "edit_document" => obj(
            json!({
                "documentId": s("Document id"),
                "note": s("Why this change"),
                "replace": {"type": "object", "properties": {"find": {"type": "string"}, "with": {"type": "string"}}},
                "append": s("Text to append"),
            }),
            &["documentId", "note"],
        ),
        "create_work_product" => obj(
            json!({
                "typeKey": s("Work product type key (default deliverable)"),
                "typeId": s("Work product type id"),
                "title": s("Work product title"),
                "fields": {"type": "object"},
                "task": {"type": "object", "properties": {"title": {"type": "string"}, "description": {"type": "string"}}},
            }),
            &["title"],
        ),
        "move_work_product" => obj(
            json!({
                "workProductId": s("Work product id"),
                "stageKey": s("Target stage key or name"),
                "stageId": s("Target stage id"),
                "note": s("Reason, required on send-back"),
                "task": {"type": "object", "properties": {"title": {"type": "string"}, "description": {"type": "string"}}},
            }),
            &["workProductId"],
        ),
        "list_work_products" => obj(
            json!({
                "typeKey": s("Filter by type key"),
                "open": b("Only open work products"),
                "limit": {"type": "integer", "minimum": 1, "maximum": 200},
            }),
            &[],
        ),
        "get_work_product" => obj(
            json!({"workProductId": s("Work product id")}),
            &["workProductId"],
        ),
        "update_work_product" => obj(
            json!({
                "workProductId": s("Work product id"),
                "title": s("New title"),
                "fields": {"type": "object", "description": "Fields to merge"},
            }),
            &["workProductId"],
        ),
        "read_deliverable" => obj(
            json!({
                "workProductId": s("Work product id (default: your task's work product)"),
                "revision": {"type": "integer", "minimum": 1},
            }),
            &[],
        ),
        "write_deliverable" => obj(
            json!({
                "workProductId": s("Work product id (default: your task's work product)"),
                "title": s("Deliverable title"),
                "body": s("Full deliverable body"),
                "baseRevisionId": {"type": ["string", "null"], "description": "Revision you read; null for the first write"},
                "operationId": s("Idempotency key for this write"),
                "note": s("What changed"),
            }),
            &["body"],
        ),
        "get_skill" => obj(json!({"slug": s("Skill slug")}), &["slug"]),
        "ask_user_questions" | "request_approval" => obj(
            json!({
                "title": s("Decision or question title"),
                "body": s("Context for the person"),
                "taskId": s("Task id (default: your bound task)"),
                "questions": {"type": "array", "items": {"type": "object"}},
                "draft": {"type": "object", "description": "Optional Flywheel-style {subject, body}"},
            }),
            &["title"],
        ),
        "schedule_wake" => obj(
            json!({
                "taskId": s("Task id (default: your bound task)"),
                "delaySec": {"type": "integer", "minimum": 1, "maximum": 604800},
                "note": s("Why come back / what to check"),
                "waitForTaskIds": {"type": "array", "items": {"type": "string"}},
            }),
            &["delaySec"],
        ),
        "block_task" => obj(
            json!({
                "taskId": s("Task id (default: your bound task)"),
                "reason": s("One sentence on what stops the work"),
                "blockedByTaskIds": {"type": "array", "items": {"type": "string"}},
                "needsPerson": b("True when work waits for a person answer"),
                "draft": {"type": "object", "description": "Optional {subject, body} for needsPerson"},
            }),
            &["reason"],
        ),
        "request_review" => obj(
            json!({
                "taskId": s("Task id (default: your bound task)"),
                "summary": s("What was done and what the reviewer should check"),
                "reviewerAgentId": s("Optional agent to assign a review task"),
                "note": s("Optional short note"),
                "draft": {"type": "object", "description": "Optional Flywheel-style {subject, body}"},
            }),
            &[],
        ),
        "request_task_changes" => obj(
            json!({
                "authorTaskId": s("Task to send back to its author"),
                "instructions": s("What must change"),
                "reviewTaskId": s("Optional review task id (defaults to your open review task)"),
            }),
            &["authorTaskId", "instructions"],
        ),
        "hand_over" => obj(
            json!({
                "title": s("Deliverable title"),
                "body": s("Text to hand over"),
                "text": s("Optional replacement text for a deliverable revision"),
                "documentId": s("Document id to hand over"),
                "path": s("Workspace-relative file path to hand over"),
                "workProductId": s("Work product (default: your task's work product)"),
                "taskId": s("Task id (default: your bound task)"),
                "deliverable": b("Write a new deliverable revision"),
                "baseRevisionId": {"type": ["string", "null"]},
                "operationId": s("Idempotency key"),
                "note": s("What changed"),
            }),
            &["title"],
        ),
        "reassign_task" => obj(
            json!({
                "taskId": s("Task id"),
                "assigneeAgentId": s("New assignee agent id or name"),
                "reason": s("Why the task is being reassigned"),
            }),
            &["taskId", "assigneeAgentId", "reason"],
        ),
        "reply_to_request" => obj(
            json!({
                "threadId": s("Inbox request/interaction id"),
                "body": s("Message to the person"),
                "disposition": s("Optional: answered | withdrawn"),
                "document": {"type": "object", "description": "Optional {title, body} reading material"},
            }),
            &["threadId"],
        ),
        "read_progress" => obj(
            json!({
                "businessFunctionId": s("Optional business function id"),
                "from": s("Optional YYYY-MM-DD start"),
                "to": s("Optional YYYY-MM-DD end"),
                "metricKey": s("Optional metric key"),
                "workProductId": s("Optional work product id"),
                "choice": s("Optional choice field"),
                "currency": s("Optional currency"),
                "campaign": s("Optional campaign"),
            }),
            &[],
        ),
        "create_routine" => obj(
            json!({
                "name": s("Routine name"),
                "instructions": s("What one run does"),
                "schedule": {"type": "object", "description": "{cron, timezone} or {everyMinutes} / {intervalSeconds}"},
                "assignTo": s("Agent id or name that does the work"),
                "agentId": s("Alias of assignTo"),
                "businessFunctionId": s("Optional business function id"),
                "skills": {"type": "array", "items": {"type": "string"}},
                "documentIds": {"type": "array", "items": {"type": "string"}},
                "taskTitle": s("Task title template ({date} substitutes today)"),
                "reason": s("Why the routine exists"),
                "intervalSeconds": {"type": "integer", "minimum": 1},
                "everyMinutes": {"type": "integer", "minimum": 1},
            }),
            &["name", "instructions"],
        ),
        "list_routines" => obj(json!({}), &[]),
        "update_routine" => obj(
            json!({
                "routineId": s("Routine id"),
                "name": s("New name"),
                "instructions": s("New instructions"),
                "schedule": {"type": "object"},
                "assignTo": s("New agent id or name"),
                "agentId": s("Alias of assignTo"),
                "skills": {"type": "array", "items": {"type": "string"}},
                "documentIds": {"type": "array", "items": {"type": "string"}},
                "enabled": b("Enable or disable the routine"),
                "scheduleEnabled": b("Alias of enabled"),
                "reason": s("Reason for the change"),
            }),
            &["routineId"],
        ),
        "delete_routine" => obj(
            json!({"routineId": s("Routine id"), "reason": s("Optional reason")}),
            &["routineId"],
        ),
        "write_skill" => obj(
            json!({
                "slug": s("Skill slug (lowercase words separated by hyphens)"),
                "files": {"type": "array", "items": {"type": "object", "properties": {"path": {"type": "string"}, "body": {"type": "string"}}}},
                "body": s("Skill body (SKILL.md) when files is omitted"),
                "description": s("Skill description when files is omitted"),
                "reason": s("Why the skill is written"),
            }),
            &["slug"],
        ),
        "edit_skill" => obj(
            json!({
                "slug": s("Skill slug"),
                "file": s("File path within the skill (default SKILL.md; only SKILL.md in M1b)"),
                "mode": s("replace or append"),
                "find": s("Exact text to find once when replacing"),
                "text": s("Replacement or appended text"),
                "reason": s("Why the change is made"),
            }),
            &["slug", "text"],
        ),
        "read_north_star" => obj(
            json!({"businessFunctionId": s("Optional business function id")}),
            &[],
        ),
        "declare_measure" => obj(
            json!({
                "key": s("Measure key (lowercase words separated by hyphens)"),
                "name": s("Readable label"),
                "unit": s("Unit, default count"),
                "better": s("higher or lower (default higher)"),
                "description": s("What the measure means"),
                "meaning": {"type": ["string", "object"]},
                "calculation": {"type": ["string", "object"]},
                "timezone": s("Optional timezone"),
                "source": s("agent, browser, connector or count"),
                "businessFunctionId": s("Optional business function id"),
                "reason": s("Why the measure is declared"),
            }),
            &["key", "name"],
        ),
        "record_reading" => obj(
            json!({
                "measureKey": s("Measure key"),
                "value": {"type": "number"},
                "readAt": s("Observation time ISO datetime (default now)"),
                "taskId": s("Optional task the reading belongs to"),
                "workProductId": s("Optional work product the reading is about"),
                "choiceValue": s("Optional choice value (for experiments; inferred from work product fields when possible)"),
                "sampleSize": {"type": "integer", "minimum": 0},
                "note": s("Optional note"),
            }),
            &["measureKey", "value"],
        ),
        "set_goal" => obj(
            json!({
                "businessFunctionId": s("Optional business function id"),
                "hypothesisId": s("Optional hypothesis id (accepted for compatibility)"),
                "measureKey": s("Measure key"),
                "startValue": {"type": "number"},
                "target": {"type": "number"},
                "startOn": s("Start day YYYY-MM-DD"),
                "endOn": s("End day YYYY-MM-DD"),
                "approach": s("How the team will move the measure"),
                "reason": s("Why this goal"),
                "title": s("Optional goal title"),
            }),
            &["measureKey", "target", "startOn", "endOn"],
        ),
        "list_goals" => obj(
            json!({
                "businessFunctionId": s("Optional business function id"),
                "status": s("Optional status filter: active, met, missed, dropped"),
            }),
            &[],
        ),
        "change_goal" => obj(
            json!({
                "goalId": s("Goal id"),
                "target": {"type": "number"},
                "endOn": s("New end day YYYY-MM-DD"),
                "approach": s("New approach"),
                "reason": s("Reason for the change"),
            }),
            &["goalId"],
        ),
        "decide_goal" => obj(
            json!({
                "goalId": s("Goal id"),
                "status": s("met, missed or dropped"),
                "reason": s("Reason with numbers"),
            }),
            &["goalId", "status", "reason"],
        ),
        "start_experiment" => obj(
            json!({
                "businessFunctionId": s("Optional business function id"),
                "hypothesisId": s("Optional hypothesis id"),
                "question": s("What the experiment asks"),
                "choiceField": s("Choice field name"),
                "values": {"type": "array", "items": {"type": "string"}, "minItems": 2, "maxItems": 2},
                "measureKey": s("Measure key that decides"),
                "expected": s("What is expected"),
                "reviewOn": s("Review day YYYY-MM-DD"),
            }),
            &[
                "question",
                "choiceField",
                "values",
                "measureKey",
                "reviewOn",
            ],
        ),
        "list_experiments" => obj(
            json!({"businessFunctionId": s("Optional business function id")}),
            &[],
        ),
        "decide_experiment" => obj(
            json!({
                "experimentId": s("Experiment id"),
                "decision": s("kept, dropped or extended"),
                "result": s("What the readings showed"),
                "value": s("Winning value when kept"),
                "reviewOn": s("New review day when extended (YYYY-MM-DD)"),
            }),
            &["experimentId", "decision", "result"],
        ),
        _ => obj(json!({}), &[]),
    }
}

pub fn tool_definitions(binding: &AgentBinding) -> Vec<ToolDefinition> {
    if binding.claims.is_empty() {
        return Vec::new();
    }
    specs()
        .into_iter()
        .filter(|s| holds_claims(&binding.claims, s.claims))
        .map(|s| ToolDefinition {
            name: format!("flywheel_{}", s.name),
            description: format!("{}. {}", s.title, s.description),
            input_schema: schema_for(s.name),
        })
        .collect()
}

pub fn execute_tool_for_binding(
    binding: &AgentBinding,
    full_name: &str,
    args: &Value,
) -> ToolResult {
    let short = full_name.strip_prefix("flywheel_").unwrap_or(full_name);
    let Some(spec) = spec_for(short) else {
        return ToolResult::err(format!(
            "{}",
            json!({"error": {"code": "unknown_tool", "message": format!("unknown company tool `{full_name}`")}})
        ));
    };
    let args = if args.is_object() {
        args.clone()
    } else {
        json!({})
    };
    let store = CompanyStore::new(binding.home.clone());
    let allowed = !binding.claims.is_empty() && holds_claims(&binding.claims, spec.claims);
    let result: Result<Value, String> = if !allowed {
        Err(format!("missing claim(s): {}", spec.claims.join(", ")))
    } else {
        store.with_state(|state| {
            // A cancelled or recovered run must not keep changing the company.
            if let Some(run) = state.runs.iter().find(|r| r.id == binding.run_id) {
                if !run.status.is_active() {
                    return Err(format!(
                        "this run is over ({}); stop working",
                        run.status.as_str()
                    ));
                }
            }
            dispatch(state, binding, short, &args)
        })
    };
    if spec.side_effect == "write" {
        let entry = json!({
            "ts": utc_now_iso(),
            "run_id": binding.run_id,
            "agent_id": binding.agent_id,
            "tool": short,
            "arguments": args,
            "ok": result.is_ok(),
            "error": result.as_ref().err(),
            "refused_claim": (!allowed).then_some(spec.claims),
        });
        let _ = store.append_audit(&entry);
    }
    match result {
        Ok(v) => ToolResult::ok(serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".into())),
        Err(e) => {
            ToolResult::err(json!({"error": {"code": "tool_failed", "message": e}}).to_string())
        }
    }
}

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing required argument `{key}`"))
}

fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn arg_task_id<'a>(
    state: &CompanyState,
    binding: &'a AgentBinding,
    args: &'a Value,
) -> Result<String, String> {
    if let Some(raw) = opt_str(args, "taskId") {
        let t = state
            .task(raw)
            .ok_or_else(|| format!("task not found: {raw}"))?;
        return Ok(t.id.clone());
    }
    if let Some(id) = &binding.task_id {
        if let Some(t) = state.task(id) {
            return Ok(t.id.clone());
        }
        return Ok(id.clone());
    }
    Err("No task in this run; pass taskId".to_string())
}

fn actor_of(binding: &AgentBinding) -> Actor {
    Actor::agent(&binding.agent_id)
}

fn agent_name(state: &CompanyState, id: &str) -> String {
    state
        .agents
        .iter()
        .find(|a| a.id == id)
        .map(|a| a.name.clone())
        .unwrap_or_else(|| id.to_string())
}

fn is_agent(state: &CompanyState, raw: &str) -> Option<String> {
    state.agent(raw).map(|a| a.id.clone())
}

fn add_activity(
    state: &mut CompanyState,
    task_id: Option<&str>,
    run_id: Option<&str>,
    actor: Actor,
    kind: &str,
    data: Value,
) {
    state.activities.push(crate::company::model::Activity {
        id: crate::company::ids::new_id("act"),
        task_id: task_id.map(str::to_string),
        run_id: run_id.map(str::to_string),
        actor,
        kind: kind.to_string(),
        data,
        created_at: utc_now_iso(),
        created_ms: crate::company::ids::now_ms(),
    });
}

fn doc_summary(d: &Document) -> Value {
    json!({
        "id": d.id,
        "ownerKind": d.owner_kind,
        "ownerId": d.owner_id,
        "key": d.key,
        "title": d.title,
        "chars": d.body.chars().count(),
        "revision": d.revision,
        "revisionId": d.revision_id,
        "updatedAt": d.updated_at,
    })
}

fn doc_detail(d: &Document) -> Value {
    json!({
        "id": d.id,
        "ownerKind": d.owner_kind,
        "ownerId": d.owner_id,
        "key": d.key,
        "title": d.title,
        "body": d.body,
        "chars": d.body.chars().count(),
        "revision": d.revision,
        "revisionId": d.revision_id,
        "lastOperationId": d.last_operation_id,
        "createdAt": d.created_at,
        "updatedAt": d.updated_at,
    })
}

fn new_doc(owner_kind: &str, owner_id: &str, key: &str, title: &str, body: &str) -> Document {
    let now = utc_now_iso();
    let revision_id = crate::company::ids::new_id("rev");
    let mut doc = Document {
        id: crate::company::ids::new_id("doc"),
        owner_kind: owner_kind.to_string(),
        owner_id: owner_id.to_string(),
        key: key.to_string(),
        title: title.to_string(),
        body: body.to_string(),
        revision: 1,
        revision_id: revision_id.clone(),
        created_at: now.clone(),
        updated_at: now.clone(),
        created_ms: crate::company::ids::now_ms(),
        updated_ms: crate::company::ids::now_ms(),
        ..Default::default()
    };
    doc.revisions.push(DocRevision {
        id: revision_id,
        revision: 1,
        title: title.to_string(),
        body: body.to_string(),
        note: "created".to_string(),
        created_at: now,
        created_ms: crate::company::ids::now_ms(),
    });
    doc
}

fn add_revision(doc: &mut Document, title: &str, body: &str, note: &str) -> String {
    let now = utc_now_iso();
    doc.revision += 1;
    let rev_id = crate::company::ids::new_id("rev");
    doc.title = title.to_string();
    doc.body = body.to_string();
    doc.revision_id = rev_id.clone();
    doc.updated_at = now.clone();
    doc.updated_ms = crate::company::ids::now_ms();
    doc.revisions.push(DocRevision {
        id: rev_id.clone(),
        revision: doc.revision,
        title: title.to_string(),
        body: body.to_string(),
        note: note.to_string(),
        created_at: now,
        created_ms: crate::company::ids::now_ms(),
    });
    rev_id
}

fn stage_for<'a>(wp_type: &'a WorkProductType, key_or_name_or_id: &str) -> Option<&'a StageDef> {
    wp_type
        .stages
        .iter()
        .find(|s| s.key == key_or_name_or_id || s.name.eq_ignore_ascii_case(key_or_name_or_id))
}

fn wp_tasks(state: &CompanyState, wp_id: &str, stage_key: Option<&str>) -> (usize, usize, usize) {
    let tasks: Vec<&Task> = state
        .tasks
        .iter()
        .filter(|t| {
            t.work_product_id.as_deref() == Some(wp_id)
                && stage_key.is_none_or(|k| t.stage_key.as_deref() == Some(k))
        })
        .collect();
    let total = tasks.len();
    let done = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Done)
        .count();
    let open = tasks.iter().filter(|t| t.status.is_open()).count();
    (done, total, open)
}

fn wp_detail(state: &CompanyState, wp: &WorkProduct) -> Value {
    let wp_type = state.wp_type(&wp.type_id);
    let stages: Vec<Value> = wp_type
        .map(|t| {
            t.stages
                .iter()
                .map(|s| {
                    json!({
                        "key": s.key,
                        "name": s.name,
                        "description": s.description,
                        "owner": s.owner_agent_id.as_ref().map(|id| json!({"id": id, "name": agent_name(state, id)})),
                        "skill": s.skill,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let current_stage = wp_type.and_then(|t| stage_for(t, &wp.stage_key).cloned());
    let (done, total, open) = wp_tasks(state, &wp.id, None);
    json!({
        "id": wp.id,
        "title": wp.title,
        "type": wp_type.map(|t| json!({"id": t.id, "key": t.key, "name": t.name})),
        "fields": wp.fields,
        "stage": current_stage.as_ref().map(|s| json!({"key": s.key, "name": s.name})),
        "stages": stages,
        "status": wp.status.as_str(),
        "history": wp.history,
        "tasks": {"done": done, "total": total, "open": open},
        "createdAt": wp.created_at,
        "updatedAt": wp.updated_at,
    })
}

fn default_wp_type(state: &CompanyState) -> Option<WorkProductType> {
    state
        .work_product_types
        .iter()
        .find(|t| t.key == "deliverable")
        .or_else(|| state.work_product_types.first())
        .cloned()
}

#[allow(clippy::too_many_arguments)]
fn create_task_internal(
    state: &mut CompanyState,
    binding: &AgentBinding,
    title: &str,
    description: &str,
    assignee: Option<Actor>,
    parent_task_id: Option<String>,
    priority: u8,
    blocked_by: Vec<String>,
    wp_id: Option<String>,
    stage_key: Option<String>,
    document_ids: Vec<String>,
) -> Result<(Task, Option<crate::company::wakes::WakeEnqueue>), String> {
    create_task_as(
        state,
        actor_of(binding),
        Some(binding.run_id.as_str()),
        title,
        description,
        assignee,
        parent_task_id,
        priority,
        blocked_by,
        wp_id,
        stage_key,
        document_ids,
    )
}

/// Create a task as an explicit actor (`run_id` is set for actions taken inside a run).
#[allow(clippy::too_many_arguments)]
pub fn create_task_as(
    state: &mut CompanyState,
    actor: Actor,
    run_id: Option<&str>,
    title: &str,
    description: &str,
    assignee: Option<Actor>,
    parent_task_id: Option<String>,
    priority: u8,
    blocked_by: Vec<String>,
    wp_id: Option<String>,
    stage_key: Option<String>,
    document_ids: Vec<String>,
) -> Result<(Task, Option<crate::company::wakes::WakeEnqueue>), String> {
    let number = state.company.next_task_number;
    state.company.next_task_number += 1;
    let identifier = format!("{}-{}", state.company.task_key, number);
    let now = utc_now_iso();
    let now_ms = crate::company::ids::now_ms();
    let task = Task {
        id: crate::company::ids::new_id("tsk"),
        identifier,
        title: title.to_string(),
        description: description.to_string(),
        status: TaskStatus::Todo,
        priority,
        assignee: assignee.clone(),
        parent_task_id,
        work_product_id: wp_id,
        stage_key,
        blocked_by_task_ids: blocked_by,
        blocked_reason: None,
        review_of_task_id: None,
        review_summary: None,
        review_decision: None,
        routine_id: None,
        resolution: None,
        checkout: None,
        skill: None,
        document_ids,
        starts_at_ms: None,
        created_by: actor.clone(),
        created_at: now.clone(),
        updated_at: now,
        created_ms: now_ms,
        updated_ms: now_ms,
    };
    let id = task.id.clone();
    add_activity(
        state,
        Some(&id),
        run_id,
        actor.clone(),
        "task_created",
        json!({"title": task.title, "identifier": task.identifier, "assignee": task.assignee}),
    );
    state.tasks.push(task.clone());
    let wake = if let Some(Actor {
        kind: ActorKind::Agent,
        id: aid,
    }) = &assignee
    {
        Some(crate::company::wakes::enqueue_wake(
            state,
            aid,
            Some(&id),
            "assigned",
            Some(&id),
        ))
    } else {
        None
    };
    Ok((task, wake))
}

fn update_task_internal(
    state: &mut CompanyState,
    binding: &AgentBinding,
    task_id: &str,
    args: &Value,
) -> Result<Task, String> {
    update_task_as(
        state,
        actor_of(binding),
        Some(binding.run_id.as_str()),
        task_id,
        args,
    )
}

/// Update a task as an explicit actor (`run_id` is set for actions taken inside a run).
pub fn update_task_as(
    state: &mut CompanyState,
    actor: Actor,
    run_id: Option<&str>,
    task_id: &str,
    args: &Value,
) -> Result<Task, String> {
    let Some(task_ref) = state.task(task_id) else {
        return Err(format!("task not found: {task_id}"));
    };
    let tid = task_ref.id.clone();
    let old_status = task_ref.status;
    let mut new_status = old_status;
    if let Some(raw) = opt_str(args, "status") {
        if raw == "in_review" {
            return Err(
                "The server refuses in_review from an agent. To ask the boss for a review, use request_review."
                    .to_string(),
            );
        }
        new_status = TaskStatus::parse(raw)?;
    }
    let resolution_arg = opt_str(args, "resolution").map(str::to_string);
    if new_status == TaskStatus::Done {
        let has_resolution = resolution_arg.is_some()
            || state
                .task(&tid)
                .and_then(|t| t.resolution.clone())
                .is_some_and(|r| !r.trim().is_empty());
        if !has_resolution {
            return Err("Give resolution with done.".to_string());
        }
    }
    {
        let task = state.task_mut(&tid).unwrap();
        if let Some(title) = opt_str(args, "title") {
            task.title = title.to_string();
        }
        if let Some(desc) = opt_str(args, "description") {
            task.description = desc.to_string();
        }
        if let Some(p) = args.get("priority").and_then(|v| v.as_u64()) {
            task.priority = p.min(4) as u8;
        }
        if let Some(docs) = args.get("documentIds").and_then(|v| v.as_array()) {
            task.document_ids = docs
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
        }
        task.status = new_status;
        if new_status != TaskStatus::Blocked {
            task.blocked_reason = None;
        }
        if let Some(res) = resolution_arg {
            task.resolution = Some(res);
        }
        if new_status == TaskStatus::Cancelled && task.resolution.is_none() {
            task.resolution = Some("cancelled".to_string());
        }
        task.updated_at = utc_now_iso();
        task.updated_ms = crate::company::ids::now_ms();
    }
    if old_status != new_status {
        add_activity(
            state,
            Some(&tid),
            run_id,
            actor.clone(),
            "status_changed",
            json!({"before": old_status.as_str(), "after": new_status.as_str(), "runId": run_id}),
        );
    }
    if old_status.is_open() && matches!(new_status, TaskStatus::Done | TaskStatus::Cancelled) {
        finish_closed_task(state, &tid, &actor, run_id)?;
    }
    Ok(state.task(&tid).unwrap().clone())
}

/// Loop-closing side effects when a task reaches done/cancelled:
/// review approval, dependency clearing, parent children-completed wakes,
/// and work-product stage advancement.
fn finish_closed_task(
    state: &mut CompanyState,
    closed_id: &str,
    actor: &Actor,
    run_id: Option<&str>,
) -> Result<(), String> {
    let mut queue = std::collections::VecDeque::new();
    queue.push_back(closed_id.to_string());
    let mut visited = std::collections::HashSet::new();
    while let Some(id) = queue.pop_front() {
        if !visited.insert(id.clone()) {
            continue;
        }
        let Some(task) = state.task(&id).cloned() else {
            continue;
        };
        if task.status.is_open() {
            continue;
        }
        if task.status == TaskStatus::Done {
            if let (Some(wp_id), Some(stage)) = (&task.work_product_id, &task.stage_key) {
                advance_work_product_if_ready(state, wp_id, stage, actor.clone(), run_id)?;
            }
        }
        // Reviewer completed a review task -> approve the author task and wake the author.
        if task.status == TaskStatus::Done
            && task.review_decision.as_deref() != Some("changes_requested")
        {
            if let Some(orig_id) = task.review_of_task_id.clone() {
                if let Some(orig) = state.task(&orig_id).cloned() {
                    if orig.status.is_open() {
                        let resolution = task
                            .resolution
                            .clone()
                            .filter(|r| !r.trim().is_empty())
                            .unwrap_or_else(|| "approved by review".to_string());
                        if let Some(o) = state.task_mut(&orig_id) {
                            o.status = TaskStatus::Done;
                            o.resolution = Some(resolution.clone());
                            o.updated_at = utc_now_iso();
                            o.updated_ms = crate::company::ids::now_ms();
                        }
                        add_activity(
                            state,
                            Some(&orig_id),
                            run_id,
                            actor.clone(),
                            "review_approved",
                            json!({"reviewTaskId": id, "resolution": resolution}),
                        );
                        if let Some(Actor {
                            kind: ActorKind::Agent,
                            id: aid,
                        }) = &orig.assignee
                        {
                            if state.agent(aid).is_some() {
                                let _ = crate::company::wakes::enqueue_wake(
                                    state,
                                    aid,
                                    Some(&orig_id),
                                    "review_resolved",
                                    Some(&id),
                                );
                            }
                        }
                        queue.push_back(orig_id);
                    }
                }
            }
        }
        // Clear this closed task from other tasks' dependencies and wake when unblocked.
        let dependent_ids: Vec<String> = state
            .tasks
            .iter()
            .filter(|t| t.status.is_open() && t.blocked_by_task_ids.contains(&id))
            .map(|t| t.id.clone())
            .collect();
        for dep_id in dependent_ids {
            let (was_blocked, assignee, still_blocked) = {
                let dep = state.task(&dep_id).cloned().unwrap();
                let remaining: Vec<String> = dep
                    .blocked_by_task_ids
                    .iter()
                    .filter(|b| b.as_str() != id.as_str())
                    .cloned()
                    .collect();
                let open = remaining
                    .iter()
                    .any(|b| state.task(b).is_some_and(|t| t.status.is_open()));
                (
                    dep.status == TaskStatus::Blocked,
                    dep.assignee.clone(),
                    open,
                )
            };
            if let Some(dep) = state.task_mut(&dep_id) {
                dep.blocked_by_task_ids.retain(|b| b != &id);
                if !still_blocked {
                    dep.blocked_reason = None;
                    if dep.status == TaskStatus::Blocked {
                        dep.status = TaskStatus::Todo;
                    }
                    dep.updated_at = utc_now_iso();
                    dep.updated_ms = crate::company::ids::now_ms();
                }
            }
            if !still_blocked {
                add_activity(
                    state,
                    Some(&dep_id),
                    run_id,
                    actor.clone(),
                    if was_blocked {
                        "unblocked"
                    } else {
                        "dependency_cleared"
                    },
                    json!({"clearedTaskId": id}),
                );
                if let Some(Actor {
                    kind: ActorKind::Agent,
                    id: aid,
                }) = assignee
                {
                    if state.agent(&aid).is_some() {
                        let _ = crate::company::wakes::enqueue_wake(
                            state,
                            &aid,
                            Some(&dep_id),
                            "dependency_cleared",
                            Some(&id),
                        );
                    }
                }
            }
        }
        // Wake the parent task's assignee when the last open child closes.
        if let Some(pid) = task.parent_task_id.clone() {
            let parent_open = state.task(&pid).is_some_and(|p| p.status.is_open());
            if parent_open {
                let all_closed = state
                    .tasks
                    .iter()
                    .filter(|t| t.parent_task_id.as_deref() == Some(pid.as_str()))
                    .all(|t| !t.status.is_open());
                if all_closed {
                    if let Some(Actor {
                        kind: ActorKind::Agent,
                        id: aid,
                    }) = state.task(&pid).and_then(|p| p.assignee.clone())
                    {
                        if state.agent(&aid).is_some() {
                            let _ = crate::company::wakes::enqueue_wake(
                                state,
                                &aid,
                                Some(&pid),
                                "children_completed",
                                Some(&pid),
                            );
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn advance_work_product_if_ready(
    state: &mut CompanyState,
    wp_id: &str,
    stage_key: &str,
    actor: Actor,
    run_id: Option<&str>,
) -> Result<(), String> {
    let Some(wp) = state.work_product(wp_id).cloned() else {
        return Ok(());
    };
    if wp.status != WpStatus::Open || wp.stage_key != stage_key {
        return Ok(());
    }
    let open_in_stage = state
        .tasks
        .iter()
        .filter(|t| {
            t.work_product_id.as_deref() == Some(wp_id)
                && t.stage_key.as_deref() == Some(stage_key)
                && t.status.is_open()
        })
        .count();
    if open_in_stage > 0 {
        return Ok(());
    }
    let Some(wp_type) = state.wp_type(&wp.type_id).cloned() else {
        return Ok(());
    };
    let Some(stage) = stage_for(&wp_type, stage_key).cloned() else {
        return Ok(());
    };
    let now = utc_now_iso();
    if stage.next.is_empty() {
        if let Some(w) = state.work_product_mut(wp_id) {
            w.status = WpStatus::Done;
            w.updated_at = now.clone();
            w.updated_ms = crate::company::ids::now_ms();
            w.history.push(WpHistoryEvent {
                at: now,
                kind: "completed".to_string(),
                note: format!("stage `{stage_key}` completed; work product done"),
                actor,
                run_id: run_id.map(str::to_string),
            });
        }
        return Ok(());
    }
    if stage.next.len() == 1 {
        let next = stage.next[0].clone();
        if let Some(w) = state.work_product_mut(wp_id) {
            w.stage_key = next.clone();
            w.updated_at = now.clone();
            w.updated_ms = crate::company::ids::now_ms();
            w.history.push(WpHistoryEvent {
                at: now,
                kind: "stage_advanced".to_string(),
                note: format!("{} -> {next}", wp.stage_key),
                actor,
                run_id: run_id.map(str::to_string),
            });
        }
    }
    Ok(())
}

fn create_wp_task(
    state: &mut CompanyState,
    binding: &AgentBinding,
    wp: &WorkProduct,
    stage: &StageDef,
    task_obj: Option<&Value>,
) -> Result<Option<Task>, String> {
    let Some(obj) = task_obj else {
        return Ok(None);
    };
    let title = obj
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "task.title is required".to_string())?;
    let description = obj
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let assignee_id = stage
        .owner_agent_id
        .clone()
        .or_else(|| Some(binding.agent_id.clone()));
    let assignee = assignee_id
        .filter(|id| state.agent(id).is_some())
        .map(|id| Actor::agent(&id));
    let docs = obj
        .get("documentIds")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let (task, wake) = create_task_internal(
        state,
        binding,
        title,
        description,
        assignee,
        None,
        0,
        Vec::new(),
        Some(wp.id.clone()),
        Some(stage.key.clone()),
        docs,
    )?;
    if let Some(w) = wake {
        if let Some(id) = w.wake_id {
            add_activity(
                state,
                Some(&task.id),
                Some(&binding.run_id),
                actor_of(binding),
                "work_product_task_wake",
                json!({"wakeId": id, "status": w.status}),
            );
        }
    }
    Ok(Some(task))
}

fn resolve_wp_id(
    state: &CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<String, String> {
    if let Some(raw) = opt_str(args, "workProductId") {
        let wp = state
            .work_product(raw)
            .ok_or_else(|| format!("work product not found: {raw}"))?;
        return Ok(wp.id.clone());
    }
    let t = arg_task_id(state, binding, args)?;
    let task = state
        .task(&t)
        .ok_or_else(|| format!("task not found: {t}"))?;
    task.work_product_id
        .clone()
        .ok_or_else(|| "The task has no work product and none was named".to_string())
}

fn deliverable_doc<'a>(state: &'a CompanyState, wp_id: &str) -> Option<&'a Document> {
    state
        .documents
        .iter()
        .find(|d| d.owner_kind == "work_product" && d.owner_id == wp_id && d.key == "deliverable")
}

fn opt_task_id_from_args(
    state: &CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Option<String>, String> {
    if let Some(raw) = opt_str(args, "taskId") {
        let t = state
            .task(raw)
            .ok_or_else(|| format!("task not found: {raw}"))?;
        return Ok(Some(t.id.clone()));
    }
    Ok(binding
        .task_id
        .clone()
        .filter(|id| state.task(id).is_some()))
}

fn new_inbox_message(author: Actor, body: &str) -> InboxMessage {
    InboxMessage {
        id: crate::company::ids::new_id("msg"),
        author,
        body: body.to_string(),
        created_at: utc_now_iso(),
        created_ms: crate::company::ids::now_ms(),
    }
}

fn handle_schedule_wake(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let task_id = opt_task_id_from_args(state, binding, args)?;
    let delay_sec = args
        .get("delaySec")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| "delaySec is required".to_string())?;
    if delay_sec == 0 || delay_sec > 7 * 24 * 3600 {
        return Err("delaySec must be between 1 and 604800".to_string());
    }
    let wait_ids: Vec<String> = args
        .get("waitForTaskIds")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let note = opt_str(args, "note");
    let wake = crate::company::wakes::schedule_timed_wake(
        state,
        &binding.agent_id,
        task_id.as_deref(),
        delay_sec,
        note,
        &wait_ids,
    )?;
    add_activity(
        state,
        task_id.as_deref(),
        Some(&binding.run_id),
        actor_of(binding),
        "wake_scheduled",
        json!({
            "wakeId": wake.id,
            "delaySec": delay_sec,
            "notBeforeMs": wake.not_before_ms,
            "waitForTaskIds": wait_ids,
            "note": note,
        }),
    );
    Ok(json!({
        "wake": wake,
        "taskId": task_id,
        "delaySec": delay_sec,
    }))
}

fn handle_block_task(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let task_id = arg_task_id(state, binding, args)?;
    let reason = req_str(args, "reason")?.to_string();
    let blocked_by: Vec<String> = args
        .get("blockedByTaskIds")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .map(|raw| {
                    state
                        .task(raw)
                        .map(|t| t.id.clone())
                        .ok_or_else(|| format!("blocker task not found: {raw}"))
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?
        .unwrap_or_default();
    let needs_person = args
        .get("needsPerson")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let task_snapshot = state
        .task(&task_id)
        .ok_or_else(|| format!("task not found: {task_id}"))?
        .clone();
    if matches!(
        task_snapshot.status,
        TaskStatus::Done | TaskStatus::Cancelled
    ) {
        return Err(format!("{} is already closed", task_snapshot.identifier));
    }
    {
        let task = state.task_mut(&task_id).unwrap();
        task.status = TaskStatus::Blocked;
        task.blocked_reason = Some(reason.clone());
        for b in &blocked_by {
            if b != &task_id && !task.blocked_by_task_ids.contains(b) {
                task.blocked_by_task_ids.push(b.clone());
            }
        }
        task.updated_at = utc_now_iso();
        task.updated_ms = crate::company::ids::now_ms();
    }
    add_activity(
        state,
        Some(&task_id),
        Some(&binding.run_id),
        actor_of(binding),
        "blocked",
        json!({"reason": reason, "blockedByTaskIds": blocked_by, "needsPerson": needs_person}),
    );
    let mut interaction = None;
    if needs_person {
        let draft = args.get("draft");
        let title = opt_str(args, "title")
            .or_else(|| {
                draft
                    .and_then(|d| d.get("subject"))
                    .and_then(|v| v.as_str())
            })
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!(
                    "Blocked: {} — {}",
                    task_snapshot.identifier, task_snapshot.title
                )
            });
        let body = draft
            .and_then(|d| d.get("body"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| reason.clone());
        let now = utc_now_iso();
        let item = InboxInteraction {
            id: crate::company::ids::new_id("int"),
            kind: InteractionKind::Question,
            agent_id: binding.agent_id.clone(),
            task_id: Some(task_id.clone()),
            run_id: Some(binding.run_id.clone()),
            title,
            body: body.clone(),
            questions: None,
            messages: vec![new_inbox_message(actor_of(binding), &body)],
            status: InteractionStatus::Pending,
            answer: None,
            created_at: now.clone(),
            updated_at: now,
            created_ms: crate::company::ids::now_ms(),
            answered_ms: None,
        };
        interaction = Some(item.clone());
        state.inbox.push(item);
    }
    let task = state.task(&task_id).unwrap().clone();
    let mut out = serde_json::to_value(&task).map_err(|e| e.to_string())?;
    if let Some(obj) = out.as_object_mut() {
        obj.insert(
            "interaction".into(),
            serde_json::to_value(interaction).unwrap_or(Value::Null),
        );
    }
    Ok(out)
}

fn handle_request_review(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let task_id = arg_task_id(state, binding, args)?;
    let draft = args.get("draft");
    let summary = opt_str(args, "summary")
        .or_else(|| draft.and_then(|d| d.get("body")).and_then(|v| v.as_str()))
        .or_else(|| {
            draft
                .and_then(|d| d.get("subject"))
                .and_then(|v| v.as_str())
        })
        .unwrap_or("Review requested.")
        .to_string();
    let task_snapshot = state
        .task(&task_id)
        .ok_or_else(|| format!("task not found: {task_id}"))?
        .clone();
    if matches!(
        task_snapshot.status,
        TaskStatus::Done | TaskStatus::Cancelled
    ) {
        return Err(format!("{} is already closed", task_snapshot.identifier));
    }
    let reviewer = match opt_str(args, "reviewerAgentId") {
        Some(raw) => Some(
            state
                .agent(raw)
                .ok_or_else(|| format!("reviewer agent not found: {raw}"))?
                .clone(),
        ),
        None => None,
    };
    {
        let task = state.task_mut(&task_id).unwrap();
        task.status = TaskStatus::InReview;
        task.review_summary = Some(summary.clone());
        task.updated_at = utc_now_iso();
        task.updated_ms = crate::company::ids::now_ms();
    }
    add_activity(
        state,
        Some(&task_id),
        Some(&binding.run_id),
        actor_of(binding),
        "review_requested",
        json!({"summary": summary, "reviewerAgentId": reviewer.as_ref().map(|a| &a.id)}),
    );
    let mut review_task: Option<Task> = None;
    let mut wake = None;
    if let Some(reviewer) = &reviewer {
        let existing_idx = state.tasks.iter().position(|t| {
            t.review_of_task_id.as_deref() == Some(task_id.as_str())
                && t.assignee
                    .as_ref()
                    .is_some_and(|a| a.kind == ActorKind::Agent && a.id == reviewer.id)
        });
        if let Some(idx) = existing_idx {
            let review_id = {
                let rt = &mut state.tasks[idx];
                rt.title = format!(
                    "Review {}: {}",
                    task_snapshot.identifier, task_snapshot.title
                );
                rt.description = summary.clone();
                rt.status = TaskStatus::Todo;
                rt.resolution = None;
                rt.review_decision = None;
                rt.checkout = None;
                rt.updated_at = utc_now_iso();
                rt.updated_ms = crate::company::ids::now_ms();
                rt.id.clone()
            };
            let rt = state.task(&review_id).unwrap().clone();
            add_activity(
                state,
                Some(&review_id),
                Some(&binding.run_id),
                actor_of(binding),
                "review_task_reopened",
                json!({"authorTaskId": task_id}),
            );
            wake = Some(crate::company::wakes::enqueue_wake(
                state,
                &reviewer.id,
                Some(&review_id),
                "reassigned",
                Some(&crate::company::ids::new_id("rev")),
            ));
            review_task = Some(rt);
        } else {
            let (rt, w) = create_task_as(
                state,
                actor_of(binding),
                Some(&binding.run_id),
                &format!(
                    "Review {}: {}",
                    task_snapshot.identifier, task_snapshot.title
                ),
                &summary,
                Some(Actor::agent(&reviewer.id)),
                task_snapshot.parent_task_id.clone(),
                0,
                Vec::new(),
                None,
                None,
                Vec::new(),
            )?;
            if let Some(t) = state.task_mut(&rt.id) {
                t.review_of_task_id = Some(task_id.clone());
                t.updated_at = utc_now_iso();
                t.updated_ms = crate::company::ids::now_ms();
            }
            wake = w;
            review_task = Some(state.task(&rt.id).unwrap().clone());
        }
    } else if let Some(parent_id) = task_snapshot.parent_task_id.clone() {
        if let Some(Actor {
            kind: ActorKind::Agent,
            id: aid,
        }) = state.task(&parent_id).and_then(|p| p.assignee.clone())
        {
            if aid != binding.agent_id && state.agent(&aid).is_some() {
                wake = Some(crate::company::wakes::enqueue_wake(
                    state,
                    &aid,
                    Some(&parent_id),
                    "review_requested",
                    Some(&task_id),
                ));
            }
        }
    }
    let task = state.task(&task_id).unwrap().clone();
    Ok(json!({
        "task": task,
        "reviewTask": review_task,
        "wake": wake,
        "reviewerAgentId": reviewer.map(|a| a.id),
    }))
}

fn handle_request_task_changes(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let author_raw = req_str(args, "authorTaskId")?;
    let author_id = state
        .task(author_raw)
        .ok_or_else(|| format!("task not found: {author_raw}"))?
        .id
        .clone();
    let instructions = req_str(args, "instructions")?.to_string();
    let author_snapshot = state.task(&author_id).unwrap().clone();
    if matches!(
        author_snapshot.status,
        TaskStatus::Done | TaskStatus::Cancelled
    ) {
        return Err(format!(
            "{} is closed; comment on it or reopen it first",
            author_snapshot.identifier
        ));
    }
    let review_id = if let Some(raw) = opt_str(args, "reviewTaskId") {
        Some(
            state
                .task(raw)
                .ok_or_else(|| format!("review task not found: {raw}"))?
                .id
                .clone(),
        )
    } else {
        state
            .tasks
            .iter()
            .find(|t| {
                t.status.is_open()
                    && t.review_of_task_id.as_deref() == Some(author_id.as_str())
                    && t.assignee
                        .as_ref()
                        .is_some_and(|a| a.kind == ActorKind::Agent && a.id == binding.agent_id)
            })
            .map(|t| t.id.clone())
    };
    let mut review_task_val = Value::Null;
    if let Some(rid) = &review_id {
        let review_of = state.task(rid).and_then(|t| t.review_of_task_id.clone());
        if review_of.as_deref() != Some(author_id.as_str()) {
            return Err("reviewTaskId is not a review task of that author task".to_string());
        }
        if let Some(rt) = state.task_mut(rid) {
            let before = rt.status;
            rt.status = TaskStatus::Done;
            rt.review_decision = Some("changes_requested".to_string());
            rt.resolution = Some("changes requested".to_string());
            rt.updated_at = utc_now_iso();
            rt.updated_ms = crate::company::ids::now_ms();
            let after = rt.status;
            add_activity(
                state,
                Some(rid),
                Some(&binding.run_id),
                actor_of(binding),
                "status_changed",
                json!({"before": before.as_str(), "after": after.as_str(), "decision": "changes_requested"}),
            );
        }
        review_task_val =
            serde_json::to_value(state.task(rid).unwrap()).map_err(|e| e.to_string())?;
    }
    let author_assignee = author_snapshot
        .assignee
        .clone()
        .filter(|a| a.kind == ActorKind::Agent && state.agent(&a.id).is_some());
    {
        let author = state.task_mut(&author_id).unwrap();
        author.status = TaskStatus::InProgress;
        author.resolution = None;
        author.blocked_reason = None;
        author.review_summary = None;
        if let Some(a) = &author_assignee {
            author.assignee = Some(a.clone());
        }
        author.updated_at = utc_now_iso();
        author.updated_ms = crate::company::ids::now_ms();
    }
    let comment = crate::company::model::Comment {
        id: crate::company::ids::new_id("cmt"),
        task_id: author_id.clone(),
        run_id: Some(binding.run_id.clone()),
        author: actor_of(binding),
        body: format!("Changes requested:\n{instructions}"),
        created_at: utc_now_iso(),
        created_ms: crate::company::ids::now_ms(),
    };
    state.comments.push(comment.clone());
    add_activity(
        state,
        Some(&author_id),
        Some(&binding.run_id),
        actor_of(binding),
        "changes_requested",
        json!({"instructions": instructions, "reviewTaskId": review_id, "commentId": comment.id}),
    );
    let wake = if let Some(Actor {
        kind: ActorKind::Agent,
        id: aid,
    }) = &author_assignee
    {
        Some(crate::company::wakes::enqueue_wake(
            state,
            aid,
            Some(&author_id),
            "reassigned",
            Some(&crate::company::ids::new_id("rev")),
        ))
    } else {
        None
    };
    let author = state.task(&author_id).unwrap().clone();
    Ok(json!({
        "task": author,
        "reviewTask": review_task_val,
        "comment": comment,
        "wake": wake,
    }))
}

fn handle_hand_over(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let title = req_str(args, "title")?.to_string();
    let task_id = match opt_str(args, "taskId") {
        Some(raw) => Some(
            state
                .task(raw)
                .ok_or_else(|| format!("task not found: {raw}"))?
                .id
                .clone(),
        ),
        None => binding
            .task_id
            .clone()
            .filter(|id| state.task(id).is_some()),
    };
    let wp_id = match opt_str(args, "workProductId") {
        Some(raw) => Some(
            state
                .work_product(raw)
                .ok_or_else(|| format!("work product not found: {raw}"))?
                .id
                .clone(),
        ),
        None => task_id
            .as_deref()
            .and_then(|tid| state.task(tid))
            .and_then(|t| t.work_product_id.clone()),
    };
    let body_arg = opt_str(args, "body");
    let doc_id_arg = opt_str(args, "documentId");
    let path_arg = opt_str(args, "path");
    let text_arg = opt_str(args, "text");
    let provided = [body_arg.is_some(), doc_id_arg.is_some(), path_arg.is_some()]
        .iter()
        .filter(|b| **b)
        .count();
    if provided > 1 {
        return Err("Give exactly 1 of body, documentId or path".to_string());
    }
    let content = if let Some(doc_id) = doc_id_arg {
        state
            .document(doc_id)
            .ok_or_else(|| format!("document not found: {doc_id}"))?
            .body
            .clone()
    } else if let Some(rel) = path_arg {
        let rel_path = std::path::Path::new(rel);
        if rel_path.is_absolute()
            || rel_path.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            })
        {
            return Err("path must be relative to your task working directory".to_string());
        }
        let work_key = task_id.clone().unwrap_or_else(|| binding.run_id.clone());
        let full = CompanyStore::new(binding.home.clone())
            .work_dir(&work_key)
            .join(rel_path);
        std::fs::read_to_string(&full)
            .map_err(|e| format!("cannot read handed-over file {}: {e}", full.display()))?
    } else if let Some(body) = body_arg {
        body.to_string()
    } else if let Some(text) = text_arg {
        text.to_string()
    } else {
        return Err("Give one of body, documentId or path".to_string());
    };
    if content.chars().count() > 500_000 {
        return Err("handed-over content exceeds 500000 characters".to_string());
    }
    let deliverable_flag = args.get("deliverable").and_then(|v| v.as_bool());
    let note = opt_str(args, "note").unwrap_or("hand_over");
    let operation_id = opt_str(args, "operationId").map(str::to_string);
    let base_rev = args.get("baseRevisionId").and_then(|v| v.as_str());
    // Always record an attachment document on the task (or work product/company).
    let attach_owner_kind = if task_id.is_some() {
        "task"
    } else if wp_id.is_some() {
        "work_product"
    } else {
        "company"
    };
    let attach_owner_id = task_id
        .clone()
        .or_else(|| wp_id.clone())
        .unwrap_or_else(|| "company".to_string());
    let attach_key = format!("handover-{}", crate::company::ids::new_id("h"));
    let attach_doc = new_doc(
        attach_owner_kind,
        &attach_owner_id,
        &attach_key,
        &title,
        if content.is_empty() { &title } else { &content },
    );
    let attach_doc_id = attach_doc.id.clone();
    state.documents.push(attach_doc);
    if let Some(tid) = &task_id {
        if let Some(t) = state.task_mut(tid) {
            if !t.document_ids.contains(&attach_doc_id) {
                t.document_ids.push(attach_doc_id.clone());
            }
            t.updated_at = utc_now_iso();
            t.updated_ms = crate::company::ids::now_ms();
        }
    }
    // Optionally write a new deliverable revision.
    let mut deliverable_val = Value::Null;
    let wants_deliverable = wp_id.is_some()
        && (deliverable_flag == Some(true)
            || (deliverable_flag != Some(false)
                && (body_arg.is_some() || doc_id_arg.is_some() || text_arg.is_some())));
    if wants_deliverable {
        let wp_id = wp_id.clone().unwrap();
        let wp = state
            .work_product(&wp_id)
            .cloned()
            .ok_or_else(|| format!("work product not found: {wp_id}"))?;
        let deliverable_body = text_arg.unwrap_or(&content);
        let idx = state.documents.iter().position(|d| {
            d.owner_kind == "work_product" && d.owner_id == wp_id && d.key == "deliverable"
        });
        let mut replayed = false;
        let doc_id;
        if let Some(i) = idx {
            if operation_id.is_some() && state.documents[i].last_operation_id == operation_id {
                replayed = true;
                doc_id = state.documents[i].id.clone();
            } else {
                let current_rev = state.documents[i].revision_id.clone();
                if base_rev != Some(current_rev.as_str()) {
                    return Err(
                        "base revision changed or missing; read the deliverable first and pass baseRevisionId"
                            .to_string(),
                    );
                }
                let doc = &mut state.documents[i];
                add_revision(doc, &title, deliverable_body, note);
                doc.last_operation_id = operation_id.clone();
                doc_id = doc.id.clone();
            }
        } else {
            let mut doc = new_doc(
                "work_product",
                &wp_id,
                "deliverable",
                &title,
                deliverable_body,
            );
            doc.last_operation_id = operation_id.clone();
            doc_id = doc.id.clone();
            state.documents.push(doc);
        }
        let (rev, rev_id, doc_rev, doc_title) = {
            let d = state.document(&doc_id).unwrap();
            (
                d.revision,
                d.revision_id.clone(),
                d.revision,
                d.title.clone(),
            )
        };
        deliverable_val = json!({
            "workProductId": wp_id,
            "documentId": doc_id,
            "revision": rev,
            "revisionId": rev_id,
            "title": doc_title,
            "note": note,
            "replayed": replayed,
            "workProductTitle": wp.title,
            "_revision": doc_rev,
        });
    }
    if let Some(tid) = task_id.as_deref() {
        add_activity(
            state,
            Some(tid),
            Some(&binding.run_id),
            actor_of(binding),
            "handover",
            json!({"title": title, "documentId": attach_doc_id, "workProductId": wp_id, "deliverable": !deliverable_val.is_null(), "note": note}),
        );
    }
    Ok(json!({
        "taskId": task_id,
        "workProductId": wp_id,
        "documentId": attach_doc_id,
        "attachment": doc_summary(state.document(&attach_doc_id).unwrap()),
        "deliverable": deliverable_val,
        "note": note,
    }))
}

fn handle_reassign_task(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let raw = req_str(args, "taskId")?;
    let task = state
        .task(raw)
        .ok_or_else(|| format!("task not found: {raw}"))?
        .clone();
    if binding.task_id.as_deref() == Some(task.id.as_str()) {
        return Err(
            "Use create_task to give out part of your own task; reassign_task is for another task."
                .to_string(),
        );
    }
    if matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled) {
        return Err(format!("{} is already closed", task.identifier));
    }
    let target_raw = req_str(args, "assigneeAgentId")?;
    let target = state
        .agent(target_raw)
        .ok_or_else(|| format!("agent not found: {target_raw}"))?
        .clone();
    if target.status != AgentStatus::Active {
        return Err(format!(
            "cannot reassign to {} because the agent is {}",
            target.name,
            target.status.as_str()
        ));
    }
    let reason = req_str(args, "reason")?.to_string();
    let old_assignee = task.assignee.clone();
    {
        let t = state.task_mut(&task.id).unwrap();
        t.assignee = Some(Actor::agent(&target.id));
        t.checkout = None;
        if t.status == TaskStatus::InReview {
            t.status = TaskStatus::Todo;
        }
        t.updated_at = utc_now_iso();
        t.updated_ms = crate::company::ids::now_ms();
    }
    add_activity(
        state,
        Some(&task.id),
        Some(&binding.run_id),
        actor_of(binding),
        "reassigned",
        json!({
            "from": old_assignee,
            "to": {"kind": "agent", "id": target.id, "name": target.name},
            "reason": reason,
        }),
    );
    let wake = crate::company::wakes::enqueue_wake(
        state,
        &target.id,
        Some(&task.id),
        "reassigned",
        Some(&crate::company::ids::new_id("reas")),
    );
    let updated = state.task(&task.id).unwrap().clone();
    Ok(json!({
        "task": updated,
        "wake": wake,
        "previousAssignee": old_assignee,
        "newAssignee": target.id,
    }))
}

fn handle_reply_to_request(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let thread_id = req_str(args, "threadId")?;
    let disposition = opt_str(args, "disposition");
    if let Some(d) = disposition {
        if d != "answered" && d != "withdrawn" {
            return Err("disposition must be answered or withdrawn".to_string());
        }
    }
    let mut body = opt_str(args, "body")
        .or_else(|| opt_str(args, "message"))
        .unwrap_or("")
        .to_string();
    if let Some(doc) = args.get("document").filter(|v| v.is_object()) {
        let dtitle = doc.get("title").and_then(|v| v.as_str()).unwrap_or("");
        let dbody = doc.get("body").and_then(|v| v.as_str()).unwrap_or("");
        if !dbody.trim().is_empty() {
            if !body.is_empty() {
                body.push_str("\n\n");
            }
            if !dtitle.trim().is_empty() {
                body.push_str(dtitle.trim());
                body.push_str("\n\n");
            }
            body.push_str(dbody);
        }
    }
    if body.trim().is_empty() {
        return Err("body is required".to_string());
    }
    let idx = state
        .inbox
        .iter()
        .position(|i| i.id == thread_id)
        .ok_or_else(|| format!("request thread not found: {thread_id}"))?;
    if state.inbox[idx].agent_id != binding.agent_id {
        return Err("this request thread belongs to another agent".to_string());
    }
    let now = utc_now_iso();
    let msg = new_inbox_message(actor_of(binding), &body);
    let new_status = match disposition {
        Some("answered") => InteractionStatus::Answered,
        Some("withdrawn") => InteractionStatus::Withdrawn,
        _ => InteractionStatus::Pending,
    };
    {
        let item = &mut state.inbox[idx];
        item.messages.push(msg.clone());
        item.status = new_status;
        if matches!(
            new_status,
            InteractionStatus::Answered | InteractionStatus::Withdrawn
        ) {
            item.answer = Some(body.clone());
            item.answered_ms = Some(crate::company::ids::now_ms());
        }
        item.updated_at = now;
    }
    let item = state.inbox[idx].clone();
    if let Some(tid) = item.task_id.clone() {
        add_activity(
            state,
            Some(&tid),
            Some(&binding.run_id),
            actor_of(binding),
            "reply_sent",
            json!({"threadId": item.id, "disposition": disposition}),
        );
    }
    Ok(json!({"request": item, "message": msg}))
}

fn handle_read_progress(state: &CompanyState, args: &Value) -> Result<Value, String> {
    let from = opt_str(args, "from");
    let to = opt_str(args, "to");
    let in_range = |iso: &str| -> bool {
        let day = iso.get(..10).unwrap_or(iso);
        from.is_none_or(|f| day >= f) && to.is_none_or(|t| day <= t)
    };
    let mut by_status = serde_json::Map::new();
    for t in &state.tasks {
        let entry = by_status
            .entry(t.status.as_str().to_string())
            .or_insert_with(|| json!(0));
        if let Some(n) = entry.as_u64() {
            *entry = json!(n + 1);
        }
    }
    let open_tasks: Vec<Value> = state
        .tasks
        .iter()
        .filter(|t| t.status.is_open())
        .take(100)
        .map(|t| {
            json!({
                "id": t.id,
                "identifier": t.identifier,
                "title": t.title,
                "status": t.status.as_str(),
                "assignee": t.assignee,
                "parentTaskId": t.parent_task_id,
                "blockedReason": t.blocked_reason,
                "blockedBy": t.blocked_by_task_ids,
                "reviewOfTaskId": t.review_of_task_id,
                "workProductId": t.work_product_id,
                "updatedAt": t.updated_at,
            })
        })
        .collect();
    let blocked: Vec<Value> = state
        .tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Blocked)
        .map(|t| {
            json!({
                "id": t.id,
                "identifier": t.identifier,
                "title": t.title,
                "assignee": t.assignee,
                "blockedReason": t.blocked_reason,
                "blockedBy": t.blocked_by_task_ids,
                "blockedByOpen": t.blocked_by_task_ids.iter().filter_map(|b| state.task(b)).filter(|b| b.status.is_open()).map(|b| b.identifier.clone()).collect::<Vec<_>>(),
            })
        })
        .collect();
    let mut wp_by_status = serde_json::Map::new();
    for w in &state.work_products {
        let entry = wp_by_status
            .entry(w.status.as_str().to_string())
            .or_insert_with(|| json!(0));
        if let Some(n) = entry.as_u64() {
            *entry = json!(n + 1);
        }
    }
    let agents: Vec<Value> = state
        .agents
        .iter()
        .map(|a| {
            let runs: Vec<&crate::company::model::Run> = state
                .runs
                .iter()
                .filter(|r| r.agent_id == a.id && in_range(&r.created_at))
                .collect();
            let cost: f64 = state
                .cost_events
                .iter()
                .filter(|e| {
                    e.agent_id.as_deref() == Some(a.id.as_str()) && in_range(&e.occurred_at)
                })
                .map(|e| e.cost_cents)
                .sum();
            json!({
                "id": a.id,
                "name": a.name,
                "role": a.role,
                "status": a.status.as_str(),
                "openTasks": state.tasks.iter().filter(|t| t.status.is_actionable() && t.assignee.as_ref().is_some_and(|x| x.kind == ActorKind::Agent && x.id == a.id)).count(),
                "runs": runs.len(),
                "completedRuns": runs.iter().filter(|r| r.status == crate::company::model::RunStatus::Completed).count(),
                "failedRuns": runs.iter().filter(|r| r.status == crate::company::model::RunStatus::Failed).count(),
                "noProgressRuns": runs.iter().filter(|r| r.outcome.as_deref() == Some("no_progress")).count(),
                "costCents": cost,
                "lastActiveMs": runs.iter().filter_map(|r| r.finished_ms.or(r.started_ms)).max(),
            })
        })
        .collect();
    let mut runs_sorted: Vec<&crate::company::model::Run> = state
        .runs
        .iter()
        .filter(|r| in_range(&r.created_at))
        .collect();
    runs_sorted.sort_by_key(|r| std::cmp::Reverse(r.created_ms));
    let recent_runs: Vec<Value> = runs_sorted
        .into_iter()
        .take(20)
        .map(|r| {
            json!({
                "id": r.id,
                "agentId": r.agent_id,
                "taskId": r.task_id,
                "status": r.status.as_str(),
                "outcome": r.outcome,
                "wakeReason": r.wake_reason,
                "costCents": r.cost_cents,
                "startedAt": r.started_at,
                "finishedAt": r.finished_at,
                "summary": r.summary.as_deref().map(|s| crate::util::truncate_chars(s, 200)),
            })
        })
        .collect();
    let mut acts: Vec<&crate::company::model::Activity> = state
        .activities
        .iter()
        .filter(|a| in_range(&a.created_at))
        .collect();
    acts.sort_by_key(|a| std::cmp::Reverse(a.created_ms));
    let recent_activity: Vec<Value> = acts
        .into_iter()
        .take(30)
        .map(|a| {
            json!({
                "id": a.id,
                "taskId": a.task_id,
                "runId": a.run_id,
                "actor": a.actor,
                "kind": a.kind,
                "createdAt": a.created_at,
                "data": a.data,
            })
        })
        .collect();
    let pending_inbox: Vec<Value> = state
        .inbox
        .iter()
        .filter(|i| i.status == InteractionStatus::Pending)
        .map(|i| {
            json!({
                "id": i.id,
                "kind": match i.kind { InteractionKind::Question => "question", InteractionKind::Approval => "approval" },
                "agentId": i.agent_id,
                "taskId": i.task_id,
                "title": i.title,
                "createdAt": i.created_at,
            })
        })
        .collect();
    let now_ms = crate::company::ids::now_ms();
    let pending_wakes = state
        .wakes
        .iter()
        .filter(|w| w.status == crate::company::model::WakeStatus::Pending)
        .count();
    let scheduled_wakes = state
        .wakes
        .iter()
        .filter(|w| {
            w.status == crate::company::model::WakeStatus::Pending
                && w.not_before_ms.is_some_and(|t| t > now_ms)
        })
        .count();
    let work_products: Vec<Value> = state
        .work_products
        .iter()
        .filter(|w| w.status == WpStatus::Open)
        .take(50)
        .map(|w| {
            let (done, total, open) = wp_tasks(state, &w.id, None);
            json!({
                "id": w.id,
                "title": w.title,
                "stageKey": w.stage_key,
                "status": w.status.as_str(),
                "tasks": {"done": done, "total": total, "open": open},
                "updatedAt": w.updated_at,
            })
        })
        .collect();
    Ok(json!({
        "generatedAt": utc_now_iso(),
        "businessFunctionId": opt_str(args, "businessFunctionId"),
        "from": from,
        "to": to,
        "company": {"name": state.company.name, "taskKey": state.company.task_key},
        "tasks": {
            "total": state.tasks.len(),
            "open": state.tasks.iter().filter(|t| t.status.is_open()).count(),
            "byStatus": by_status,
            "openItems": open_tasks,
            "blocked": blocked,
        },
        "workProducts": {
            "total": state.work_products.len(),
            "byStatus": wp_by_status,
            "openItems": work_products,
        },
        "agents": agents,
        "recentRuns": recent_runs,
        "recentActivity": recent_activity,
        "inbox": {"pending": pending_inbox.len(), "items": pending_inbox},
        "wakes": {"pending": pending_wakes, "scheduled": scheduled_wakes},
        "metrics": {},
    }))
}

fn valid_measure_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !key.starts_with('-')
        && !key.ends_with('-')
}

fn valid_day(day: &str) -> bool {
    if day.len() != 10 {
        return false;
    }
    let b = day.as_bytes();
    if b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let y: Result<u32, _> = day[0..4].parse();
    let m: Result<u32, _> = day[5..7].parse();
    let d: Result<u32, _> = day[8..10].parse();
    match (y, m, d) {
        (Ok(y), Ok(m), Ok(d)) => y >= 1970 && (1..=12).contains(&m) && (1..=31).contains(&d),
        _ => false,
    }
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = ((m as i64) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + (d as i64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn parse_iso_ms(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    if raw.len() < 10 {
        return None;
    }
    let day = &raw[..10];
    if !valid_day(day) {
        return None;
    }
    let y: i64 = day[0..4].parse().ok()?;
    let m: u32 = day[5..7].parse().ok()?;
    let d: u32 = day[8..10].parse().ok()?;
    let mut secs = days_from_civil(y, m, d) * 86_400;
    if raw.len() >= 19 {
        let h: i64 = raw[11..13].parse().ok()?;
        let mi: i64 = raw[14..16].parse().ok()?;
        let s: i64 = raw[17..19].parse().ok()?;
        if !(0..24).contains(&h) || !(0..60).contains(&mi) || !(0..60).contains(&s) {
            return None;
        }
        secs += h * 3600 + mi * 60 + s;
    }
    Some((secs.max(0) as u64) * 1000)
}

fn round4(x: f64) -> f64 {
    (x * 10_000.0).round() / 10_000.0
}

fn median_f64(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = values.len();
    if n % 2 == 1 {
        Some(values[n / 2])
    } else {
        Some((values[n / 2 - 1] + values[n / 2]) / 2.0)
    }
}

fn parse_skill_markdown(raw: &str) -> (String, String) {
    let normalized = raw.replace("\r\n", "\n");
    if let Some(rest) = normalized.strip_prefix("---\n") {
        if let Some(pos) = rest.find("\n---") {
            let front = &rest[..pos];
            let after = rest[pos + 4..].trim_start_matches('\n').to_string();
            let mut description = String::new();
            let mut name = String::new();
            for line in front.lines() {
                if let Some(v) = line.strip_prefix("description:") {
                    description = v.trim().trim_matches('"').trim_matches('\'').to_string();
                } else if let Some(v) = line.strip_prefix("name:") {
                    name = v.trim().trim_matches('"').trim_matches('\'').to_string();
                }
            }
            let desc = if description.is_empty() {
                name
            } else {
                description
            };
            return (desc, after);
        }
    }
    (String::new(), normalized)
}

fn handle_write_skill(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let slug = req_str(args, "slug")?.to_string();
    if !valid_measure_key(&slug) {
        return Err("skill slug must be lowercase words separated by hyphens".to_string());
    }
    let (mut description, body) = if let Some(files) = args.get("files").and_then(|v| v.as_array())
    {
        if files.is_empty() {
            return Err("files must not be empty".to_string());
        }
        let file = files
            .iter()
            .find(|f| {
                f.get("path")
                    .and_then(|v| v.as_str())
                    .is_some_and(|p| p.eq_ignore_ascii_case("SKILL.md"))
            })
            .or_else(|| files.first())
            .unwrap();
        let raw = file
            .get("body")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "each skill file needs a body string".to_string())?;
        parse_skill_markdown(raw)
    } else {
        let raw = args
            .get("body")
            .and_then(|v| v.as_str())
            .or_else(|| args.get("text").and_then(|v| v.as_str()))
            .or_else(|| args.get("content").and_then(|v| v.as_str()))
            .ok_or_else(|| "files or body is required".to_string())?;
        let (desc, clean) = parse_skill_markdown(raw);
        let desc = opt_str(args, "description")
            .map(str::to_string)
            .filter(|s| !s.is_empty())
            .unwrap_or(desc);
        (desc, clean)
    };
    if description.trim().is_empty() {
        description = slug.clone();
    }
    let reason = opt_str(args, "reason").unwrap_or("");
    let now = utc_now_iso();
    let changed;
    if let Some(skill) = state.skills.iter_mut().find(|s| s.slug == slug) {
        skill.description = description.clone();
        skill.body = body.clone();
        skill.version += 1;
        skill.updated_at = now.clone();
        changed = "updated";
    } else {
        state.skills.push(crate::company::model::Skill {
            slug: slug.clone(),
            description: description.clone(),
            body: body.clone(),
            version: 1,
            updated_at: now.clone(),
        });
        changed = "created";
    }
    let skill = state
        .skills
        .iter()
        .find(|s| s.slug == slug)
        .unwrap()
        .clone();
    add_activity(
        state,
        binding.task_id.as_deref(),
        Some(&binding.run_id),
        actor_of(binding),
        "skill_written",
        json!({"slug": slug, "version": skill.version, "changed": changed, "reason": reason}),
    );
    Ok(json!({"skill": skill, "changed": changed}))
}

fn handle_edit_skill(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let slug = req_str(args, "slug")?.to_string();
    let file = opt_str(args, "file").unwrap_or("SKILL.md");
    if !file.eq_ignore_ascii_case("SKILL.md") {
        return Err("only SKILL.md is editable in M1b".to_string());
    }
    let mode = opt_str(args, "mode").unwrap_or("replace");
    let text = args
        .get("text")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "text is required".to_string())?;
    let idx = state
        .skills
        .iter()
        .position(|s| s.slug == slug)
        .ok_or_else(|| format!("skill not found: {slug}"))?;
    let body = {
        let skill = &mut state.skills[idx];
        match mode {
            "replace" => {
                if let Some(find) = opt_str(args, "find") {
                    let count = skill.body.matches(find).count();
                    if count != 1 {
                        return Err(format!(
                            "find must match exactly 1 place in the skill (matched {count})"
                        ));
                    }
                    skill.body = skill.body.replacen(find, text, 1);
                } else {
                    skill.body = text.to_string();
                }
            }
            "append" => {
                if !skill.body.is_empty() {
                    if !skill.body.ends_with('\n') {
                        skill.body.push('\n');
                    }
                    skill.body.push('\n');
                }
                skill.body.push_str(text);
            }
            other => return Err(format!("mode must be replace or append (got `{other}`)")),
        }
        skill.version += 1;
        skill.updated_at = utc_now_iso();
        skill.body.clone()
    };
    let skill = state.skills[idx].clone();
    add_activity(
        state,
        binding.task_id.as_deref(),
        Some(&binding.run_id),
        actor_of(binding),
        "skill_edited",
        json!({"slug": slug, "version": skill.version, "mode": mode, "bodyChars": body.chars().count()}),
    );
    Ok(json!({"skill": skill, "changed": true}))
}

fn parse_routine_schedule(
    args: &Value,
    now_ms: u64,
) -> Result<(String, u64, String, String, u64), String> {
    let sched = args.get("schedule").filter(|v| v.is_object());
    if let Some(sched) = sched {
        if let Some(cron) = sched
            .get("cron")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            crate::company::schedule::validate_cron(cron)?;
            let tz = sched
                .get("timezone")
                .and_then(|v| v.as_str())
                .unwrap_or("UTC")
                .to_string();
            let next = crate::company::schedule::cron_next_after(now_ms, cron)?;
            return Ok(("cron".to_string(), 0, cron.to_string(), tz, next));
        }
        if let Some(mins) = sched.get("everyMinutes").and_then(|v| v.as_u64()) {
            if mins == 0 {
                return Err("everyMinutes must be positive".to_string());
            }
            let secs = mins.saturating_mul(60);
            return Ok((
                "interval".to_string(),
                secs,
                String::new(),
                "UTC".to_string(),
                now_ms.saturating_add(secs.saturating_mul(1000)),
            ));
        }
        if let Some(secs) = sched.get("intervalSeconds").and_then(|v| v.as_u64()) {
            if secs == 0 {
                return Err("intervalSeconds must be positive".to_string());
            }
            return Ok((
                "interval".to_string(),
                secs,
                String::new(),
                "UTC".to_string(),
                now_ms.saturating_add(secs.saturating_mul(1000)),
            ));
        }
        return Err("schedule needs cron or everyMinutes or intervalSeconds".to_string());
    }
    if let Some(mins) = args.get("everyMinutes").and_then(|v| v.as_u64()) {
        if mins == 0 {
            return Err("everyMinutes must be positive".to_string());
        }
        let secs = mins.saturating_mul(60);
        return Ok((
            "interval".to_string(),
            secs,
            String::new(),
            "UTC".to_string(),
            now_ms.saturating_add(secs.saturating_mul(1000)),
        ));
    }
    if let Some(secs) = args.get("intervalSeconds").and_then(|v| v.as_u64()) {
        if secs == 0 {
            return Err("intervalSeconds must be positive".to_string());
        }
        return Ok((
            "interval".to_string(),
            secs,
            String::new(),
            "UTC".to_string(),
            now_ms.saturating_add(secs.saturating_mul(1000)),
        ));
    }
    Err("schedule is required (cron or everyMinutes/intervalSeconds)".to_string())
}

fn string_array(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn handle_create_routine(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let name = req_str(args, "name")?.to_string();
    let instructions = req_str(args, "instructions")?.to_string();
    let assign_raw = opt_str(args, "assignTo")
        .or_else(|| opt_str(args, "agentId"))
        .ok_or_else(|| "assignTo (agent id or name) is required".to_string())?;
    let agent = state
        .agent(assign_raw)
        .ok_or_else(|| format!("agent not found: {assign_raw}"))?
        .clone();
    let now_ms = crate::company::ids::now_ms();
    let (trigger_kind, interval_seconds, cron, timezone, next_run_ms) =
        parse_routine_schedule(args, now_ms)?;
    let skills = string_array(args, "skills");
    for slug in &skills {
        if !state.skills.iter().any(|s| s.slug == *slug) {
            return Err(format!("skill not found: {slug}"));
        }
    }
    let document_ids = string_array(args, "documentIds");
    for did in &document_ids {
        if state.document(did).is_none() {
            return Err(format!("document not found: {did}"));
        }
    }
    let task_title = opt_str(args, "taskTitle")
        .map(str::to_string)
        .unwrap_or_else(|| format!("{name}: {{date}}"));
    let now = utc_now_iso();
    let routine = Routine {
        id: crate::company::ids::new_id("rtn"),
        name,
        instructions,
        agent_id: agent.id,
        task_title: Some(task_title),
        enabled: true,
        trigger_kind,
        interval_seconds,
        cron,
        timezone,
        skills,
        document_ids,
        next_run_ms,
        last_run_ms: None,
        last_task_id: None,
        reason: opt_str(args, "reason").unwrap_or("").to_string(),
        created_by: Some(binding.agent_id.clone()),
        created_at: now.clone(),
        updated_at: now,
        created_ms: now_ms,
    };
    let out = routine.clone();
    state.routines.push(routine);
    add_activity(
        state,
        binding.task_id.as_deref(),
        Some(&binding.run_id),
        actor_of(binding),
        "routine_created",
        json!({"routineId": out.id, "name": out.name, "trigger": out.trigger_kind, "nextRunMs": out.next_run_ms}),
    );
    serde_json::to_value(&out).map_err(|e| e.to_string())
}

fn handle_list_routines(state: &CompanyState) -> Result<Value, String> {
    Ok(json!({"items": state.routines}))
}

fn handle_update_routine(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let rid = req_str(args, "routineId")?;
    let idx = state
        .routines
        .iter()
        .position(|r| r.id == rid)
        .ok_or_else(|| format!("routine not found: {rid}"))?;
    let now_ms = crate::company::ids::now_ms();
    let schedule_changed = args.get("schedule").is_some()
        || args.get("intervalSeconds").is_some()
        || args.get("everyMinutes").is_some();
    if let Some(raw) = opt_str(args, "assignTo").or_else(|| opt_str(args, "agentId")) {
        let agent = state
            .agent(raw)
            .ok_or_else(|| format!("agent not found: {raw}"))?
            .clone();
        state.routines[idx].agent_id = agent.id;
    }
    if let Some(v) = opt_str(args, "name") {
        state.routines[idx].name = v.to_string();
    }
    if let Some(v) = opt_str(args, "instructions") {
        state.routines[idx].instructions = v.to_string();
    }
    if let Some(v) = opt_str(args, "taskTitle") {
        state.routines[idx].task_title = Some(v.to_string());
    }
    if let Some(v) = opt_str(args, "reason") {
        state.routines[idx].reason = v.to_string();
    }
    if args.get("skills").is_some() {
        let skills = string_array(args, "skills");
        for slug in &skills {
            if !state.skills.iter().any(|s| s.slug == *slug) {
                return Err(format!("skill not found: {slug}"));
            }
        }
        state.routines[idx].skills = skills;
    }
    if args.get("documentIds").is_some() {
        let docs = string_array(args, "documentIds");
        for did in &docs {
            if state.document(did).is_none() {
                return Err(format!("document not found: {did}"));
            }
        }
        state.routines[idx].document_ids = docs;
    }
    let old_enabled = state.routines[idx].enabled;
    if let Some(enabled) = args
        .get("enabled")
        .and_then(|v| v.as_bool())
        .or_else(|| args.get("scheduleEnabled").and_then(|v| v.as_bool()))
    {
        state.routines[idx].enabled = enabled;
    }
    if schedule_changed {
        let (kind, interval, cron, tz, next) = parse_routine_schedule(args, now_ms)?;
        let r = &mut state.routines[idx];
        r.trigger_kind = kind;
        r.interval_seconds = interval;
        r.cron = cron;
        r.timezone = tz;
        r.next_run_ms = next;
    } else if !old_enabled
        && state.routines[idx].enabled
        && state.routines[idx].next_run_ms <= now_ms
    {
        let r = &mut state.routines[idx];
        r.next_run_ms = match r.trigger_kind.as_str() {
            "interval" => now_ms.saturating_add(r.interval_seconds.max(1).saturating_mul(1000)),
            "cron" => crate::company::schedule::cron_next_after(now_ms, &r.cron)
                .unwrap_or_else(|_| now_ms + 60_000),
            _ => now_ms + 60_000,
        };
    }
    state.routines[idx].updated_at = utc_now_iso();
    let out = state.routines[idx].clone();
    add_activity(
        state,
        binding.task_id.as_deref(),
        Some(&binding.run_id),
        actor_of(binding),
        "routine_updated",
        json!({"routineId": out.id, "enabled": out.enabled}),
    );
    serde_json::to_value(&out).map_err(|e| e.to_string())
}

fn handle_delete_routine(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let rid = req_str(args, "routineId")?;
    let idx = state
        .routines
        .iter()
        .position(|r| r.id == rid)
        .ok_or_else(|| format!("routine not found: {rid}"))?;
    let removed = state.routines.remove(idx);
    add_activity(
        state,
        binding.task_id.as_deref(),
        Some(&binding.run_id),
        actor_of(binding),
        "routine_deleted",
        json!({"routineId": removed.id, "name": removed.name, "reason": opt_str(args, "reason")}),
    );
    Ok(json!({"deleted": removed.id}))
}

fn measure_values<'a>(state: &'a CompanyState, key: &str) -> Vec<&'a Reading> {
    let mut readings: Vec<&Reading> = state
        .readings
        .iter()
        .filter(|r| r.measure_key == key)
        .collect();
    readings.sort_by_key(|r| r.read_at_ms);
    readings
}

fn measure_current(state: &CompanyState, key: &str) -> (Option<f64>, f64, Option<Reading>) {
    let readings = measure_values(state, key);
    let Some(last) = readings.last() else {
        return (None, 0.0, None);
    };
    let trend = if readings.len() >= 2 {
        let first = readings.first().unwrap();
        let span = last.read_at_ms.saturating_sub(first.read_at_ms) as f64;
        if span > 0.0 {
            round4((last.value - first.value) / (span / 86_400_000.0))
        } else {
            0.0
        }
    } else {
        0.0
    };
    (Some(last.value), trend, Some((*last).clone()))
}

fn handle_declare_measure(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let key = req_str(args, "key")?.to_string();
    if !valid_measure_key(&key) {
        return Err("measure key must be lowercase words separated by hyphens".to_string());
    }
    if state.measure(&key).is_some() {
        return Err(format!("measure key already exists: {key}"));
    }
    let name = req_str(args, "name")?.to_string();
    let unit = opt_str(args, "unit").unwrap_or("count").to_string();
    let better_raw = opt_str(args, "better").unwrap_or("higher");
    let better = match better_raw {
        "higher" | "up" | "increase" => "higher",
        "lower" | "down" | "decrease" => "lower",
        other => return Err(format!("better must be higher or lower (got `{other}`)")),
    }
    .to_string();
    let description = opt_str(args, "description")
        .map(str::to_string)
        .or_else(|| {
            args.get("meaning").map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
        })
        .unwrap_or_default();
    let source = opt_str(args, "source").unwrap_or("agent").to_string();
    let now = utc_now_iso();
    let measure = Measure {
        id: crate::company::ids::new_id("msr"),
        key: key.clone(),
        name,
        unit,
        better,
        description,
        source,
        created_at: now.clone(),
        created_ms: crate::company::ids::now_ms(),
    };
    state.measures.push(measure.clone());
    add_activity(
        state,
        binding.task_id.as_deref(),
        Some(&binding.run_id),
        actor_of(binding),
        "measure_declared",
        json!({"key": key, "name": measure.name}),
    );
    serde_json::to_value(&measure).map_err(|e| e.to_string())
}

fn handle_record_reading(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let measure_key = opt_str(args, "measureKey")
        .or_else(|| opt_str(args, "metricKey"))
        .ok_or_else(|| "measureKey is required".to_string())?
        .to_string();
    if state.measure(&measure_key).is_none() {
        return Err(format!("measure not declared: {measure_key}"));
    }
    let value = args
        .get("value")
        .and_then(|v| v.as_f64())
        .ok_or_else(|| "numeric value is required".to_string())?;
    if !value.is_finite() {
        return Err("value must be a finite number".to_string());
    }
    let now = utc_now_iso();
    let now_ms = crate::company::ids::now_ms();
    let (read_at, read_at_ms) = if let Some(raw) = opt_str(args, "readAt") {
        let ms = parse_iso_ms(raw).ok_or_else(|| {
            format!("invalid readAt datetime `{raw}` (use ISO YYYY-MM-DDTHH:MM:SSZ)")
        })?;
        (raw.to_string(), ms)
    } else {
        (now.clone(), now_ms)
    };
    let task_id = match opt_str(args, "taskId") {
        Some(raw) => Some(
            state
                .task(raw)
                .ok_or_else(|| format!("task not found: {raw}"))?
                .id
                .clone(),
        ),
        None => binding
            .task_id
            .clone()
            .filter(|id| state.task(id).is_some()),
    };
    let work_product_id = match opt_str(args, "workProductId") {
        Some(raw) => Some(
            state
                .work_product(raw)
                .ok_or_else(|| format!("work product not found: {raw}"))?
                .id
                .clone(),
        ),
        None => task_id
            .as_deref()
            .and_then(|tid| state.task(tid))
            .and_then(|t| t.work_product_id.clone()),
    };
    let mut choice_value = opt_str(args, "choiceValue")
        .or_else(|| opt_str(args, "choice_value"))
        .map(str::to_string);
    if choice_value.is_none() {
        if let Some(wp_id) = &work_product_id {
            if let Some(wp) = state.work_product(wp_id) {
                if let Some(exp) = state
                    .experiments
                    .iter()
                    .find(|e| e.measure_key == measure_key)
                {
                    choice_value = wp
                        .fields
                        .get(&exp.choice_field)
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                }
            }
        }
    }
    let sample_size = args.get("sampleSize").and_then(|v| v.as_u64());
    let reading = Reading {
        id: crate::company::ids::new_id("rdg"),
        measure_key: measure_key.clone(),
        value,
        read_at,
        read_at_ms,
        task_id: task_id.clone(),
        work_product_id,
        choice_value,
        sample_size,
        run_id: Some(binding.run_id.clone()),
        agent_id: Some(binding.agent_id.clone()),
        created_at: now.clone(),
        created_ms: now_ms,
    };
    state.readings.push(reading.clone());
    add_activity(
        state,
        task_id.as_deref().or(binding.task_id.as_deref()),
        Some(&binding.run_id),
        actor_of(binding),
        "reading_recorded",
        json!({"measureKey": measure_key, "value": value, "readingId": reading.id}),
    );
    serde_json::to_value(&reading).map_err(|e| e.to_string())
}

fn handle_read_north_star(state: &CompanyState, args: &Value) -> Result<Value, String> {
    let ns = state.active_north_star().cloned();
    let mut values = Vec::new();
    if let Some(ns) = &ns {
        for key in &ns.measure_keys {
            let Some(m) = state.measure(key) else {
                continue;
            };
            let (current, trend, latest) = measure_current(state, key);
            values.push(json!({
                "key": m.key,
                "name": m.name,
                "unit": m.unit,
                "better": m.better,
                "current": current,
                "trend": trend,
                "latestReading": latest.map(|r| json!({"value": r.value, "readAt": r.read_at, "day": r.read_at.get(..10).unwrap_or(&r.read_at), "readingId": r.id})),
            }));
        }
    }
    Ok(json!({
        "businessFunctionId": opt_str(args, "businessFunctionId"),
        "northStar": ns,
        "values": {"measures": values},
        "measures": state.measures,
    }))
}

fn goal_with_reading(state: &CompanyState, g: &Goal) -> Value {
    let (current, _trend, latest) = measure_current(state, &g.measure_key);
    let mut v = serde_json::to_value(g).unwrap_or(Value::Null);
    if let Some(obj) = v.as_object_mut() {
        obj.insert("current".into(), json!(current));
        obj.insert(
            "latestReading".into(),
            latest
                .map(|r| {
                    json!({
                        "value": r.value,
                        "readAt": r.read_at,
                        "day": r.read_at.get(..10).unwrap_or(&r.read_at),
                        "readingId": r.id,
                    })
                })
                .unwrap_or(Value::Null),
        );
    }
    v
}

fn handle_set_goal(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let measure_key = req_str(args, "measureKey")?.to_string();
    let measure = state
        .measure(&measure_key)
        .ok_or_else(|| format!("measure not declared: {measure_key}"))?
        .clone();
    let target = args
        .get("target")
        .and_then(|v| v.as_f64())
        .ok_or_else(|| "numeric target is required".to_string())?;
    if !target.is_finite() {
        return Err("target must be finite".to_string());
    }
    let start_on = req_str(args, "startOn")?.to_string();
    let end_on = req_str(args, "endOn")?.to_string();
    if !valid_day(&start_on) || !valid_day(&end_on) {
        return Err("startOn and endOn must be YYYY-MM-DD days".to_string());
    }
    if end_on <= start_on {
        return Err("endOn must come after startOn".to_string());
    }
    let start_value = if let Some(v) = args.get("startValue").and_then(|v| v.as_f64()) {
        Some(v)
    } else {
        state
            .readings
            .iter()
            .filter(|r| {
                r.measure_key == measure_key
                    && r.read_at.get(..10).unwrap_or("") <= start_on.as_str()
            })
            .max_by_key(|r| r.read_at_ms)
            .map(|r| r.value)
    };
    let approach = opt_str(args, "approach").unwrap_or("").to_string();
    let reason = opt_str(args, "reason").unwrap_or("").to_string();
    let title = opt_str(args, "title")
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}: reach {} by {}", measure.name, target, end_on));
    let now = utc_now_iso();
    let goal = Goal {
        id: crate::company::ids::new_id("goal"),
        measure_key,
        title,
        start_value,
        target,
        start_on,
        end_on,
        approach,
        reason,
        status: "active".to_string(),
        created_by_agent_id: Some(binding.agent_id.clone()),
        decision_reason: None,
        created_at: now.clone(),
        updated_at: now,
        decided_at: None,
        created_ms: crate::company::ids::now_ms(),
    };
    state.goals.push(goal.clone());
    add_activity(
        state,
        binding.task_id.as_deref(),
        Some(&binding.run_id),
        actor_of(binding),
        "goal_set",
        json!({"goalId": goal.id, "measureKey": goal.measure_key, "target": goal.target}),
    );
    Ok(goal_with_reading(state, &goal))
}

fn handle_list_goals(state: &CompanyState, args: &Value) -> Result<Value, String> {
    let status = opt_str(args, "status");
    let items: Vec<Value> = state
        .goals
        .iter()
        .filter(|g| status.is_none_or(|s| g.status == s))
        .map(|g| goal_with_reading(state, g))
        .collect();
    Ok(json!({"businessFunctionId": opt_str(args, "businessFunctionId"), "items": items}))
}

fn handle_change_goal(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let gid = req_str(args, "goalId")?;
    let idx = state
        .goals
        .iter()
        .position(|g| g.id == gid)
        .ok_or_else(|| format!("goal not found: {gid}"))?;
    if state.goals[idx].status != "active" {
        return Err("only active goals can be changed".to_string());
    }
    if let Some(target) = args.get("target").and_then(|v| v.as_f64()) {
        if !target.is_finite() {
            return Err("target must be finite".to_string());
        }
        state.goals[idx].target = target;
    }
    if let Some(end_on) = opt_str(args, "endOn") {
        if !valid_day(end_on) {
            return Err("endOn must be YYYY-MM-DD".to_string());
        }
        if end_on <= state.goals[idx].start_on.as_str() {
            return Err("endOn must come after startOn".to_string());
        }
        state.goals[idx].end_on = end_on.to_string();
    }
    if let Some(approach) = opt_str(args, "approach") {
        state.goals[idx].approach = approach.to_string();
    }
    state.goals[idx].updated_at = utc_now_iso();
    let goal = state.goals[idx].clone();
    add_activity(
        state,
        binding.task_id.as_deref(),
        Some(&binding.run_id),
        actor_of(binding),
        "goal_changed",
        json!({"goalId": goal.id, "reason": opt_str(args, "reason")}),
    );
    Ok(goal_with_reading(state, &goal))
}

fn handle_decide_goal(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let gid = req_str(args, "goalId")?;
    let status = req_str(args, "status")?;
    if !matches!(status, "met" | "missed" | "dropped") {
        return Err("status must be met, missed or dropped".to_string());
    }
    let reason = req_str(args, "reason")?.to_string();
    let idx = state
        .goals
        .iter()
        .position(|g| g.id == gid)
        .ok_or_else(|| format!("goal not found: {gid}"))?;
    if state.goals[idx].status != "active" {
        return Err("goal is already ended".to_string());
    }
    let now = utc_now_iso();
    {
        let g = &mut state.goals[idx];
        g.status = status.to_string();
        g.decision_reason = Some(reason.clone());
        g.decided_at = Some(now.clone());
        g.updated_at = now;
    }
    let goal = state.goals[idx].clone();
    add_activity(
        state,
        binding.task_id.as_deref(),
        Some(&binding.run_id),
        actor_of(binding),
        "goal_decided",
        json!({"goalId": goal.id, "status": status, "reason": reason}),
    );
    Ok(goal_with_reading(state, &goal))
}

fn experiment_with_medians(state: &CompanyState, exp: &Experiment) -> Value {
    let readings: Vec<&Reading> = state
        .readings
        .iter()
        .filter(|r| r.measure_key == exp.measure_key && r.read_at_ms >= exp.started_ms)
        .collect();
    let medians: Vec<Value> = exp
        .values
        .iter()
        .map(|v| {
            let vals: Vec<f64> = readings
                .iter()
                .filter(|r| r.choice_value.as_deref() == Some(v.as_str()))
                .map(|r| r.value)
                .collect();
            let sample = vals.len();
            json!({
                "value": v,
                "median": median_f64(vals),
                "sampleSize": sample,
            })
        })
        .collect();
    let mut out = serde_json::to_value(exp).unwrap_or(Value::Null);
    if let Some(obj) = out.as_object_mut() {
        obj.insert("medians".into(), json!(medians));
    }
    out
}

fn handle_start_experiment(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let question = req_str(args, "question")?.to_string();
    let choice_field = req_str(args, "choiceField")?.to_string();
    let values: Vec<String> = args
        .get("values")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if values.len() != 2 || values.iter().any(|v| v.trim().is_empty()) || values[0] == values[1] {
        return Err("values must be two different non-empty strings".to_string());
    }
    let measure_key = req_str(args, "measureKey")?.to_string();
    if state.measure(&measure_key).is_none() {
        return Err(format!("measure not declared: {measure_key}"));
    }
    let review_on = req_str(args, "reviewOn")?.to_string();
    if !valid_day(&review_on) {
        return Err("reviewOn must be YYYY-MM-DD".to_string());
    }
    let expected = opt_str(args, "expected").unwrap_or("").to_string();
    let now = utc_now_iso();
    let now_ms = crate::company::ids::now_ms();
    let exp = Experiment {
        id: crate::company::ids::new_id("exp"),
        question,
        choice_field,
        values,
        measure_key,
        expected,
        review_on,
        started_at: now.clone(),
        started_ms: now_ms,
        owner_agent_id: binding.agent_id.clone(),
        status: "running".to_string(),
        decision_result: None,
        chosen_value: None,
        decided_at: None,
        review_task_id: None,
        created_at: now.clone(),
        updated_at: now,
        created_ms: now_ms,
    };
    state.experiments.push(exp.clone());
    add_activity(
        state,
        binding.task_id.as_deref(),
        Some(&binding.run_id),
        actor_of(binding),
        "experiment_started",
        json!({"experimentId": exp.id, "question": exp.question, "measureKey": exp.measure_key, "reviewOn": exp.review_on}),
    );
    Ok(experiment_with_medians(state, &exp))
}

fn handle_list_experiments(state: &CompanyState, args: &Value) -> Result<Value, String> {
    let items: Vec<Value> = state
        .experiments
        .iter()
        .map(|e| experiment_with_medians(state, e))
        .collect();
    Ok(json!({"businessFunctionId": opt_str(args, "businessFunctionId"), "items": items}))
}

fn close_experiment_review_task(
    state: &mut CompanyState,
    review_task_id: Option<&str>,
    resolution: &str,
    actor: &Actor,
    run_id: Option<&str>,
) {
    let Some(tid) = review_task_id else { return };
    let before = match state.task(tid) {
        Some(t) if t.status.is_open() => t.status,
        _ => return,
    };
    if let Some(t) = state.task_mut(tid) {
        t.status = TaskStatus::Done;
        t.resolution = Some(resolution.to_string());
        t.updated_at = utc_now_iso();
        t.updated_ms = crate::company::ids::now_ms();
    }
    add_activity(
        state,
        Some(tid),
        run_id,
        actor.clone(),
        "status_changed",
        json!({"before": before.as_str(), "after": "done", "resolution": resolution}),
    );
}

fn handle_decide_experiment(
    state: &mut CompanyState,
    binding: &AgentBinding,
    args: &Value,
) -> Result<Value, String> {
    let eid = req_str(args, "experimentId")?;
    let decision = req_str(args, "decision")?;
    let result = req_str(args, "result")?.to_string();
    let idx = state
        .experiments
        .iter()
        .position(|e| e.id == eid)
        .ok_or_else(|| format!("experiment not found: {eid}"))?;
    if state.experiments[idx].status != "running" {
        return Err("experiment has already been decided".to_string());
    }
    let exp_before = state.experiments[idx].clone();
    let now = utc_now_iso();
    match decision {
        "kept" | "dropped" => {
            let chosen = if decision == "kept" {
                let value = req_str(args, "value")?.to_string();
                if !exp_before.values.contains(&value) {
                    return Err(format!(
                        "value must be one of the experiment values: {}",
                        exp_before.values.join(", ")
                    ));
                }
                Some(value)
            } else {
                None
            };
            {
                let e = &mut state.experiments[idx];
                e.status = decision.to_string();
                e.chosen_value = chosen;
                e.decision_result = Some(result.clone());
                e.decided_at = Some(now.clone());
                e.updated_at = now.clone();
                e.review_task_id = None;
            }
            close_experiment_review_task(
                state,
                exp_before.review_task_id.as_deref(),
                &format!("decision: {decision} ({result})"),
                &actor_of(binding),
                Some(&binding.run_id),
            );
        }
        "extended" => {
            let review_on = req_str(args, "reviewOn")?.to_string();
            if !valid_day(&review_on) {
                return Err("reviewOn must be YYYY-MM-DD when extending".to_string());
            }
            {
                let e = &mut state.experiments[idx];
                e.review_on = review_on.clone();
                e.decision_result = Some(format!("extended: {result}"));
                e.updated_at = now.clone();
                e.review_task_id = None;
            }
            close_experiment_review_task(
                state,
                exp_before.review_task_id.as_deref(),
                &format!("extended to {review_on}"),
                &actor_of(binding),
                Some(&binding.run_id),
            );
        }
        other => {
            return Err(format!(
                "decision must be kept, dropped or extended (got `{other}`)"
            ));
        }
    }
    let exp = state.experiments[idx].clone();
    add_activity(
        state,
        binding.task_id.as_deref(),
        Some(&binding.run_id),
        actor_of(binding),
        "experiment_decided",
        json!({"experimentId": exp.id, "decision": decision, "reviewOn": exp.review_on, "chosenValue": exp.chosen_value}),
    );
    Ok(experiment_with_medians(state, &exp))
}

fn secret_config_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "api_key"
            | "apikey"
            | "key"
            | "token"
            | "auth"
            | "authorization"
            | "secret"
            | "password"
            | "passwd"
            | "access_token"
            | "refresh_token"
    ) || lower.contains("api_key")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("token")
        || lower.contains("credential")
        || lower.ends_with("_key")
        || lower.ends_with("_token")
}

fn redact_config_map(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for val in map.values_mut() {
                *val = json!("[redacted]");
            }
        }
        Value::Null => {}
        _ => *value = json!("[redacted]"),
    }
}

fn redact_config_value(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, val) in map.iter_mut() {
                let lower = key.to_ascii_lowercase();
                if lower == "env" || lower == "headers" || lower == "header" {
                    redact_config_map(val);
                } else if secret_config_key(&lower) {
                    *val = json!("[redacted]");
                } else {
                    redact_config_value(val);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_config_value(item);
            }
        }
        _ => {}
    }
}

/// Agent as JSON with credentials in its harness config redacted.
pub fn redact_agent_value(agent: &Agent) -> Value {
    let mut value = serde_json::to_value(agent).unwrap_or(Value::Null);
    if let Some(config) = value.get_mut("harness").and_then(|h| h.get_mut("config")) {
        redact_config_value(config);
    }
    value
}

pub fn dispatch(
    state: &mut CompanyState,
    binding: &AgentBinding,
    tool: &str,
    args: &Value,
) -> Result<Value, String> {
    match tool {
        "me" => {
            let agent = state
                .agent(&binding.agent_id)
                .ok_or_else(|| format!("agent not found: {}", binding.agent_id))?
                .clone();
            let run = state.runs.iter().find(|r| r.id == binding.run_id).cloned();
            let task = run
                .as_ref()
                .and_then(|r| r.task_id.as_deref())
                .or(binding.task_id.as_deref())
                .and_then(|id| state.task(id))
                .cloned();
            Ok(json!({
                "agent": redact_agent_value(&agent),
                "run": run,
                "task": task,
                "claims": binding.claims,
            }))
        }
        "inbox" => {
            let items: Vec<Value> = state
                .tasks
                .iter()
                .filter(|t| {
                    t.status.is_actionable()
                        && t.assignee
                            .as_ref()
                            .is_some_and(|a| a.kind == ActorKind::Agent && a.id == binding.agent_id)
                })
                .map(|t| {
                    let blocked: Vec<String> = t
                        .blocked_by_task_ids
                        .iter()
                        .filter_map(|id| state.task(id))
                        .filter(|b| b.status.is_open())
                        .map(|b| b.identifier.clone())
                        .collect();
                    json!({"task": t, "blockedBy": blocked})
                })
                .collect();
            Ok(json!({"items": items}))
        }
        "list_agents" => {
            let items: Vec<Value> = state.agents.iter().map(redact_agent_value).collect();
            Ok(json!({"items": items}))
        }
        "get_agent" => {
            let raw = req_str(args, "agentId")?;
            let agent = state
                .agent(raw)
                .ok_or_else(|| format!("agent not found: {raw}"))?;
            Ok(redact_agent_value(agent))
        }
        "list_tasks" => {
            let status_filter: Vec<String> = match args.get("status") {
                Some(Value::Array(a)) => a
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect(),
                Some(Value::String(s)) => vec![s.clone()],
                _ => Vec::new(),
            };
            let assignee_filter = opt_str(args, "assignee");
            let parent_filter = opt_str(args, "parentTaskId");
            let q = opt_str(args, "q").map(|s| s.to_ascii_lowercase());
            let blocked_only = args
                .get("blocked")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let items: Vec<&Task> = state
                .tasks
                .iter()
                .filter(|t| {
                    if !status_filter.is_empty()
                        && !status_filter.iter().any(|s| s == t.status.as_str())
                    {
                        return false;
                    }
                    if let Some(a) = assignee_filter {
                        let a = a.strip_prefix("agent:").unwrap_or(a);
                        let Some(assign) = &t.assignee else {
                            return false;
                        };
                        if assign.kind != ActorKind::Agent || assign.id != a {
                            return false;
                        }
                    }
                    if let Some(p) = parent_filter {
                        if t.parent_task_id.as_deref() != Some(p) {
                            return false;
                        }
                    }
                    if let Some(q) = &q {
                        if !t.title.to_ascii_lowercase().contains(q)
                            && !t.description.to_ascii_lowercase().contains(q)
                        {
                            return false;
                        }
                    }
                    if blocked_only {
                        let open = t
                            .blocked_by_task_ids
                            .iter()
                            .filter_map(|id| state.task(id))
                            .any(|b| b.status.is_open());
                        if !open {
                            return false;
                        }
                    }
                    true
                })
                .collect();
            Ok(json!({"items": items}))
        }
        "get_task" => {
            let raw = req_str(args, "taskId")?;
            let task = state
                .task(raw)
                .ok_or_else(|| format!("task not found: {raw}"))?
                .clone();
            let subtasks: Vec<&Task> = state
                .tasks
                .iter()
                .filter(|t| t.parent_task_id.as_deref() == Some(task.id.as_str()))
                .collect();
            let open_blockers: Vec<&Task> = task
                .blocked_by_task_ids
                .iter()
                .filter_map(|id| state.task(id))
                .filter(|b| b.status.is_open())
                .collect();
            let mut v = serde_json::to_value(&task).map_err(|e| e.to_string())?;
            if let Some(obj) = v.as_object_mut() {
                obj.insert("subtasks".into(), json!(subtasks));
                obj.insert("blockedByOpen".into(), json!(open_blockers));
            }
            Ok(v)
        }
        "get_task_context" => {
            let id = arg_task_id(state, binding, args)?;
            let task = state
                .task(&id)
                .ok_or_else(|| format!("task not found: {id}"))?
                .clone();
            let mut thread: Vec<Value> = Vec::new();
            for c in state.comments.iter().filter(|c| c.task_id == task.id) {
                thread.push(json!({"type": "comment", "comment": c, "sortMs": c.created_ms}));
            }
            for a in state
                .activities
                .iter()
                .filter(|a| a.task_id.as_deref() == Some(&task.id))
            {
                thread.push(json!({"type": "activity", "activity": a, "sortMs": a.created_ms}));
            }
            thread.sort_by_key(|v| v.get("sortMs").and_then(|m| m.as_u64()).unwrap_or(0));
            for item in &mut thread {
                if let Some(obj) = item.as_object_mut() {
                    obj.remove("sortMs");
                }
            }
            let documents: Vec<Value> = state
                .documents
                .iter()
                .filter(|d| d.owner_kind == "task" && d.owner_id == task.id)
                .map(doc_summary)
                .collect();
            let work_product = task.work_product_id.as_deref().and_then(|wp_id| {
                let wp = state.work_product(wp_id)?;
                let mut detail = wp_detail(state, wp);
                if let Some(wp_type) = state.wp_type(&wp.type_id) {
                    let of_task = task
                        .stage_key
                        .as_deref()
                        .and_then(|k| stage_for(wp_type, k))
                        .map(|s| {
                            json!({
                                "key": s.key,
                                "name": s.name,
                                "owner": s.owner_agent_id.as_ref().map(|id| agent_name(state, id)),
                                "description": s.description,
                                "skill": s.skill,
                            })
                        });
                    if let Some(obj) = detail.as_object_mut() {
                        obj.insert("taskStage".into(), of_task.unwrap_or(Value::Null));
                    }
                }
                Some(detail)
            });
            Ok(json!({
                "task": task,
                "workProduct": work_product,
                "thread": {"items": thread},
                "documents": {"items": documents},
            }))
        }
        "list_comments" => {
            let id = arg_task_id(state, binding, args)?;
            let mut items: Vec<Value> = Vec::new();
            for c in state.comments.iter().filter(|c| c.task_id == id) {
                items.push(json!({"type": "comment", "comment": c, "ms": c.created_ms}));
            }
            for a in state
                .activities
                .iter()
                .filter(|a| a.task_id.as_deref() == Some(id.as_str()))
            {
                items.push(json!({"type": "activity", "activity": a, "ms": a.created_ms}));
            }
            items.sort_by_key(|v| v.get("ms").and_then(|m| m.as_u64()).unwrap_or(0));
            for item in &mut items {
                if let Some(obj) = item.as_object_mut() {
                    obj.remove("ms");
                }
            }
            Ok(json!({"items": items}))
        }
        "list_documents" => {
            let owner_kind = opt_str(args, "ownerKind").unwrap_or("task");
            let owner_id = resolve_doc_owner(state, binding, owner_kind, opt_str(args, "ownerId"))?;
            let items: Vec<Value> = state
                .documents
                .iter()
                .filter(|d| d.owner_kind == owner_kind && d.owner_id == owner_id)
                .map(doc_summary)
                .collect();
            Ok(json!({"items": items}))
        }
        "get_document" => {
            let id = req_str(args, "documentId")?;
            let doc = state
                .document(id)
                .ok_or_else(|| format!("document not found: {id}"))?;
            let outline = args
                .get("outline")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let section = opt_str(args, "section");
            if outline && section.is_some() {
                return Err("A call takes outline or section. Give 1 of them.".to_string());
            }
            if outline {
                let headings = markdown_headings(&doc.body);
                return Ok(json!({"document": doc_summary(doc), "outline": headings}));
            }
            if let Some(heading) = section {
                let text = markdown_section(&doc.body, heading)
                    .ok_or_else(|| format!("The document has no heading `{heading}`"))?;
                return Ok(
                    json!({"document": doc_summary(doc), "section": {"heading": heading, "text": text}}),
                );
            }
            Ok(doc_detail(doc))
        }
        "upsert_document" => {
            let owner_kind = opt_str(args, "ownerKind").unwrap_or("task");
            if !["task", "agent", "company"].contains(&owner_kind) {
                return Err(format!("unsupported ownerKind `{owner_kind}` in M0"));
            }
            let owner_id = resolve_doc_owner(state, binding, owner_kind, opt_str(args, "ownerId"))?;
            let key = req_str(args, "key")?;
            let title = req_str(args, "title")?;
            let body = args.get("body").and_then(|v| v.as_str()).unwrap_or("");
            let note = opt_str(args, "summary").unwrap_or("upsert");
            let base_rev = args.get("baseRevisionId").and_then(|v| v.as_str());
            let existing_idx = state
                .documents
                .iter()
                .position(|d| d.owner_kind == owner_kind && d.owner_id == owner_id && d.key == key);
            let result = if let Some(idx) = existing_idx {
                let current_rev = state.documents[idx].revision_id.clone();
                if let Some(base) = base_rev {
                    if base != current_rev {
                        return Err("base revision changed; read the document again".to_string());
                    }
                }
                let doc = &mut state.documents[idx];
                let new_title = title.to_string();
                let new_body = if args.get("body").is_some() {
                    body.to_string()
                } else {
                    doc.body.clone()
                };
                add_revision(doc, &new_title, &new_body, note);
                doc_detail(doc)
            } else {
                let doc = new_doc(owner_kind, &owner_id, key, title, body);
                let detail = doc_detail(&doc);
                state.documents.push(doc);
                detail
            };
            if owner_kind == "task" {
                add_activity(
                    state,
                    Some(&owner_id),
                    Some(&binding.run_id),
                    actor_of(binding),
                    "document_written",
                    json!({"key": key}),
                );
            }
            Ok(result)
        }
        "edit_document" => {
            let id = req_str(args, "documentId")?;
            let note = req_str(args, "note")?;
            let replace = args.get("replace").filter(|v| !v.is_null());
            let append = opt_str(args, "append");
            if replace.is_some() == append.is_some() {
                return Err("Not exactly 1 of replace and append".to_string());
            }
            let doc = state
                .documents
                .iter_mut()
                .find(|d| d.id == id)
                .ok_or_else(|| format!("document not found: {id}"))?;
            let new_body = if let Some(rep) = replace {
                let find = rep
                    .get("find")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "replace.find is required".to_string())?;
                let with = rep.get("with").and_then(|v| v.as_str()).unwrap_or("");
                let count = doc.body.matches(find).count();
                if count != 1 {
                    return Err(format!(
                        "replace.find must match exactly 1 place in the document (matched {count})"
                    ));
                }
                doc.body.replacen(find, with, 1)
            } else {
                let mut body = doc.body.clone();
                body.push_str(append.unwrap_or(""));
                body
            };
            let title = doc.title.clone();
            let rev = add_revision(doc, &title, &new_body, note);
            let owner_task = (doc.owner_kind == "task").then(|| doc.owner_id.clone());
            let out = json!({
                "id": doc.id,
                "revision": doc.revision,
                "revisionId": rev,
                "title": doc.title,
                "updatedAt": doc.updated_at,
            });
            if let Some(tid) = owner_task {
                add_activity(
                    state,
                    Some(&tid),
                    Some(&binding.run_id),
                    actor_of(binding),
                    "document_written",
                    json!({"documentId": id}),
                );
            }
            Ok(out)
        }
        "create_task" => {
            let title = req_str(args, "title")?;
            let description = args
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let assignee = match opt_str(args, "assigneeAgentId") {
                Some(raw) => {
                    let aid = is_agent(state, raw)
                        .ok_or_else(|| format!("assignee agent not found: {raw}"))?;
                    Some(Actor::agent(&aid))
                }
                None => None,
            };
            let parent = if let Some(v) = args.get("parentTaskId") {
                if v.is_null() {
                    None
                } else {
                    let raw = v.as_str().unwrap_or("");
                    let p = state
                        .task(raw)
                        .ok_or_else(|| format!("parent task not found: {raw}"))?;
                    Some(p.id.clone())
                }
            } else {
                binding.task_id.clone()
            };
            let priority = args
                .get("priority")
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
                .min(4) as u8;
            let blocked_by: Vec<String> = args
                .get("blockedByTaskIds")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str())
                        .map(|raw| {
                            state
                                .task(raw)
                                .map(|t| t.id.clone())
                                .ok_or_else(|| format!("blocker task not found: {raw}"))
                        })
                        .collect::<Result<Vec<_>, _>>()
                })
                .transpose()?
                .unwrap_or_default();
            let wp_id = match opt_str(args, "workProductId") {
                Some(raw) => {
                    let wp = state
                        .work_product(raw)
                        .ok_or_else(|| format!("work product not found: {raw}"))?;
                    Some(wp.id.clone())
                }
                None => None,
            };
            let stage_key = if wp_id.is_some() {
                if let Some(stage) = opt_str(args, "stageKey") {
                    Some(stage.to_string())
                } else {
                    wp_id
                        .as_deref()
                        .and_then(|id| state.work_product(id))
                        .map(|wp| wp.stage_key.clone())
                }
            } else {
                None
            };
            let docs: Vec<String> = args
                .get("documentIds")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let (task, wake) = create_task_internal(
                state,
                binding,
                title,
                description,
                assignee,
                parent,
                priority,
                blocked_by,
                wp_id,
                stage_key,
                docs,
            )?;
            let mut v = serde_json::to_value(&task).map_err(|e| e.to_string())?;
            if let (Some(obj), Some(w)) = (v.as_object_mut(), wake) {
                obj.insert(
                    "wake".into(),
                    serde_json::to_value(w).unwrap_or(Value::Null),
                );
            }
            Ok(v)
        }
        "update_task" => {
            let task_id = arg_task_id(state, binding, args)?;
            let task = update_task_internal(state, binding, &task_id, args)?;
            Ok(json!(task))
        }
        "cancel_task" => {
            let raw = req_str(args, "taskId")?;
            let reason = req_str(args, "reason")?;
            let task = state
                .task(raw)
                .ok_or_else(|| format!("task not found: {raw}"))?
                .clone();
            if !task.status.is_open() {
                return Err(format!("{} is already closed", task.identifier));
            }
            let updated = update_task_internal(
                state,
                binding,
                &task.id,
                &json!({"status": "cancelled", "resolution": reason}),
            )?;
            Ok(json!(updated))
        }
        "checkout_task" => {
            let task_id = arg_task_id(state, binding, args)?;
            let actor = actor_of(binding);
            let task = state
                .task_mut(&task_id)
                .ok_or_else(|| format!("task not found: {task_id}"))?;
            if !task.status.is_open() {
                return Err(format!("{} is closed", task.identifier));
            }
            if let Some(co) = &task.checkout {
                if co.agent_id != binding.agent_id {
                    return Err("task is checked out by another agent".to_string());
                }
            }
            task.checkout = Some(crate::company::model::Checkout {
                agent_id: binding.agent_id.clone(),
                since_ms: crate::company::ids::now_ms(),
            });
            task.assignee = Some(actor.clone());
            if task.status == TaskStatus::Todo {
                task.status = TaskStatus::InProgress;
            }
            task.updated_at = utc_now_iso();
            task.updated_ms = crate::company::ids::now_ms();
            let t = task.clone();
            add_activity(
                state,
                Some(&task_id),
                Some(&binding.run_id),
                actor,
                "checked_out",
                json!({}),
            );
            Ok(json!(t))
        }
        "release_task" => {
            let task_id = arg_task_id(state, binding, args)?;
            let actor = actor_of(binding);
            let task = state
                .task_mut(&task_id)
                .ok_or_else(|| format!("task not found: {task_id}"))?;
            if let Some(co) = &task.checkout {
                if co.agent_id != binding.agent_id {
                    return Err("task is checked out by another agent".to_string());
                }
            }
            task.checkout = None;
            if task.status == TaskStatus::InProgress {
                task.status = TaskStatus::Todo;
                task.assignee = None;
            }
            task.updated_at = utc_now_iso();
            task.updated_ms = crate::company::ids::now_ms();
            let t = task.clone();
            add_activity(
                state,
                Some(&task_id),
                Some(&binding.run_id),
                actor,
                "released",
                json!({}),
            );
            Ok(json!(t))
        }
        "add_comment" | "report_progress" => {
            let task_id = arg_task_id(state, binding, args)?;
            let body = req_str(args, "body")?;
            if state.task(&task_id).is_none() {
                return Err(format!("task not found: {task_id}"));
            }
            let comment = crate::company::model::Comment {
                id: crate::company::ids::new_id("cmt"),
                task_id: task_id.clone(),
                run_id: Some(binding.run_id.clone()),
                author: actor_of(binding),
                body: body.to_string(),
                created_at: utc_now_iso(),
                created_ms: crate::company::ids::now_ms(),
            };
            state.comments.push(comment.clone());
            add_activity(
                state,
                Some(&task_id),
                Some(&binding.run_id),
                actor_of(binding),
                if tool == "add_comment" {
                    "commented"
                } else {
                    "progress_reported"
                },
                json!({"commentId": comment.id}),
            );
            Ok(json!(comment))
        }
        "create_work_product" => {
            let title = req_str(args, "title")?;
            let wp_type = if let Some(raw) = opt_str(args, "typeId") {
                state
                    .work_product_types
                    .iter()
                    .find(|t| t.id == raw)
                    .cloned()
                    .ok_or_else(|| format!("work product type not found: {raw}"))?
            } else if let Some(raw) = opt_str(args, "typeKey") {
                if let Some(t) = state.wp_type(raw) {
                    t.clone()
                } else {
                    return Err(format!("work product type not found: {raw}"));
                }
            } else {
                default_wp_type(state).ok_or_else(|| "no work product type declared".to_string())?
            };
            let Some(first_stage) = wp_type.stages.first().cloned() else {
                return Err(format!("work product type `{}` has no stages", wp_type.key));
            };
            let fields = args.get("fields").cloned().unwrap_or_else(|| json!({}));
            if !fields.is_object() {
                return Err("fields must be an object".to_string());
            }
            let now = utc_now_iso();
            let wp = WorkProduct {
                id: crate::company::ids::new_id("wp"),
                type_id: wp_type.id.clone(),
                title: title.to_string(),
                fields,
                stage_key: first_stage.key.clone(),
                status: WpStatus::Open,
                history: vec![WpHistoryEvent {
                    at: now.clone(),
                    kind: "created".to_string(),
                    note: format!("created in stage `{}`", first_stage.key),
                    actor: actor_of(binding),
                    run_id: Some(binding.run_id.clone()),
                }],
                created_at: now.clone(),
                updated_at: now,
                created_ms: crate::company::ids::now_ms(),
                updated_ms: crate::company::ids::now_ms(),
            };
            let wp_id = wp.id.clone();
            state.work_products.push(wp.clone());
            let mut task_val = Value::Null;
            if let Some(task_obj) = args.get("task").filter(|v| v.is_object()) {
                let task = create_wp_task(state, binding, &wp, &first_stage, Some(task_obj))?;
                if let Some(t) = task {
                    task_val = json!(t);
                }
            }
            let mut detail = wp_detail(state, state.work_product(&wp_id).unwrap());
            if let Some(obj) = detail.as_object_mut() {
                obj.insert("task".into(), task_val);
            }
            Ok(detail)
        }
        "move_work_product" => {
            let wp_id = req_str(args, "workProductId")?;
            let wp = state
                .work_product(wp_id)
                .cloned()
                .ok_or_else(|| format!("work product not found: {wp_id}"))?;
            if wp.status != WpStatus::Open {
                return Err("The work product is out or stopped.".to_string());
            }
            let wp_type = state
                .wp_type(&wp.type_id)
                .cloned()
                .ok_or_else(|| "work product type missing".to_string())?;
            let target_raw = opt_str(args, "stageKey")
                .or_else(|| opt_str(args, "stageId"))
                .ok_or_else(|| "Give stageKey or stageId".to_string())?;
            let target = wp_type
                .stages
                .iter()
                .find(|s| {
                    s.key == target_raw
                        || s.id_eq(target_raw)
                        || s.name.eq_ignore_ascii_case(target_raw)
                })
                .cloned()
                .ok_or_else(|| format!("stage not found: {target_raw}"))?;
            let current_idx = wp_type
                .stages
                .iter()
                .position(|s| s.key == wp.stage_key)
                .ok_or_else(|| "current stage missing".to_string())?;
            let target_idx = wp_type
                .stages
                .iter()
                .position(|s| s.key == target.key)
                .unwrap_or(current_idx);
            let note = opt_str(args, "note").unwrap_or("").to_string();
            let forward = target_idx > current_idx;
            if forward {
                let current = &wp_type.stages[current_idx];
                if !current.next.contains(&target.key) {
                    return Err(format!(
                        "No transition from `{}` to `{}`",
                        current.key, target.key
                    ));
                }
            } else if note.trim().is_empty() {
                return Err("Give note with a send-back.".to_string());
            }
            let now = utc_now_iso();
            {
                let w = state.work_product_mut(&wp.id).unwrap();
                let from = w.stage_key.clone();
                w.stage_key = target.key.clone();
                w.updated_at = now.clone();
                w.updated_ms = crate::company::ids::now_ms();
                w.history.push(WpHistoryEvent {
                    at: now,
                    kind: if forward {
                        "stage_advanced"
                    } else {
                        "sent_back"
                    }
                    .to_string(),
                    note: if note.is_empty() {
                        format!("{from} -> {}", target.key)
                    } else {
                        format!("{from} -> {}: {note}", target.key)
                    },
                    actor: actor_of(binding),
                    run_id: Some(binding.run_id.clone()),
                });
            }
            let mut task_val = Value::Null;
            if let Some(task_obj) = args.get("task").filter(|v| v.is_object()) {
                let wp_now = state.work_product(&wp.id).unwrap().clone();
                if let Some(t) = create_wp_task(state, binding, &wp_now, &target, Some(task_obj))? {
                    task_val = json!(t);
                }
            }
            let mut detail = wp_detail(state, state.work_product(&wp.id).unwrap());
            if let Some(obj) = detail.as_object_mut() {
                obj.insert("task".into(), task_val);
            }
            Ok(detail)
        }
        "list_work_products" => {
            let type_filter = opt_str(args, "typeKey").map(|k| {
                state
                    .wp_type(k)
                    .map(|t| t.id.clone())
                    .unwrap_or_else(|| k.to_string())
            });
            let open_only = args.get("open").and_then(|v| v.as_bool()).unwrap_or(false);
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(50)
                .clamp(1, 200) as usize;
            let mut items: Vec<&WorkProduct> = state
                .work_products
                .iter()
                .filter(|w| type_filter.as_deref().is_none_or(|t| w.type_id == t))
                .filter(|w| !open_only || w.status == WpStatus::Open)
                .collect();
            items.sort_by_key(|a| std::cmp::Reverse(a.created_ms));
            items.truncate(limit);
            let out: Vec<Value> = items
                .into_iter()
                .map(|wp| {
                    let (done, total, open) = wp_tasks(state, &wp.id, None);
                    json!({
                        "id": wp.id,
                        "title": wp.title,
                        "type": state.wp_type(&wp.type_id).map(|t| json!({"id": t.id, "key": t.key, "name": t.name})),
                        "stageKey": wp.stage_key,
                        "status": wp.status.as_str(),
                        "tasks": {"done": done, "total": total, "open": open},
                        "updatedAt": wp.updated_at,
                    })
                })
                .collect();
            Ok(json!({"items": out}))
        }
        "get_work_product" => {
            let id = req_str(args, "workProductId")?;
            let wp = state
                .work_product(id)
                .ok_or_else(|| format!("work product not found: {id}"))?;
            Ok(wp_detail(state, wp))
        }
        "update_work_product" => {
            let id = req_str(args, "workProductId")?;
            let wp = state
                .work_product_mut(id)
                .ok_or_else(|| format!("work product not found: {id}"))?;
            if wp.status != WpStatus::Open {
                return Err("The work product is out or stopped.".to_string());
            }
            if let Some(title) = opt_str(args, "title") {
                wp.title = title.to_string();
            }
            if let Some(fields) = args.get("fields").and_then(|v| v.as_object()) {
                if !wp.fields.is_object() {
                    wp.fields = json!({});
                }
                if let Some(obj) = wp.fields.as_object_mut() {
                    for (k, v) in fields {
                        obj.insert(k.clone(), v.clone());
                    }
                }
            }
            wp.updated_at = utc_now_iso();
            wp.updated_ms = crate::company::ids::now_ms();
            let wp_clone = wp.clone();
            Ok(wp_detail(state, &wp_clone))
        }
        "read_deliverable" => {
            let wp_id = resolve_wp_id(state, binding, args)?;
            let revision = args.get("revision").and_then(|v| v.as_u64());
            let Some(doc) = deliverable_doc(state, &wp_id) else {
                return Ok(json!({"deliverable": null, "workProductId": wp_id}));
            };
            let rev = if let Some(n) = revision {
                doc.revisions
                    .iter()
                    .find(|r| r.revision as u64 == n)
                    .ok_or_else(|| format!("deliverable revision {n} not found"))?
                    .clone()
            } else {
                doc.revisions
                    .last()
                    .cloned()
                    .unwrap_or_else(|| DocRevision {
                        id: doc.revision_id.clone(),
                        revision: doc.revision,
                        title: doc.title.clone(),
                        body: doc.body.clone(),
                        note: String::new(),
                        created_at: doc.updated_at.clone(),
                        created_ms: doc.updated_ms,
                    })
            };
            Ok(json!({
                "deliverable": {
                    "workProductId": wp_id,
                    "documentId": doc.id,
                    "revision": rev.revision,
                    "revisionId": rev.id,
                    "title": rev.title,
                    "body": rev.body,
                    "note": rev.note,
                    "updatedAt": doc.updated_at,
                },
                "revisions": doc.revision,
            }))
        }
        "write_deliverable" => {
            let wp_id = resolve_wp_id(state, binding, args)?;
            let wp = state
                .work_product(&wp_id)
                .cloned()
                .ok_or_else(|| format!("work product not found: {wp_id}"))?;
            let body = args
                .get("body")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "body is required".to_string())?;
            let note = opt_str(args, "note").unwrap_or("write_deliverable");
            let operation_id = opt_str(args, "operationId").map(str::to_string);
            let base_rev = args.get("baseRevisionId").and_then(|v| v.as_str());
            let idx = state.documents.iter().position(|d| {
                d.owner_kind == "work_product" && d.owner_id == wp_id && d.key == "deliverable"
            });
            let title = opt_str(args, "title")
                .map(str::to_string)
                .or_else(|| idx.map(|i| state.documents[i].title.clone()))
                .unwrap_or_else(|| wp.title.clone());
            let mut replayed = false;
            let doc_id;
            if let Some(i) = idx {
                if operation_id.is_some() && state.documents[i].last_operation_id == operation_id {
                    replayed = true;
                    doc_id = state.documents[i].id.clone();
                } else {
                    let current_rev = state.documents[i].revision_id.clone();
                    if base_rev != Some(current_rev.as_str()) {
                        return Err(
                            "base revision changed or missing; read the deliverable first and pass baseRevisionId"
                                .to_string(),
                        );
                    }
                    let doc = &mut state.documents[i];
                    add_revision(doc, &title, body, note);
                    doc.last_operation_id = operation_id;
                    doc_id = doc.id.clone();
                }
            } else {
                if let Some(base) = base_rev {
                    let _ = base;
                }
                let mut doc = new_doc("work_product", &wp_id, "deliverable", &title, body);
                doc.last_operation_id = operation_id;
                doc_id = doc.id.clone();
                state.documents.push(doc);
            }
            let (rev_id, doc_revision, doc_title) = {
                let doc = state.document(&doc_id).unwrap();
                (doc.revision_id.clone(), doc.revision, doc.title.clone())
            };
            if let Some(tid) = binding.task_id.clone() {
                add_activity(
                    state,
                    Some(&tid),
                    Some(&binding.run_id),
                    actor_of(binding),
                    "document_written",
                    json!({"deliverable": wp_id}),
                );
            }
            Ok(json!({
                "workProductId": wp_id,
                "documentId": doc_id,
                "revision": doc_revision,
                "revisionId": rev_id,
                "title": doc_title,
                "replayed": replayed,
            }))
        }
        "list_skills" => {
            let items: Vec<Value> = state
                .skills
                .iter()
                .map(|s| {
                    json!({
                        "slug": s.slug,
                        "description": s.description,
                        "version": s.version,
                        "updatedAt": s.updated_at,
                    })
                })
                .collect();
            Ok(json!({"items": items}))
        }
        "get_skill" => {
            let slug = req_str(args, "slug")?;
            let skill = state
                .skills
                .iter()
                .find(|s| s.slug == slug)
                .ok_or_else(|| format!("skill not found: {slug}"))?;
            Ok(json!({
                "slug": skill.slug,
                "description": skill.description,
                "body": skill.body,
                "version": skill.version,
                "updatedAt": skill.updated_at,
            }))
        }
        "use_skill" => {
            let task_id = arg_task_id(state, binding, args)?;
            let slug = req_str(args, "skill")?;
            if !state.skills.iter().any(|s| s.slug == slug) {
                return Err(format!("skill not found: {slug}"));
            }
            let task = state
                .task_mut(&task_id)
                .ok_or_else(|| format!("task not found: {task_id}"))?;
            task.skill = Some(slug.to_string());
            task.updated_at = utc_now_iso();
            task.updated_ms = crate::company::ids::now_ms();
            let t = task.clone();
            add_activity(
                state,
                Some(&task_id),
                Some(&binding.run_id),
                actor_of(binding),
                "skill_set",
                json!({"skill": slug}),
            );
            Ok(json!({"taskId": t.id, "skill": slug}))
        }
        "ask_user_questions" | "request_approval" => {
            let task_id = match opt_str(args, "taskId") {
                Some(raw) => {
                    let t = state
                        .task(raw)
                        .ok_or_else(|| format!("task not found: {raw}"))?;
                    Some(t.id.clone())
                }
                None => binding.task_id.clone(),
            };
            let draft = args.get("draft");
            let title = opt_str(args, "title")
                .or_else(|| {
                    draft
                        .and_then(|d| d.get("subject"))
                        .and_then(|v| v.as_str())
                })
                .ok_or_else(|| "title (or draft.subject) is required".to_string())?;
            let body = opt_str(args, "body")
                .or_else(|| draft.and_then(|d| d.get("body")).and_then(|v| v.as_str()))
                .unwrap_or("");
            let kind = if tool == "request_approval" {
                InteractionKind::Approval
            } else {
                InteractionKind::Question
            };
            let now = utc_now_iso();
            let item = InboxInteraction {
                id: crate::company::ids::new_id("int"),
                kind,
                agent_id: binding.agent_id.clone(),
                task_id,
                run_id: Some(binding.run_id.clone()),
                title: title.to_string(),
                body: body.to_string(),
                questions: args.get("questions").cloned(),
                messages: if body.is_empty() {
                    Vec::new()
                } else {
                    vec![new_inbox_message(actor_of(binding), body)]
                },
                status: InteractionStatus::Pending,
                answer: None,
                created_at: now.clone(),
                updated_at: now,
                created_ms: crate::company::ids::now_ms(),
                answered_ms: None,
            };
            let out = serde_json::to_value(&item).map_err(|e| e.to_string())?;
            state.inbox.push(item);
            Ok(out)
        }
        "schedule_wake" => handle_schedule_wake(state, binding, args),
        "block_task" => handle_block_task(state, binding, args),
        "request_review" => handle_request_review(state, binding, args),
        "request_task_changes" => handle_request_task_changes(state, binding, args),
        "hand_over" => handle_hand_over(state, binding, args),
        "reassign_task" => handle_reassign_task(state, binding, args),
        "reply_to_request" => handle_reply_to_request(state, binding, args),
        "read_progress" => handle_read_progress(state, args),
        "create_routine" => handle_create_routine(state, binding, args),
        "list_routines" => handle_list_routines(state),
        "update_routine" => handle_update_routine(state, binding, args),
        "delete_routine" => handle_delete_routine(state, binding, args),
        "write_skill" => handle_write_skill(state, binding, args),
        "edit_skill" => handle_edit_skill(state, binding, args),
        "read_north_star" => handle_read_north_star(state, args),
        "declare_measure" => handle_declare_measure(state, binding, args),
        "record_reading" => handle_record_reading(state, binding, args),
        "set_goal" => handle_set_goal(state, binding, args),
        "list_goals" => handle_list_goals(state, args),
        "change_goal" => handle_change_goal(state, binding, args),
        "decide_goal" => handle_decide_goal(state, binding, args),
        "start_experiment" => handle_start_experiment(state, binding, args),
        "list_experiments" => handle_list_experiments(state, args),
        "decide_experiment" => handle_decide_experiment(state, binding, args),
        other => Err(format!("tool `{other}` is not implemented yet")),
    }
}

trait StageIdCompat {
    fn id_eq(&self, raw: &str) -> bool;
}
impl StageIdCompat for StageDef {
    fn id_eq(&self, raw: &str) -> bool {
        // M0 stages have no separate ids; accept `stage_<key>` as well as key/name.
        raw == format!("stage_{}", self.key) || raw == self.key
    }
}

fn resolve_doc_owner(
    state: &CompanyState,
    binding: &AgentBinding,
    owner_kind: &str,
    owner_arg: Option<&str>,
) -> Result<String, String> {
    match owner_kind {
        "task" => arg_task_id(
            state,
            binding,
            &owner_arg
                .map(|s| json!({"taskId": s}))
                .unwrap_or_else(|| json!({})),
        ),
        "agent" => Ok(owner_arg
            .map(str::to_string)
            .unwrap_or_else(|| binding.agent_id.clone())),
        "company" => Ok("company".to_string()),
        other => Err(format!("unsupported ownerKind `{other}` in M0")),
    }
}

fn markdown_headings(body: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for (idx, line) in body.lines().enumerate() {
        let trimmed = line.trim_start();
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) && trimmed.chars().nth(hashes) == Some(' ') {
            let text = trimmed[hashes..].trim().to_string();
            let _ = idx;
            let level = hashes;
            let chars = body.chars().count();
            out.push(json!({"level": level, "text": text, "chars": chars}));
        }
    }
    out
}

fn markdown_section(body: &str, heading: &str) -> Option<String> {
    let want = heading.trim().trim_start_matches('#').trim();
    let lines: Vec<&str> = body.lines().collect();
    let mut start = None;
    let mut level = 0usize;
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes)
            && trimmed.chars().nth(hashes) == Some(' ')
            && trimmed[hashes..].trim().eq_ignore_ascii_case(want)
        {
            start = Some(i);
            level = hashes;
            break;
        }
    }
    let start = start?;
    let mut out = Vec::new();
    for line in &lines[start..] {
        let trimmed = line.trim_start();
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes)
            && trimmed.chars().nth(hashes) == Some(' ')
            && *line != lines[start]
            && hashes <= level
        {
            break;
        }
        out.push(*line);
    }
    Some(out.join("\n"))
}

/// Helper for the CLI: write a file atomically (used for dry JSON outputs).
pub fn write_json_file(path: &std::path::Path, value: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    write_atomic(path, format!("{text}\n").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::company::ids::now_ms;
    use crate::company::model::{Agent, CompanyState, WakeStatus};
    use crate::company::store::CompanyStore;

    fn setup() -> (tempfile::TempDir, CompanyStore, AgentBinding) {
        let dir = tempfile::tempdir().unwrap();
        let store = CompanyStore::new(dir.path().join("co"));
        store.init("Co", Some("CO")).unwrap();
        let (agent_id, run_id, task_id) = store
            .with_state(|st| {
                st.agents.push(Agent {
                    id: "agt_1".into(),
                    name: "Ada".into(),
                    ..Default::default()
                });
                let run = crate::company::model::Run {
                    id: "run_1".into(),
                    agent_id: "agt_1".into(),
                    task_id: Some("tsk_1".into()),
                    status: crate::company::model::RunStatus::Running,
                    ..Default::default()
                };
                let task = Task {
                    id: "tsk_1".into(),
                    identifier: "CO-1".into(),
                    title: "Work".into(),
                    assignee: Some(Actor::agent("agt_1")),
                    ..Default::default()
                };
                st.tasks.push(task);
                st.runs.push(run);
                Ok((
                    "agt_1".to_string(),
                    "run_1".to_string(),
                    Some("tsk_1".to_string()),
                ))
            })
            .unwrap();
        let binding = AgentBinding {
            home: store.home.clone(),
            run_id,
            agent_id,
            task_id,
            claims: crate::company::claims::standard_claims(),
        };
        (dir, store, binding)
    }

    fn call(binding: &AgentBinding, name: &str, args: Value) -> Value {
        let r = execute_tool_for_binding(binding, &format!("flywheel_{name}"), &args);
        assert!(!r.is_error, "tool error: {}", r.content);
        serde_json::from_str(&r.content).unwrap()
    }

    #[test]
    fn tools_refuse_a_run_that_is_over() {
        let (_dir, store, binding) = setup();
        call(&binding, "add_comment", json!({"body": "working"}));
        for status in [
            crate::company::model::RunStatus::Cancelled,
            crate::company::model::RunStatus::Failed,
        ] {
            store
                .with_state(|st| {
                    st.runs[0].status = status;
                    Ok(())
                })
                .unwrap();
            let r = execute_tool_for_binding(
                &binding,
                "flywheel_add_comment",
                &json!({"body": "late"}),
            );
            assert!(
                r.is_error && r.content.contains("run is over"),
                "{}",
                r.content
            );
        }
        assert_eq!(store.load().unwrap().comments.len(), 1);
    }

    #[test]
    fn p0_tool_list_is_claim_filtered() {
        let (_dir, _store, mut binding) = setup();
        let all = tool_definitions(&binding);
        assert_eq!(all.len(), 55);
        binding.claims = crate::company::claims::preset_claims(
            crate::company::model::TrustPreset::LowTrustReview,
        );
        assert!(tool_definitions(&binding).is_empty());
        let refused =
            execute_tool_for_binding(&binding, "flywheel_add_comment", &json!({"body": "hi"}));
        assert!(refused.is_error);
    }

    #[test]
    fn me_and_inbox_read() {
        let (_dir, _store, binding) = setup();
        let me = call(&binding, "me", json!({}));
        assert_eq!(me["agent"]["name"], "Ada");
        assert_eq!(me["task"]["identifier"], "CO-1");
        let inbox = call(&binding, "inbox", json!({}));
        assert_eq!(inbox["items"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn comment_and_done_requires_resolution_and_advances_work_product() {
        let (_dir, store, binding) = setup();
        call(&binding, "add_comment", json!({"body": "progress"}));
        let err =
            execute_tool_for_binding(&binding, "flywheel_update_task", &json!({"status": "done"}));
        assert!(err.is_error);
        assert!(err.content.contains("resolution"));
        let wp = call(
            &binding,
            "create_work_product",
            json!({
                "title": "Article",
                "task": {"title": "Draft article", "description": "write it"}
            }),
        );
        let wp_id = wp["id"].as_str().unwrap().to_string();
        let task_id = wp["task"]["id"].as_str().unwrap().to_string();
        let b2 = AgentBinding {
            task_id: Some(task_id.clone()),
            ..binding.clone()
        };
        let done = call(
            &b2,
            "update_task",
            json!({"status": "done", "resolution": "draft finished"}),
        );
        assert_eq!(done["status"], "done");
        let st = store.load().unwrap();
        let wp_now = st.work_product(&wp_id).unwrap();
        assert_eq!(wp_now.stage_key, "final");
    }

    #[test]
    fn deliverable_revisions_and_idempotency() {
        let (_dir, _store, binding) = setup();
        let wp = call(&binding, "create_work_product", json!({"title": "Report"}));
        let wp_id = wp["id"].as_str().unwrap().to_string();
        let b2 = AgentBinding {
            task_id: None,
            ..binding.clone()
        };
        let r1 = call(
            &b2,
            "write_deliverable",
            json!({
                "workProductId": wp_id,
                "body": "v1",
                "operationId": "op-1",
                "baseRevisionId": null,
                "note": "first"
            }),
        );
        let rev1 = r1["revisionId"].as_str().unwrap().to_string();
        assert_eq!(r1["revision"], 1);
        let replay = call(
            &b2,
            "write_deliverable",
            json!({
                "workProductId": wp_id,
                "body": "ignored",
                "operationId": "op-1",
                "baseRevisionId": null
            }),
        );
        assert_eq!(replay["replayed"], true);
        let stale = execute_tool_for_binding(
            &b2,
            "flywheel_write_deliverable",
            &json!({"workProductId": wp_id, "body": "v2", "baseRevisionId": "wrong"}),
        );
        assert!(stale.is_error);
        let r2 = call(
            &b2,
            "write_deliverable",
            json!({
                "workProductId": wp_id,
                "body": "v2",
                "operationId": "op-2",
                "baseRevisionId": rev1,
                "note": "second"
            }),
        );
        assert_eq!(r2["revision"], 2);
        let read = call(
            &b2,
            "read_deliverable",
            json!({"workProductId": wp_id, "revision": 1}),
        );
        assert_eq!(read["deliverable"]["body"], "v1");
    }

    #[test]
    fn documents_upsert_edit_outline_section() {
        let (_dir, _store, binding) = setup();
        let d = call(
            &binding,
            "upsert_document",
            json!({"key": "notes", "title": "Notes", "body": "# Intro\nhello\n## Detail\nold"}),
        );
        let id = d["id"].as_str().unwrap().to_string();
        let edited = call(
            &binding,
            "edit_document",
            json!({"documentId": id, "note": "fix", "replace": {"find": "old", "with": "new"}}),
        );
        assert_eq!(edited["revision"], 2);
        let outline = call(
            &binding,
            "get_document",
            json!({"documentId": id, "outline": true}),
        );
        assert_eq!(outline["outline"].as_array().unwrap().len(), 2);
        let section = call(
            &binding,
            "get_document",
            json!({"documentId": id, "section": "Detail"}),
        );
        assert!(section["section"]["text"].as_str().unwrap().contains("new"));
        let bad = execute_tool_for_binding(
            &binding,
            "flywheel_edit_document",
            &json!({"documentId": id, "note": "x", "replace": {"find": "missing", "with": "y"}}),
        );
        assert!(bad.is_error);
    }

    #[test]
    fn ask_question_and_approval_pass_claims() {
        let (_dir, _store, binding) = setup();
        let q = call(
            &binding,
            "ask_user_questions",
            json!({"title": "Which color?", "body": "Pick one"}),
        );
        assert_eq!(q["status"], "pending");
        let a = call(
            &binding,
            "request_approval",
            json!({"title": "Publish?", "body": "Ready to publish"}),
        );
        assert_eq!(a["kind"], "approval");
    }

    #[test]
    fn task_cancel_and_checkout_release() {
        let (_dir, _store, binding) = setup();
        let checked = call(&binding, "checkout_task", json!({}));
        assert_eq!(checked["status"], "in_progress");
        let released = call(&binding, "release_task", json!({}));
        assert_eq!(released["status"], "todo");
        let cancelled = call(
            &binding,
            "cancel_task",
            json!({"taskId": "tsk_1", "reason": "duplicate"}),
        );
        assert_eq!(cancelled["status"], "cancelled");
    }

    #[test]
    fn state_clone_compiles() {
        let st = CompanyState::default();
        let _ = st.clone();
    }

    fn add_agent(store: &CompanyStore, id: &str, name: &str) {
        store
            .with_state(|st| {
                st.agents.push(Agent {
                    id: id.to_string(),
                    name: name.to_string(),
                    claims: crate::company::claims::standard_claims(),
                    ..Default::default()
                });
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn schedule_wake_updates_due_and_rejects_cycles() {
        let (_dir, store, binding) = setup();
        call(
            &binding,
            "create_task",
            json!({"title": "Other", "parentTaskId": null}),
        );
        let other_id = store
            .load()
            .unwrap()
            .tasks
            .iter()
            .find(|t| t.title == "Other")
            .unwrap()
            .id
            .clone();
        let w1 = call(
            &binding,
            "schedule_wake",
            json!({"delaySec": 60, "note": "check"}),
        );
        let wake_id = w1["wake"]["id"].as_str().unwrap().to_string();
        let due1 = w1["wake"]["not_before_ms"].as_u64().unwrap();
        assert!(due1 > now_ms());
        assert_eq!(w1["wake"]["status"], "pending");
        let w2 = call(&binding, "schedule_wake", json!({"delaySec": 120}));
        assert_eq!(w2["wake"]["id"], wake_id);
        assert!(w2["wake"]["not_before_ms"].as_u64().unwrap() > due1);
        let with_wait = call(
            &binding,
            "schedule_wake",
            json!({"delaySec": 30, "waitForTaskIds": [other_id]}),
        );
        assert_eq!(with_wait["wake"]["reason"], "scheduled");
        let st = store.load().unwrap();
        assert!(
            st.task("tsk_1")
                .unwrap()
                .blocked_by_task_ids
                .contains(&other_id)
        );
        let cycle = execute_tool_for_binding(
            &binding,
            "flywheel_schedule_wake",
            &json!({"taskId": other_id, "delaySec": 30, "waitForTaskIds": ["tsk_1"]}),
        );
        assert!(cycle.is_error);
        assert!(cycle.content.contains("circular wait"));
        let zero =
            execute_tool_for_binding(&binding, "flywheel_schedule_wake", &json!({"delaySec": 0}));
        assert!(zero.is_error);
    }

    #[test]
    fn block_task_and_dependency_clear_wake() {
        let (_dir, store, binding) = setup();
        let blocker = call(
            &binding,
            "create_task",
            json!({"title": "Blocker", "parentTaskId": null}),
        );
        let blocker_id = blocker["id"].as_str().unwrap().to_string();
        let blocked = call(
            &binding,
            "block_task",
            json!({
                "reason": "waiting on blocker",
                "blockedByTaskIds": [blocker_id],
            }),
        );
        assert_eq!(blocked["status"], "blocked");
        assert_eq!(blocked["blocked_reason"], "waiting on blocker");
        let b2 = AgentBinding {
            task_id: Some(blocker_id.clone()),
            ..binding.clone()
        };
        let done = call(
            &b2,
            "update_task",
            json!({"status": "done", "resolution": "blocker done"}),
        );
        assert_eq!(done["status"], "done");
        let st = store.load().unwrap();
        let t = st.task("tsk_1").unwrap();
        assert_eq!(t.status, TaskStatus::Todo);
        assert!(t.blocked_by_task_ids.is_empty());
        assert!(t.blocked_reason.is_none());
        assert!(
            st.wakes.iter().any(|w| w.reason == "dependency_cleared"
                && w.task_id.as_deref() == Some("tsk_1")
                && w.status == WakeStatus::Deferred),
            "wakes: {:?}",
            st.wakes
        );
    }

    #[test]
    fn block_task_needs_person_creates_inbox_and_reply_loop() {
        let (_dir, store, binding) = setup();
        let blocked = call(
            &binding,
            "block_task",
            json!({
                "reason": "need a choice",
                "needsPerson": true,
                "draft": {"subject": "Pick a color", "body": "Red or blue?"},
            }),
        );
        assert_eq!(blocked["status"], "blocked");
        let interaction = &blocked["interaction"];
        assert_eq!(interaction["status"], "pending");
        assert_eq!(interaction["title"], "Pick a color");
        let thread_id = interaction["id"].as_str().unwrap().to_string();
        let reply = call(
            &binding,
            "reply_to_request",
            json!({"threadId": thread_id, "body": "Any preference?"}),
        );
        assert_eq!(reply["request"]["status"], "pending");
        assert_eq!(reply["request"]["messages"].as_array().unwrap().len(), 2);
        assert_eq!(reply["request"]["messages"][1]["author"]["kind"], "agent");
        let answered = call(
            &binding,
            "reply_to_request",
            json!({"threadId": thread_id, "body": "Blue works", "disposition": "answered"}),
        );
        assert_eq!(answered["request"]["status"], "answered");
        let withdrawn = call(
            &binding,
            "reply_to_request",
            json!({"threadId": thread_id, "body": "No longer needed", "disposition": "withdrawn"}),
        );
        assert_eq!(withdrawn["request"]["status"], "withdrawn");
        let st = store.load().unwrap();
        assert_eq!(st.inbox.len(), 1);
    }

    #[test]
    fn request_review_changes_and_approval_loop() {
        let (_dir, store, binding) = setup();
        add_agent(&store, "agt_2", "Reviewer");
        let requested = call(
            &binding,
            "request_review",
            json!({"summary": "Please check the draft", "reviewerAgentId": "agt_2"}),
        );
        assert_eq!(requested["task"]["status"], "in_review");
        let review_task = &requested["reviewTask"];
        let review_id = review_task["id"].as_str().unwrap().to_string();
        assert_eq!(review_task["assignee"]["id"], "agt_2");
        assert_eq!(review_task["review_of_task_id"], "tsk_1");
        let reviewer = AgentBinding {
            home: binding.home.clone(),
            run_id: "run_2".into(),
            agent_id: "agt_2".into(),
            task_id: Some(review_id.clone()),
            claims: crate::company::claims::standard_claims(),
        };
        let changes = call(
            &reviewer,
            "request_task_changes",
            json!({"authorTaskId": "tsk_1", "instructions": "Fix the typo"}),
        );
        assert_eq!(changes["task"]["status"], "in_progress");
        assert_eq!(changes["reviewTask"]["status"], "done");
        assert_eq!(
            changes["reviewTask"]["review_decision"],
            "changes_requested"
        );
        assert!(
            changes["comment"]["body"]
                .as_str()
                .unwrap()
                .contains("Fix the typo")
        );
        let st = store.load().unwrap();
        assert!(st.wakes.iter().any(|w| w.reason == "reassigned"
            && w.agent_id == "agt_1"
            && w.task_id.as_deref() == Some("tsk_1")));
        // Simulate the author consuming that wake before the reviewer approves.
        store
            .with_state(|st| {
                for w in &mut st.wakes {
                    if w.agent_id == "agt_1" && w.status == WakeStatus::Pending {
                        w.status = WakeStatus::Done;
                    }
                }
                Ok(())
            })
            .unwrap();

        // Author re-requests review; existing review task is reopened and reviewer woken.
        let again = call(
            &binding,
            "request_review",
            json!({"summary": "Fixed the typo", "reviewerAgentId": "agt_2"}),
        );
        assert_eq!(again["reviewTask"]["id"], review_id);
        assert_eq!(again["reviewTask"]["status"], "todo");
        // Reviewer approves by completing the review task.
        let approved = call(
            &reviewer,
            "update_task",
            json!({"status": "done", "resolution": "looks good"}),
        );
        assert_eq!(approved["status"], "done");
        let st = store.load().unwrap();
        let orig = st.task("tsk_1").unwrap();
        assert_eq!(orig.status, TaskStatus::Done);
        assert_eq!(orig.resolution.as_deref(), Some("looks good"));
        assert!(st.wakes.iter().any(|w| w.reason == "review_resolved"
            && w.agent_id == "agt_1"
            && w.task_id.as_deref() == Some("tsk_1")));
    }

    #[test]
    fn reassign_task_moves_assignee_and_wakes() {
        let (_dir, store, binding) = setup();
        add_agent(&store, "agt_2", "Bob");
        let other = call(
            &binding,
            "create_task",
            json!({"title": "Hand off", "parentTaskId": null}),
        );
        let other_id = other["id"].as_str().unwrap().to_string();
        // Reassigning the bound task is refused.
        let own = execute_tool_for_binding(
            &binding,
            "flywheel_reassign_task",
            &json!({"taskId": "tsk_1", "assigneeAgentId": "agt_2", "reason": "x"}),
        );
        assert!(own.is_error);
        let reassigned = call(
            &binding,
            "reassign_task",
            json!({"taskId": other_id, "assigneeAgentId": "agt_2", "reason": "better fit"}),
        );
        assert_eq!(reassigned["task"]["assignee"]["id"], "agt_2");
        assert_eq!(reassigned["wake"]["status"], "pending");
        let st = store.load().unwrap();
        assert!(st.wakes.iter().any(|w| w.reason == "reassigned"
            && w.agent_id == "agt_2"
            && w.task_id.as_deref() == Some(other_id.as_str())));
    }

    #[test]
    fn hand_over_attachment_deliverable_and_path() {
        let (_dir, store, binding) = setup();
        let wp = call(&binding, "create_work_product", json!({"title": "Report"}));
        let wp_id = wp["id"].as_str().unwrap().to_string();
        let b2 = AgentBinding {
            task_id: None,
            ..binding.clone()
        };
        let first = call(
            &b2,
            "hand_over",
            json!({
                "title": "Report",
                "body": "v1 body",
                "workProductId": wp_id,
                "deliverable": true,
                "operationId": "ho-1",
                "baseRevisionId": null,
                "note": "first handover"
            }),
        );
        let rev1 = first["deliverable"]["revisionId"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(first["deliverable"]["revision"], 1);
        let replay = call(
            &b2,
            "hand_over",
            json!({
                "title": "Report",
                "body": "ignored",
                "workProductId": wp_id,
                "deliverable": true,
                "operationId": "ho-1",
                "baseRevisionId": null
            }),
        );
        assert_eq!(replay["deliverable"]["replayed"], true);
        let second = call(
            &b2,
            "hand_over",
            json!({
                "title": "Report v2",
                "text": "v2 body",
                "workProductId": wp_id,
                "deliverable": true,
                "operationId": "ho-2",
                "baseRevisionId": rev1,
                "note": "second"
            }),
        );
        assert_eq!(second["deliverable"]["revision"], 2);
        let stale = execute_tool_for_binding(
            &b2,
            "flywheel_hand_over",
            &json!({
                "title": "Report v3",
                "body": "v3",
                "workProductId": wp_id,
                "deliverable": true,
                "baseRevisionId": "wrong"
            }),
        );
        assert!(stale.is_error);
        // Path handover reads from the task work dir.
        std::fs::create_dir_all(store.work_dir("tsk_1")).unwrap();
        std::fs::write(store.work_dir("tsk_1").join("note.txt"), "file handover").unwrap();
        let with_path = call(
            &binding,
            "hand_over",
            json!({"title": "File note", "path": "note.txt", "taskId": "tsk_1"}),
        );
        assert!(with_path["attachment"]["chars"].as_u64().unwrap() > 0);
        let escape = execute_tool_for_binding(
            &binding,
            "flywheel_hand_over",
            &json!({"title": "Bad", "path": "../escape.txt"}),
        );
        assert!(escape.is_error);
    }

    #[test]
    fn read_progress_reports_counts_agents_and_recent() {
        let (_dir, _store, binding) = setup();
        call(
            &binding,
            "create_task",
            json!({"title": "Queued", "parentTaskId": null}),
        );
        call(&binding, "request_review", json!({"summary": "check"}));
        let p = call(&binding, "read_progress", json!({}));
        assert_eq!(p["company"]["taskKey"], "CO");
        assert_eq!(p["tasks"]["total"], 2);
        assert_eq!(p["tasks"]["byStatus"]["in_review"], 1);
        assert!(
            p["agents"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["id"] == "agt_1")
        );
        assert_eq!(p["wakes"]["pending"], 0);
        assert!(
            p["recentActivity"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["kind"] == "review_requested")
        );
    }

    #[test]
    fn child_done_wakes_parent_with_children_completed() {
        let (_dir, store, binding) = setup();
        add_agent(&store, "agt_2", "Child Worker");
        let child = call(
            &binding,
            "create_task",
            json!({
                "title": "Child work",
                "parentTaskId": "tsk_1",
                "assigneeAgentId": "agt_2"
            }),
        );
        let child_id = child["id"].as_str().unwrap().to_string();
        let worker = AgentBinding {
            home: binding.home.clone(),
            run_id: "run_2".into(),
            agent_id: "agt_2".into(),
            task_id: Some(child_id),
            claims: crate::company::claims::standard_claims(),
        };
        let done = call(
            &worker,
            "update_task",
            json!({"status": "done", "resolution": "child finished"}),
        );
        assert_eq!(done["status"], "done");
        let st = store.load().unwrap();
        assert!(
            st.wakes.iter().any(|w| {
                w.reason == "children_completed"
                    && w.agent_id == "agt_1"
                    && w.task_id.as_deref() == Some("tsk_1")
                    && w.status == WakeStatus::Deferred
            }),
            "wakes: {:?}",
            st.wakes
        );
    }

    #[test]
    fn skills_write_and_edit_versions() {
        let (_dir, _store, binding) = setup();
        let w = call(
            &binding,
            "write_skill",
            json!({
                "slug": "weekly-report",
                "files": [{
                    "path": "SKILL.md",
                    "body": "---\nname: weekly-report\ndescription: Make a weekly report\n---\n# Report\nSteps"
                }],
                "reason": "learned from runs"
            }),
        );
        assert_eq!(w["skill"]["version"], 1);
        assert_eq!(w["skill"]["description"], "Make a weekly report");
        assert!(w["skill"]["body"].as_str().unwrap().contains("# Report"));
        let e = call(
            &binding,
            "edit_skill",
            json!({"slug": "weekly-report", "mode": "append", "text": "More steps"}),
        );
        assert_eq!(e["skill"]["version"], 2);
        assert!(e["skill"]["body"].as_str().unwrap().contains("More steps"));
        let e2 = call(
            &binding,
            "edit_skill",
            json!({
                "slug": "weekly-report",
                "mode": "replace",
                "find": "More steps",
                "text": "Better steps"
            }),
        );
        assert_eq!(e2["skill"]["version"], 3);
        assert!(
            e2["skill"]["body"]
                .as_str()
                .unwrap()
                .contains("Better steps")
        );
        let bad = execute_tool_for_binding(
            &binding,
            "flywheel_edit_skill",
            &json!({"slug": "weekly-report", "mode": "replace", "find": "missing", "text": "x"}),
        );
        assert!(bad.is_error);
        let bad_file = execute_tool_for_binding(
            &binding,
            "flywheel_edit_skill",
            &json!({"slug": "weekly-report", "file": "other.md", "text": "x"}),
        );
        assert!(bad_file.is_error);
        let w2 = call(
            &binding,
            "write_skill",
            json!({"slug": "weekly-report", "body": "New body", "description": "Updated"}),
        );
        assert_eq!(w2["skill"]["version"], 4);
        let got = call(&binding, "get_skill", json!({"slug": "weekly-report"}));
        assert_eq!(got["description"], "Updated");
        assert_eq!(got["body"], "New body");
    }

    #[test]
    fn measures_readings_north_star_and_goals() {
        let (_dir, store, binding) = setup();
        let m = call(
            &binding,
            "declare_measure",
            json!({"key": "signups", "name": "Signups", "unit": "count", "better": "higher"}),
        );
        assert_eq!(m["key"], "signups");
        let dup = execute_tool_for_binding(
            &binding,
            "flywheel_declare_measure",
            &json!({"key": "signups", "name": "Dup"}),
        );
        assert!(dup.is_error);
        call(
            &binding,
            "record_reading",
            json!({"measureKey": "signups", "value": 10, "readAt": "2026-12-01T00:00:00Z"}),
        );
        call(
            &binding,
            "record_reading",
            json!({"measureKey": "signups", "value": 20, "readAt": "2026-12-11T00:00:00Z"}),
        );
        store
            .with_state(|st| {
                st.north_stars.push(crate::company::model::NorthStar {
                    id: "ns_1".into(),
                    statement: "Grow signups".into(),
                    body: "Weekly".into(),
                    measure_keys: vec!["signups".into()],
                    active: true,
                    created_at: utc_now_iso(),
                    updated_at: utc_now_iso(),
                    created_ms: now_ms(),
                });
                Ok(())
            })
            .unwrap();
        let ns = call(&binding, "read_north_star", json!({}));
        assert_eq!(ns["northStar"]["statement"], "Grow signups");
        assert_eq!(ns["values"]["measures"][0]["current"], 20.0);
        assert_eq!(ns["values"]["measures"][0]["trend"], 1.0);
        let goal = call(
            &binding,
            "set_goal",
            json!({
                "measureKey": "signups",
                "target": 50,
                "startOn": "2026-12-01",
                "endOn": "2026-12-31",
                "approach": "ads",
                "reason": "growth"
            }),
        );
        assert_eq!(goal["status"], "active");
        assert_eq!(goal["start_value"], 10.0);
        let gid = goal["id"].as_str().unwrap().to_string();
        let listed = call(&binding, "list_goals", json!({}));
        assert_eq!(listed["items"][0]["current"], 20.0);
        let changed = call(
            &binding,
            "change_goal",
            json!({"goalId": gid, "target": 60, "reason": "stretch"}),
        );
        assert_eq!(changed["target"], 60.0);
        let decided = call(
            &binding,
            "decide_goal",
            json!({"goalId": gid, "status": "met", "reason": "hit 60"}),
        );
        assert_eq!(decided["status"], "met");
        let again = execute_tool_for_binding(
            &binding,
            "flywheel_decide_goal",
            &json!({"goalId": gid, "status": "missed", "reason": "x"}),
        );
        assert!(again.is_error);
        let bad_goal = execute_tool_for_binding(
            &binding,
            "flywheel_set_goal",
            &json!({"measureKey": "signups", "target": 5, "startOn": "2026-12-31", "endOn": "2026-12-01"}),
        );
        assert!(bad_goal.is_error);
    }

    #[test]
    fn experiments_median_and_decisions() {
        let (_dir, _store, binding) = setup();
        call(
            &binding,
            "declare_measure",
            json!({"key": "conversion", "name": "Conversion", "unit": "percent", "better": "higher"}),
        );
        let exp = call(
            &binding,
            "start_experiment",
            json!({
                "question": "Which subject wins?",
                "choiceField": "subject",
                "values": ["A", "B"],
                "measureKey": "conversion",
                "expected": "B wins",
                "reviewOn": "2026-12-31"
            }),
        );
        let eid = exp["id"].as_str().unwrap().to_string();
        for (choice, value) in [("A", 5.0), ("A", 7.0), ("B", 9.0), ("B", 11.0), ("B", 15.0)] {
            call(
                &binding,
                "record_reading",
                json!({
                    "measureKey": "conversion",
                    "value": value,
                    "choiceValue": choice,
                    "readAt": "2099-01-01T00:00:00Z"
                }),
            );
        }
        let listed = call(&binding, "list_experiments", json!({}));
        let medians = listed["items"][0]["medians"].as_array().unwrap();
        assert_eq!(medians[0]["value"], "A");
        assert_eq!(medians[0]["median"], 6.0);
        assert_eq!(medians[0]["sampleSize"], 2);
        assert_eq!(medians[1]["median"], 11.0);
        assert_eq!(medians[1]["sampleSize"], 3);
        let bad = execute_tool_for_binding(
            &binding,
            "flywheel_decide_experiment",
            &json!({"experimentId": eid, "decision": "kept", "result": "x", "value": "C"}),
        );
        assert!(bad.is_error);
        let decided = call(
            &binding,
            "decide_experiment",
            json!({"experimentId": eid, "decision": "kept", "result": "B higher", "value": "B"}),
        );
        assert_eq!(decided["status"], "kept");
        assert_eq!(decided["chosen_value"], "B");
        let again = execute_tool_for_binding(
            &binding,
            "flywheel_decide_experiment",
            &json!({"experimentId": eid, "decision": "dropped", "result": "x"}),
        );
        assert!(again.is_error);
        // Extended keeps running with a new review day.
        let exp2 = call(
            &binding,
            "start_experiment",
            json!({
                "question": "Second?",
                "choiceField": "subject",
                "values": ["A", "B"],
                "measureKey": "conversion",
                "reviewOn": "2026-12-31"
            }),
        );
        let eid2 = exp2["id"].as_str().unwrap().to_string();
        let extended = call(
            &binding,
            "decide_experiment",
            json!({"experimentId": eid2, "decision": "extended", "result": "too few", "reviewOn": "2027-01-15"}),
        );
        assert_eq!(extended["status"], "running");
        assert_eq!(extended["review_on"], "2027-01-15");
    }

    #[test]
    fn routines_create_list_update_delete() {
        let (_dir, _store, binding) = setup();
        let r = call(
            &binding,
            "create_routine",
            json!({
                "name": "Daily check",
                "instructions": "Review the queue",
                "assignTo": "agt_1",
                "intervalSeconds": 60
            }),
        );
        let rid = r["id"].as_str().unwrap().to_string();
        assert_eq!(r["trigger_kind"], "interval");
        assert_eq!(r["enabled"], true);
        let list = call(&binding, "list_routines", json!({}));
        assert_eq!(list["items"].as_array().unwrap().len(), 1);
        let upd = call(
            &binding,
            "update_routine",
            json!({"routineId": rid, "enabled": false, "name": "Hourly check"}),
        );
        assert_eq!(upd["enabled"], false);
        assert_eq!(upd["name"], "Hourly check");
        let cron = call(
            &binding,
            "create_routine",
            json!({
                "name": "Morning",
                "instructions": "Plan the day",
                "assignTo": "agt_1",
                "schedule": {"cron": "0 9 * * *", "timezone": "UTC"}
            }),
        );
        assert_eq!(cron["trigger_kind"], "cron");
        assert!(cron["next_run_ms"].as_u64().unwrap() > 0);
        let bad = execute_tool_for_binding(
            &binding,
            "flywheel_create_routine",
            &json!({"name": "Bad", "instructions": "x", "assignTo": "agt_1", "schedule": {"cron": "nope"}}),
        );
        assert!(bad.is_error);
        let del = call(&binding, "delete_routine", json!({"routineId": rid}));
        assert_eq!(del["deleted"], rid);
        let list = call(&binding, "list_routines", json!({}));
        assert_eq!(list["items"].as_array().unwrap().len(), 1);
    }
    #[test]
    fn agent_tool_outputs_redact_harness_secrets() {
        let mut st = CompanyState::default();
        let secret_config = json!({
            "provider": "http",
            "model": "m",
            "command": "/bin/echo",
            "api_key": "sk-api-secret",
            "headers": {"Authorization": "Bearer hdr-secret", "X-Trace": "ok"},
            "env": {"OPENAI_API_KEY": "sk-env-secret", "SAFE": "value"},
            "nested": {"token": "nested-secret", "keep": 1}
        });
        st.agents.push(Agent {
            id: "agt_a".into(),
            name: "Ada".into(),
            harness: crate::company::model::AgentHarness {
                kind: "http".into(),
                config: secret_config,
            },
            ..Default::default()
        });
        st.agents.push(Agent {
            id: "agt_b".into(),
            name: "Bob".into(),
            ..Default::default()
        });
        let binding = AgentBinding {
            home: std::path::PathBuf::from("."),
            run_id: "run_a".into(),
            agent_id: "agt_a".into(),
            task_id: None,
            claims: crate::company::claims::standard_claims(),
        };
        let outputs = [
            dispatch(&mut st, &binding, "get_agent", &json!({"agentId": "Ada"})).unwrap(),
            dispatch(&mut st, &binding, "list_agents", &json!({})).unwrap(),
            dispatch(&mut st, &binding, "me", &json!({})).unwrap(),
        ];
        for out in outputs {
            let text = serde_json::to_string(&out).unwrap();
            assert!(!text.contains("sk-api-secret"), "{text}");
            assert!(!text.contains("hdr-secret"), "{text}");
            assert!(!text.contains("sk-env-secret"), "{text}");
            assert!(!text.contains("nested-secret"), "{text}");
            assert!(text.contains("[redacted]"), "{text}");
        }
        let get = dispatch(&mut st, &binding, "get_agent", &json!({"agentId": "Ada"})).unwrap();
        assert_eq!(get["harness"]["config"]["model"], "m");
        assert_eq!(get["harness"]["config"]["nested"]["keep"], 1);
    }
}
