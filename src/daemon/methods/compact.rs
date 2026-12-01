//! The compact tool surface's own verbs: `workspaces` (list, create and
//! close in one tool) and `execute` (an ordered batch of typed-tool
//! steps).
//!
//! Both forward through [`router::dispatch`], so every step gets the same
//! method lookup, workspace resolution, `readOnly` gate and
//! `command_id`/`seq` envelope as a top-level request.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::daemon::{
    DaemonContext,
    catalog::{Surface, ToolMeta},
    protocol::{ErrorResponse, Request, code},
    router::{self, METHODS, MethodDef, RequestContext, Scope},
};

/// The most steps one `execute` call may carry.
pub const MAX_STEPS: usize = 32;

/// `workspaces` — `workspace_list`, `workspace_create` and
/// `workspace_close` behind one `action`.
pub const WORKSPACES: MethodDef = MethodDef {
    name: "workspaces",
    scope: Scope::Daemon { mutating: true },
    run: |call| {
        Box::pin(async move {
            let conn = RequestContext {
                cancel: call.cancel,
                peer_pid: call.peer_pid,
            };
            workspaces(&call.ctx, call.params, conn).await
        })
    },
    mcp: ToolMeta::new(
        "List, create or close workspaces. action \"create\" makes an isolated headless Wayland \
         workspace under an id you choose (repeating with the same options returns it; different \
         options fail with WORKSPACE_CONFLICT); \"close\" kills its apps, buses and compositor; \
         \"list\" (the default) shows every live workspace.",
    )
    .params(
        || {
            json!({
                "action": {"type": "string", "enum": ["list", "create", "close"], "description": "What to do (default list)."},
                "id": {"type": "string", "pattern": "^[A-Za-z0-9_-]{1,64}$", "description": "The workspace id to create or close, e.g. auth-flow."},
                "readOnly": {"type": "boolean", "description": "create: refuse every mutating tool in this workspace (default false)."},
                "keepOpen": {"type": "boolean", "description": "create: exempt the workspace from idle cleanup (default false)."},
                "idleTtlMs": {"type": "integer", "minimum": 1, "description": "create: idle time before automatic cleanup, in milliseconds."}
            })
        },
        &[],
    )
    .destructive()
    .compact_only(),
};

#[derive(Deserialize, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Action {
    #[default]
    List,
    Create,
    Close,
}

async fn workspaces(
    ctx: &Arc<DaemonContext>,
    params: Value,
    conn: RequestContext,
) -> Result<Value, ErrorResponse> {
    let mut params = match params {
        Value::Null => Map::new(),
        Value::Object(map) => map,
        _ => return Err(ErrorResponse::invalid_params("expected an object")),
    };
    let action: Action = match params.remove("action") {
        None => Action::default(),
        Some(action) => serde_json::from_value(action).map_err(ErrorResponse::invalid_params)?,
    };
    let (method, forwarded) = match action {
        Action::List => {
            if !params.is_empty() {
                return Err(ErrorResponse::invalid_params(
                    "action \"list\" takes no other parameters",
                ));
            }
            ("workspace_list", json!({}))
        }
        Action::Create => ("workspace_create", Value::Object(params)),
        Action::Close => {
            let id = params.remove("id").ok_or_else(|| {
                ErrorResponse::invalid_params("action \"close\" needs the workspace \"id\"")
            })?;
            if let Some(extra) = params.keys().next() {
                return Err(ErrorResponse::invalid_params(format!(
                    "action \"close\" takes only \"id\", not {extra:?}"
                )));
            }
            ("workspace_close", json!({"workspace": id}))
        }
    };
    let request = Request {
        id: None,
        method: method.to_string(),
        params: forwarded,
    };
    Box::pin(router::dispatch(ctx, request, conn)).await
}

/// `execute` — runs typed tools as an ordered batch of steps.
pub const EXECUTE: MethodDef = MethodDef {
    name: "execute",
    scope: Scope::Daemon { mutating: true },
    run: |call| {
        Box::pin(async move {
            let conn = RequestContext {
                cancel: call.cancel,
                peer_pid: call.peer_pid,
            };
            execute(&call.ctx, call.params, conn).await
        })
    },
    mcp: ToolMeta::new(
        "Run typed scry tools as ordered steps in one call, e.g. [{\"tool\":\"get_tree\",\
         \"args\":{\"workspace\":\"w\"}}, {\"tool\":\"click_node\",\"args\":{...}}]. Each step \
         behaves exactly like calling that tool (same args, workspace checks and errors). \
         Execution stops at the first failing step; the result lists every step that ran and \
         the failing index. Refs come from a step's result, so inspect in one execute and act \
         and verify in the next.",
    )
    .params(
        || {
            json!({
                "steps": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_STEPS,
                    "description": "The steps, in order.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "tool": {"type": "string", "description": "A typed tool name: workspace_create, spawn_app, wait_for_window, get_tree, tree_find, tree_diff, click_node, node_action, click, type_text, key_combo, capture_window, portal_script_set, …"},
                            "args": {"type": "object", "description": "That tool's arguments."}
                        },
                        "required": ["tool"],
                        "additionalProperties": false
                    }
                },
                "return": {"type": "string", "enum": ["all", "last"], "description": "Return every step's result (default) or only the last one's; a failed batch always returns every step that ran."}
            })
        },
        &["steps"],
    )
    .compact_only(),
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecuteParams {
    steps: Vec<Step>,
    #[serde(default, rename = "return")]
    keep: Keep,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    tool: String,
    #[serde(default)]
    args: Value,
}

#[derive(Deserialize, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Keep {
    #[default]
    All,
    Last,
}

async fn execute(
    ctx: &Arc<DaemonContext>,
    params: Value,
    conn: RequestContext,
) -> Result<Value, ErrorResponse> {
    let params: ExecuteParams =
        serde_json::from_value(params).map_err(ErrorResponse::invalid_params)?;
    validate(&params.steps)?;

    let mut ran: Vec<Value> = Vec::with_capacity(params.steps.len());
    let mut failed = None;
    for (index, step) in params.steps.into_iter().enumerate() {
        let request = Request {
            id: Some(json!(index)),
            method: step.tool.clone(),
            params: step.args,
        };
        let outcome = Box::pin(router::dispatch(ctx, request, conn.clone())).await;
        let entry = match outcome {
            Ok(result) => json!({"index": index, "tool": step.tool, "ok": true, "result": result}),
            Err(err) => {
                failed = Some(index);
                json!({
                    "index": index,
                    "tool": step.tool,
                    "ok": false,
                    "error": {
                        "code": err.code,
                        "name": code::name(err.code),
                        "message": err.message,
                        "data": err.data,
                    },
                })
            }
        };
        ran.push(entry);
        if failed.is_some() {
            break;
        }
    }
    // "last" trims only a successful batch: on failure the earlier steps
    // stay so the caller sees what ran before the error.
    if params.keep == Keep::Last && failed.is_none() {
        ran.drain(..ran.len().saturating_sub(1));
    }
    Ok(json!({"steps": ran, "failed": failed}))
}

/// Rejects a batch before any step runs: empty or oversized, or naming a
/// tool that is not a typed tool (`execute` itself included).
fn validate(steps: &[Step]) -> Result<(), ErrorResponse> {
    if steps.is_empty() {
        return Err(ErrorResponse::invalid_params("steps must not be empty"));
    }
    if steps.len() > MAX_STEPS {
        return Err(ErrorResponse::invalid_params(format!(
            "{} steps exceed the limit of {MAX_STEPS}; split the batch",
            steps.len()
        )));
    }
    for (index, step) in steps.iter().enumerate() {
        let typed = METHODS
            .iter()
            .any(|def| def.name == step.tool && Surface::Typed.includes(def));
        if !typed {
            let why = match step.tool.as_str() {
                "execute" => "execute steps cannot nest execute",
                "workspaces" => "use workspace_create, workspace_list or workspace_close in steps",
                _ => "not a typed scry tool",
            };
            return Err(ErrorResponse::with_data(
                code::INVALID_PARAMS,
                format!("invalid params: step {index} names {:?}: {why}", step.tool),
                json!({"index": index, "tool": step.tool}),
            ));
        }
    }
    Ok(())
}
