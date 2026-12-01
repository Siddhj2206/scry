//! Integration tests for `scry mcp` over stdio (issue #30).
//!
//! The seam under test is the real binary (`CARGO_BIN_EXE_scry mcp`)
//! driven by an rmcp test client over its stdin/stdout, against an
//! isolated `TestDaemon`. Assertions stick to what an MCP client sees
//! (`instructions`, `tools/list`, tool results) and to real workspace
//! effects observed through a `wayland-client` test client.

mod common;

use std::{collections::HashSet, ffi::OsString, path::Path, path::PathBuf, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use common::a11y;
use rmcp::{
    RoleClient, ServiceError, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, Implementation,
        Tool,
    },
    service::RunningService,
    transport::{ConfigureCommandExt, TokioChildProcess},
};
use serde_json::{Value, json};

/// A synchronous wrapper around an rmcp client talking to `scry mcp`.
struct Mcp {
    rt: tokio::runtime::Runtime,
    client: Option<RunningService<RoleClient, ClientConfig>>,
}

impl Mcp {
    /// Spawns `scry <args> mcp` with extra environment and runs `initialize`.
    fn spawn(args: &[OsString], env: &[(&str, &Path)]) -> Self {
        Self::spawn_with(args, &[], env)
    }

    /// Spawns `scry <args> mcp <mcp_args>` with extra environment and runs
    /// `initialize`.
    fn spawn_with(args: &[OsString], mcp_args: &[&str], env: &[(&str, &Path)]) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let client = rt.block_on(async {
            let transport = TokioChildProcess::new(
                tokio::process::Command::new(env!("CARGO_BIN_EXE_scry")).configure(|cmd| {
                    cmd.args(args).arg("mcp").args(mcp_args);
                    for (key, value) in env {
                        cmd.env(key, value);
                    }
                }),
            )
            .expect("failed to spawn scry mcp");
            let config = ClientConfig::new(
                ClientCapabilities::default(),
                Implementation::new("scry-test-client", "0"),
            );
            tokio::time::timeout(Duration::from_secs(30), config.serve(transport))
                .await
                .expect("initialize timed out")
                .expect("initialize failed")
        });
        Self {
            rt,
            client: Some(client),
        }
    }

    /// `scry --socket <socket> mcp` against a test daemon.
    fn connect(socket: &Path) -> Self {
        Self::spawn(&["--socket".into(), socket.into()], &[])
    }

    fn client(&self) -> &RunningService<RoleClient, ClientConfig> {
        self.client.as_ref().unwrap()
    }

    fn instructions(&self) -> Option<String> {
        self.client().peer_info().unwrap().instructions.clone()
    }

    fn tools(&self) -> Vec<Tool> {
        self.rt
            .block_on(self.client().list_all_tools())
            .expect("tools/list failed")
    }

    fn try_call(&self, name: &str, args: Value) -> Result<CallToolResult, ServiceError> {
        let params = CallToolRequestParams::new(name.to_string())
            .with_arguments(args.as_object().expect("object args").clone());
        self.rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(30), self.client().call_tool(params))
                .await
                .expect("tools/call timed out")
        })
    }

    /// Calls a tool, asserting it succeeded at both protocol and tool level.
    fn call(&self, name: &str, args: Value) -> CallToolResult {
        let result = self.try_call(name, args).expect("protocol error");
        assert_ne!(
            result.is_error,
            Some(true),
            "{name} failed: {:?}",
            text(&result)
        );
        result
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            let _ = self.rt.block_on(client.cancel());
        }
    }
}

/// The concatenated text content of a result.
fn text(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.clone()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn structured(result: &CallToolResult) -> &Value {
    result
        .structured_content
        .as_ref()
        .expect("structuredContent present")
}

// -- the tracer bullet -------------------------------------------------------------

/// An MCP client initializes, lists tools, creates a workspace, sees it
/// as a real Wayland socket, and reads `status`.
#[test]
fn mcp_client_creates_a_workspace_and_reads_status() {
    let daemon = common::daemon::spawn_daemon();
    let mcp = Mcp::connect(&daemon.socket_path);

    // A named client gets the typed surface, and the agent guide for it.
    let instructions = mcp.instructions().expect("server instructions");
    assert_eq!(instructions, scry::daemon::guide::typed());

    let names: HashSet<String> = mcp.tools().iter().map(|t| t.name.to_string()).collect();
    for verb in ["workspace_create", "status", "get_tree", "click_node"] {
        assert!(names.contains(verb), "missing {verb}: {names:?}");
    }

    let created = mcp.call("workspace_create", json!({"workspace": "mcp-a"}));
    let payload = structured(&created);
    assert_eq!(payload["workspace"]["id"], "mcp-a");
    assert!(payload.get("command_id").is_some(), "envelope: {payload}");
    // Text is the CLI's compact human line, not JSON.
    let line = text(&created);
    assert!(
        line.starts_with("workspace \"mcp-a\" created (seq "),
        "{line}"
    );

    // The workspace is real: a Wayland client maps a window in it.
    let ws_socket = PathBuf::from(payload["workspace"]["socket_path"].as_str().unwrap());
    let mut wl = common::TestClient::connect(&ws_socket);
    let _toplevel = wl.map_toplevel(120, 80, "mcp.test", "Hello MCP");
    let waited = mcp.call(
        "wait_for_window",
        json!({"workspace": "mcp-a", "app_id": "mcp.test", "timeout_ms": 10_000}),
    );
    assert_eq!(structured(&waited)["window"]["title"], "Hello MCP");

    let status = mcp.call("status", json!({}));
    let ids: Vec<&str> = structured(&status)["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["mcp-a"]);
}

// -- result shaping ----------------------------------------------------------------

/// `BTN_LEFT` on the evdev wire.
const BTN_LEFT: u32 = 0x110;
/// The fill color `TestClient::map_toplevel` paints (0xAARRGGBB).
const TOPLEVEL_RGBA: [u8; 4] = [0x33, 0x66, 0x99, 0xff];

/// A fake app whose one frame (`title`) holds one push button `button`.
fn app_tree(title: &str, button: &str) -> a11y::FakeNode {
    a11y::FakeNode::new("fake-app", "application").child(
        a11y::FakeNode::new(title, "frame")
            .bounds([0, 0, 400, 300])
            .child(
                a11y::FakeNode::new(button, "button")
                    .bounds([10, 20, 80, 30])
                    .actions(&["click"]),
            ),
    )
}

/// The first node with `role` in a `get_tree` payload.
fn find_role<'a>(tree: &'a Value, role: &str) -> &'a Value {
    fn walk<'b>(node: &'b Value, role: &str) -> Option<&'b Value> {
        if node["role"] == role {
            return Some(node);
        }
        node["children"]
            .as_array()?
            .iter()
            .find_map(|child| walk(child, role))
    }
    tree["windows"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|w| w.get("root"))
        .find_map(|root| walk(root, role))
        .unwrap_or_else(|| panic!("no {role} in {tree}"))
}

/// A workspace with one mapped 400x300 toplevel titled `title`, waited
/// for over MCP. Returns the AT-SPI2 bus address, the Wayland client and
/// its toplevel (keep both alive).
fn workspace_with_window(
    mcp: &Mcp,
    id: &str,
    title: &str,
    extra: Value,
) -> (String, common::TestClient, common::Toplevel) {
    let mut params = json!({"workspace": id});
    params
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let created = mcp.call("workspace_create", params);
    let ws = &structured(&created)["workspace"];
    let mut wl = common::TestClient::connect(Path::new(ws["socket_path"].as_str().unwrap()));
    let toplevel = wl.map_toplevel(400, 300, "org.scry.Mcp", title);
    mcp.call(
        "wait_for_window",
        json!({"workspace": id, "title": title, "timeout_ms": 10_000}),
    );
    let a11y = ws["bus"]["at_spi"]["address"].as_str().unwrap().to_string();
    (a11y, wl, toplevel)
}

/// The roadmap's acceptance flow over stdio: `get_tree` reads as compact
/// tree lines with refs (full payload structured), `click_node` delivers
/// a real pointer click, and `capture_window` is a real image.
#[test]
fn tree_click_capture_over_mcp() {
    let daemon = common::daemon::spawn_daemon();
    let mcp = Mcp::connect(&daemon.socket_path);
    let (a11y_addr, mut wl, _toplevel) = workspace_with_window(&mcp, "flow", "Flow", json!({}));
    let _peer = a11y::serve(&a11y_addr, &app_tree("Flow", "Submit"));

    let tree = mcp.call("get_tree", json!({"workspace": "flow"}));
    let payload = structured(&tree);
    assert!(payload["command_id"].is_u64(), "{payload}");
    assert!(payload["seq"].is_u64(), "{payload}");
    let button = find_role(payload, "button");
    let button_ref = button["ref"].as_str().unwrap();
    let lines = text(&tree);
    assert!(lines.starts_with("snapshot "), "{lines}");
    assert!(
        lines.contains(&format!("[{button_ref}] button \"Submit\" (")),
        "{lines}"
    );

    let clicked = mcp.call(
        "click_node",
        json!({"workspace": "flow", "ref": button_ref}),
    );
    assert!(text(&clicked).starts_with("clicked "), "{}", text(&clicked));
    wl.pump_until(|s| {
        s.pointer_buttons.contains(&(BTN_LEFT, 1)) && s.pointer_buttons.contains(&(BTN_LEFT, 0))
    });

    let window_id = button_window(payload);
    let capture = mcp.call(
        "capture_window",
        json!({"workspace": "flow", "window": window_id}),
    );
    assert!(capture.structured_content.is_none(), "{capture:?}");
    let images: Vec<_> = capture
        .content
        .iter()
        .filter_map(|c| c.as_image())
        .collect();
    assert_eq!(images.len(), 1, "{capture:?}");
    assert_eq!(images[0].mime_type, "image/png");
    let bytes = BASE64.decode(&images[0].data).unwrap();
    let decoded = image::load_from_memory(&bytes).unwrap().to_rgba8();
    assert_eq!(decoded.dimensions(), (400, 300));
    assert!(decoded.pixels().all(|p| p.0 == TOPLEVEL_RGBA));
    let summary = text(&capture);
    assert!(!summary.contains('\n'), "{summary}");
    for part in [&format!("window {window_id}"), "400x300", "png", "seq "] {
        assert!(summary.contains(part), "summary lacks {part:?}: {summary}");
    }
    assert!(!summary.contains(&images[0].data[..16]), "base64 in text");
}

/// The window id a `get_tree` payload fused the button into.
fn button_window(tree: &Value) -> u64 {
    tree["windows"][0]["window_id"].as_u64().unwrap()
}

/// `capture_workspace` returns an image of the output plus a summary
/// naming it.
#[test]
fn capture_workspace_is_image_content() {
    let daemon = common::daemon::spawn_daemon();
    let mcp = Mcp::connect(&daemon.socket_path);
    let (_a11y, _wl, _toplevel) = workspace_with_window(&mcp, "shot", "Shot", json!({}));
    let capture = mcp.call(
        "capture_workspace",
        json!({"workspace": "shot", "format": "webp"}),
    );
    assert!(capture.structured_content.is_none());
    let images: Vec<_> = capture
        .content
        .iter()
        .filter_map(|c| c.as_image())
        .collect();
    assert_eq!(images.len(), 1, "{capture:?}");
    assert_eq!(images[0].mime_type, "image/webp");
    let bytes = BASE64.decode(&images[0].data).unwrap();
    image::load_from_memory(&bytes).expect("webp decodes");
    let summary = text(&capture);
    assert!(
        summary.contains("output ") && summary.contains("webp"),
        "{summary}"
    );
}

/// A ref invalidated by a UI change is an `isError` `STALE_REF` result
/// that says to snapshot again.
#[test]
fn stale_ref_is_a_tool_error_with_resnapshot_hint() {
    let daemon = common::daemon::spawn_daemon();
    let mcp = Mcp::connect(&daemon.socket_path);
    let (a11y_addr, _wl, _toplevel) = workspace_with_window(&mcp, "stale", "Stale", json!({}));
    let peer = a11y::serve(&a11y_addr, &app_tree("Stale", "OK"));

    let tree = mcp.call("get_tree", json!({"workspace": "stale"}));
    let button = find_role(structured(&tree), "button");
    let button_ref = button["ref"].as_str().unwrap();
    peer.set_name(button["path"].as_str().unwrap(), "Renamed");

    let result = mcp
        .try_call(
            "click_node",
            json!({"workspace": "stale", "ref": button_ref}),
        )
        .unwrap();
    assert_eq!(result.is_error, Some(true));
    let message = text(&result);
    assert!(message.starts_with("STALE_REF: "), "{message}");
    assert!(message.contains("Hint: "), "{message}");
    assert!(message.contains("tree_find"), "{message}");
    let detail = structured(&result);
    assert_eq!(detail["data"]["ref"], button_ref, "{detail}");
}

/// A mutating tool on a `readOnly` workspace says what still works.
#[test]
fn read_only_is_a_tool_error_listing_what_is_allowed() {
    let daemon = common::daemon::spawn_daemon();
    let mcp = Mcp::connect(&daemon.socket_path);
    mcp.call(
        "workspace_create",
        json!({"workspace": "ro", "readOnly": true}),
    );
    let result = mcp
        .try_call("click", json!({"workspace": "ro", "x": 1, "y": 1}))
        .unwrap();
    assert_eq!(result.is_error, Some(true));
    let message = text(&result);
    assert!(message.starts_with("READ_ONLY: "), "{message}");
    for allowed in [
        "get_tree",
        "tree_find",
        "tree_diff",
        "capture_window",
        "portal_history",
    ] {
        assert!(message.contains(allowed), "hint lacks {allowed}: {message}");
    }
    assert_eq!(structured(&result)["data"]["method"], "click");
}

/// Password text stays redacted in both the text and structured content
/// of `get_tree` and `tree_find`.
#[test]
fn password_text_stays_redacted_over_mcp() {
    let daemon = common::daemon::spawn_daemon();
    let mcp = Mcp::connect(&daemon.socket_path);
    let (a11y_addr, _wl, _toplevel) = workspace_with_window(&mcp, "pw", "Login", json!({}));
    let secret = "hunter2-correct-horse";
    let app = a11y::FakeNode::new("fake-app", "application").child(
        a11y::FakeNode::new("Login", "frame")
            .bounds([0, 0, 400, 300])
            .child(
                a11y::FakeNode::new("Password", "password text")
                    .text(secret)
                    .value_text(secret),
            ),
    );
    let _peer = a11y::serve(&a11y_addr, &app);

    for (tool, args) in [
        ("get_tree", json!({"workspace": "pw"})),
        (
            "tree_find",
            json!({"workspace": "pw", "role": "password text"}),
        ),
    ] {
        let result = mcp.call(tool, args);
        let lines = text(&result);
        let payload = structured(&result).to_string();
        assert!(!lines.contains(secret), "{tool} text leaks: {lines}");
        assert!(
            !payload.contains(secret),
            "{tool} structured leaks: {payload}"
        );
        assert!(lines.contains("[REDACTED]"), "{tool}: {lines}");
    }
}

// -- tools/list --------------------------------------------------------------------

/// `tools/list` lists every registered verb once with a strict schema and
/// all four annotation hints.
#[test]
fn tools_list_is_every_verb_once_with_strict_schemas() {
    let daemon = common::daemon::spawn_daemon();
    let mcp = Mcp::connect(&daemon.socket_path);
    let tools = mcp.tools();

    let names: Vec<String> = tools.iter().map(|t| t.name.to_string()).collect();
    let unique: HashSet<&str> = names.iter().map(String::as_str).collect();
    assert_eq!(unique.len(), names.len(), "duplicates in {names:?}");
    let typed: HashSet<&str> = scry::daemon::router::METHODS
        .iter()
        .filter(|d| scry::daemon::catalog::Surface::Typed.includes(d))
        .map(|d| d.name)
        .collect();
    assert_eq!(unique, typed);

    for tool in &tools {
        let name = &tool.name;
        let schema = &*tool.input_schema;
        assert_eq!(schema["type"], "object", "{name}");
        assert_eq!(schema["additionalProperties"], false, "{name}");
        let props = schema["properties"].as_object().unwrap();
        for req in schema["required"].as_array().unwrap() {
            assert!(props.contains_key(req.as_str().unwrap()), "{name}: {req}");
        }
        for (prop, def) in props {
            if let Some(values) = def.get("enum") {
                let ty = def["type"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{name}.{prop}"));
                assert!(
                    values
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|v| ty == "string" && v.is_string() || ty == "integer" && v.is_i64()),
                    "{name}.{prop}: mixed enum {values}"
                );
            }
        }
        let hints = tool
            .annotations
            .as_ref()
            .unwrap_or_else(|| panic!("{name}"));
        assert!(hints.read_only_hint.is_some(), "{name}");
        assert!(hints.destructive_hint.is_some(), "{name}");
        assert!(hints.idempotent_hint.is_some(), "{name}");
        assert!(hints.open_world_hint.is_some(), "{name}");
    }
}

// -- errors ------------------------------------------------------------------------

/// Daemon errors are `isError` tool results naming the code; an unknown
/// tool is a protocol error.
#[test]
fn daemon_errors_are_tool_errors_and_unknown_tools_are_protocol_errors() {
    let daemon = common::daemon::spawn_daemon();
    let mcp = Mcp::connect(&daemon.socket_path);

    let result = mcp
        .try_call("list_windows", json!({"workspace": "nope"}))
        .expect("a tool result, not a protocol error");
    assert_eq!(result.is_error, Some(true));
    let message = text(&result);
    assert!(message.starts_with("UNKNOWN_WORKSPACE:"), "{message}");
    assert!(
        message.contains("workspace_list") && message.contains("workspace_create"),
        "hint: {message}"
    );
    assert_eq!(structured(&result)["name"], "UNKNOWN_WORKSPACE");

    match mcp.try_call("no_such_tool", json!({})) {
        Err(ServiceError::McpError(err)) => {
            assert_eq!(err.code.0, -32602, "{err:?}");
            assert!(err.message.contains("no_such_tool"), "{err:?}");
        }
        other => panic!("expected a protocol error, got {other:?}"),
    }
}

// -- daemon discovery --------------------------------------------------------------

/// With no `--socket`, `scry mcp` auto-starts a daemon on the default
/// socket; `--no-autostart` against a dead socket still initializes and
/// reports the unreachable daemon as a tool error.
#[test]
fn mcp_autostarts_on_default_socket_and_honors_no_autostart() {
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("xdg-runtime");
    std::fs::create_dir_all(&runtime_dir).unwrap();
    let state_dir = dir.path().join("state");

    let mcp = Mcp::spawn(
        &[],
        &[
            ("XDG_RUNTIME_DIR", &runtime_dir),
            ("SCRY_STATE_DIR", &state_dir),
        ],
    );
    let status = mcp.call("status", json!({}));
    let daemon = &structured(&status)["daemon"];
    let socket_path = runtime_dir.join("scry/control.sock");
    assert_eq!(daemon["socket_path"], json!(socket_path));
    let pid = daemon["pid"].as_u64().unwrap() as i32;
    assert_ne!(pid as u32, std::process::id());
    drop(mcp);
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while socket_path.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!socket_path.exists(), "auto-started daemon did not stop");

    // Explicit dead socket + --no-autostart: nothing is spawned.
    let dead = dir.path().join("dead.sock");
    let mcp = Mcp::spawn(
        &[
            "--socket".into(),
            dead.clone().into(),
            "--no-autostart".into(),
        ],
        &[("SCRY_STATE_DIR", &state_dir)],
    );
    let result = mcp.try_call("status", json!({})).expect("tool result");
    assert_eq!(result.is_error, Some(true));
    let message = text(&result);
    assert!(message.starts_with("DAEMON_UNREACHABLE: "), "{message}");
    assert!(message.contains("cannot connect to daemon"), "{message}");
    assert!(
        message.contains("scry daemon") && message.contains("status"),
        "hint: {message}"
    );
    assert!(!dead.exists(), "--no-autostart must not start a daemon");
}

// -- the compact surface -----------------------------------------------------------

fn tool_names(mcp: &Mcp) -> HashSet<String> {
    mcp.tools().iter().map(|t| t.name.to_string()).collect()
}

/// A client on `socket` with `scry mcp --tools <tools>`.
fn with_tools(socket: &Path, tools: &str) -> Mcp {
    Mcp::spawn_with(
        &["--socket".into(), socket.into()],
        &["--tools", tools],
        &[],
    )
}

/// `--tools compact` (or `SCRY_MCP_TOOLS`) serves exactly the three compact
/// tools and the compact guide; `all` lists both surfaces.
#[test]
fn tools_flag_selects_the_surface() {
    let daemon = common::daemon::spawn_daemon();
    let compact: HashSet<String> = ["status", "workspaces", "execute"].map(String::from).into();

    let mcp = with_tools(&daemon.socket_path, "compact");
    assert_eq!(tool_names(&mcp), compact);
    assert_eq!(
        mcp.instructions().as_deref(),
        Some(scry::daemon::guide::compact().as_str())
    );
    drop(mcp);

    let mcp = Mcp::spawn(
        &["--socket".into(), daemon.socket_path.clone().into()],
        &[("SCRY_MCP_TOOLS", Path::new("compact"))],
    );
    assert_eq!(tool_names(&mcp), compact);
    drop(mcp);

    let all = tool_names(&with_tools(&daemon.socket_path, "all"));
    for name in [
        "execute",
        "workspaces",
        "get_tree",
        "workspace_create",
        "status",
    ] {
        assert!(all.contains(name), "all lacks {name}: {all:?}");
    }
}

/// One `execute` call runs wait → tree → click → capture: the click lands
/// as a real pointer event and the capture comes back as image content,
/// with each step's compact line in order.
#[test]
fn execute_runs_the_loop_with_image_content() {
    let daemon = common::daemon::spawn_daemon();
    let mcp = with_tools(&daemon.socket_path, "compact");
    let created = mcp.call("workspaces", json!({"action": "create", "id": "ex"}));
    let ws = &structured(&created)["workspace"];
    let mut wl = common::TestClient::connect(Path::new(ws["socket_path"].as_str().unwrap()));
    let _toplevel = wl.map_toplevel(400, 300, "org.scry.Exec", "Exec");
    let _peer = a11y::serve(
        ws["bus"]["at_spi"]["address"].as_str().unwrap(),
        &app_tree("Exec", "Go"),
    );

    // Inspect in one execute to learn the button's ref and window...
    let probe = mcp.call(
        "execute",
        json!({"steps": [
            {"tool": "wait_for_window", "args": {"workspace": "ex", "title": "Exec", "timeout_ms": 10_000}},
            {"tool": "get_tree", "args": {"workspace": "ex"}},
        ], "return": "last"}),
    );
    let tree = &structured(&probe)["steps"][0]["result"];
    let button_ref = find_role(tree, "button")["ref"]
        .as_str()
        .unwrap()
        .to_string();
    let window_id = button_window(tree);

    // ...then run the whole loop as one batch.
    let result = mcp.call(
        "execute",
        json!({"steps": [
            {"tool": "wait_for_window", "args": {"workspace": "ex", "title": "Exec", "timeout_ms": 10_000}},
            {"tool": "get_tree", "args": {"workspace": "ex"}},
            {"tool": "click_node", "args": {"workspace": "ex", "ref": button_ref}},
            {"tool": "capture_window", "args": {"workspace": "ex", "window": window_id}},
        ]}),
    );
    wl.pump_until(|s| {
        s.pointer_buttons.contains(&(BTN_LEFT, 1)) && s.pointer_buttons.contains(&(BTN_LEFT, 0))
    });

    let lines = text(&result);
    let order: Vec<usize> = [
        "[0] wait_for_window",
        "[1] get_tree",
        "[2] click_node",
        "[3] capture_window",
    ]
    .iter()
    .map(|head| {
        lines
            .find(head)
            .unwrap_or_else(|| panic!("no {head:?} in {lines}"))
    })
    .collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{lines}");
    assert!(
        lines.contains(&format!("[{button_ref}] button \"Go\"")),
        "{lines}"
    );
    assert!(lines.contains("clicked "), "{lines}");
    assert!(lines.contains("400x300"), "{lines}");

    let images: Vec<_> = result.content.iter().filter_map(|c| c.as_image()).collect();
    assert_eq!(images.len(), 1, "{result:?}");
    let bytes = BASE64.decode(&images[0].data).unwrap();
    let decoded = image::load_from_memory(&bytes).unwrap().to_rgba8();
    assert_eq!(decoded.dimensions(), (400, 300));
    assert!(!lines.contains(&images[0].data[..16]), "base64 in text");
}

/// A failing step makes the call an error naming the step and its hint,
/// with the earlier steps' lines kept.
#[test]
fn execute_failure_names_the_step_and_its_hint() {
    let daemon = common::daemon::spawn_daemon();
    let mcp = with_tools(&daemon.socket_path, "compact");
    mcp.call(
        "workspaces",
        json!({"action": "create", "id": "ro", "readOnly": true}),
    );
    let result = mcp
        .try_call(
            "execute",
            json!({"steps": [
                {"tool": "list_windows", "args": {"workspace": "ro"}},
                {"tool": "click", "args": {"workspace": "ro", "x": 1, "y": 1}},
                {"tool": "list_windows", "args": {"workspace": "ro"}},
            ]}),
        )
        .unwrap();
    assert_eq!(result.is_error, Some(true), "{result:?}");
    let lines = text(&result);
    assert!(lines.contains("[0] list_windows"), "{lines}");
    assert!(lines.contains("[1] click failed: READ_ONLY: "), "{lines}");
    assert!(lines.contains("Hint: "), "{lines}");
    assert!(!lines.contains("[2]"), "{lines}");
    assert_eq!(structured(&result)["failed"], 1);
}
