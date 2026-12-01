//! Integration tests for the compact-surface verbs `workspaces` and
//! `execute` (issue #34), over the daemon's real JSON-RPC socket.
//!
//! The seam is the control socket: each test drives a live `TestDaemon`
//! with `RpcClient` and asserts only on wire results.

mod common;

use common::daemon::{RpcClient, spawn_daemon};
use serde_json::{Value, json};

/// JSON-RPC `INVALID_PARAMS`.
const INVALID_PARAMS: i64 = -32602;
/// scry's `READ_ONLY`.
const READ_ONLY: i64 = -32003;
/// scry's `UNKNOWN_WINDOW`.
const UNKNOWN_WINDOW: i64 = -32004;

fn steps(result: &Value) -> &Vec<Value> {
    result["steps"].as_array().expect("steps array")
}

/// `workspaces` forwards list, create and close to the workspace verbs.
#[test]
fn workspaces_lists_creates_and_closes() {
    let daemon = spawn_daemon();
    let mut rpc = RpcClient::connect(&daemon.socket_path);

    let created = rpc.call(
        "workspaces",
        json!({"action": "create", "id": "w1", "keepOpen": true}),
    );
    assert_eq!(created["created"], true, "{created}");
    assert_eq!(created["workspace"]["id"], "w1");
    assert_eq!(created["workspace"]["keep_open"], true, "{created}");

    let listed = rpc.call("workspaces", json!({"action": "list"}));
    let ids: Vec<&str> = listed["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["w1"]);
    // `list` is the default action.
    assert_eq!(
        rpc.call("workspaces", json!({}))["workspaces"],
        listed["workspaces"]
    );

    let closed = rpc.call("workspaces", json!({"action": "close", "id": "w1"}));
    assert_eq!(closed["closed"], "w1");
    assert_eq!(
        rpc.call("workspace_list", json!({}))["workspaces"],
        json!([])
    );

    let err = rpc.call_err("workspaces", json!({"action": "close"}));
    assert_eq!(err.code, INVALID_PARAMS, "{err:?}");
}

/// Each step runs like a top-level request, in order, with its own
/// envelope; `return: "last"` keeps only the final step.
#[test]
fn execute_runs_steps_in_order() {
    let daemon = spawn_daemon();
    let mut rpc = RpcClient::connect(&daemon.socket_path);
    let batch = json!([
        {"tool": "workspace_create", "args": {"workspace": "ex"}},
        {"tool": "mark_set", "args": {"workspace": "ex", "name": "start"}},
        {"tool": "mark_list", "args": {"workspace": "ex"}},
    ]);

    let result = rpc.call("execute", json!({"steps": batch}));
    assert_eq!(result["failed"], Value::Null, "{result}");
    let all = steps(&result);
    assert_eq!(all.len(), 3);
    for (i, (step, tool)) in all
        .iter()
        .zip(["workspace_create", "mark_set", "mark_list"])
        .enumerate()
    {
        assert_eq!(step["index"], i, "{step}");
        assert_eq!(step["tool"], tool, "{step}");
        assert_eq!(step["ok"], true, "{step}");
        assert!(step["result"].get("command_id").is_some(), "{step}");
    }
    assert!(all[1]["result"]["seq"].is_u64(), "{}", all[1]);
    assert_eq!(all[2]["result"]["marks"][0]["name"], "start", "{}", all[2]);

    let last = rpc.call(
        "execute",
        json!({"steps": [
            {"tool": "mark_set", "args": {"workspace": "ex", "name": "again"}},
            {"tool": "mark_list", "args": {"workspace": "ex"}},
        ], "return": "last"}),
    );
    let only = steps(&last);
    assert_eq!(only.len(), 1, "{last}");
    assert_eq!(only[0]["index"], 1);
    assert_eq!(only[0]["tool"], "mark_list");
}

/// The first failing step stops the batch; earlier results survive and
/// the failure names its index and code.
#[test]
fn execute_stops_at_the_first_failing_step() {
    let daemon = spawn_daemon();
    let mut rpc = RpcClient::connect(&daemon.socket_path);
    rpc.call("workspace_create", json!({"workspace": "f"}));

    let result = rpc.call(
        "execute",
        json!({"steps": [
            {"tool": "mark_set", "args": {"workspace": "f", "name": "before"}},
            {"tool": "get_damage", "args": {"workspace": "f", "window": 999}},
            {"tool": "mark_set", "args": {"workspace": "f", "name": "after"}},
        ]}),
    );
    assert_eq!(result["failed"], 1, "{result}");
    let all = steps(&result);
    assert_eq!(all.len(), 2, "{result}");
    assert_eq!(all[0]["ok"], true);
    assert_eq!(all[1]["ok"], false);
    assert_eq!(all[1]["error"]["code"], UNKNOWN_WINDOW, "{}", all[1]);
    assert_eq!(all[1]["error"]["name"], "UNKNOWN_WINDOW", "{}", all[1]);

    let marks = rpc.call("mark_list", json!({"workspace": "f"}));
    let names: Vec<&str> = marks["marks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["before"], "the step after the failure must not run");
}

/// A mutating step on a `readOnly` workspace hits the same gate as a
/// top-level call.
#[test]
fn execute_step_on_read_only_workspace_is_refused() {
    let daemon = spawn_daemon();
    let mut rpc = RpcClient::connect(&daemon.socket_path);
    rpc.call(
        "workspace_create",
        json!({"workspace": "ro", "readOnly": true}),
    );
    let result = rpc.call(
        "execute",
        json!({"steps": [
            {"tool": "list_windows", "args": {"workspace": "ro"}},
            {"tool": "click", "args": {"workspace": "ro", "x": 1, "y": 1}},
        ]}),
    );
    assert_eq!(result["failed"], 1, "{result}");
    assert_eq!(steps(&result)[1]["error"]["code"], READ_ONLY);
    assert_eq!(steps(&result)[1]["error"]["name"], "READ_ONLY");
}

/// Oversized batches, nested `execute`, compact-only and unknown tools
/// are rejected before any step runs.
#[test]
fn execute_rejects_bad_batches_up_front() {
    let daemon = spawn_daemon();
    let mut rpc = RpcClient::connect(&daemon.socket_path);
    let create = json!({"tool": "workspace_create", "args": {"workspace": "never"}});

    let too_many: Vec<Value> = (0..33).map(|_| json!({"tool": "workspace_list"})).collect();
    let err = rpc.call_err("execute", json!({"steps": too_many}));
    assert_eq!(err.code, INVALID_PARAMS, "{err:?}");
    assert!(err.message.contains("32"), "{err:?}");

    for bad in ["execute", "workspaces", "no_such_tool"] {
        let err = rpc.call_err(
            "execute",
            json!({"steps": [create, {"tool": bad, "args": {}}]}),
        );
        assert_eq!(err.code, INVALID_PARAMS, "{bad}: {err:?}");
        assert!(err.message.contains(bad), "{bad}: {err:?}");
    }
    let err = rpc.call_err("execute", json!({"steps": []}));
    assert_eq!(err.code, INVALID_PARAMS, "{err:?}");

    assert_eq!(
        rpc.call("workspace_list", json!({}))["workspaces"],
        json!([])
    );
}

/// `return: "last"` trims only a successful batch: when a step fails the
/// earlier results are kept so the agent sees what ran before it.
#[test]
fn execute_return_last_keeps_earlier_steps_on_failure() {
    let daemon = spawn_daemon();
    let mut rpc = RpcClient::connect(&daemon.socket_path);
    rpc.call("workspace_create", json!({"workspace": "l"}));

    let result = rpc.call(
        "execute",
        json!({"steps": [
            {"tool": "mark_set", "args": {"workspace": "l", "name": "before"}},
            {"tool": "get_damage", "args": {"workspace": "l", "window": 999}},
        ], "return": "last"}),
    );
    assert_eq!(result["failed"], 1, "{result}");
    let all = steps(&result);
    assert_eq!(all.len(), 2, "{result}");
    assert_eq!(all[0]["ok"], true, "{result}");
    assert_eq!(all[1]["ok"], false, "{result}");
}

/// `close` accepts only `id`, matching its `additionalProperties: false`
/// schema: unknown keys and the undocumented `workspace` alias fail.
#[test]
fn workspaces_close_rejects_unknown_params() {
    let daemon = spawn_daemon();
    let mut rpc = RpcClient::connect(&daemon.socket_path);
    rpc.call("workspace_create", json!({"workspace": "c"}));

    for bad in [
        json!({"action": "close", "id": "c", "bogus": 1}),
        json!({"action": "close", "workspace": "c"}),
    ] {
        let err = rpc.call_err("workspaces", bad.clone());
        assert_eq!(err.code, INVALID_PARAMS, "{bad}: {err:?}");
    }
    let live = rpc.call("workspace_list", json!({}))["workspaces"].clone();
    assert_eq!(live.as_array().unwrap().len(), 1, "{live}");
}
