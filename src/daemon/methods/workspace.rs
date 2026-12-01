//! Workspace lifecycle verbs: `workspace_create`, `workspace_list`,
//! `workspace_close`.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::daemon::{
    DaemonContext,
    catalog::ToolMeta,
    protocol::ErrorResponse,
    registry::WorkspaceOptions,
    router::{MethodDef, Scope},
};

/// `workspace_create` — idempotent creation keyed by an agent-chosen slug.
pub const CREATE: MethodDef = MethodDef {
    name: "workspace_create",
    scope: Scope::Daemon { mutating: true },
    run: |call| Box::pin(create(call.ctx, call.params)),
    mcp: ToolMeta::new(
        "Create an isolated headless Wayland workspace (own compositor, D-Bus and AT-SPI2 buses, portal stub) under an id you choose. Repeating with the same options returns the existing workspace; different options fail with WORKSPACE_CONFLICT.",
    )
    .params(
        || {
            json!({
                "workspace": {"type": "string", "pattern": "^[A-Za-z0-9_-]{1,64}$", "description": "The id to create, e.g. auth-flow."},
                "readOnly": {"type": "boolean", "description": "Refuse every mutating tool in this workspace (default false)."},
                "keepOpen": {"type": "boolean", "description": "Exempt the workspace from idle cleanup (default false)."},
                "idleTtlMs": {"type": "integer", "minimum": 1, "description": "Idle time before automatic cleanup, in milliseconds."}
            })
        },
        &["workspace"],
    )
    .idempotent(),
};

/// `workspace_list` — every live workspace with its current seq.
pub const LIST: MethodDef = MethodDef {
    name: "workspace_list",
    scope: Scope::Daemon { mutating: false },
    run: |call| Box::pin(list(call.ctx)),
    mcp: ToolMeta::new("List every live workspace with its options, seq and active waits."),
};

/// `workspace_close` — tear a workspace down (allowed on `readOnly`).
pub const CLOSE: MethodDef = MethodDef {
    name: "workspace_close",
    scope: Scope::Workspace { mutating: false },
    run: |call| {
        Box::pin(async move {
            let ws = call
                .workspace
                .expect("workspace scope resolves a workspace");
            // The Arc this handler holds keeps the record alive while
            // `close` removes it from the registry and tears down its
            // compositor.
            call.ctx.registry.close(ws.id(), "client_request").await?;
            Ok(json!({ "closed": ws.id() }))
        })
    },
    mcp: ToolMeta::new(
        "Close a workspace: kill its apps, buses and compositor. Allowed on readOnly workspaces.",
    )
    .destructive(),
};

#[derive(Deserialize)]
struct CreateParams {
    /// The agent-chosen workspace slug (`[A-Za-z0-9_-]{1,64}`).
    #[serde(alias = "workspace")]
    id: String,
    #[serde(flatten)]
    options: WorkspaceOptions,
}

async fn create(ctx: Arc<DaemonContext>, params: Value) -> Result<Value, ErrorResponse> {
    let params: CreateParams =
        serde_json::from_value(params).map_err(ErrorResponse::invalid_params)?;
    let created = ctx.registry.create(&params.id, params.options).await?;
    Ok(json!({
        "created": created.created,
        "workspace": created.workspace.summary(),
        "seq": created.workspace.seq(),
    }))
}

async fn list(ctx: Arc<DaemonContext>) -> Result<Value, ErrorResponse> {
    Ok(json!({ "workspaces": ctx.registry.list() }))
}
