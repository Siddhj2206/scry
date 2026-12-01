//! Real-app E2E over MCP (issue #36): an unmodified GTK4 `zenity`
//! (`GSK_RENDERER=cairo`) driven entirely through `scry mcp`, over both
//! transports — stdio and `--http`.
//!
//! The same flow runs over each transport: spawn the app, wait for its
//! window, read its real AT-SPI2 tree with fused bounds, capture the
//! window as image content, `click_node` the OK button, and verify the
//! effect through the app's own behavior (exit 0).
//!
//! Both tests are `#[ignore]`d — opt in with:
//!
//!     cargo test --test e2e_mcp -- --ignored --nocapture
//!
//! (or `mise run container-test-e2e-mcp` inside the `scry-e2e` image).
//! They skip cleanly, printing why, when `zenity` or `at-spi2-registryd`
//! is not installed. Synchronization is event-driven through the
//! daemon's wait verbs — no `sleep()` in the flow.

mod common;

use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use common::daemon::spawn_daemon;
use rmcp::{
    RoleClient, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, Implementation,
    },
    service::RunningService,
    transport::{
        ConfigureCommandExt, StreamableHttpClientTransport, TokioChildProcess,
        streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};

const WORKSPACE: &str = "mcp-e2e";
/// Server-side bound for each wait verb.
const WAIT_TIMEOUT_MS: u64 = 12_000;
const POLL_QUIET_MS: u64 = 250;
const POLL_ROUNDS: usize = 40;
const START_BOUND: Duration = Duration::from_secs(15);
/// Where `scry` looks for `at-spi2-registryd` beyond `PATH`.
const REGISTRY_DIRS: &[&str] = &["/usr/libexec", "/usr/lib/at-spi2-core", "/usr/lib"];

fn find_on_path(program: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(program))
            .find(|candidate| candidate.is_file())
    })
}

/// Why this host cannot run the E2E, if it cannot.
fn skip_reason() -> Option<String> {
    if find_on_path("zenity").is_none() {
        return Some("zenity not on PATH".into());
    }
    let has_registry = find_on_path("at-spi2-registryd").is_some()
        || REGISTRY_DIRS
            .iter()
            .any(|dir| Path::new(dir).join("at-spi2-registryd").is_file());
    (!has_registry).then(|| "at-spi2-registryd not installed (AT-SPI2 binaries missing)".into())
}

/// How the MCP client reaches `scry mcp`.
enum Transport {
    Stdio,
    Http,
}

/// A synchronous rmcp client over either transport. Owns the `--http`
/// server process when there is one.
struct Mcp {
    rt: tokio::runtime::Runtime,
    client: Option<RunningService<RoleClient, ClientConfig>>,
    server: Option<Child>,
}

impl Mcp {
    fn connect(transport: Transport, socket: &Path) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let config = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("scry-e2e-client", "0"),
        );
        let (client, server) = match transport {
            Transport::Stdio => {
                let client = rt.block_on(async {
                    let child = TokioChildProcess::new(
                        tokio::process::Command::new(env!("CARGO_BIN_EXE_scry")).configure(|cmd| {
                            cmd.arg("--socket").arg(socket).arg("mcp");
                        }),
                    )
                    .expect("failed to spawn scry mcp");
                    tokio::time::timeout(Duration::from_secs(30), config.serve(child))
                        .await
                        .expect("initialize timed out")
                        .expect("initialize failed")
                });
                (client, None)
            }
            Transport::Http => {
                let (server, url) = spawn_http_server(socket);
                let client = rt.block_on(async {
                    let transport = StreamableHttpClientTransport::from_config(
                        StreamableHttpClientTransportConfig::with_uri(url),
                    );
                    tokio::time::timeout(Duration::from_secs(30), config.serve(transport))
                        .await
                        .expect("initialize timed out")
                        .expect("initialize failed")
                });
                (client, Some(server))
            }
        };
        Self {
            rt,
            client: Some(client),
            server,
        }
    }

    /// Calls a tool, asserting protocol- and tool-level success.
    fn call(&self, name: &str, args: Value) -> CallToolResult {
        let params = CallToolRequestParams::new(name.to_string())
            .with_arguments(args.as_object().expect("object args").clone());
        let result = self
            .rt
            .block_on(async {
                tokio::time::timeout(
                    Duration::from_secs(30),
                    self.client.as_ref().unwrap().call_tool(params),
                )
                .await
                .expect("tools/call timed out")
            })
            .expect("protocol error");
        assert_ne!(
            result.is_error,
            Some(true),
            "{name} failed: {}",
            text(&result)
        );
        result
    }

    /// Calls a tool and returns its structured payload.
    fn call_json(&self, name: &str, args: Value) -> Value {
        self.call(name, args)
            .structured_content
            .unwrap_or_else(|| panic!("{name}: no structuredContent"))
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            let _ = self.rt.block_on(client.cancel());
        }
        if let Some(mut server) = self.server.take() {
            let _ = server.kill();
            let _ = server.wait();
        }
    }
}

/// Starts `scry mcp --http 127.0.0.1:0` and reads its URL from stderr.
fn spawn_http_server(socket: &Path) -> (Child, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_scry"))
        .arg("--socket")
        .arg(socket)
        .args(["mcp", "--http", "127.0.0.1:0"])
        .env_remove("SCRY_MCP_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn scry mcp --http");
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            eprintln!("[scry mcp] {line}");
            let _ = tx.send(line);
        }
    });
    let deadline = Instant::now() + START_BOUND;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(line) => {
                if let Some(at) = line.find("http://") {
                    return (child, line[at..].trim().to_string());
                }
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("scry mcp --http did not announce its endpoint");
            }
        }
    }
}

fn text(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.clone()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn settle(mcp: &Mcp) {
    mcp.call(
        "wait_for_idle",
        json!({"workspace": WORKSPACE, "quiet_ms": POLL_QUIET_MS, "timeout_ms": WAIT_TIMEOUT_MS}),
    );
}

/// Polls `get_tree` (paced by `wait_for_idle`) until the window has
/// fused with its AT-SPI2 peer.
fn await_fused_tree(mcp: &Mcp, window_id: u64) -> Value {
    for _ in 0..POLL_ROUNDS {
        settle(mcp);
        let tree = mcp.call_json("get_tree", json!({"workspace": WORKSPACE}));
        let fused = tree["windows"]
            .as_array()
            .and_then(|ws| {
                ws.iter()
                    .find(|w| w["window_id"].as_u64() == Some(window_id))
            })
            .is_some_and(|w| w["a11y_status"] == "ok");
        if fused {
            return tree;
        }
    }
    panic!("window {window_id} never fused with an AT-SPI2 tree");
}

/// Polls `status` until process `pid` leaves `running`.
fn await_process_exit(mcp: &Mcp, pid: u64) -> Value {
    for _ in 0..POLL_ROUNDS {
        settle(mcp);
        let status = mcp.call_json("status", json!({"workspace": WORKSPACE}));
        let proc = status["workspaces"]
            .as_array()
            .and_then(|ws| ws.iter().find(|w| w["id"] == WORKSPACE))
            .and_then(|ws| ws["processes"].as_array())
            .and_then(|ps| ps.iter().find(|p| p["pid"].as_u64() == Some(pid)))
            .cloned()
            .unwrap_or_else(|| panic!("pid {pid} missing from status: {status}"));
        if proc["state"] != "running" {
            return proc;
        }
    }
    panic!("pid {pid} still running");
}

/// The shared flow: everything goes through MCP tool calls.
fn zenity_flow(transport: Transport) {
    if let Some(reason) = skip_reason() {
        eprintln!("skipping: {reason}");
        return;
    }
    let daemon = spawn_daemon();
    let mcp = Mcp::connect(transport, &daemon.socket_path);

    mcp.call("workspace_create", json!({"workspace": WORKSPACE}));
    let spawned = mcp.call_json(
        "spawn_app",
        json!({
            "workspace": WORKSPACE,
            "program": "zenity",
            "args": [
                "--question",
                "--text", "scry mcp e2e",
                "--ok-label", "SCRYOK",
                "--cancel-label", "SCRYCANCEL",
                "--width", "420",
                "--height", "200",
            ],
            "env": {"GSK_RENDERER": "cairo", "GTK_A11Y": "atspi"},
        }),
    );
    let pid = spawned["pid"].as_u64().expect("spawn_app pid");

    let waited = mcp.call_json(
        "wait_for_window",
        json!({"workspace": WORKSPACE, "pid": pid, "timeout_ms": WAIT_TIMEOUT_MS}),
    );
    let window_id = waited["window"]["id"].as_u64().expect("window id");

    // Real AT-SPI2 tree, fused with compositor geometry.
    let tree = await_fused_tree(&mcp, window_id);
    let window = tree["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["window_id"].as_u64() == Some(window_id))
        .unwrap();
    assert_eq!(window["a11y"]["pid"].as_u64(), Some(pid), "{window}");
    let bounds = &window["root"]["bounds"];
    assert!(
        bounds["width"].as_i64().unwrap_or(0) > 0 && bounds["height"].as_i64().unwrap_or(0) > 0,
        "fused root lacks bounds: {}",
        window["root"]
    );

    // The button, by name and role.
    let found = mcp.call_json(
        "tree_find",
        json!({"workspace": WORKSPACE, "name": "SCRYOK", "role": "button"}),
    );
    assert_eq!(found["match_count"], 1, "tree_find: {found}");
    let button = &found["matches"][0];
    assert!(
        button["bounds"]["width"].as_i64().unwrap_or(0) > 0,
        "{button}"
    );
    let button_ref = button["ref"].as_str().unwrap().to_string();

    // Capture the window as image content (before the click closes it).
    let capture = mcp.call(
        "capture_window",
        json!({"workspace": WORKSPACE, "window": window_id}),
    );
    let images: Vec<_> = capture
        .content
        .iter()
        .filter_map(|c| c.as_image())
        .collect();
    assert_eq!(images.len(), 1, "{capture:?}");
    assert_eq!(images[0].mime_type, "image/png");
    let png = image::load_from_memory(&BASE64.decode(&images[0].data).unwrap())
        .expect("capture is a PNG")
        .to_rgba8();
    let first = png.pixels().next().unwrap();
    assert!(
        png.pixels().any(|p| p != first),
        "capture is a single flat color — nothing rendered"
    );

    // Click through MCP; zenity confirms by exiting 0.
    mcp.call(
        "click_node",
        json!({"workspace": WORKSPACE, "ref": button_ref}),
    );
    let proc = await_process_exit(&mcp, pid);
    assert_eq!(proc["exit_code"], 0, "zenity should exit 0 on OK: {proc}");

    mcp.call("workspace_close", json!({"workspace": WORKSPACE}));
}

#[test]
#[ignore = "opt-in real-app e2e: needs zenity (GTK4) and at-spi2-registryd"]
fn zenity_gtk4_flow_over_mcp_stdio() {
    zenity_flow(Transport::Stdio);
}

#[test]
#[ignore = "opt-in real-app e2e: needs zenity (GTK4) and at-spi2-registryd"]
fn zenity_gtk4_flow_over_mcp_http() {
    zenity_flow(Transport::Http);
}
