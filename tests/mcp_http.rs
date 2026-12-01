//! Integration tests for `scry mcp --http` (issue #35).
//!
//! The seam under test is the real binary serving MCP streamable HTTP on a
//! free loopback port, against an isolated `TestDaemon`. The acceptance flow
//! drives it with an rmcp HTTP client; the security and disconnect tests use
//! raw HTTP requests so they can see status codes and drop a request
//! mid-flight. Daemon-side effects are observed through the daemon's own
//! `workspace_list` `active_waits` counter.

mod common;

use std::path::Path;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use common::{
    a11y,
    daemon::{RpcClient, spawn_daemon, until_active_waits},
    mcp::{
        HttpServer, Launch, Mcp, Transport, find_role, launch, serve, serve_with, structured, text,
    },
};
use serde_json::{Value, json};

/// `BTN_LEFT` on the evdev wire.
const BTN_LEFT: u32 = 0x110;
/// The fill color `TestClient::map_toplevel` paints (0xAARRGGBB).
const TOPLEVEL_RGBA: [u8; 4] = [0x33, 0x66, 0x99, 0xff];

// -- acceptance flow ---------------------------------------------------------------

/// The roadmap's acceptance flow over HTTP: create a workspace, map a
/// window, `wait_for_window`, `get_tree`, `click_node` (a real pointer
/// click), `capture_window` (a real image).
#[test]
fn acceptance_flow_over_http() {
    let daemon = spawn_daemon();
    let server = serve(&daemon.socket_path);
    assert!(
        server.url.starts_with("http://127.0.0.1:"),
        "{}",
        server.url
    );
    let mcp = Mcp::connect(Transport::Http {
        url: &server.url,
        token: None,
    });

    let created = mcp.call("workspace_create", json!({"workspace": "http"}));
    let ws = &structured(&created)["workspace"];
    let mut wl = common::TestClient::connect(Path::new(ws["socket_path"].as_str().unwrap()));
    let _toplevel = wl.map_toplevel(400, 300, "org.scry.Http", "Http");
    let a11y_addr = ws["bus"]["at_spi"]["address"].as_str().unwrap().to_string();
    let waited = mcp.call(
        "wait_for_window",
        json!({"workspace": "http", "title": "Http", "timeout_ms": 10_000}),
    );
    assert_eq!(structured(&waited)["window"]["app_id"], "org.scry.Http");

    let app = a11y::FakeNode::new("fake-app", "application").child(
        a11y::FakeNode::new("Http", "frame")
            .bounds([0, 0, 400, 300])
            .child(
                a11y::FakeNode::new("Submit", "button")
                    .bounds([10, 20, 80, 30])
                    .actions(&["click"]),
            ),
    );
    let _peer = a11y::serve(&a11y_addr, &app);

    let tree = mcp.call("get_tree", json!({"workspace": "http"}));
    let payload = structured(&tree);
    let button_ref = find_role(payload, "button")["ref"].as_str().unwrap();
    assert!(text(&tree).starts_with("snapshot "), "{}", text(&tree));

    let clicked = mcp.call(
        "click_node",
        json!({"workspace": "http", "ref": button_ref}),
    );
    assert!(text(&clicked).starts_with("clicked "), "{}", text(&clicked));
    wl.pump_until(|s| {
        s.pointer_buttons.contains(&(BTN_LEFT, 1)) && s.pointer_buttons.contains(&(BTN_LEFT, 0))
    });

    let window_id = payload["windows"][0]["window_id"].as_u64().unwrap();
    let capture = mcp.call(
        "capture_window",
        json!({"workspace": "http", "window": window_id}),
    );
    let images: Vec<_> = capture
        .content
        .iter()
        .filter_map(|c| c.as_image())
        .collect();
    assert_eq!(images.len(), 1, "{capture:?}");
    let bytes = BASE64.decode(&images[0].data).unwrap();
    let decoded = image::load_from_memory(&bytes).unwrap().to_rgba8();
    assert_eq!(decoded.dimensions(), (400, 300));
    assert!(decoded.pixels().all(|p| p.0 == TOPLEVEL_RGBA));
}

// -- raw HTTP ----------------------------------------------------------------------

/// The `initialize` request body a raw client sends.
fn initialize_body() -> Value {
    json!({
        "jsonrpc": "2.0", "id": 0, "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "raw-http-client", "version": "0"},
        },
    })
}

/// A raw MCP-over-HTTP client for status-code checks.
struct Raw {
    rt: tokio::runtime::Runtime,
    http: reqwest::Client,
    url: String,
}

impl Raw {
    fn new(url: &str) -> Self {
        Self {
            rt: tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap(),
            http: reqwest::Client::new(),
            url: url.to_string(),
        }
    }

    /// A POST with the MCP headers plus `extra`, not yet sent.
    fn post(&self, body: &Value, extra: &[(&str, &str)]) -> reqwest::RequestBuilder {
        let mut request = self
            .http
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .body(body.to_string());
        for (name, value) in extra {
            request = request.header(*name, *value);
        }
        request
    }

    /// The status of an `initialize` POST carrying `extra` headers.
    fn initialize_status(&self, extra: &[(&str, &str)]) -> u16 {
        let request = self.post(&initialize_body(), extra);
        self.rt
            .block_on(async { request.send().await })
            .expect("HTTP request failed")
            .status()
            .as_u16()
    }
}

/// The server's port, from its announced URL.
fn port(server: &HttpServer) -> &str {
    let authority = server
        .url
        .trim_start_matches("http://")
        .trim_end_matches("/mcp");
    authority.rsplit(':').next().unwrap()
}

// -- DNS rebinding -----------------------------------------------------------------

/// A browser request from a foreign `Origin` (or under a foreign `Host`)
/// is rejected; a loopback origin and an origin-less client are served.
#[test]
fn foreign_origin_and_host_are_rejected() {
    let daemon = spawn_daemon();
    let server = serve(&daemon.socket_path);
    let raw = Raw::new(&server.url);
    let port = port(&server);

    assert_eq!(
        raw.initialize_status(&[("Origin", "http://evil.example")]),
        403
    );
    assert_eq!(
        raw.initialize_status(&[("Origin", &format!("http://evil.example:{port}"))]),
        403
    );
    assert_eq!(
        raw.initialize_status(&[("Host", &format!("evil.example:{port}"))]),
        403
    );
    assert_eq!(
        raw.initialize_status(&[("Origin", &format!("http://localhost:{port}"))]),
        200
    );
    assert_eq!(raw.initialize_status(&[]), 200);
}

// -- bearer token ------------------------------------------------------------------

/// A non-loopback bind without a token refuses to start, naming the fix.
#[test]
fn non_loopback_bind_without_token_refuses_to_start() {
    let daemon = spawn_daemon();
    match launch(&daemon.socket_path, "0.0.0.0:0", &[], &[]) {
        Launch::Listening(server) => panic!("started on {}", server.url),
        Launch::Exited(status, stderr) => {
            assert!(!status.success(), "{status}");
            assert!(stderr.contains("non-loopback"), "{stderr}");
            assert!(stderr.contains("SCRY_MCP_TOKEN"), "{stderr}");
        }
    }
}

/// With a token (from `SCRY_MCP_TOKEN` or `--token`), a missing or wrong
/// bearer token is rejected and the right one works.
#[test]
fn bearer_token_is_required_when_configured() {
    let daemon = spawn_daemon();
    for (args, env) in [
        (vec![], vec![("SCRY_MCP_TOKEN", "s3cret-token")]),
        (vec!["--token", "s3cret-token"], vec![]),
    ] {
        let server = serve_with(&daemon.socket_path, "0.0.0.0:0", &args, &env);
        let url = format!("http://127.0.0.1:{}/mcp", port(&server));
        let raw = Raw::new(&url);
        assert_eq!(raw.initialize_status(&[]), 401);
        assert_eq!(
            raw.initialize_status(&[("Authorization", "Bearer wrong-token!")]),
            401
        );
        assert_eq!(
            raw.initialize_status(&[("Authorization", "s3cret-token")]),
            401
        );
        assert_eq!(
            raw.initialize_status(&[("Authorization", "Bearer s3cret-token")]),
            200
        );

        assert!(
            Mcp::try_connect(Transport::Http {
                url: &url,
                token: None
            })
            .is_err()
        );
        let mcp = Mcp::connect(Transport::Http {
            url: &url,
            token: Some("s3cret-token"),
        });
        let status = mcp.call("status", json!({}));
        assert!(structured(&status)["daemon"].is_object());
    }
}

/// A token on a loopback bind is enforced too.
#[test]
fn loopback_bind_with_token_enforces_it() {
    let daemon = spawn_daemon();
    let server = serve_with(&daemon.socket_path, "127.0.0.1:0", &["--token", "t0k"], &[]);
    let raw = Raw::new(&server.url);
    assert_eq!(raw.initialize_status(&[]), 401);
    assert_eq!(
        raw.initialize_status(&[("Authorization", "Bearer t0k")]),
        200
    );
    // The auth scheme is case-insensitive (RFC 7235); the token is not.
    assert_eq!(
        raw.initialize_status(&[("Authorization", "bearer t0k")]),
        200
    );
    assert_eq!(
        raw.initialize_status(&[("Authorization", "BEARER t0k")]),
        200
    );
    assert_eq!(
        raw.initialize_status(&[("Authorization", "Bearer T0K")]),
        401
    );
}

// -- dropped requests --------------------------------------------------------------

/// A raw MCP session: the `Mcp-Session-Id` to send with every request.
struct Session<'a> {
    raw: &'a Raw,
    id: String,
}

impl<'a> Session<'a> {
    fn open(raw: &'a Raw) -> Self {
        let request = raw.post(&initialize_body(), &[]);
        let id = raw.rt.block_on(async {
            let response = request.send().await.expect("initialize");
            assert_eq!(response.status(), 200);
            let id = response.headers()["mcp-session-id"]
                .to_str()
                .unwrap()
                .to_string();
            let body = response.text().await.unwrap();
            assert!(body.contains("\"result\""), "{body}");
            id
        });
        let session = Self { raw, id };
        let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        let request = session.post(&initialized);
        let status = raw
            .rt
            .block_on(async { request.send().await.unwrap().status() });
        assert_eq!(status, 202);
        session
    }

    fn post(&self, body: &Value) -> reqwest::RequestBuilder {
        self.raw.post(
            body,
            &[
                ("Mcp-Session-Id", &self.id),
                ("MCP-Protocol-Version", "2025-06-18"),
            ],
        )
    }

    fn tools_call(&self, id: u64, name: &str, arguments: Value) -> reqwest::RequestBuilder {
        self.post(&json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        }))
    }
}

/// Dropping the HTTP request that carries a `wait_for_window` stops the
/// wait daemon-side, and the session keeps answering.
#[test]
fn dropped_request_stops_the_wait_daemon_side() {
    let daemon = spawn_daemon();
    let mut rpc = RpcClient::connect(&daemon.socket_path);
    let server = serve(&daemon.socket_path);
    let raw = Raw::new(&server.url);
    let session = Session::open(&raw);

    let created = session.tools_call(1, "workspace_create", json!({"workspace": "drop"}));
    let body = raw
        .rt
        .block_on(async { created.send().await.unwrap().text().await.unwrap() });
    assert!(body.contains("\"result\""), "{body}");

    let wait = session.tools_call(
        2,
        "wait_for_window",
        json!({"workspace": "drop", "app_id": "never.appears", "timeout_ms": 600_000}),
    );
    let response = raw.rt.block_on(async { wait.send().await.unwrap() });
    assert_eq!(response.status(), 200);
    until_active_waits(&mut rpc, "drop", 1);
    drop(response);
    until_active_waits(&mut rpc, "drop", 0);

    let status = session.tools_call(3, "status", json!({}));
    let body = raw
        .rt
        .block_on(async { status.send().await.unwrap().text().await.unwrap() });
    assert!(body.contains("\"result\""), "{body}");
}
