//! Human-readable result rendering for the CLI, keyed off the typed
//! [`Verb`]/[`Outcome`] produced by `build_request` — never raw
//! method-name strings.

use std::path::PathBuf;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde_json::Value;

/// The control verb one CLI subcommand issues — the typed key every
/// per-verb decision (wire method, human formatting) is made on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    /// `workspace_create`.
    WorkspaceCreate,
    /// `workspace_list`.
    WorkspaceList,
    /// `workspace_close`.
    WorkspaceClose,
    /// `output_add`.
    OutputAdd,
    /// `output_list`.
    OutputList,
    /// `output_remove`.
    OutputRemove,
    /// `spawn_app`.
    SpawnApp,
    /// `list_windows`.
    ListWindows,
    /// `place_window`.
    PlaceWindow,
    /// `capture_window`.
    CaptureWindow,
    /// `capture_workspace`.
    CaptureWorkspace,
    /// `get_damage`.
    GetDamage,
    /// `click`.
    Click,
    /// `drag`.
    Drag,
    /// `type_text`.
    TypeText,
    /// `key_combo`.
    KeyCombo,
    /// `clipboard_get`.
    ClipboardGet,
    /// `clipboard_set`.
    ClipboardSet,
    /// `wait_for_window`.
    WaitForWindow,
    /// `wait_for_commit`.
    WaitForCommit,
    /// `wait_for_idle`.
    WaitForIdle,
    /// `get_tree`.
    GetTree,
    /// `tree_find`.
    TreeFind,
    /// `tree_diff`.
    TreeDiff,
    /// `click_node`.
    ClickNode,
    /// `node_action`.
    NodeAction,
    /// `get_changes_since`.
    GetChangesSince,
    /// `mark_set`.
    MarkSet,
    /// `mark_list`.
    MarkList,
    /// `portal_script_set`.
    PortalScriptSet,
    /// `portal_script_clear`.
    PortalScriptClear,
    /// `portal_history`.
    PortalHistory,
    /// `status`.
    Status,
    /// `workspaces` (compact surface).
    Workspaces,
    /// `execute` (compact surface).
    Execute,
    /// `tool_catalog`.
    ToolCatalog,
}

impl Verb {
    /// Every verb (a test checks this against the daemon's `METHODS`).
    pub const ALL: &[Self] = &[
        Self::WorkspaceCreate,
        Self::WorkspaceList,
        Self::WorkspaceClose,
        Self::OutputAdd,
        Self::OutputList,
        Self::OutputRemove,
        Self::SpawnApp,
        Self::ListWindows,
        Self::PlaceWindow,
        Self::CaptureWindow,
        Self::CaptureWorkspace,
        Self::GetDamage,
        Self::Click,
        Self::Drag,
        Self::TypeText,
        Self::KeyCombo,
        Self::ClipboardGet,
        Self::ClipboardSet,
        Self::WaitForWindow,
        Self::WaitForCommit,
        Self::WaitForIdle,
        Self::GetTree,
        Self::TreeFind,
        Self::TreeDiff,
        Self::ClickNode,
        Self::NodeAction,
        Self::GetChangesSince,
        Self::MarkSet,
        Self::MarkList,
        Self::PortalScriptSet,
        Self::PortalScriptClear,
        Self::PortalHistory,
        Self::Status,
        Self::Workspaces,
        Self::Execute,
        Self::ToolCatalog,
    ];

    /// The verb whose wire method is `name`, if the CLI knows it.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|verb| verb.name() == name)
    }

    /// The JSON-RPC method name sent on the wire.
    pub fn name(self) -> &'static str {
        match self {
            Self::WorkspaceCreate => "workspace_create",
            Self::WorkspaceList => "workspace_list",
            Self::WorkspaceClose => "workspace_close",
            Self::OutputAdd => "output_add",
            Self::OutputList => "output_list",
            Self::OutputRemove => "output_remove",
            Self::SpawnApp => "spawn_app",
            Self::ListWindows => "list_windows",
            Self::PlaceWindow => "place_window",
            Self::CaptureWindow => "capture_window",
            Self::CaptureWorkspace => "capture_workspace",
            Self::GetDamage => "get_damage",
            Self::Click => "click",
            Self::Drag => "drag",
            Self::TypeText => "type_text",
            Self::KeyCombo => "key_combo",
            Self::ClipboardGet => "clipboard_get",
            Self::ClipboardSet => "clipboard_set",
            Self::WaitForWindow => "wait_for_window",
            Self::WaitForCommit => "wait_for_commit",
            Self::WaitForIdle => "wait_for_idle",
            Self::GetTree => "get_tree",
            Self::TreeFind => "tree_find",
            Self::TreeDiff => "tree_diff",
            Self::ClickNode => "click_node",
            Self::NodeAction => "node_action",
            Self::GetChangesSince => "get_changes_since",
            Self::MarkSet => "mark_set",
            Self::MarkList => "mark_list",
            Self::PortalScriptSet => "portal_script_set",
            Self::PortalScriptClear => "portal_script_clear",
            Self::PortalHistory => "portal_history",
            Self::Status => "status",
            Self::Workspaces => "workspaces",
            Self::Execute => "execute",
            Self::ToolCatalog => "tool_catalog",
        }
    }
}

/// How a verb's result reaches the user beyond the standard formatters.
pub enum Outcome {
    /// Render with the per-verb human formatter / raw JSON.
    Default,
    /// `capture_*`: decode `data` and write it to a file when `--out` is
    /// given; otherwise print the summary (human) or full JSON (`--json`).
    Capture {
        /// The `--out` file target, if any.
        out: Option<PathBuf>,
    },
    /// `clipboard_get`: write the decoded payload bytes to stdout in
    /// human mode (pipe-friendly, like `wl-paste`).
    ClipboardGet,
}

/// The human-readable rendering of one verb's result envelope; `request`
/// is the params the verb was called with.
pub fn render(verb: Verb, request: &Value, r: &Value, outcome: &Outcome) -> String {
    let seq = r["seq"].as_u64();
    let at = seq.map(|s| format!(" (seq {s})")).unwrap_or_default();
    match verb {
        Verb::WorkspaceCreate => {
            let id = r["workspace"]["id"].as_str().unwrap_or("?");
            if r["created"].as_bool().unwrap_or(false) {
                format!("workspace \"{id}\" created{at}")
            } else {
                format!("workspace \"{id}\" already exists{at}")
            }
        }
        Verb::WorkspaceList => {
            let workspaces = r["workspaces"].as_array();
            match workspaces {
                None => return "no workspaces".to_string(),
                Some(list) if list.is_empty() => return "no workspaces".to_string(),
                _ => {}
            }
            workspaces
                .unwrap()
                .iter()
                .map(|ws| {
                    format!(
                        "{}  state={}  seq={}  apps={}  socket={}",
                        ws["id"].as_str().unwrap_or("?"),
                        ws["state"].as_str().unwrap_or("?"),
                        ws["seq"],
                        ws["processes"].as_array().map(Vec::len).unwrap_or(0),
                        ws["socket_path"].as_str().unwrap_or("?"),
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        Verb::WorkspaceClose => {
            format!(
                "workspace {:?} closed{at}",
                r["closed"].as_str().unwrap_or("?")
            )
        }
        Verb::OutputAdd => {
            let o = &r["output"];
            format!(
                "output {:?} {}x{}@{:.3}Hz scale={} at ({},{}){}",
                o["name"].as_str().unwrap_or("?"),
                o["size"][0],
                o["size"][1],
                o["refresh_millihertz"].as_f64().unwrap_or(0.0) / 1000.0,
                o["scale"],
                o["geometry"]["x"],
                o["geometry"]["y"],
                at,
            )
        }
        Verb::OutputList => {
            let outputs = r["outputs"].as_array();
            match outputs {
                None => return "no outputs".to_string(),
                Some(list) if list.is_empty() => return "no outputs".to_string(),
                _ => {}
            }
            outputs
                .unwrap()
                .iter()
                .map(|o| {
                    format!(
                        "{}  {}x{}@{:.3}Hz  scale={}  geometry=({},{ } {}x{})",
                        o["name"].as_str().unwrap_or("?"),
                        o["size"][0],
                        o["size"][1],
                        o["refresh_millihertz"].as_f64().unwrap_or(0.0) / 1000.0,
                        o["scale"],
                        o["geometry"]["x"],
                        o["geometry"]["y"],
                        o["geometry"]["width"],
                        o["geometry"]["height"],
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        Verb::OutputRemove => {
            format!(
                "output {:?} removed{at}",
                r["removed"].as_str().unwrap_or("?")
            )
        }
        Verb::SpawnApp => {
            let proc = &r["process"];
            format!(
                "spawned {:?} pid {} {}{}",
                proc["program"].as_str().unwrap_or("?"),
                r["pid"],
                proc["args"]
                    .as_array()
                    .map(|args| format!("args={args:?}"))
                    .unwrap_or_default(),
                at,
            )
        }
        Verb::ListWindows => {
            let mut lines: Vec<String> = Vec::new();
            if let Some(windows) = r["windows"].as_array() {
                for w in windows {
                    lines.push(format_window(w));
                }
            }
            if let Some(popups) = r["popups"].as_array() {
                for p in popups {
                    lines.push(format!(
                        "popup  surface={}  window={}  geometry=({},{} {}x{})",
                        p["surface_id"],
                        p["window_id"],
                        p["geometry"]["x"],
                        p["geometry"]["y"],
                        p["geometry"]["width"],
                        p["geometry"]["height"],
                    ));
                }
            }
            if lines.is_empty() {
                "no windows".to_string()
            } else {
                lines.join("\n")
            }
        }
        Verb::PlaceWindow => {
            let w = &r["window"];
            let g = &w["geometry"];
            format!(
                "window {} placed at ({},{}) {}x{}{}",
                w["id"], g["x"], g["y"], g["width"], g["height"], at
            )
        }
        Verb::CaptureWindow | Verb::CaptureWorkspace => {
            let note = match outcome {
                Outcome::Capture { out: Some(path) } => format!(", wrote {}", path.display()),
                Outcome::Capture { out: None } => " (use --out FILE to save)".to_string(),
                // An `execute` step: no `--out` there, only the JSON payload.
                _ => " (image data in --json output)".to_string(),
            };
            capture_summary(verb, r, result_data_len(r), &note)
        }
        Verb::GetDamage => {
            let entries = r["damage"].as_array();
            match entries {
                None => return "no damage".to_string(),
                Some(list) if list.is_empty() => return "no damage".to_string(),
                _ => {}
            }
            entries
                .unwrap()
                .iter()
                .map(|e| {
                    format!(
                        "seq={}  window={}  {}",
                        e["seq"],
                        e["window_id"],
                        e["damage"]
                            .as_array()
                            .map(|rects| rects
                                .iter()
                                .map(|rc| format!(
                                    "({},{} {}x{})",
                                    rc["x"], rc["y"], rc["width"], rc["height"]
                                ))
                                .collect::<Vec<_>>()
                                .join(" "))
                            .unwrap_or_default(),
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        Verb::Click => format!(
            "clicked {} at ({},{}) x{}{}",
            r["button"], r["x"], r["y"], r["clicked"], at
        ),
        Verb::Drag => format!(
            "dragged {} from ({},{}) to ({},{}) in {} steps{}",
            r["button"], r["from"]["x"], r["from"]["y"], r["to"]["x"], r["to"]["y"], r["steps"], at
        ),
        Verb::TypeText => format!(
            "typed {} characters{}",
            r["text"].as_str().map(str::len).unwrap_or(0),
            at
        ),
        Verb::KeyCombo => {
            let mods = r["modifiers"]
                .as_array()
                .map(|mods| {
                    mods.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("+")
                })
                .unwrap_or_default();
            let combo = if mods.is_empty() {
                r["key"].as_str().unwrap_or("?").to_string()
            } else {
                format!("{mods}+{}", r["key"].as_str().unwrap_or("?"))
            };
            format!("pressed {combo}{at}")
        }
        Verb::ClipboardSet => format!(
            "set {} selection: {}, {} bytes{}",
            r["selection"].as_str().unwrap_or("clipboard"),
            r["mime"].as_str().unwrap_or("?"),
            r["size"],
            at
        ),
        Verb::WaitForWindow => {
            let w = &r["window"];
            format!("mapped {}", format_window(w))
        }
        Verb::WaitForCommit => {
            let window = r["window_id"]
                .as_u64()
                .map(|id| format!(" on window {id}"))
                .unwrap_or_default();
            format!("commit observed{window} at seq {}", r["seq"])
        }
        Verb::WaitForIdle => {
            format!("workspace idle after {}ms quiet{}", r["quiet_ms"], at)
        }
        Verb::GetTree => format_tree(r),
        Verb::TreeFind => format_tree_find(r),
        Verb::TreeDiff => format_tree_diff(r),
        Verb::ClickNode => format!(
            "clicked {} at ({},{}) x{} on {} (window {}){}",
            r["button"],
            r["x"],
            r["y"],
            r["clicked"],
            r["ref"].as_str().unwrap_or("?"),
            r["window"],
            at,
        ),
        Verb::NodeAction => format!(
            "performed {:?} on {} (window {}){}",
            r["action"].as_str().unwrap_or("?"),
            r["ref"].as_str().unwrap_or("?"),
            r["window"],
            at,
        ),
        Verb::GetChangesSince => serde_json::to_string_pretty(r).unwrap_or_default(),
        Verb::MarkSet => {
            let mark = &r["mark"];
            format!(
                "mark {:?} set at seq {}",
                mark["name"].as_str().unwrap_or("?"),
                mark["seq"]
            )
        }
        Verb::MarkList => {
            let marks = r["marks"].as_array();
            match marks {
                None => return "no marks".to_string(),
                Some(list) if list.is_empty() => return "no marks".to_string(),
                _ => {}
            }
            marks
                .unwrap()
                .iter()
                .map(|m| {
                    let meta = match m.get("metadata") {
                        Some(Value::Null) | None => String::new(),
                        Some(meta) => format!("  {meta}"),
                    };
                    format!(
                        "seq={}  {}{}",
                        m["seq"],
                        m["name"].as_str().unwrap_or("?"),
                        meta
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        Verb::PortalScriptSet => format!(
            "queued {} script for {} (queue depth {}){}",
            portal_response_name(r["response"].as_u64().unwrap_or(0)),
            r["interface"].as_str().unwrap_or("?"),
            r["queued"],
            at,
        ),
        Verb::PortalScriptClear => {
            let n = r["cleared"].as_u64().unwrap_or(0);
            format!(
                "cleared {} portal script{}{}",
                n,
                if n == 1 { "" } else { "s" },
                at
            )
        }
        Verb::PortalHistory => format_portal_history(r),
        Verb::Status => format_status(r),
        Verb::ClipboardGet => serde_json::to_string_pretty(r).unwrap_or_default(),
        // `workspaces` returns whichever workspace verb its action forwards to.
        Verb::Workspaces => {
            let forwarded = match request["action"].as_str() {
                Some("create") => Verb::WorkspaceCreate,
                Some("close") => Verb::WorkspaceClose,
                _ => Verb::WorkspaceList,
            };
            render(forwarded, &Value::Null, r, outcome)
        }
        Verb::Execute => r["steps"]
            .as_array()
            .map(|steps| steps.iter().map(render_step).collect::<Vec<_>>().join("\n"))
            .unwrap_or_default(),
        Verb::ToolCatalog => {
            let tools = r["tools"].as_array().map(Vec::as_slice).unwrap_or_default();
            let mut out = format!(
                "surface {}: {} tools",
                r["surface"].as_str().unwrap_or("?"),
                tools.len()
            );
            for tool in tools {
                out.push_str("\n  ");
                out.push_str(tool["name"].as_str().unwrap_or("?"));
            }
            out
        }
    }
}

/// The compact text rendering of one tool's result, by tool name and call
/// arguments: the verb's human line where it has one, compact JSON
/// otherwise.
pub fn render_tool(tool: &str, args: &Value, payload: &Value) -> String {
    match Verb::from_name(tool) {
        // No dedicated compact rendering (the CLI pretty-prints these).
        None | Some(Verb::GetChangesSince | Verb::ClipboardGet) => payload.to_string(),
        Some(verb) => render(verb, args, payload, &Outcome::Default),
    }
}

/// One `execute` step as text: `[<index>] <tool>: <compact rendering>`,
/// or `[<index>] <tool> failed: <NAME>: <message>`.
pub fn render_step(step: &Value) -> String {
    let head = step_head(step);
    match step_error(step) {
        Some(error) => format!("{head} failed: {error}"),
        None => format!(
            "{head}: {}",
            // Steps never name `workspaces`, the one verb keyed on its args.
            render_tool(
                step["tool"].as_str().unwrap_or("?"),
                &Value::Null,
                &step["result"]
            )
        ),
    }
}

/// `captured <subject>: <W>x<H> <format>, <N> bytes<note> (seq S)`: the
/// one-line capture summary the CLI and MCP share. `bytes` is the decoded
/// image size.
pub fn capture_summary(verb: Verb, r: &Value, bytes: usize, note: &str) -> String {
    let subject = if verb == Verb::CaptureWindow {
        format!("window {}", r["window_id"])
    } else {
        format!("output {:?}", r["output"].as_str().unwrap_or("?"))
    };
    let at = r["seq"]
        .as_u64()
        .map(|s| format!(" (seq {s})"))
        .unwrap_or_default();
    format!(
        "captured {subject}: {}x{} {}, {bytes} bytes{note}{at}",
        r["width"],
        r["height"],
        r["format"].as_str().unwrap_or("?"),
    )
}

/// `[<index>] <tool>`: how an `execute` step is named in text.
pub fn step_head(step: &Value) -> String {
    format!(
        "[{}] {}",
        step["index"],
        step["tool"].as_str().unwrap_or("?")
    )
}

/// A failed `execute` step's `<NAME>: <message>`, or `None` if it
/// succeeded.
fn step_error(step: &Value) -> Option<String> {
    if step["ok"].as_bool() != Some(false) {
        return None;
    }
    let error = &step["error"];
    Some(format!(
        "{}: {}",
        error["name"].as_str().unwrap_or("ERROR"),
        error["message"].as_str().unwrap_or_default()
    ))
}

/// The friendly name of a portal `Response` code.
fn portal_response_name(code: u64) -> String {
    match code {
        0 => "accept".to_string(),
        1 => "cancel".to_string(),
        2 => "close".to_string(),
        other => format!("code {other}"),
    }
}

/// `Interface.Method` for a portal invocation record, with the
/// `org.freedesktop.portal.` prefix dropped.
fn portal_call_name(e: &Value) -> String {
    format!(
        "{}.{}",
        e["interface"]
            .as_str()
            .unwrap_or("?")
            .rsplit('.')
            .next()
            .unwrap_or("?"),
        e["method"].as_str().unwrap_or("?"),
    )
}

/// Human rendering of `portal_history`: one line per invocation.
fn format_portal_history(r: &Value) -> String {
    let invocations = r["invocations"].as_array();
    match invocations {
        None => return "no portal invocations".to_string(),
        Some(list) if list.is_empty() => return "no portal invocations".to_string(),
        _ => {}
    }
    invocations
        .unwrap()
        .iter()
        .map(|e| {
            let mut line = format!(
                "{} caller={} response={} ({})",
                portal_call_name(e),
                e["caller"].as_str().unwrap_or("?"),
                portal_response_name(e["response"].as_u64().unwrap_or(9)),
                if e["scripted"].as_bool().unwrap_or(false) {
                    "scripted"
                } else {
                    "unscripted"
                },
            );
            if let Some(uri) = e["arguments"]["uri"].as_str() {
                line.push_str(&format!(" uri={uri}"));
            }
            if let Some(title) = e["arguments"]["title"].as_str()
                && !title.is_empty()
            {
                line.push_str(&format!(" title=\"{title}\""));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One `list_windows` line.
fn format_window(w: &Value) -> String {
    let g = &w["geometry"];
    let mut parts = vec![
        format!("id={}", w["id"]),
        format!(
            "app_id={}",
            w["app_id"]
                .as_str()
                .map(|s| format!("\"{s}\""))
                .unwrap_or("-".into())
        ),
        format!(
            "title={}",
            w["title"]
                .as_str()
                .map(|s| format!("\"{s}\""))
                .unwrap_or("-".into())
        ),
        format!("at ({},{}) {}x{}", g["x"], g["y"], g["width"], g["height"]),
        format!("scale={}", w["scale"]),
    ];
    if let Some(pid) = w["pid"].as_u64() {
        parts.push(format!("pid={pid}"));
    }
    if w["activated"].as_bool().unwrap_or(false) {
        parts.push("activated".to_string());
    }
    parts.join("  ")
}

/// The byte length of a capture's `data` field (base64 → decoded length).
fn result_data_len(r: &Value) -> usize {
    r["data"]
        .as_str()
        .and_then(|b64| BASE64.decode(b64).ok())
        .map(|b| b.len())
        .unwrap_or(0)
}

/// Human rendering of `get_tree`: a snapshot header, one line per window
/// and an indented `[eN] role "name" (x, y WxH)` per node — the compact
/// canonical line shape `tree_find`/`tree_diff` reuse.
fn format_tree(r: &Value) -> String {
    let mut out = format!("snapshot {}", r["snapshot_id"]);
    if let Some(seq) = r["seq"].as_u64() {
        out.push_str(&format!(" (seq {seq})"));
    }
    if let Some(node_ref) = r["root_ref"].as_str() {
        out.push_str(&format!(" scoped to {node_ref}"));
    }
    let tripped: Vec<&str> = r["truncation"]["tripped"]
        .as_array()
        .map(|list| list.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if !tripped.is_empty() {
        out.push_str(&format!(" truncated: {}", tripped.join(",")));
    }
    let Some(windows) = r["windows"].as_array() else {
        out.push_str("\nno windows");
        return out;
    };
    if windows.is_empty() {
        out.push_str("\nno windows");
        return out;
    }
    for w in windows {
        out.push('\n');
        out.push_str(&format_tree_window(w));
    }
    out
}

/// Human rendering of `tree_find`: a snapshot/match-count header, then
/// each match's ref line followed by its canonical context block —
/// context lines indented, the match line marked `>`.
fn format_tree_find(r: &Value) -> String {
    let count = r["match_count"].as_u64().unwrap_or(0);
    let mut out = format!(
        "snapshot {} — {}",
        r["snapshot_id"],
        if count == 0 {
            "no matches".to_string()
        } else {
            format!("{count} match{}", if count == 1 { "" } else { "es" })
        }
    );
    let Some(matches) = r["matches"].as_array() else {
        return out;
    };
    for m in matches {
        out.push_str(&format!(
            "\n{} {} {:?} (window {})",
            m["ref"].as_str().unwrap_or("?"),
            m["role"].as_str().unwrap_or("?"),
            m["name"].as_str().unwrap_or(""),
            m["window_id"],
        ));
        let context = &m["context"];
        if let Some(before) = context["before"].as_array() {
            for line in before {
                out.push_str(&format!("\n    {}", line.as_str().unwrap_or("")));
            }
        }
        if let Some(matched) = context["match"].as_str() {
            out.push_str(&format!("\n  > {matched}"));
        }
        if let Some(after) = context["after"].as_array() {
            for line in after {
                out.push_str(&format!("\n    {}", line.as_str().unwrap_or("")));
            }
        }
    }
    out
}

/// Human rendering of `tree_diff`: a `from → to` header, then each
/// hunk's `-`/`+` lines grouped by kind.
fn format_tree_diff(r: &Value) -> String {
    let changed = r["changed"].as_bool().unwrap_or(false);
    let mut out = format!(
        "diff snapshot {} → {}",
        r["from_snapshot"], r["snapshot_id"]
    );
    if !changed {
        out.push_str(" — no changes");
        return out;
    }
    out.push_str(&format!(
        " — {} added, {} removed",
        r["added_lines"], r["removed_lines"]
    ));
    let Some(hunks) = r["hunks"].as_array() else {
        return out;
    };
    for hunk in hunks {
        out.push_str(&format!("\n{}", hunk["kind"].as_str().unwrap_or("changed")));
        if let Some(removed) = hunk["removed"].as_array() {
            for line in removed {
                out.push_str(&format!("\n- {}", line.as_str().unwrap_or("")));
            }
        }
        if let Some(added) = hunk["added"].as_array() {
            for line in added {
                out.push_str(&format!("\n+ {}", line.as_str().unwrap_or("")));
            }
        }
    }
    out
}

/// One `get_tree` window line plus its indented accessibility subtree.
fn format_tree_window(w: &Value) -> String {
    let g = &w["geometry"];
    let mut line = format!(
        "window {} {}{}({},{ } {}x{})  a11y={}",
        w["window_id"],
        w["app_id"]
            .as_str()
            .map(|s| format!("{s:?} "))
            .unwrap_or_default(),
        w["title"]
            .as_str()
            .map(|s| format!("{s:?} "))
            .unwrap_or_default(),
        g["x"],
        g["y"],
        g["width"],
        g["height"],
        w["a11y_status"].as_str().unwrap_or("?"),
    );
    if let Some(error) = w["a11y_error"].as_str() {
        line.push_str(&format!(" — {error}"));
    }
    if let Some(hint) = w["hint"].as_str() {
        line.push_str(&format!(" [{hint}]"));
    }
    if let Some(note) = w.pointer("/truncated/note").and_then(Value::as_str) {
        line.push_str(&format!("\n  {note}"));
    }
    if let Some(root) = w.get("root").and_then(|r| r.as_object()) {
        format_tree_node(&Value::Object(root.clone()), 0, &mut line);
    }
    line
}

/// One indented canonical tree line per node, depth-first, with
/// `text=`/`value=` fields and `- ... <reason>` markers for cut branches.
fn format_tree_node(node: &Value, depth: usize, out: &mut String) {
    let indent = "  ".repeat(depth + 1);
    let bounds = node["bounds"]
        .as_object()
        .map(|b| format!(" ({},{ } {}x{})", b["x"], b["y"], b["width"], b["height"]))
        .unwrap_or_default();
    let text = node["text"]
        .as_str()
        .map(|t| format!(" text={t:?}"))
        .unwrap_or_default();
    let value = node
        .get("value")
        .filter(|v| !v.is_null())
        .map(|v| format!(" value={v}"))
        .unwrap_or_default();
    let value_text = node["value_text"]
        .as_str()
        .map(|t| format!(" value_text={t:?}"))
        .unwrap_or_default();
    out.push_str(&format!(
        "\n{indent}[{}] {} {:?}{}{}{}{}",
        node["ref"].as_str().unwrap_or("?"),
        node["role"].as_str().unwrap_or("?"),
        node["name"].as_str().unwrap_or(""),
        bounds,
        text,
        value,
        value_text,
    ));
    if let Some(children) = node["children"].as_array() {
        for child in children {
            format_tree_node(child, depth + 1, out);
        }
    }
    if let Some(note) = node.pointer("/truncated/note").and_then(Value::as_str) {
        out.push_str(&format!("\n{indent}  {note}"));
    }
}

/// The `status` portal-activity line for one workspace: call counts and
/// the most recent invocations with their responses (empty when the
/// portal has not been called).
fn format_status_portal(portal: &Value) -> String {
    let calls = portal["calls"].as_u64().unwrap_or(0);
    if calls == 0 {
        return String::new();
    }
    let recent = portal["recent"]
        .as_array()
        .map(|list| {
            list.iter()
                .map(|e| {
                    format!(
                        "{} -> {}",
                        portal_call_name(e),
                        portal_response_name(e["response"].as_u64().unwrap_or(9))
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    format!(
        "\n    portal: {calls} call{} ({} scripted); recent: {recent}",
        if calls == 1 { "" } else { "s" },
        portal["scripted"].as_u64().unwrap_or(0),
    )
}

/// Human rendering of `status`: the narrative plus findings and next steps.
fn format_status(r: &Value) -> String {
    let mut out = String::new();
    out.push_str(r["running"].as_str().unwrap_or("scry daemon"));
    if let Some(workspaces) = r["workspaces"].as_array() {
        for ws in workspaces {
            let at_spi = &ws["bus"]["at_spi"];
            let apps = match at_spi["registered_apps"].as_u64() {
                Some(n) => format!(" ({n} app{})", if n == 1 { "" } else { "s" }),
                None => String::new(),
            };
            out.push_str(&format!(
                "\n  {}: {} windows, compositor {}, bus session={} at_spi={}{apps}, portal={}, {}",
                ws["id"].as_str().unwrap_or("?"),
                ws["window_count"],
                ws["compositor_responsive"]
                    .as_bool()
                    .map(|ok| if ok { "responsive" } else { "UNRESPONSIVE" })
                    .unwrap_or("?"),
                ws["bus"]["session"]["state"].as_str().unwrap_or("?"),
                at_spi["state"].as_str().unwrap_or("?"),
                ws["portal"]["state"].as_str().unwrap_or("?"),
                ws["healthy"]
                    .as_bool()
                    .map(|ok| if ok { "healthy" } else { "UNHEALTHY" })
                    .unwrap_or("?"),
            ));
            out.push_str(&format_status_portal(&ws["portal"]));
        }
    }
    let findings = r["unhealthy"].as_array();
    match findings {
        Some(list) if !list.is_empty() => {
            out.push_str("\nunhealthy findings:");
            for finding in list {
                out.push_str(&format!("\n  - {}", finding.as_str().unwrap_or("?")));
            }
        }
        _ => out.push_str("\nno unhealthy findings"),
    }
    if let Some(steps) = r["next_steps"].as_array() {
        out.push_str("\nnext steps:");
        for step in steps {
            out.push_str(&format!("\n  - {}", step.as_str().unwrap_or("?")));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// `Verb::ALL` lists every registered Control API verb, once.
    #[test]
    fn verbs_cover_every_registered_method() {
        let mut names: Vec<&str> = Verb::ALL.iter().map(|verb| verb.name()).collect();
        let mut methods: Vec<&str> = scry::daemon::router::METHODS
            .iter()
            .map(|def| def.name)
            .collect();
        names.sort_unstable();
        methods.sort_unstable();
        assert_eq!(names, methods);
    }

    /// A capture step inside `scry execute` cannot be saved with `--out`
    /// (execute has none), so its line points at `--json` instead.
    #[test]
    fn execute_capture_step_does_not_offer_out() {
        let result = json!({"steps": [{
            "index": 0,
            "tool": "capture_workspace",
            "ok": true,
            "result": {"output": "HEADLESS-1", "width": 2, "height": 1, "format": "png", "data": "AAAA"},
        }], "failed": null});
        let text = render(Verb::Execute, &Value::Null, &result, &Outcome::Default);
        assert!(
            text.starts_with("[0] capture_workspace: captured output"),
            "{text}"
        );
        assert!(!text.contains("--out"), "{text}");
        assert!(text.contains("--json"), "{text}");
    }
}
