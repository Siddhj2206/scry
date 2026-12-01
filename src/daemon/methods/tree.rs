//! `get_tree`: the fused compositor-window ↔ AT-SPI2 accessibility tree
//! snapshot (M3.2), bounded and redacted (M3.3).
//!
//! The verb snapshots the workspace's mapped windows, connects to the
//! workspace's private a11y bus, correlates registered applications to
//! windows by pid, walks each matched subtree under fused absolute
//! coordinates and stores the bounded result as the workspace's next
//! `snapshot_id` — the basis for M3.4's staleness-checked refs and M3.5's
//! `tree_find`/`tree_diff`.
//!
//! M3.3 hardens the walk: `max_depth`/`max_nodes`/`deadline_ms` bounds
//! degrade open branches into inline `- ... <reason>` markers plus a
//! structured `truncation` summary; `root_ref` scopes the capture to one
//! previously snapshotted node (with a live staleness re-check);
//! `ROLE_PASSWORD_TEXT` text/value are redacted; and socket disconnect or
//! `client_pid` death cancels the capture mid-flight.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::daemon::{
    catalog::ToolMeta,
    methods::a11y_common::{
        capture_limits, limits_json, observe_capture, resolve_ref, window_filter,
    },
    protocol::ErrorResponse,
    registry::Workspace,
    router::{Call, MethodDef, Scope},
};

/// `get_tree` — fused window metadata + accessibility trees (read-only,
/// allowed on `readOnly` workspaces).
pub const GET_TREE: MethodDef = MethodDef {
    name: "get_tree",
    scope: Scope::Workspace { mutating: false },
    run: |call| {
        Box::pin(async move {
            let ws = call
                .workspace
                .clone()
                .expect("workspace scope resolves a workspace");
            get_tree(ws, call).await
        })
    },
    mcp: ToolMeta::new(
        "Snapshot the fused window and AT-SPI2 accessibility tree. Nodes carry eN refs to act on with \
         click_node or node_action. Full trees are large: prefer tree_find to locate nodes and tree_diff \
         to see what changed.",
    )
    .params(
        || {
            json!({
                "window": {"type": "integer", "minimum": 0, "description": "Only this window."},
                "root_ref": {"type": "string", "description": "Only the subtree under this eN ref."},
                "snapshot": {"type": "integer", "minimum": 0, "description": "Snapshot root_ref belongs to (default: the latest)."},
                "max_depth": {"type": "integer", "minimum": 1, "description": "Deepest tree level to include."},
                "max_nodes": {"type": "integer", "minimum": 1, "description": "Most nodes to include before truncating."},
                "deadline_ms": {"type": "integer", "minimum": 1, "description": "Bound on the AT-SPI2 walk in milliseconds."}
            })
        },
        &[],
    ),
};

async fn get_tree(ws: Arc<Workspace>, call: Call) -> Result<Value, ErrorResponse> {
    let params = &call.params;
    let limits = capture_limits(params)?;
    let root_ref = params
        .get("root_ref")
        .or_else(|| params.get("root"))
        .and_then(Value::as_str);
    let snapshot_id = params
        .get("snapshot")
        .or_else(|| params.get("snapshot_id"))
        .and_then(Value::as_u64);

    // `root_ref` resolves against the requested snapshot (or the
    // latest) — the same contract `click_node`/`node_action` use.
    let root = root_ref
        .map(|node_ref| resolve_ref(&ws, node_ref, snapshot_id))
        .transpose()?;

    let (capture, seq) = observe_capture(
        &ws,
        &call,
        "get_tree",
        window_filter(params),
        &limits,
        root.as_ref(),
    )
    .await?;

    let snapshot = ws.record_tree_snapshot(capture.windows);
    let mut out = json!({
        "workspace": ws.id(),
        "snapshot_id": snapshot.id,
        "a11y": capture.bus,
        "limits": limits_json(&limits),
        "truncation": capture.truncation,
        "windows": snapshot.windows,
        "seq": seq,
    });
    if let Some(root) = &root {
        out["root_ref"] = json!(root.node_ref);
    }
    Ok(out)
}
