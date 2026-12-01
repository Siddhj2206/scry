//! `scry mcp --http`: the same proxy over MCP streamable HTTP.
//!
//! One endpoint (`/mcp`). Each MCP session gets its own `Proxy`, which
//! remembers only the client's catalog (chosen by client name); every tool
//! call still opens its own daemon connection.
//!
//! Security:
//! - rmcp rejects a `Host` that isn't loopback or the specific bind
//!   address (DNS rebinding), and any `Origin` that isn't a loopback
//!   origin. A wildcard bind (`0.0.0.0`, `[::]`) disables the `Host` check,
//!   since clients reach it under names we can't know; the token is the
//!   guard there.
//! - With a token, every request needs `Authorization: Bearer <token>`
//!   (scheme case-insensitive). A non-loopback bind without a token is
//!   refused before binding.
//!
//! A dropped HTTP request cancels its tool call: [`guard`] hands each
//! request a [`Disconnect`] token that is cancelled when hyper drops the
//! response body, and `call_tool` races the daemon call against it.

use std::{
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use tokio_util::sync::{CancellationToken, DropGuard};

use scry::daemon::catalog::Surface;

use super::{Proxy, daemon::DaemonLink};

/// The MCP endpoint's path.
const ENDPOINT: &str = "/mcp";

/// Browser origins allowed to talk to the server (any port).
const LOOPBACK_ORIGINS: [&str; 3] = ["http://localhost:*", "http://127.0.0.1:*", "http://[::1]:*"];

/// Cancelled when the HTTP request that carried a tool call goes away.
#[derive(Clone)]
pub(super) struct Disconnect(pub CancellationToken);

/// Why the server could not start.
#[derive(Debug)]
pub(super) enum StartError {
    /// A non-loopback address without a token.
    TokenRequired(SocketAddr),
    Bind(SocketAddr, std::io::Error),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TokenRequired(addr) => write!(
                f,
                "refusing to serve on non-loopback address {addr} without a token; \
                 pass --token or set SCRY_MCP_TOKEN"
            ),
            Self::Bind(addr, err) => write!(f, "cannot listen on {addr}: {err}"),
        }
    }
}

/// Serves MCP over HTTP on `addr` until `shutdown` is cancelled.
pub(super) async fn serve(
    daemon: DaemonLink,
    tools: Option<Surface>,
    addr: SocketAddr,
    token: Option<String>,
    shutdown: CancellationToken,
) -> Result<(), StartError> {
    let loopback = addr.ip().is_loopback();
    if !loopback && token.is_none() {
        return Err(StartError::TokenRequired(addr));
    }
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|err| StartError::Bind(addr, err))?;
    let local = listener
        .local_addr()
        .map_err(|err| StartError::Bind(addr, err))?;

    let config = StreamableHttpServerConfig::default()
        .with_allowed_hosts(allowed_hosts(addr.ip()))
        .with_allowed_origins(LOOPBACK_ORIGINS)
        .with_cancellation_token(shutdown.child_token());
    let config = if !loopback && addr.ip().is_unspecified() {
        // Clients reach a wildcard bind under names we can't know; the
        // bearer token (mandatory here) is the guard.
        config.disable_allowed_hosts()
    } else {
        config
    };
    let service = StreamableHttpService::new(
        move || Ok(Proxy::new(daemon.clone(), tools)),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    let router = Router::new()
        .route_service(ENDPOINT, service)
        .layer(middleware::from_fn_with_state(Arc::new(token), guard));

    eprintln!("scry mcp: listening on http://{local}{ENDPOINT}");
    axum::serve(listener, router)
        .with_graceful_shutdown(async move { shutdown.cancelled().await })
        .await
        .map_err(|err| StartError::Bind(addr, err))
}

/// Hosts accepted in `Host`: loopback names, plus a specific bind address.
fn allowed_hosts(bind: IpAddr) -> Vec<String> {
    let mut hosts = vec!["localhost".into(), "127.0.0.1".into(), "::1".into()];
    if !bind.is_loopback() && !bind.is_unspecified() {
        hosts.push(bind.to_string());
    }
    hosts
}

/// Checks the bearer token, then ties the request to a [`Disconnect`]
/// token that fires when the response body is dropped.
async fn guard(
    State(token): State<Arc<Option<String>>>,
    mut request: Request,
    next: Next,
) -> Response {
    if let Some(expected) = token.as_deref()
        && !bearer_matches(request.headers().get(header::AUTHORIZATION), expected)
    {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "Unauthorized: missing or wrong bearer token",
        )
            .into_response();
    }
    let disconnect = CancellationToken::new();
    request
        .extensions_mut()
        .insert(Disconnect(disconnect.clone()));
    // Also fires if hyper drops this future before the response exists.
    let guard = disconnect.drop_guard();
    let response = next.run(request).await;
    response.map(|body| {
        Body::new(Guarded {
            inner: body,
            _guard: guard,
        })
    })
}

/// Whether `Authorization` is `Bearer <expected>`, the scheme matched
/// case-insensitively (RFC 7235). The token bytes are compared without
/// early exit; a length mismatch returns at once, so only the token's
/// length can leak through timing.
fn bearer_matches(value: Option<&HeaderValue>, expected: &str) -> bool {
    let Some(given) = value
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, token)| token)
    else {
        return false;
    };
    let (given, expected) = (given.trim().as_bytes(), expected.as_bytes());
    given.len() == expected.len()
        && given
            .iter()
            .zip(expected)
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

/// A response body that cancels its request's [`Disconnect`] when dropped:
/// on completion, or when the client goes away mid-stream.
struct Guarded {
    inner: Body,
    _guard: DropGuard,
}

impl http_body::Body for Guarded {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}
