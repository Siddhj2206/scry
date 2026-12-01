//! Shared helpers for driving `scry mcp` as an MCP client: a synchronous
//! rmcp client over stdio or streamable HTTP, a `scry mcp --http` server
//! process, and readers for tool results.
#![allow(dead_code)] // each test binary uses a different subset of helpers

use std::{
    ffi::OsString,
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc::{Receiver, channel},
    thread,
    time::{Duration, Instant},
};

use rmcp::{
    RoleClient, ServiceError, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, Implementation,
        Tool,
    },
    service::RunningService,
    transport::{
        ConfigureCommandExt, StreamableHttpClientTransport, TokioChildProcess,
        streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::Value;

/// How long `scry mcp --http` may take to start listening or to refuse.
pub const START_BOUND: Duration = Duration::from_secs(15);
/// Bound on `initialize` and on each `tools/call`.
const CALL_BOUND: Duration = Duration::from_secs(30);

/// How the MCP client reaches `scry mcp`.
pub enum Transport<'a> {
    /// Spawn `scry <args> mcp <mcp_args>` with extra environment and speak
    /// over its stdin/stdout.
    Stdio {
        args: &'a [OsString],
        mcp_args: &'a [&'a str],
        env: &'a [(&'a str, &'a Path)],
    },
    /// Connect to a `scry mcp --http` endpoint, with an optional bearer
    /// token.
    Http {
        url: &'a str,
        token: Option<&'a str>,
    },
}

/// A synchronous wrapper around an rmcp client talking to `scry mcp`.
pub struct Mcp {
    rt: tokio::runtime::Runtime,
    client: Option<RunningService<RoleClient, ClientConfig>>,
}

impl Mcp {
    /// Connects over `transport` and runs `initialize`.
    pub fn connect(transport: Transport<'_>) -> Self {
        Self::try_connect(transport).expect("initialize failed")
    }

    /// `scry --socket <socket> mcp` over stdio against a test daemon.
    pub fn stdio(socket: &Path) -> Self {
        Self::connect(Transport::Stdio {
            args: &["--socket".into(), socket.into()],
            mcp_args: &[],
            env: &[],
        })
    }

    /// Like [`Mcp::connect`], returning `initialize` failures.
    pub fn try_connect(transport: Transport<'_>) -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let config = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("scry-test-client", "0"),
        );
        let client = rt.block_on(async {
            let served = match transport {
                Transport::Stdio {
                    args,
                    mcp_args,
                    env,
                } => {
                    let child = TokioChildProcess::new(
                        tokio::process::Command::new(env!("CARGO_BIN_EXE_scry")).configure(|cmd| {
                            cmd.args(args).arg("mcp").args(mcp_args);
                            for (key, value) in env {
                                cmd.env(key, value);
                            }
                        }),
                    )
                    .expect("failed to spawn scry mcp");
                    tokio::time::timeout(CALL_BOUND, config.serve(child)).await
                }
                Transport::Http { url, token } => {
                    let mut http = StreamableHttpClientTransportConfig::with_uri(url.to_string());
                    if let Some(token) = token {
                        http = http.auth_header(token.to_string());
                    }
                    let transport = StreamableHttpClientTransport::from_config(http);
                    tokio::time::timeout(CALL_BOUND, config.serve(transport)).await
                }
            };
            served
                .expect("initialize timed out")
                .map_err(|err| err.to_string())
        })?;
        Ok(Self {
            rt,
            client: Some(client),
        })
    }

    pub fn client(&self) -> &RunningService<RoleClient, ClientConfig> {
        self.client.as_ref().unwrap()
    }

    /// The server's `instructions`.
    pub fn instructions(&self) -> Option<String> {
        self.client().peer_info().unwrap().instructions.clone()
    }

    /// Every tool `tools/list` returns.
    pub fn tools(&self) -> Vec<Tool> {
        self.rt
            .block_on(self.client().list_all_tools())
            .expect("tools/list failed")
    }

    /// Calls a tool, returning protocol errors.
    pub fn try_call(&self, name: &str, args: Value) -> Result<CallToolResult, ServiceError> {
        let params = CallToolRequestParams::new(name.to_string())
            .with_arguments(args.as_object().expect("object args").clone());
        self.rt.block_on(async {
            tokio::time::timeout(CALL_BOUND, self.client().call_tool(params))
                .await
                .expect("tools/call timed out")
        })
    }

    /// Calls a tool, asserting it succeeded at both protocol and tool level.
    pub fn call(&self, name: &str, args: Value) -> CallToolResult {
        let result = self.try_call(name, args).expect("protocol error");
        assert_ne!(
            result.is_error,
            Some(true),
            "{name} failed: {:?}",
            text(&result)
        );
        result
    }

    /// Calls a tool and returns its structured payload.
    pub fn call_json(&self, name: &str, args: Value) -> Value {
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
    }
}

/// The concatenated text content of a result.
pub fn text(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.clone()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A result's `structuredContent`.
pub fn structured(result: &CallToolResult) -> &Value {
    result
        .structured_content
        .as_ref()
        .expect("structuredContent present")
}

/// The first node with `role` in a `get_tree` payload.
pub fn find_role<'a>(tree: &'a Value, role: &str) -> &'a Value {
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

// -- `scry mcp --http` -------------------------------------------------------------

/// A running `scry mcp --http` process and the endpoint it announced.
/// Killed on drop.
pub struct HttpServer {
    child: Child,
    /// `http://<addr>/mcp`, as printed on stderr.
    pub url: String,
}

/// What became of a `scry mcp --http` launch.
pub enum Launch {
    Listening(HttpServer),
    Exited(ExitStatus, String),
}

/// Spawns `scry --socket <socket> mcp --http <addr> [args]` and waits for
/// it to announce its endpoint (or exit).
pub fn launch(socket: &Path, addr: &str, args: &[&str], env: &[(&str, &str)]) -> Launch {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_scry"));
    cmd.arg("--socket")
        .arg(socket)
        .args(["mcp", "--http", addr])
        .args(args)
        .env_remove("SCRY_MCP_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for (key, value) in env {
        cmd.env(key, value);
    }
    let mut child = cmd.spawn().expect("failed to spawn scry mcp --http");
    let lines = stderr_lines(&mut child);
    let deadline = Instant::now() + START_BOUND;
    let mut seen = String::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match lines.recv_timeout(left) {
            Ok(line) => {
                if let Some(at) = line.find("http://") {
                    let url = line[at..].trim().to_string();
                    return Launch::Listening(HttpServer { child, url });
                }
                seen.push_str(&line);
                seen.push('\n');
            }
            Err(_) => {
                let status = wait_timeout_or_kill(&mut child);
                return Launch::Exited(status, seen);
            }
        }
    }
}

/// A loopback `scry mcp --http` on a free port.
pub fn serve(socket: &Path) -> HttpServer {
    serve_with(socket, "127.0.0.1:0", &[], &[])
}

/// `scry mcp --http <addr> [args]`, which must start listening.
pub fn serve_with(socket: &Path, addr: &str, args: &[&str], env: &[(&str, &str)]) -> HttpServer {
    match launch(socket, addr, args, env) {
        Launch::Listening(server) => server,
        Launch::Exited(status, stderr) => panic!("scry mcp --http exited ({status}): {stderr}"),
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Forwards the child's stderr lines to a channel (and to our stderr).
fn stderr_lines(child: &mut Child) -> Receiver<String> {
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = channel();
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            eprintln!("[scry mcp] {line}");
            let _ = tx.send(line);
        }
    });
    rx
}

/// Waits up to [`START_BOUND`] for `child` to exit, then kills it.
fn wait_timeout_or_kill(child: &mut Child) -> ExitStatus {
    let deadline = Instant::now() + START_BOUND;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    child.wait().unwrap()
}
