//! Plumbing shared by every verb that reads or acts on the fused
//! accessibility tree (`get_tree`, `tree_find`, `tree_diff`,
//! `click_node`, `node_action`): capture bounds, cancellation, snapshot
//! ref resolution and the structured errors they produce.
//!
//! One contract for all of them:
//!
//! - **Cancellation**: socket disconnect, workspace teardown or death of
//!   a watched pid (`client_pid` param / `SO_PEERCRED` peer) aborts the
//!   verb with `CANCELLED` and a `reason`, so a slow or hung AT-SPI2 peer
//!   can never wedge the daemon.
//! - **Snapshots**: an unknown, evicted or not-yet-taken snapshot fails
//!   with `SNAPSHOT_EVICTED` (-32011) and a `get_tree` resync hint; a ref
//!   absent from a retained snapshot is `INVALID_PARAMS`; a ref whose live
//!   node vanished or drifted is `STALE_REF` (-32010).

use std::{future::Future, sync::Arc, time::Duration};

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    WindowId,
    daemon::{
        a11y::{self, Limits, Mismatch, RefTarget, StaleRef, TreeSnapshot},
        pid_alive,
        protocol::{ErrorResponse, code},
        registry::Workspace,
        router::Call,
        watched_pids,
    },
};

// -- parameters -----------------------------------------------------------------

/// Reads `name` as a positive integer bound (`≥1`), defaulting to `None`.
fn bounded_param(params: &Value, name: &str) -> Result<Option<usize>, ErrorResponse> {
    match params.get(name).and_then(Value::as_u64) {
        None => Ok(None),
        Some(0) => Err(ErrorResponse::invalid_params(format!(
            "{name} must be at least 1"
        ))),
        Some(value) => Ok(Some(value as usize)),
    }
}

/// `max_depth`/`max_nodes`/`deadline_ms` (alias `timeout_ms`) overrides
/// on top of `Limits::default()`.
pub(crate) fn capture_limits(params: &Value) -> Result<Limits, ErrorResponse> {
    let mut limits = Limits::default();
    if let Some(depth) = bounded_param(params, "max_depth")? {
        limits.max_depth = depth;
    }
    if let Some(nodes) = bounded_param(params, "max_nodes")? {
        limits.max_nodes = nodes;
    }
    if let Some(ms) = params
        .get("deadline_ms")
        .or_else(|| params.get("timeout_ms"))
        .and_then(Value::as_u64)
    {
        limits.deadline = Duration::from_millis(ms.max(1));
    }
    Ok(limits)
}

/// The `limits` block every capture verb echoes back.
pub(crate) fn limits_json(limits: &Limits) -> Value {
    json!({
        "max_depth": limits.max_depth,
        "max_nodes": limits.max_nodes,
        "deadline_ms": limits.deadline.as_millis() as u64,
    })
}

/// The optional `window`/`window_id` scope parameter.
pub(crate) fn window_filter(params: &Value) -> Option<WindowId> {
    params
        .get("window")
        .or_else(|| params.get("window_id"))
        .and_then(Value::as_u64)
        .map(WindowId)
}

/// The optional `client_pid` whose death cancels the verb.
pub(crate) fn client_pid(params: &Value) -> Option<u32> {
    params
        .get("client_pid")
        .and_then(Value::as_u64)
        .map(|pid| pid as u32)
}

// -- cancellation -----------------------------------------------------------------

/// A `CANCELLED` error for an aborted verb.
fn cancelled(verb: &'static str, reason: &'static str) -> ErrorResponse {
    ErrorResponse::with_data(
        code::CANCELLED,
        format!("{verb} cancelled: {reason}"),
        json!({"verb": verb, "reason": reason}),
    )
}

/// Resolves to the cancellation reason as soon as the connection drops,
/// the workspace starts teardown, or a watched pid exits.
async fn cancel_reason(cancel: &CancellationToken, ws: &Workspace, pids: &[u32]) -> &'static str {
    let mut liveness = tokio::time::interval(crate::daemon::LIVENESS_INTERVAL);
    liveness.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let ws_closing = ws.closing_token();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return "client_disconnected",
            _ = ws_closing.cancelled() => return "workspace_closed",
            _ = liveness.tick() => {
                // Keep the idle reaper from reaping a live verb.
                ws.touch();
                if !pids.iter().all(|&pid| pid_alive(pid)) {
                    return "client_pid_exited";
                }
            }
        }
    }
}

/// Runs `work` until it finishes or the caller goes away: disconnect,
/// workspace teardown, or death of `client_pid` / the `SO_PEERCRED`
/// peer all abort it with `CANCELLED`.
pub(crate) async fn with_cancel<T>(
    verb: &'static str,
    call: &Call,
    ws: &Workspace,
    client_pid: Option<u32>,
    work: impl Future<Output = Result<T, ErrorResponse>>,
) -> Result<T, ErrorResponse> {
    let pids = watched_pids(client_pid, call.peer_pid);
    tokio::select! {
        reason = cancel_reason(&call.cancel, ws, &pids) => Err(cancelled(verb, reason)),
        outcome = work => outcome,
    }
}

/// [`with_cancel`] plus a whole-verb `deadline` that fails with
/// `TIMEOUT`.
pub(crate) async fn with_cancel_and_deadline<T>(
    verb: &'static str,
    call: &Call,
    ws: &Workspace,
    client_pid: Option<u32>,
    deadline: Duration,
    work: impl Future<Output = Result<T, ErrorResponse>>,
) -> Result<T, ErrorResponse> {
    with_cancel(verb, call, ws, client_pid, async {
        tokio::time::timeout(deadline, work).await.map_err(|_| {
            ErrorResponse::with_data(
                code::TIMEOUT,
                format!("{verb} exceeded its a11y deadline"),
                json!({"verb": verb, "deadline_ms": deadline.as_millis() as u64}),
            )
        })?
    })
    .await
}

// -- snapshot refs ---------------------------------------------------------------

/// The `SNAPSHOT_EVICTED` failure: the snapshot named by `param` (`id`)
/// is unknown or was evicted from the bounded history — or, with `id`
/// `None`, no snapshot exists yet.
pub(crate) fn snapshot_evicted_error(param: &'static str, id: Option<u64>) -> ErrorResponse {
    let detail = match id {
        Some(id) => {
            format!("{param} {id} is unknown or has been evicted from the bounded snapshot history")
        }
        None => "no get_tree snapshot exists yet".to_string(),
    };
    let mut data = serde_json::Map::new();
    data.insert(param.to_string(), json!(id));
    data.insert(
        "hint".to_string(),
        json!("run get_tree to capture a fresh snapshot, then use its snapshot_id and refs"),
    );
    ErrorResponse::with_data(
        code::SNAPSHOT_EVICTED,
        format!("{detail}; run get_tree to capture a fresh snapshot"),
        Value::Object(data),
    )
}

/// A ref resolved against a retained snapshot: everything needed to
/// re-verify it live and to report it stale.
pub(crate) struct ResolvedRef {
    /// The `eN` ref as the caller passed it.
    pub node_ref: String,
    /// The snapshot the ref resolved in.
    pub snapshot: TreeSnapshot,
    /// The ref's staleness identity.
    pub target: RefTarget,
}

/// Resolves `node_ref` against snapshot `snapshot_id` (default: the
/// workspace's latest). A missing snapshot is `SNAPSHOT_EVICTED`; a ref
/// absent from the snapshot is `INVALID_PARAMS`.
pub(crate) fn resolve_ref(
    ws: &Workspace,
    node_ref: &str,
    snapshot_id: Option<u64>,
) -> Result<ResolvedRef, ErrorResponse> {
    let with_ref = |mut err: ErrorResponse| {
        if let Some(Value::Object(data)) = &mut err.data {
            data.insert("ref".to_string(), json!(node_ref));
        }
        err
    };
    let snapshot = match snapshot_id {
        Some(id) => ws
            .tree_snapshot(id)
            .ok_or_else(|| with_ref(snapshot_evicted_error("snapshot", Some(id))))?,
        None => ws
            .latest_tree_snapshot()
            .ok_or_else(|| with_ref(snapshot_evicted_error("snapshot", None)))?,
    };
    let target = snapshot.lookup_ref(node_ref).ok_or_else(|| {
        ErrorResponse::invalid_params_data(
            format!(
                "ref {node_ref:?} does not exist in snapshot {}",
                snapshot.id
            ),
            json!({
                "ref": node_ref,
                "snapshot_id": snapshot.id,
                "hint": "run get_tree for fresh refs",
            }),
        )
    })?;
    Ok(ResolvedRef {
        node_ref: node_ref.to_string(),
        snapshot,
        target,
    })
}

impl ResolvedRef {
    /// The structured `STALE_REF` failure: what drifted, the live values
    /// seen, and the re-snapshot hint.
    pub(crate) fn stale_error(&self, stale: &StaleRef) -> ErrorResponse {
        let target = &self.target;
        let drift = match stale.mismatch {
            Mismatch::Role => format!(
                "its role changed from {:?} to {:?}",
                target.role,
                stale.actual_role.as_deref().unwrap_or("?")
            ),
            Mismatch::Name => format!(
                "its name changed from {:?} to {:?}",
                target.name,
                stale.actual_name.as_deref().unwrap_or("?")
            ),
            Mismatch::Missing => format!(
                "the node no longer exists{}",
                stale
                    .detail
                    .as_deref()
                    .map(|d| format!(" ({d})"))
                    .unwrap_or_default()
            ),
        };
        let node_ref = &self.node_ref;
        ErrorResponse::with_data(
            code::STALE_REF,
            format!(
                "ref {node_ref:?} is stale: {drift}; run get_tree to re-snapshot and use a fresh ref"
            ),
            json!({
                "ref": node_ref,
                "snapshot_id": self.snapshot.id,
                "mismatch": stale.mismatch,
                "bus_name": target.bus_name,
                "path": target.object_path,
                "expected": {"role": target.role, "name": target.name},
                "actual": {"role": stale.actual_role, "name": stale.actual_name},
                "hint": "run get_tree to re-snapshot and use fresh refs",
            }),
        )
    }
}

// -- capture --------------------------------------------------------------------

/// The capture half every tree-reading verb shares: list windows, narrow
/// to `window_filter` (erroring `UNKNOWN_WINDOW`) or to the `root` ref's
/// window, then run `a11y::capture` under [`with_cancel`] and the
/// deadline envelope. Returns the capture and the compositor seq the
/// window list was read at.
pub(crate) async fn observe_capture(
    ws: &Arc<Workspace>,
    call: &Call,
    verb: &'static str,
    window_filter: Option<WindowId>,
    limits: &Limits,
    root: Option<&ResolvedRef>,
) -> Result<(a11y::Capture, u64), ErrorResponse> {
    let reply = ws.call(|handle| handle.windows()).await?;
    let mut windows = reply.value;
    if let Some(root) = root {
        let window_id = root.target.window_id;
        if let Some(id) = window_filter
            && id != window_id
        {
            return Err(ErrorResponse::invalid_params(format!(
                "window {id:?} does not contain root_ref: the ref lives in window {window_id:?}"
            )));
        }
        if !windows.iter().any(|w| w.id == window_id) {
            return Err(root.stale_error(&StaleRef::missing(
                "the window the ref was captured in no longer exists".to_string(),
            )));
        }
        windows.retain(|w| w.id == window_id);
    } else if let Some(id) = window_filter {
        if !windows.iter().any(|w| w.id == id) {
            return Err(ErrorResponse::with_data(
                code::UNKNOWN_WINDOW,
                format!("unknown window id: {id:?}"),
                json!({"window_id": id.0}),
            ));
        }
        windows.retain(|w| w.id == id);
    }

    let capture = with_cancel(verb, call, ws, client_pid(&call.params), async {
        a11y::capture(
            ws.a11y_address(),
            &windows,
            limits,
            root.map(|root| &root.target),
        )
        .await
        .map_err(|err| match err {
            a11y::CaptureError::Deadline => ErrorResponse::with_data(
                code::TIMEOUT,
                format!("{verb} exceeded its deadline: an AT-SPI2 peer stopped answering"),
                json!({"verb": verb, "deadline_ms": limits.deadline.as_millis() as u64}),
            ),
            a11y::CaptureError::StaleRoot(stale) => match root {
                Some(root) => root.stale_error(&stale),
                None => ErrorResponse::new(
                    code::INTERNAL,
                    format!("{verb} reported a stale root with no subtree scope"),
                ),
            },
        })
    })
    .await?;
    Ok((capture, reply.seq))
}
