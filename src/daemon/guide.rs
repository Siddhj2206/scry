//! The **agent guide**: the one source that teaches agents how to use scry.
//!
//! It renders as the MCP `instructions` of a tool surface (see
//! [`crate::daemon::catalog::instructions`]) and as the agent-guide section
//! of `scry --help`, so the two cannot drift apart. Kept short on purpose:
//! details belong in tool descriptions.
//!
//! The guide is a list of [`Point`]s, one sentence group each. A point is
//! written once per surface rendering: the typed surface (one tool per
//! verb) and the compact surface (the same loop written as `execute`
//! steps).

/// One point of the guide, written once per surface.
#[derive(Debug, Clone, Copy)]
pub struct Point {
    /// The point written for the typed surface, naming typed tools.
    pub typed: &'static str,
    /// The point written for the compact surface: it names only `status`,
    /// `workspaces` and `execute` as tools, and writes each typed tool as
    /// an execute step, `{"tool":"get_tree"}`.
    pub compact: &'static str,
}

/// The guide, in reading order.
pub const GUIDE: &[Point] = &[
    Point {
        typed: "scry runs unmodified Wayland apps in isolated, headless workspaces. \
                Read the UI as structure first (the accessibility tree) and pixels second.",
        compact: "scry runs unmodified Wayland apps in isolated, headless workspaces. \
                  Read the UI as structure first (the accessibility tree) and pixels second. \
                  You have three tools: status, workspaces and execute. execute runs an \
                  ordered batch of steps, each an object with `tool` (a scry tool name) and \
                  `args` (its arguments), and stops at the first failing step.",
    },
    Point {
        typed: "Create a workspace with workspace_create, launch the app with spawn_app, \
                then wait_for_window until it maps.",
        compact: "Create a workspace with workspaces (action \"create\"), then launch the app \
                  and wait for it in one execute: a {\"tool\":\"spawn_app\"} step, then a \
                  {\"tool\":\"wait_for_window\"} step.",
    },
    Point {
        typed: "Inspect with get_tree or tree_find; act on their eN refs with click_node \
                or node_action; verify with tree_diff, wait_for_commit, wait_for_idle or \
                capture_window. A call that returned is not proof that the UI changed.",
        compact: "Inspect with a {\"tool\":\"get_tree\"} or {\"tool\":\"tree_find\"} step; act \
                  on their eN refs with {\"tool\":\"click_node\"} or {\"tool\":\"node_action\"} \
                  steps; verify with {\"tool\":\"tree_diff\"}, {\"tool\":\"wait_for_commit\"}, \
                  {\"tool\":\"wait_for_idle\"} or {\"tool\":\"capture_window\"} steps. Refs \
                  come from a step's result, so inspect in one execute, then act and verify \
                  in the next. A step that returned is not proof that the UI changed.",
    },
    Point {
        typed: "Waits are event-driven: use wait_for_window, wait_for_commit or \
                wait_for_idle, and never sleep.",
        compact: "Waits are event-driven: use {\"tool\":\"wait_for_window\"}, \
                  {\"tool\":\"wait_for_commit\"} or {\"tool\":\"wait_for_idle\"} steps, and \
                  never sleep.",
    },
    Point {
        typed: "Refs go stale when the UI changes (STALE_REF): take a fresh snapshot. \
                Prefer tree_find and tree_diff over re-reading the full tree.",
        compact: "Refs go stale when the UI changes (STALE_REF): take a fresh snapshot. \
                  Prefer {\"tool\":\"tree_find\"} and {\"tool\":\"tree_diff\"} steps over \
                  re-reading the full tree.",
    },
    Point {
        typed: "Script the portal response with portal_script_set before triggering a \
                file chooser or URI dialog; portal_history shows what each dialog got.",
        compact: "Script the portal response with a {\"tool\":\"portal_script_set\"} step \
                  before the step that triggers a file chooser or URI dialog; a \
                  {\"tool\":\"portal_history\"} step shows what each dialog got.",
    },
    Point {
        typed: "Password fields are redacted in every tree result.",
        compact: "Password fields are redacted in every tree result.",
    },
    Point {
        typed: "Pass `workspace` on every workspace-scoped call. Close the workspaces you \
                created with workspace_close unless they are keepOpen.",
        compact: "Pass `workspace` in the args of every workspace-scoped step. Close the \
                  workspaces you created with workspaces (action \"close\") unless they are \
                  keepOpen.",
    },
    Point {
        typed: "When something fails, call status: its next_steps explain what to do.",
        compact: "When something fails, call status: its next_steps explain what to do.",
    },
];

/// The guide written for the typed surface: one point per line.
pub fn typed() -> String {
    render(|point| point.typed)
}

/// The guide written for the compact surface: one point per line.
pub fn compact() -> String {
    render(|point| point.compact)
}

/// One line per point, written by `pick`.
fn render(pick: fn(&Point) -> &'static str) -> String {
    GUIDE.iter().map(pick).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::daemon::catalog::{self, Surface};

    /// Snake_case identifiers in `text` (tool names, field names).
    fn identifiers(text: &str) -> Vec<&str> {
        text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|word| word.contains('_') && word.chars().any(|c| c.is_ascii_lowercase()))
            .collect()
    }

    /// The tool names a surface lists.
    fn surface_tools(surface: Surface) -> HashSet<String> {
        catalog::catalog(Some(surface), None)["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_string())
            .collect()
    }

    /// Result fields and step-object keys the guide may name that are not
    /// tools.
    const FIELDS: &[&str] = &["next_steps"];

    /// `{"tool":"<name>"}` step names in `text`, and `text` without them.
    fn split_steps(text: &str) -> (Vec<&str>, String) {
        const OPEN: &str = "{\"tool\":\"";
        let mut steps = Vec::new();
        let mut rest = String::new();
        let mut text = text;
        while let Some(start) = text.find(OPEN) {
            rest.push_str(&text[..start]);
            let after = &text[start + OPEN.len()..];
            let end = after.find('"').expect("closed step name");
            steps.push(&after[..end]);
            text = &after[end..];
        }
        rest.push_str(text);
        (steps, rest)
    }

    #[test]
    fn each_surface_guide_names_only_its_own_tools() {
        for surface in [Surface::Typed, Surface::Compact] {
            let tools = surface_tools(surface);
            let guide = catalog::instructions(surface);
            let (steps, prose) = split_steps(&guide);
            for word in identifiers(&prose) {
                assert!(
                    tools.contains(word) || FIELDS.contains(&word),
                    "{surface:?} guide names {word:?}, which is not one of its tools:\n{guide}"
                );
            }
            // Step names (only the compact guide has any) are typed tools
            // an `execute` step can run.
            let typed = surface_tools(Surface::Typed);
            for step in steps {
                assert!(typed.contains(step), "step {step:?} is not a typed tool");
            }
        }
    }

    #[test]
    fn compact_guide_teaches_the_loop_as_execute_steps() {
        let guide = compact();
        let (steps, prose) = split_steps(&guide);
        for tool in ["status", "workspaces", "execute"] {
            assert!(
                identifiers(&prose).contains(&tool) || prose.contains(tool),
                "{tool}"
            );
        }
        for step in [
            "spawn_app",
            "wait_for_window",
            "get_tree",
            "tree_find",
            "click_node",
            "node_action",
            "tree_diff",
            "wait_for_commit",
            "wait_for_idle",
            "capture_window",
            "portal_script_set",
        ] {
            assert!(
                steps.contains(&step),
                "compact guide lacks step {step}:\n{guide}"
            );
        }
        for phrase in ["never sleep", "stale", "redacted", "keepOpen", "next_steps"] {
            assert!(guide.contains(phrase), "guide lacks {phrase:?}:\n{guide}");
        }
    }

    #[test]
    fn typed_guide_teaches_the_inspect_act_verify_loop() {
        let guide = typed();
        for tool in [
            "workspace_create",
            "get_tree",
            "tree_find",
            "click_node",
            "node_action",
            "tree_diff",
            "wait_for_window",
            "wait_for_commit",
            "wait_for_idle",
            "capture_window",
            "portal_script_set",
            "workspace_close",
            "status",
        ] {
            assert!(
                identifiers(&guide).contains(&tool) || guide.contains(tool),
                "guide does not name {tool}:\n{guide}"
            );
        }
        for phrase in ["never sleep", "stale", "redacted", "keepOpen", "next_steps"] {
            assert!(guide.contains(phrase), "guide lacks {phrase:?}:\n{guide}");
        }
    }
}
