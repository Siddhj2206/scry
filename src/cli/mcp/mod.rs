//! `scry mcp`: a thin, stateless MCP proxy over the daemon.
//!
//! The daemon owns the tool catalog (`tool_catalog`) and decides which
//! surface a client sees; the proxy forwards the client's name, serves the
//! catalog as `instructions` + `tools/list`, and turns each `tools/call`
//! into one JSON-RPC request on a fresh daemon connection. It keeps no
//! workspace state: every workspace-scoped tool takes `workspace`.
//!
//! Over stdio, stdout carries only MCP frames; diagnostics go to stderr.
//! `--http` serves the same proxy over streamable HTTP (see `http`).

mod daemon;
mod http;
mod result;

use std::{net::SocketAddr, sync::Arc, time::Duration};

use clap::Args;
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, DiscoverResult,
        Implementation, InitializeRequestParams, InitializeResult, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, ToolsCapability,
    },
    service::RequestContext,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::cli::{DaemonTarget, client::Failure};
use daemon::DaemonLink;

/// `scry mcp` options.
#[derive(Args, Debug, Clone, Default)]
pub struct McpArgs {
    /// The tool surface to serve: `typed` (one tool per verb), `compact`
    /// (`status`, `workspaces`, `execute`) or `all`. Default: chosen by the
    /// daemon from the client's name (typed for every client today).
    #[arg(long, env = "SCRY_MCP_TOOLS", value_enum, value_name = "SURFACE")]
    pub tools: Option<ToolSurface>,

    /// Serve MCP streamable HTTP on ADDR (`PORT` alone means
    /// 127.0.0.1:PORT) at `/mcp`, instead of stdio.
    #[arg(long, value_name = "ADDR", value_parser = parse_http_addr)]
    http: Option<SocketAddr>,

    /// Bearer token HTTP clients must send; required when --http is not
    /// loopback.
    #[arg(
        long,
        env = "SCRY_MCP_TOKEN",
        value_name = "TOKEN",
        hide_env_values = true
    )]
    token: Option<String>,
}

/// `--tools` values: the daemon's surface names.
#[derive(clap::ValueEnum, Debug, Clone, Copy)]
pub enum ToolSurface {
    Typed,
    Compact,
    All,
}

impl ToolSurface {
    /// The wire name `tool_catalog` takes.
    pub fn name(self) -> &'static str {
        match self {
            Self::Typed => "typed",
            Self::Compact => "compact",
            Self::All => "all",
        }
    }
}

/// `HOST:PORT`, or a bare port on loopback.
fn parse_http_addr(value: &str) -> Result<SocketAddr, String> {
    if let Ok(port) = value.parse::<u16>() {
        return Ok(SocketAddr::from(([127, 0, 0, 1], port)));
    }
    value
        .parse()
        .map_err(|_| format!("expected HOST:PORT or PORT, got {value:?}"))
}

/// The tool catalog the daemon served for this connection's client.
#[derive(Deserialize)]
struct Catalog {
    instructions: Option<String>,
    tools: Vec<Tool>,
}

/// The MCP server handler: one per MCP connection.
#[derive(Clone)]
struct Proxy {
    daemon: DaemonLink,
    /// The `--tools` override forwarded to `tool_catalog`.
    surface: Option<ToolSurface>,
    /// Fetched once per connection: the tool list is static
    /// (`listChanged: false`). Failures are not cached.
    catalog: Arc<OnceCell<Catalog>>,
}

impl Proxy {
    fn new(daemon: DaemonLink, surface: Option<ToolSurface>) -> Self {
        Self {
            daemon,
            surface,
            catalog: Arc::new(OnceCell::new()),
        }
    }

    /// The catalog for `client`, fetched from the daemon on first use.
    async fn catalog(&self, client: Option<&str>) -> Result<&Catalog, Failure> {
        self.catalog
            .get_or_try_init(|| async {
                let reply = self
                    .daemon
                    .call(
                        "tool_catalog",
                        json!({
                            "client": client,
                            "surface": self.surface.map(ToolSurface::name),
                        }),
                    )
                    .await?;
                serde_json::from_value(reply)
                    .map_err(|err| Failure::Protocol(format!("malformed tool catalog: {err}")))
            })
            .await
    }

    /// The server instructions, or `None` (logged) when the daemon is
    /// unreachable: connecting must still succeed so tool calls can report
    /// what is wrong.
    async fn instructions(&self, client: Option<&str>) -> Option<String> {
        match self.catalog(client).await {
            Ok(catalog) => catalog.instructions.clone(),
            Err(err) => {
                eprintln!("scry mcp: cannot load the tool catalog: {}", describe(&err));
                None
            }
        }
    }
}

fn describe(failure: &Failure) -> String {
    match failure {
        Failure::Rpc(err) => format!("{} (code {})", err.message, err.code),
        Failure::Transport(err) => err.to_string(),
        Failure::Protocol(msg) => msg.clone(),
    }
}

fn client_name(ctx: &RequestContext<RoleServer>) -> Option<String> {
    ctx.client_info().map(|info| info.name)
}

impl ServerHandler for Proxy {
    fn get_info(&self) -> ServerConfig {
        let mut tools = ToolsCapability::default();
        tools.list_changed = Some(false);
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools_with(tools)
                .build(),
        )
        .with_server_info(Implementation::new("scry", env!("CARGO_PKG_VERSION")))
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, McpError> {
        // Keeps `client_info()` working on later requests.
        context.peer.set_peer_info(request.clone());
        let mut result = self.negotiate_initialize(&request)?;
        result.instructions = self.instructions(Some(&request.client_info.name)).await;
        Ok(result)
    }

    async fn discover(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, McpError> {
        let mut info = self.get_info();
        info.instructions = self.instructions(client_name(&context).as_deref()).await;
        Ok(DiscoverResult::from_server_info(
            self.supported_protocol_versions().into_owned(),
            info,
        ))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let catalog = self
            .catalog(client_name(&context).as_deref())
            .await
            .map_err(|err| McpError::internal_error(describe(&err), None))?;
        Ok(ListToolsResult::with_all_items(catalog.tools.clone()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        // An unreachable daemon is a tool result, not a protocol error: the
        // call below reports it.
        if let Ok(catalog) = self.catalog(client_name(&context).as_deref()).await
            && !catalog.tools.iter().any(|tool| tool.name == request.name)
        {
            return Err(McpError::invalid_params(
                format!("Unknown tool: {}", request.name),
                None,
            ));
        }
        let params = Value::Object(request.arguments.unwrap_or_default());
        // Cancellation (`notifications/cancelled`, or rmcp's stdin-EOF drain
        // running out) drops the daemon call, closing its connection; the
        // daemon then cancels the work. rmcp drops the reply to a cancelled
        // id; returning a tool result (not an error) keeps its log quiet.
        // Over HTTP, a dropped request cancels too.
        let disconnect = context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|parts| parts.extensions.get::<http::Disconnect>())
            .map(|disconnect| disconnect.0.clone())
            .unwrap_or_default();
        tokio::select! {
            outcome = self.daemon.call(&request.name, params) => {
                Ok(result::shape(&request.name, outcome).into())
            }
            () = context.ct.cancelled() => {
                Ok(CallToolResult::error(vec![ContentBlock::text("cancelled")]).into())
            }
            () = disconnect.cancelled() => {
                Ok(CallToolResult::error(vec![ContentBlock::text("cancelled")]).into())
            }
        }
    }
}

/// Runs `scry mcp` over stdio until the client closes stdin, or over HTTP
/// (`--http`) until interrupted.
pub fn run(target: DaemonTarget, args: &McpArgs) -> i32 {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("scry=info,rmcp=warn")),
        )
        .init();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("scry mcp: failed to start the async runtime: {err}");
            return super::EXIT_ERROR;
        }
    };
    let code = runtime.block_on(async {
        if let Some(addr) = args.http {
            let daemon = DaemonLink::new(target);
            return serve_http(daemon, args.tools, addr, args.token.clone()).await;
        }
        let proxy = Proxy::new(DaemonLink::new(target), args.tools);
        match proxy.serve(rmcp::transport::stdio_pipes()).await {
            Ok(running) => {
                if let Err(err) = running.waiting().await {
                    eprintln!("scry mcp: {err}");
                }
                super::EXIT_OK
            }
            // stdin closed before the client initialized.
            Err(err) => {
                eprintln!("scry mcp: {err}");
                super::EXIT_OK
            }
        }
    });
    // Do not wait on stray blocking tasks (an auto-start in progress).
    runtime.shutdown_timeout(Duration::from_millis(100));
    code
}

/// Serves HTTP until SIGINT/SIGTERM.
async fn serve_http(
    daemon: DaemonLink,
    tools: Option<ToolSurface>,
    addr: SocketAddr,
    token: Option<String>,
) -> i32 {
    let token = token.filter(|token| !token.is_empty());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        let mut term =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        let term = async {
            match term.as_mut() {
                Some(term) => {
                    term.recv().await;
                }
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            () = term => {}
        }
        stop.cancel();
    });
    match http::serve(daemon, tools, addr, token, shutdown).await {
        Ok(()) => super::EXIT_OK,
        Err(err) => {
            eprintln!("scry mcp: {err}");
            match err {
                http::StartError::TokenRequired(_) => super::EXIT_USAGE,
                http::StartError::Bind(..) => super::EXIT_ERROR,
            }
        }
    }
}
