//! `click_node` and `node_action`: staleness-checked interaction with
//! fused accessibility nodes (M3.4).
//!
//! Both verbs resolve an `eN` ref through the workspace's retained
//! `get_tree` snapshots into its `(bus_name, object_path, role, name)`
//! identity, then re-query the live node before acting: a vanished node
//! or a drifted role/name fails fast with `STALE_REF` (-32010) and a
//! re-snapshot hint. `click_node` drives a real pointer click at the
//! node's fused screen center through the compositor's targeted input
//! pipeline (which raises and focuses the owning window on press);
//! `node_action` verifies and invokes a named — or the primary default —
//! `org.a11y.atspi.Action` on the node.

use std::{sync::Arc, time::Duration};

use atspi::proxy::action::ActionProxy;
use serde::Deserialize;
use serde_json::{Value, json};
use zbus::proxy::CacheProperties;

use crate::{
    Rect, WindowInfo,
    daemon::{
        a11y::{self, LiveNode, StaleRef},
        catalog::ToolMeta,
        methods::{
            a11y_common::{ResolvedRef, resolve_ref, with_cancel_and_deadline},
            input::{button_label, button_param},
        },
        protocol::{ErrorResponse, code},
        registry::Workspace,
        router::{Call, MethodDef, Scope},
    },
    input::PointerTarget,
};

/// Whole-verb bound on the a11y verification + invocation when the
/// caller passes no `deadline_ms` — a hung peer must not pin a request.
const DEFAULT_DEADLINE: Duration = Duration::from_secs(10);

/// `click_node` — staleness-checked pointer click on a node's fused
/// screen center (mutating).
pub const CLICK_NODE: MethodDef = MethodDef {
    name: "click_node",
    scope: Scope::Workspace { mutating: true },
    run: |call| {
        Box::pin(async move {
            let ws = call
                .workspace
                .clone()
                .expect("workspace scope resolves a workspace");
            click_node(ws, call).await
        })
    },
    mcp: ToolMeta::new(
        "Click the center of an accessibility node by ref. Fails with STALE_REF if the node changed \
         since the snapshot: take a fresh one. Returning is not proof: verify with tree_diff, a \
         wait_for_* call or a capture.",
    )
    .params(
        || {
            json!({
                "ref": {"type": "string", "description": "The eN ref from get_tree or tree_find."},
                "snapshot": {"type": "integer", "minimum": 0, "description": "Snapshot the ref belongs to (default: the latest)."},
                "deadline_ms": {"type": "integer", "minimum": 1, "description": "Bound on verification plus action in milliseconds."},
                "button": {"type": "string", "enum": ["left", "right", "middle", "side", "extra", "forward", "back", "task"], "description": "Pointer button (default left)."},
                "count": {"type": "integer", "minimum": 1, "maximum": 64, "description": "Number of clicks (default 1)."}
            })
        },
        &["ref"],
    ),
};

/// `node_action` — staleness-checked `org.a11y.atspi.Action` invocation
/// on a node (mutating).
pub const NODE_ACTION: MethodDef = MethodDef {
    name: "node_action",
    scope: Scope::Workspace { mutating: true },
    run: |call| {
        Box::pin(async move {
            let ws = call
                .workspace
                .clone()
                .expect("workspace scope resolves a workspace");
            node_action(ws, call).await
        })
    },
    mcp: ToolMeta::new(
        "Invoke an AT-SPI2 action (default: the primary one) on an accessibility node by ref. Fails \
         with STALE_REF if the node changed since the snapshot: take a fresh one. Returning is not \
         proof: verify with tree_diff, a wait_for_* call or a capture.",
    )
    .params(
        || {
            json!({
                "ref": {"type": "string", "description": "The eN ref from get_tree or tree_find."},
                "snapshot": {"type": "integer", "minimum": 0, "description": "Snapshot the ref belongs to (default: the latest)."},
                "deadline_ms": {"type": "integer", "minimum": 1, "description": "Bound on verification plus action in milliseconds."},
                "action": {"type": "string", "description": "Action name (default: the first action the node offers)."}
            })
        },
        &["ref"],
    ),
};

// -- parameter plumbing ---------------------------------------------------------

/// Parameters every ref-targeted verb shares.
#[derive(Deserialize)]
struct RefParams {
    /// The `eN` ref from a `get_tree` snapshot.
    #[serde(rename = "ref", alias = "node")]
    node_ref: String,
    /// The snapshot the ref belongs to (default: the workspace's
    /// latest).
    #[serde(default, alias = "snapshot_id")]
    snapshot: Option<u64>,
    /// Bound the a11y verification + action in milliseconds.
    #[serde(default)]
    deadline_ms: Option<u64>,
    /// A pid whose death cancels the verb (alongside the socket peer's
    /// `SO_PEERCRED` pid).
    #[serde(default)]
    client_pid: Option<u32>,
}

impl RefParams {
    /// The caller's deadline, or [`DEFAULT_DEADLINE`].
    fn deadline(&self) -> Duration {
        self.deadline_ms
            .map(Duration::from_millis)
            .unwrap_or(DEFAULT_DEADLINE)
    }

    /// Resolves the ref against the workspace's retained snapshots.
    fn resolve(&self, ws: &Workspace) -> Result<ResolvedRef, ErrorResponse> {
        resolve_ref(ws, &self.node_ref, self.snapshot)
    }

    /// Runs the verb's a11y work under the shared cancellation
    /// (disconnect, teardown, `client_pid`) and deadline envelope.
    async fn with_cancel_and_deadline<T>(
        &self,
        verb: &'static str,
        call: &Call,
        ws: &Workspace,
        work: impl std::future::Future<Output = Result<T, ErrorResponse>>,
    ) -> Result<T, ErrorResponse> {
        with_cancel_and_deadline(verb, call, ws, self.client_pid, self.deadline(), work).await
    }
}

#[derive(Deserialize)]
struct ClickNodeParams {
    #[serde(flatten)]
    ref_params: RefParams,
    /// Button name or evdev code (default `left`).
    #[serde(default)]
    button: Option<Value>,
    /// Press/release repetitions (1–64, default 1).
    #[serde(default)]
    count: Option<u32>,
}

#[derive(Deserialize)]
struct NodeActionParams {
    #[serde(flatten)]
    ref_params: RefParams,
    /// The action name to invoke (default: the node's primary action —
    /// the first `GetActions` entry).
    #[serde(default)]
    action: Option<String>,
}

/// Connects to the workspace's private a11y bus.
async fn a11y_connection(ws: &Workspace) -> Result<zbus::Connection, ErrorResponse> {
    let address = ws.a11y_address().ok_or_else(|| {
        ErrorResponse::new(code::INTERNAL, "the workspace AT-SPI2 bus is not running")
    })?;
    zbus::connection::Builder::address(address.as_str())
        .map_err(|err| {
            ErrorResponse::new(code::INTERNAL, format!("invalid a11y bus address: {err}"))
        })?
        .build()
        .await
        .map_err(|err| {
            ErrorResponse::new(
                code::INTERNAL,
                format!("failed to connect to the workspace AT-SPI2 bus: {err}"),
            )
        })
}

// -- click_node ---------------------------------------------------------------------

async fn click_node(ws: Arc<Workspace>, call: Call) -> Result<Value, ErrorResponse> {
    let params: ClickNodeParams =
        serde_json::from_value(call.params.clone()).map_err(ErrorResponse::invalid_params)?;
    let button = button_param(params.button.as_ref())?;
    let count = params.count.unwrap_or(1);
    if !(1..=64).contains(&count) {
        return Err(ErrorResponse::invalid_params(format!(
            "click count must be between 1 and 64, got {count}"
        )));
    }
    let resolved = params.ref_params.resolve(&ws)?;
    let target = &resolved.target;

    let (center, reply) = params
        .ref_params
        .with_cancel_and_deadline("click_node", &call, &ws, async {
            let conn = a11y_connection(&ws).await?;
            let live = a11y::verify_ref(&conn, target)
                .await
                .map_err(|stale| resolved.stale_error(&stale))?;

            // The node's fused center: live extents re-anchored on the
            // window's current geometry when the peer serves `Component`,
            // else the snapshot's fused bounds.
            let reply = ws.call(|handle| handle.windows()).await?;
            let window = reply
                .value
                .iter()
                .find(|w| w.id == target.window_id)
                .cloned()
                .ok_or_else(|| {
                    // The window disappeared between snapshot and click: the
                    // ref's fused coordinates are meaningless, so it is stale.
                    resolved
                        .stale_error(&StaleRef::missing("the node's window is gone".to_string()))
                })?;
            let bounds = fused_bounds(&conn, &resolved, &live, &window).await?;
            let center = (
                f64::from(bounds.x) + f64::from(bounds.width) / 2.0,
                f64::from(bounds.y) + f64::from(bounds.height) / 2.0,
            );

            // Dispatch through the window-targeted pipeline: the owning
            // window receives the click even under occlusion, and the press
            // raises + focuses it (click-to-focus).
            let window_id = target.window_id;
            let local = (
                center.0 - f64::from(window.geometry.x),
                center.1 - f64::from(window.geometry.y),
            );
            let reply = ws
                .call(move |handle| {
                    let mut ack =
                        handle.move_pointer(PointerTarget::Window(window_id), local.0, local.1)?;
                    for _ in 0..count {
                        handle.press_pointer_button(button)?;
                        ack = handle.release_pointer_button(button)?;
                    }
                    Ok(ack)
                })
                .await?;
            Ok((center, reply))
        })
        .await?;

    Ok(json!({
        "ref": resolved.node_ref,
        "snapshot_id": resolved.snapshot.id,
        "window": target.window_id.0,
        "x": center.0,
        "y": center.1,
        "button": button_label(button),
        "clicked": count,
        "seq": reply.seq,
    }))
}

/// The node's fused absolute bounds: live window-relative extents
/// re-anchored on the window's current compositor geometry (via the
/// fused root's live extents — the same delta `get_tree` applied at
/// capture), else the snapshot's fused bounds.
async fn fused_bounds(
    conn: &zbus::Connection,
    resolved: &ResolvedRef,
    live: &LiveNode,
    window: &WindowInfo,
) -> Result<Rect, ErrorResponse> {
    let target = &resolved.target;
    if let Some(extents) = live.extents {
        let root = resolved
            .snapshot
            .windows
            .iter()
            .find(|w| w.window_id == target.window_id)
            .and_then(|w| w.root.as_ref());
        if let Some(root) = root
            && let Some(root_extents) = a11y::extents_at(conn, &root.bus_name, &root.path).await
        {
            return Ok(Rect {
                x: extents.0 + (window.geometry.x - root_extents.0),
                y: extents.1 + (window.geometry.y - root_extents.1),
                width: extents.2,
                height: extents.3,
            });
        }
    }
    target.bounds.ok_or_else(|| {
        ErrorResponse::invalid_params(
            "ref exposes no component bounds; it cannot be clicked \
             (use node_action, or click coordinates with `click`)",
        )
    })
}

// -- node_action --------------------------------------------------------------------

async fn node_action(ws: Arc<Workspace>, call: Call) -> Result<Value, ErrorResponse> {
    let params: NodeActionParams =
        serde_json::from_value(call.params.clone()).map_err(ErrorResponse::invalid_params)?;
    let resolved = params.ref_params.resolve(&ws)?;
    let target = &resolved.target;
    let node_ref = &resolved.node_ref;

    let (action_name, index) = params
        .ref_params
        .with_cancel_and_deadline("node_action", &call, &ws, async {
            let conn = a11y_connection(&ws).await?;
            let live = a11y::verify_ref(&conn, target)
                .await
                .map_err(|stale| resolved.stale_error(&stale))?;
            if !live.has_action {
                return Err(ErrorResponse::invalid_params_data(
                    format!("ref {node_ref:?} exposes no org.a11y.atspi.Action interface"),
                    json!({
                        "ref": node_ref,
                        "hint": "this node cannot perform actions; use click_node instead",
                    }),
                ));
            }
            let proxy = ActionProxy::builder(&conn)
                .destination(target.bus_name.as_str())
                .and_then(|b| b.path(target.object_path.as_str()))
                .map_err(|err| {
                    ErrorResponse::new(
                        code::INTERNAL,
                        format!("invalid action proxy target: {err}"),
                    )
                })?
                .cache_properties(CacheProperties::No)
                .build()
                .await
                .map_err(|err| {
                    ErrorResponse::new(
                        code::INTERNAL,
                        format!("failed to reach the node's Action interface: {err}"),
                    )
                })?;
            let actions = proxy.get_actions().await.map_err(|err| {
                ErrorResponse::new(
                    code::INTERNAL,
                    format!("failed to list the node's actions: {err}"),
                )
            })?;
            let (index, name) = match &params.action {
                Some(name) => {
                    let index = actions
                        .iter()
                        .position(|action| action.name == *name)
                        .ok_or_else(|| {
                            ErrorResponse::invalid_params_data(
                                format!("ref {node_ref:?} does not offer action {name:?}"),
                                json!({
                                    "ref": node_ref,
                                    "action": name,
                                    "available": actions
                                        .iter()
                                        .map(|action| action.name.clone())
                                        .collect::<Vec<_>>(),
                                }),
                            )
                        })?;
                    (index, name.clone())
                }
                None => {
                    let first = actions.first().ok_or_else(|| {
                        ErrorResponse::invalid_params_data(
                            format!("ref {node_ref:?} offers no actions"),
                            json!({
                                "ref": node_ref,
                                "available": Vec::<String>::new(),
                            }),
                        )
                    })?;
                    (0, first.name.clone())
                }
            };
            let performed = proxy.do_action(index as i32).await.map_err(|err| {
                ErrorResponse::new(
                    code::INTERNAL,
                    format!("DoAction({index}) on ref {node_ref:?} failed: {err}"),
                )
            })?;
            if !performed {
                return Err(ErrorResponse::with_data(
                    code::INTERNAL,
                    format!(
                        "action {name:?} on ref {node_ref:?} was rejected by the application \
                         (DoAction returned false)"
                    ),
                    json!({
                        "ref": node_ref,
                        "action": name,
                        "action_index": index,
                    }),
                ));
            }
            Ok((name, index))
        })
        .await?;

    Ok(json!({
        "ref": node_ref,
        "snapshot_id": resolved.snapshot.id,
        "window": target.window_id.0,
        "action": action_name,
        "action_index": index,
        "performed": true,
    }))
}
