//! Turning a daemon reply into an MCP tool result.
//!
//! For now: the payload as compact single-line JSON text plus
//! `structuredContent`; daemon errors become `isError` results named by
//! their code.

use rmcp::model::{CallToolResult, ContentBlock};
use scry::daemon::protocol::code;
use serde_json::{Value, json};

use crate::cli::client::Failure;

/// Shapes one tool call's outcome.
pub fn shape(outcome: Result<Value, Failure>) -> CallToolResult {
    match outcome {
        Ok(payload) => {
            let mut result = CallToolResult::success(vec![ContentBlock::text(payload.to_string())]);
            result.structured_content = Some(payload);
            result
        }
        Err(failure) => error(failure),
    }
}

/// An `isError` result whose text starts with the error's code name.
fn error(failure: Failure) -> CallToolResult {
    let (name, message, detail) = match failure {
        Failure::Rpc(err) => {
            let name = code::name(err.code).unwrap_or("ERROR");
            let detail = json!({
                "code": err.code,
                "name": name,
                "message": err.message,
                "data": err.data,
            });
            (name, err.message, detail)
        }
        Failure::Transport(err) => {
            let message = err.to_string();
            let detail = json!({"name": "DAEMON_UNREACHABLE", "message": message});
            ("DAEMON_UNREACHABLE", message, detail)
        }
        Failure::Protocol(message) => {
            let detail = json!({"name": "DAEMON_PROTOCOL", "message": message});
            ("DAEMON_PROTOCOL", message, detail)
        }
    };
    let mut result = CallToolResult::error(vec![ContentBlock::text(format!("{name}: {message}"))]);
    result.structured_content = Some(detail);
    result
}
