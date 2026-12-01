//! Integration tests for `scry mcp` cancellation and stdio lifecycle
//! (issue #32).
//!
//! The seam under test is the real binary (`CARGO_BIN_EXE_scry mcp`)
//! driven by a raw newline-delimited JSON-RPC client over its
//! stdin/stdout, so the tests can see exactly which frames are (and are
//! not) written. Daemon-side effects are observed through the daemon's
//! own `workspace_list` `active_waits` counter on a separate control
//! connection.

mod common;

use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    sync::mpsc::{Receiver, RecvTimeoutError, channel},
    thread,
    time::{Duration, Instant},
};

use common::daemon::{RPC_TIMEOUT, RpcClient, spawn_daemon};
use serde_json::{Value, json};

/// How long `scry mcp` may take to exit after stdin closes. rmcp drains
/// in-flight calls for at most 5 s; allow slack on a loaded machine.
const EXIT_BOUND: Duration = Duration::from_secs(8);

/// A raw MCP client: writes JSON-RPC lines to the child's stdin and
/// collects every frame it writes to stdout.
struct RawMcp {
    child: Child,
    stdin: Option<ChildStdin>,
    frames: Receiver<Value>,
    /// Frames read while looking for a different id.
    seen: Vec<Value>,
}

impl RawMcp {
    /// Spawns `scry --socket <socket> mcp` and completes `initialize`.
    fn connect(socket: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_scry"))
            .arg("--socket")
            .arg(socket)
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("failed to spawn scry mcp");
        let stdout = child.stdout.take().unwrap();
        let (tx, frames) = channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let frame: Value = serde_json::from_str(&line)
                    .unwrap_or_else(|err| panic!("non-JSON stdout line {line:?}: {err}"));
                if tx.send(frame).is_err() {
                    break;
                }
            }
        });
        let mut mcp = Self {
            stdin: child.stdin.take(),
            child,
            frames,
            seen: Vec::new(),
        };
        mcp.send(json!({
            "jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "raw-test-client", "version": "0"},
            },
        }));
        let init = mcp.response(0);
        assert!(init.get("result").is_some(), "initialize failed: {init}");
        mcp.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        mcp
    }

    fn send(&mut self, frame: Value) {
        let stdin = self.stdin.as_mut().expect("stdin still open");
        writeln!(stdin, "{frame}").unwrap();
        stdin.flush().unwrap();
    }

    fn call_tool(&mut self, id: u64, name: &str, arguments: Value) {
        self.send(json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        }));
    }

    fn cancel(&mut self, id: u64) {
        self.send(json!({
            "jsonrpc": "2.0", "method": "notifications/cancelled",
            "params": {"requestId": id, "reason": "test"},
        }));
    }

    /// The response frame for `id`, waiting up to `RPC_TIMEOUT`.
    fn response(&mut self, id: u64) -> Value {
        if let Some(pos) = self.seen.iter().position(|f| f["id"] == id) {
            return self.seen.remove(pos);
        }
        let deadline = Instant::now() + RPC_TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let frame = self
                .frames
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("no response for id {id}"));
            if frame["id"] == id {
                return frame;
            }
            self.seen.push(frame);
        }
    }

    /// Every frame written so far or within `grace`.
    fn drain(&mut self, grace: Duration) -> Vec<Value> {
        let deadline = Instant::now() + grace;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.frames.recv_timeout(left) {
                Ok(frame) => self.seen.push(frame),
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
            }
        }
        std::mem::take(&mut self.seen)
    }

    /// Closes stdin and waits for the process to exit, returning its
    /// status and how long it took.
    fn close_stdin(&mut self) -> (ExitStatus, Duration) {
        drop(self.stdin.take());
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return (status, start.elapsed());
            }
            assert!(
                start.elapsed() < EXIT_BOUND * 2,
                "scry mcp did not exit after stdin closed"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for RawMcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The workspace's in-flight wait count as the daemon reports it.
fn active_waits(rpc: &mut RpcClient, workspace: &str) -> u64 {
    rpc.call("workspace_list", json!({}))["workspaces"]
        .as_array()
        .expect("workspaces list")
        .iter()
        .find(|w| w["id"] == workspace)
        .map(|w| w["active_waits"].as_u64().unwrap_or(0))
        .unwrap_or(0)
}

/// Bounded poll of the daemon's `active_waits` (real server-side work).
fn until_active_waits(rpc: &mut RpcClient, workspace: &str, expected: u64) {
    let deadline = Instant::now() + RPC_TIMEOUT;
    while active_waits(rpc, workspace) != expected {
        assert!(
            Instant::now() < deadline,
            "active_waits for {workspace:?} never reached {expected}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

/// A `wait_for_window` that can never complete on its own.
fn endless_wait(workspace: &str) -> Value {
    json!({"workspace": workspace, "app_id": "never.appears", "timeout_ms": 600_000})
}

// -- notifications/cancelled -----------------------------------------------------

/// Cancelling an in-flight `wait_for_window` stops the daemon-side wait and
/// sends no response for the cancelled id; the session keeps working.
#[test]
fn cancelled_wait_stops_daemon_side_and_gets_no_response() {
    let daemon = spawn_daemon();
    let mut rpc = RpcClient::connect(&daemon.socket_path);
    let mut mcp = RawMcp::connect(&daemon.socket_path);

    mcp.call_tool(1, "workspace_create", json!({"workspace": "cx"}));
    assert!(mcp.response(1).get("result").is_some());

    mcp.call_tool(2, "wait_for_window", endless_wait("cx"));
    until_active_waits(&mut rpc, "cx", 1);
    mcp.cancel(2);
    until_active_waits(&mut rpc, "cx", 0);

    // The session still answers, and nothing was ever written for id 2.
    mcp.call_tool(3, "status", json!({}));
    assert!(mcp.response(3).get("result").is_some());
    let stray: Vec<Value> = mcp
        .drain(Duration::from_millis(500))
        .into_iter()
        .filter(|f| f["id"] == 2)
        .collect();
    assert!(
        stray.is_empty(),
        "response sent for cancelled id: {stray:?}"
    );
}

// -- stdin EOF ---------------------------------------------------------------------

/// Closing stdin while a quick call is in flight still delivers its
/// answer, and the process exits 0 within the bound.
#[test]
fn stdin_eof_delivers_in_flight_answer_then_exits_zero() {
    let daemon = spawn_daemon();
    let mut mcp = RawMcp::connect(&daemon.socket_path);
    mcp.call_tool(1, "workspace_create", json!({"workspace": "eof"}));
    assert!(mcp.response(1).get("result").is_some());

    // Resolves after a short real wait, so it is in flight when stdin closes.
    mcp.call_tool(
        2,
        "wait_for_window",
        json!({"workspace": "eof", "app_id": "never.appears", "timeout_ms": 1_000}),
    );
    let (status, took) = mcp.close_stdin();
    assert_eq!(status.code(), Some(0), "{status}");
    assert!(took < EXIT_BOUND, "took {took:?}");

    let answer = mcp.response(2);
    let result = &answer["result"];
    assert_eq!(result["isError"], true, "{answer}");
    assert_eq!(result["structuredContent"]["name"], "TIMEOUT", "{answer}");
}

/// Closing stdin during a never-ending wait exits within the bound, and
/// the daemon stops waiting.
#[test]
fn stdin_eof_during_endless_wait_exits_within_bound() {
    let daemon = spawn_daemon();
    let mut rpc = RpcClient::connect(&daemon.socket_path);
    let mut mcp = RawMcp::connect(&daemon.socket_path);
    mcp.call_tool(1, "workspace_create", json!({"workspace": "eof"}));
    assert!(mcp.response(1).get("result").is_some());

    mcp.call_tool(2, "wait_for_window", endless_wait("eof"));
    until_active_waits(&mut rpc, "eof", 1);
    let (status, took) = mcp.close_stdin();
    assert_eq!(status.code(), Some(0), "{status}");
    assert!(took < EXIT_BOUND, "took {took:?}");
    until_active_waits(&mut rpc, "eof", 0);
}

// -- process death -----------------------------------------------------------------

/// A killed `scry mcp` cancels its in-flight daemon calls.
#[test]
fn killed_mcp_cancels_in_flight_waits() {
    let daemon = spawn_daemon();
    let mut rpc = RpcClient::connect(&daemon.socket_path);
    let mut mcp = RawMcp::connect(&daemon.socket_path);
    mcp.call_tool(1, "workspace_create", json!({"workspace": "kill"}));
    assert!(mcp.response(1).get("result").is_some());

    mcp.call_tool(2, "wait_for_window", endless_wait("kill"));
    until_active_waits(&mut rpc, "kill", 1);
    mcp.child.kill().unwrap();
    mcp.child.wait().unwrap();
    until_active_waits(&mut rpc, "kill", 0);
}

// -- concurrent clients ------------------------------------------------------------

/// Two `scry mcp` clients in separate workspaces don't interfere: one
/// blocked (then cancelled) wait leaves the other's calls answering, and
/// each sees only its own windows.
#[test]
fn two_mcp_clients_in_separate_workspaces_do_not_interfere() {
    let daemon = spawn_daemon();
    let mut rpc = RpcClient::connect(&daemon.socket_path);
    let mut a = RawMcp::connect(&daemon.socket_path);
    let mut b = RawMcp::connect(&daemon.socket_path);
    a.call_tool(1, "workspace_create", json!({"workspace": "ws-a"}));
    b.call_tool(1, "workspace_create", json!({"workspace": "ws-b"}));
    assert!(a.response(1).get("result").is_some());
    let created = b.response(1);
    let b_socket = created["result"]["structuredContent"]["workspace"]["socket_path"]
        .as_str()
        .expect("socket_path")
        .to_owned();

    // A blocks in ws-a; B works normally in ws-b meanwhile.
    a.call_tool(2, "wait_for_window", endless_wait("ws-a"));
    until_active_waits(&mut rpc, "ws-a", 1);
    let mut wl = common::TestClient::connect(Path::new(&b_socket));
    let _top = wl.map_toplevel(64, 64, "b.app", "B");
    b.call_tool(
        2,
        "wait_for_window",
        json!({"workspace": "ws-b", "app_id": "b.app", "timeout_ms": 10_000}),
    );
    let waited = b.response(2);
    assert_eq!(
        waited["result"]["structuredContent"]["window"]["app_id"], "b.app",
        "{waited}"
    );

    // Cancelling A's wait touches only ws-a.
    a.cancel(2);
    until_active_waits(&mut rpc, "ws-a", 0);
    b.call_tool(3, "list_windows", json!({"workspace": "ws-b"}));
    let listed = b.response(3);
    assert!(listed.to_string().contains("b.app"), "{listed}");
    a.call_tool(3, "list_windows", json!({"workspace": "ws-a"}));
    let listed = a.response(3);
    assert!(
        !listed.to_string().contains("b.app"),
        "ws-a sees ws-b's window: {listed}"
    );
}
