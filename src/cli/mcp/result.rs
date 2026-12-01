//! Turning a daemon reply into an MCP tool result.
//!
//! - Success: the CLI's compact human rendering for the verb as text
//!   (compact single-line JSON where the CLI has none) plus the full
//!   daemon payload as `structuredContent`.
//! - Captures: MCP image content plus a one-line summary, and no
//!   `structuredContent` (some clients forward only structured content
//!   and would drop the image).
//! - Errors: `isError` with `<CODE_NAME>: <message>` and a recovery hint
//!   chosen by code; the error detail (with the daemon's `data`) is the
//!   `structuredContent`.

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use rmcp::model::{CallToolResult, ContentBlock};
use scry::daemon::{
    catalog::Surface,
    protocol::code,
    router::{METHODS, Scope},
};
use serde_json::{Value, json};

use crate::cli::{
    client::Failure,
    format::{self, Verb},
};

/// Shapes one tool call's outcome.
pub fn shape(tool: &str, args: &Value, outcome: Result<Value, Failure>) -> CallToolResult {
    match outcome {
        Ok(payload) => success(tool, args, payload),
        Err(failure) => error(failure),
    }
}

fn success(tool: &str, args: &Value, payload: Value) -> CallToolResult {
    let verb = Verb::from_name(tool);
    if verb == Some(Verb::Execute) {
        return execute(payload);
    }
    if let Some(verb @ (Verb::CaptureWindow | Verb::CaptureWorkspace)) = verb {
        return match capture(verb, &payload) {
            Ok((summary, image)) => {
                CallToolResult::success(vec![ContentBlock::text(summary), image])
            }
            Err(failure) => error(failure),
        };
    }
    let text = format::render_tool(tool, args, &payload);
    let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
    result.structured_content = Some(payload);
    result
}

/// An `execute` batch: each step's compact text in order, capture steps
/// as image content, and the failing step (if any) with its hint, making
/// the whole result an error. The payload is the `structuredContent`
/// unless an image is present (see the module docs).
fn execute(payload: Value) -> CallToolResult {
    let mut content: Vec<ContentBlock> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut has_image = false;
    let steps = payload["steps"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    for step in steps {
        let tool = step["tool"].as_str().unwrap_or_default();
        let capture = match Verb::from_name(tool) {
            Some(verb @ (Verb::CaptureWindow | Verb::CaptureWorkspace)) if step["ok"] == true => {
                Some(capture(verb, &step["result"]))
            }
            _ => None,
        };
        match capture {
            Some(Ok((summary, image))) => {
                // The summary joins the text; the image follows it.
                lines.push(format!("{}: {summary}", format::step_head(step)));
                content.push(ContentBlock::text(lines.join("\n")));
                lines.clear();
                content.push(image);
                has_image = true;
            }
            Some(Err(failure)) => {
                lines.push(format!("{}: {}", format::step_head(step), failure));
            }
            None => {
                let mut line = format::render_step(step);
                if let Some(hint) = step["error"]["code"].as_i64().and_then(hint) {
                    line.push_str("\nHint: ");
                    line.push_str(&hint);
                }
                lines.push(line);
            }
        }
    }
    if !lines.is_empty() {
        content.push(ContentBlock::text(lines.join("\n")));
    }
    let mut result = if payload["failed"].is_null() {
        CallToolResult::success(content)
    } else {
        CallToolResult::error(content)
    };
    if !has_image {
        result.structured_content = Some(payload);
    }
    result
}

/// A capture as a one-line summary plus image content.
fn capture(verb: Verb, payload: &Value) -> Result<(String, ContentBlock), Failure> {
    let format = payload["format"].as_str().unwrap_or("png");
    let data = payload["data"].as_str().unwrap_or_default();
    let bytes = match BASE64.decode(data) {
        Ok(bytes) if !bytes.is_empty() => bytes,
        _ => {
            return Err(Failure::Protocol(format!(
                "{} returned no decodable image data",
                verb.name()
            )));
        }
    };
    let summary = format::capture_summary(verb, payload, bytes.len(), "");
    Ok((
        summary,
        ContentBlock::image(data, format!("image/{format}")),
    ))
}

/// The error name for a daemon that could not be reached.
const DAEMON_UNREACHABLE: &str = "DAEMON_UNREACHABLE";
/// The error name for a daemon reply the proxy could not understand.
const DAEMON_PROTOCOL: &str = "DAEMON_PROTOCOL";

/// The recovery hint for an unreachable daemon.
const UNREACHABLE_HINT: &str = "the scry daemon is not running at that socket; start it with \
     `scry daemon`, or point `scry mcp` at it with --socket / SCRY_SOCKET (auto-start is off \
     with --no-autostart), then call status.";

/// An `isError` result whose text starts with the error's code name.
fn error(failure: Failure) -> CallToolResult {
    let (name, message, mut detail, hint) = match failure {
        Failure::Rpc(err) => {
            let name = code::name(err.code).unwrap_or("ERROR");
            let detail = json!({
                "code": err.code,
                "name": name,
                "message": err.message,
                "data": err.data,
            });
            (name, err.message, detail, hint(err.code))
        }
        Failure::Transport(err) => {
            let message = err.to_string();
            let detail = json!({"name": DAEMON_UNREACHABLE, "message": message});
            (
                DAEMON_UNREACHABLE,
                message,
                detail,
                Some(UNREACHABLE_HINT.to_string()),
            )
        }
        Failure::Protocol(message) => {
            let detail = json!({"name": DAEMON_PROTOCOL, "message": message});
            (DAEMON_PROTOCOL, message, detail, None)
        }
    };
    let mut text = format!("{name}: {message}");
    if let Some(hint) = hint {
        text.push_str("\nHint: ");
        text.push_str(&hint);
        detail["hint"] = json!(hint);
    }
    let mut result = CallToolResult::error(vec![ContentBlock::text(text)]);
    result.structured_content = Some(detail);
    result
}

/// The one-line recovery hint for a daemon error code, if there is a
/// specific next step.
fn hint(error: i64) -> Option<String> {
    Some(match error {
        code::STALE_REF => {
            "the UI changed since that ref was issued; re-run get_tree or tree_find \
             and use a fresh ref."
                .to_string()
        }
        code::SNAPSHOT_EVICTED => {
            "that snapshot is gone; take a fresh snapshot with get_tree and use its refs."
                .to_string()
        }
        code::READ_ONLY => format!(
            "this workspace is read-only: inspection still works ({}); create a workspace \
             without readOnly to act.",
            read_only_tools().join(", ")
        ),
        code::UNKNOWN_WORKSPACE => "call workspace_list to see existing workspaces, or \
             workspace_create to make one (on the compact surface: workspaces with action \
             \"list\" or \"create\")."
            .to_string(),
        code::TIMEOUT => "the condition was not met in time; call status to see workspace state, \
             then retry with a longer timeout_ms or a different condition."
            .to_string(),
        _ => return None,
    })
}

/// The typed tools a `readOnly` workspace still allows: its non-mutating
/// workspace-scoped verbs.
fn read_only_tools() -> Vec<&'static str> {
    METHODS
        .iter()
        .filter(|def| {
            matches!(def.scope, Scope::Workspace { mutating: false })
                && Surface::Typed.includes(def)
        })
        .map(|def| def.name)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::client::RpcError;

    fn rpc(code: i64, message: &str) -> Result<Value, Failure> {
        Err(Failure::Rpc(RpcError {
            code,
            message: message.to_string(),
            data: Some(json!({"workspace": "w"})),
        }))
    }

    fn unreachable_daemon() -> Result<Value, Failure> {
        Err(Failure::Transport(std::io::Error::other(
            "cannot connect to daemon at /x.sock",
        )))
    }

    fn text_of(result: &CallToolResult) -> String {
        result
            .content
            .iter()
            .filter_map(|c| c.as_text().map(|t| t.text.clone()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Each error an agent can recover from names the next step.
    #[test]
    fn error_codes_map_to_recovery_hints() {
        let cases: Vec<(Result<Value, Failure>, &str, &[&str])> = vec![
            (
                rpc(code::STALE_REF, "ref e3 is stale"),
                "STALE_REF",
                &["get_tree", "tree_find"],
            ),
            (
                rpc(code::SNAPSHOT_EVICTED, "snapshot 2 evicted"),
                "SNAPSHOT_EVICTED",
                &["get_tree"],
            ),
            (
                rpc(code::READ_ONLY, "workspace \"w\" was created readOnly"),
                "READ_ONLY",
                &[
                    "get_tree",
                    "tree_find",
                    "tree_diff",
                    "capture_window",
                    "portal_history",
                ],
            ),
            (
                rpc(code::UNKNOWN_WORKSPACE, "no workspace \"w\""),
                "UNKNOWN_WORKSPACE",
                // Typed tools, and the compact surface's `workspaces`.
                &["workspace_list", "workspace_create", "workspaces"],
            ),
            (rpc(code::TIMEOUT, "timed out"), "TIMEOUT", &["status"]),
            (
                unreachable_daemon(),
                "DAEMON_UNREACHABLE",
                &["scry daemon", "--socket", "status"],
            ),
        ];
        for (outcome, name, mentions) in cases {
            let result = shape("click_node", &json!({}), outcome);
            assert_eq!(result.is_error, Some(true), "{name}");
            let text = text_of(&result);
            assert!(text.starts_with(&format!("{name}: ")), "{text}");
            for word in mentions {
                assert!(text.contains(word), "{name} hint lacks {word:?}: {text}");
            }
            assert_eq!(result.structured_content.unwrap()["name"], name);
        }
    }

    /// Codes with no specific recovery keep the bare `<NAME>: <message>`
    /// line, and the daemon's `data` survives in `structuredContent`.
    #[test]
    fn other_errors_keep_name_message_and_data() {
        let result = shape(
            "click",
            &json!({}),
            rpc(code::UNKNOWN_WINDOW, "no window 9"),
        );
        assert_eq!(text_of(&result), "UNKNOWN_WINDOW: no window 9");
        let detail = result.structured_content.unwrap();
        assert_eq!(detail["data"], json!({"workspace": "w"}));
    }
}
