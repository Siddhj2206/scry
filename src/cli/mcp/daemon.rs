//! The proxy's async daemon link: one fresh control-socket connection per
//! call, auto-starting the daemon under the CLI's rules.
//!
//! Each call owns its `UnixStream`; dropping the call's future closes the
//! connection, which trips the daemon's per-connection cancellation.

use std::sync::Arc;

use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::Mutex,
};

use crate::cli::{
    DaemonTarget,
    client::{self, Failure},
};

/// How to reach the daemon. Cheap to clone; holds no workspace state.
#[derive(Clone)]
pub struct DaemonLink {
    target: Arc<DaemonTarget>,
    /// Serializes auto-start so concurrent calls never race two daemons.
    autostart: Arc<Mutex<()>>,
}

impl DaemonLink {
    pub fn new(target: DaemonTarget) -> Self {
        Self {
            target: Arc::new(target),
            autostart: Arc::new(Mutex::new(())),
        }
    }

    /// Sends one JSON-RPC request on a fresh connection and returns the
    /// result envelope.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, Failure> {
        let mut stream = self.connect().await?;
        stream
            .write_all(&client::request_frame(1, method, params))
            .await
            .map_err(Failure::Transport)?;
        let mut line = String::new();
        BufReader::new(&mut stream)
            .read_line(&mut line)
            .await
            .map_err(Failure::Transport)?;
        client::parse_response(&line)
    }

    /// Connects, auto-starting the daemon first when allowed.
    async fn connect(&self) -> Result<UnixStream, Failure> {
        let socket = &self.target.socket;
        let unreachable = |err: std::io::Error| {
            Failure::Transport(std::io::Error::new(
                err.kind(),
                format!("cannot connect to daemon at {}: {err}", socket.display()),
            ))
        };
        match UnixStream::connect(socket).await {
            Ok(stream) => return Ok(stream),
            Err(err) if !self.target.autostart => return Err(unreachable(err)),
            Err(_) => {}
        }
        let _guard = self.autostart.lock().await;
        if let Ok(stream) = UnixStream::connect(socket).await {
            return Ok(stream);
        }
        let target = self.target.clone();
        tokio::task::spawn_blocking(move || {
            client::autostart_daemon(&target.socket, &target.state_dir)
        })
        .await
        .map_err(|err| Failure::Transport(std::io::Error::other(err)))?
        .map_err(|msg| Failure::Transport(std::io::Error::other(msg)))?;
        UnixStream::connect(socket).await.map_err(unreachable)
    }
}
