//! `tree_find` and `tree_diff`: low-token observation verbs over the
//! bounded, password-redacted canonical tree representation (M3.5).
//!
//! Both verbs capture a fresh bounded snapshot through the same
//! cancellation/deadline machinery `get_tree` uses, then answer from the
//! canonical line rendering ([`crate::daemon::canon`]):
//!
//! - `tree_find` filters nodes by optional `window_id`, `role`, `name` /
//!   `text` (substring by default, `match: "exact"` for equality) and
//!   `state`, returning each match's ref, fused bounds and ±`context`
//!   canonical lines inside its window block.
//! - `tree_diff` runs a line-oriented LCS between a retained
//!   `from_snapshot` (default: the workspace's latest) and the fresh
//!   capture, emitting compact `added`/`removed`/`changed` hunks and the
//!   new `snapshot_id`. An unknown or evicted `from_snapshot` fails with
//!   `SNAPSHOT_EVICTED` and a resync hint.
//!
//! Both are read-only (allowed on `readOnly` workspaces) and preserve
//! `ROLE_PASSWORD_TEXT` redaction unconditionally: redacted nodes only
//! ever carry the `[REDACTED]` sentinel in snapshot state.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::daemon::{
    a11y,
    canon::{self, FindQuery},
    catalog::ToolMeta,
    methods::a11y_common::{
        capture_limits, limits_json, observe_capture, snapshot_evicted_error, window_filter,
    },
    protocol::ErrorResponse,
    registry::Workspace,
    router::{Call, MethodDef, Scope},
};

/// `tree_find` — search the fused tree by role/name/text/state with
/// context lines (read-only).
pub const TREE_FIND: MethodDef = MethodDef {
    name: "tree_find",
    scope: Scope::Workspace { mutating: false },
    run: |call| {
        Box::pin(async move {
            let ws = call
                .workspace
                .clone()
                .expect("workspace scope resolves a workspace");
            tree_find(ws, call).await
        })
    },
    mcp: ToolMeta::new(
        "Search the accessibility tree by role, name, text or state and return matching nodes with refs \
         and context. Cheaper than get_tree; act on the refs with click_node or node_action.",
    )
    .params(
        || {
            json!({
                "role": {"type": "string", "description": "Role, e.g. button."},
                "name": {"type": "string", "description": "Accessible name."},
                "text": {"type": "string", "description": "Text content."},
                "match": {"type": "string", "enum": ["substring", "exact"], "description": "How name and text match (default substring)."},
                "state": {"type": "array", "items": {"type": "string"}, "description": "States that must all be set, e.g. [focused]."},
                "context": {"type": "integer", "minimum": 0, "description": "Lines of context around each match (default 2)."},
                "window": {"type": "integer", "minimum": 0, "description": "Only this window."},
                "max_depth": {"type": "integer", "minimum": 1, "description": "Deepest tree level to include."},
                "max_nodes": {"type": "integer", "minimum": 1, "description": "Most nodes to include before truncating."},
                "deadline_ms": {"type": "integer", "minimum": 1, "description": "Bound on the AT-SPI2 walk in milliseconds."}
            })
        },
        &[],
    ),
};

/// `tree_diff` — LCS diff of a retained baseline snapshot against the
/// live tree (read-only).
pub const TREE_DIFF: MethodDef = MethodDef {
    name: "tree_diff",
    scope: Scope::Workspace { mutating: false },
    run: |call| {
        Box::pin(async move {
            let ws = call
                .workspace
                .clone()
                .expect("workspace scope resolves a workspace");
            tree_diff(ws, call).await
        })
    },
    mcp: ToolMeta::new(
        "Diff an earlier tree snapshot against the live accessibility tree. Use it to verify what an \
         action changed without re-reading the full tree.",
    )
    .params(
        || {
            json!({
                "from_snapshot": {"type": "integer", "minimum": 0, "description": "Baseline snapshot (default: the latest)."},
                "max_depth": {"type": "integer", "minimum": 1, "description": "Deepest tree level to include."},
                "max_nodes": {"type": "integer", "minimum": 1, "description": "Most nodes to include before truncating."},
                "deadline_ms": {"type": "integer", "minimum": 1, "description": "Bound on the AT-SPI2 walk in milliseconds."}
            })
        },
        &[],
    ),
};

/// Default `tree_find` context: canonical lines before/after each match.
const DEFAULT_CONTEXT: usize = 2;

/// `state` accepts one state name or an array of names.
fn state_filter(params: &Value) -> Result<Vec<String>, ErrorResponse> {
    match params.get("state").or_else(|| params.get("states")) {
        None => Ok(Vec::new()),
        Some(Value::String(state)) => Ok(vec![state.clone()]),
        Some(Value::Array(states)) => states
            .iter()
            .map(|state| {
                state
                    .as_str()
                    .map(str::to_string)
                    .ok_or_else(|| ErrorResponse::invalid_params("state entries must be strings"))
            })
            .collect(),
        Some(_) => Err(ErrorResponse::invalid_params(
            "state must be a state name or an array of state names",
        )),
    }
}

async fn tree_find(ws: Arc<Workspace>, call: Call) -> Result<Value, ErrorResponse> {
    let params = &call.params;
    let query = FindQuery {
        role: params
            .get("role")
            .and_then(Value::as_str)
            .map(str::to_string),
        name: params
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string),
        text: params
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string),
        exact: match params.get("match").and_then(Value::as_str) {
            None | Some("substring") => false,
            Some("exact") => true,
            Some(other) => {
                return Err(ErrorResponse::invalid_params(format!(
                    "match must be \"substring\" or \"exact\", got {other:?}"
                )));
            }
        },
        states: state_filter(params)?,
    };
    if !query.has_criteria() {
        return Err(ErrorResponse::invalid_params(
            "tree_find needs at least one filter: role, name, text or state",
        ));
    }
    let context = match params
        .get("context")
        .or_else(|| params.get("context_lines"))
        .and_then(Value::as_u64)
    {
        None => DEFAULT_CONTEXT,
        Some(n) => n as usize,
    };
    let limits = capture_limits(params)?;
    let (capture, seq) = observe_capture(
        &ws,
        &call,
        "tree_find",
        window_filter(params),
        &limits,
        None,
    )
    .await?;
    let snapshot = ws.record_tree_snapshot(capture.windows);
    let lines = canon::canonical_lines(&snapshot);

    let matches: Vec<Value> = canon::find_matches(&lines, &query)
        .into_iter()
        .map(|index| {
            let line = &lines[index];
            let node = line.node.as_ref().expect("match lines carry nodes");
            let (before, matched, after) = canon::context_lines(&lines, index, context);
            let mut entry = Map::new();
            entry.insert("ref".to_string(), json!(node.node_ref));
            entry.insert("role".to_string(), json!(node.role));
            entry.insert("name".to_string(), json!(node.name));
            entry.insert("states".to_string(), json!(node.states));
            if let Some(bounds) = node.bounds {
                entry.insert(
                    "bounds".to_string(),
                    serde_json::to_value(bounds).unwrap_or_default(),
                );
            }
            if let Some(text) = &node.text {
                entry.insert("text".to_string(), json!(text));
            }
            if let Some(value) = node.value {
                entry.insert(
                    "value".to_string(),
                    serde_json::to_value(value).unwrap_or_default(),
                );
            }
            if let Some(value_text) = &node.value_text {
                entry.insert("value_text".to_string(), json!(value_text));
            }
            if node.redacted {
                entry.insert("redacted".to_string(), json!(true));
            }
            entry.insert("window_id".to_string(), json!(line.window_id.0));
            entry.insert(
                "context".to_string(),
                json!({"before": before, "match": matched, "after": after}),
            );
            Value::Object(entry)
        })
        .collect();

    Ok(json!({
        "workspace": ws.id(),
        "snapshot_id": snapshot.id,
        "a11y": capture.bus,
        "limits": limits_json(&limits),
        "truncation": capture.truncation,
        "query": {
            "role": query.role,
            "name": query.name,
            "text": query.text,
            "match": if query.exact { "exact" } else { "substring" },
            "state": query.states,
            "context": context,
            "window_id": window_filter(params).map(|id| id.0),
        },
        "match_count": matches.len(),
        "matches": matches,
        "seq": seq,
    }))
}

// -- tree_diff --------------------------------------------------------------------

async fn tree_diff(ws: Arc<Workspace>, call: Call) -> Result<Value, ErrorResponse> {
    let params = &call.params;
    let from = params
        .get("from_snapshot")
        .or_else(|| params.get("from"))
        .or_else(|| params.get("snapshot"))
        .and_then(Value::as_u64);
    // Resolve the baseline before capturing: an omitted `from_snapshot`
    // means the workspace's immediately preceding snapshot, which the
    // fresh capture must not overwrite first.
    let baseline = match from {
        Some(id) => ws
            .tree_snapshot(id)
            .ok_or_else(|| snapshot_evicted_error("from_snapshot", Some(id)))?,
        None => ws
            .latest_tree_snapshot()
            .ok_or_else(|| snapshot_evicted_error("from_snapshot", None))?,
    };
    let limits = capture_limits(params)?;
    let (capture, seq) = observe_capture(&ws, &call, "tree_diff", None, &limits, None).await?;
    let snapshot = ws.record_tree_snapshot(capture.windows);

    let text_of = |snapshot: &a11y::TreeSnapshot| -> Vec<String> {
        canon::canonical_lines(snapshot)
            .into_iter()
            .map(|line| line.text)
            .collect()
    };
    let old_lines = text_of(&baseline);
    let new_lines = text_of(&snapshot);
    let diff = canon::lcs_diff(&old_lines, &new_lines);

    Ok(json!({
        "workspace": ws.id(),
        "from_snapshot": baseline.id,
        "snapshot_id": snapshot.id,
        "a11y": capture.bus,
        "limits": limits_json(&limits),
        "truncation": capture.truncation,
        "changed": diff.added > 0 || diff.removed > 0,
        "added_lines": diff.added,
        "removed_lines": diff.removed,
        "unchanged_lines": diff.unchanged,
        "hunks": diff.hunks.iter().map(|hunk| json!({
            "kind": hunk.kind.name(),
            "old_start": hunk.old_start,
            "new_start": hunk.new_start,
            "removed": hunk.removed,
            "added": hunk.added,
        })).collect::<Vec<_>>(),
        "seq": seq,
    }))
}
