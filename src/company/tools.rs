//! P0 company tool catalog (Flywheel names) and in-process dispatch.
//!
//! Tools are exposed to models as `flywheel_<name>` and to MCP clients with the
//! same names, matching Flywheel's `<prefix>_<tool>` convention. Every handler
//! validates claims, mutates the company store under its lock, and records an
//! audit entry for writes (including refusals).

use crate::company::claims::holds_claims;
use crate::company::model::{
    Actor, ActorKind, Agent, CompanyState, DocRevision, Document, InboxInteraction,
    InteractionKind, InteractionStatus, StageDef, Task, TaskStatus, WorkProduct, WorkProductType,
    WpHistoryEvent, WpStatus,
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
        store.with_state(|state| dispatch(state, binding, short, &args))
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
    let (wp_to_advance, stage_done) = {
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
        if let Some(res) = resolution_arg {
            task.resolution = Some(res);
        }
        if new_status == TaskStatus::Cancelled && task.resolution.is_none() {
            task.resolution = Some("cancelled".to_string());
        }
        task.updated_at = utc_now_iso();
        task.updated_ms = crate::company::ids::now_ms();
        let wp = task.work_product_id.clone();
        let stage = task.stage_key.clone();
        (wp, stage)
    };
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
    if new_status == TaskStatus::Done {
        if let (Some(wp_id), Some(stage)) = (wp_to_advance, stage_done) {
            advance_work_product_if_ready(state, &wp_id, &stage, actor, run_id)?;
        }
    }
    Ok(state.task(&tid).unwrap().clone())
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
                "agent": agent,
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
            let items: Vec<&Agent> = state.agents.iter().collect();
            Ok(json!({"items": items}))
        }
        "get_agent" => {
            let raw = req_str(args, "agentId")?;
            let agent = state
                .agent(raw)
                .ok_or_else(|| format!("agent not found: {raw}"))?;
            Ok(json!(agent))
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
        other => Err(format!("tool `{other}` is not implemented in M0")),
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
    use crate::company::model::{Agent, CompanyState};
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
    fn p0_tool_list_is_claim_filtered() {
        let (_dir, _store, mut binding) = setup();
        let all = tool_definitions(&binding);
        assert_eq!(all.len(), 31);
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
}
