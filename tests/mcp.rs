//! Integration tests for `scry mcp` over stdio (issue #30).
//!
//! The seam under test is the real binary (`CARGO_BIN_EXE_scry mcp`)
//! driven by an rmcp test client over its stdin/stdout, against an
//! isolated `TestDaemon`. Assertions stick to what an MCP client sees
//! (`instructions`, `tools/list`, tool results) and to real workspace
//! effects observed through a `wayland-client` test client.

mod common;

use std::{collections::HashSet, ffi::OsString, path::Path, path::PathBuf, time::Duration};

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
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let client = rt.block_on(async {
            let transport = TokioChildProcess::new(
                tokio::process::Command::new(env!("CARGO_BIN_EXE_scry")).configure(|cmd| {
                    cmd.args(args).arg("mcp");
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
    // Text is the same payload as compact single-line JSON.
    let line = text(&created);
    assert!(!line.contains('\n'), "{line}");
    assert_eq!(&serde_json::from_str::<Value>(&line).unwrap(), payload);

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
    let registered: HashSet<&str> = scry::daemon::router::METHODS
        .iter()
        .map(|d| d.name)
        .collect();
    assert_eq!(unique, registered);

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
    assert!(message.contains("cannot connect to daemon"), "{message}");
    assert!(!dead.exists(), "--no-autostart must not start a daemon");
}
