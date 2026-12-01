//! The **agent guide**: the one source that teaches agents how to use scry.
//!
//! It renders as the MCP `instructions` of a tool surface (see
//! [`crate::daemon::catalog::instructions`]) and as the agent-guide section
//! of `scry --help`, so the two cannot drift apart. Kept short on purpose:
//! details belong in tool descriptions.
//!
//! The guide is a list of [`Point`]s, one sentence group each. A point is
//! written once per surface rendering; today that is the typed surface (one
//! tool per verb). A compact surface adds its own rendering of each point
//! (the same loop written as `execute` steps) and a matching arm in
//! [`render`].

/// One point of the guide.
#[derive(Debug, Clone, Copy)]
pub struct Point {
    /// The point written for the typed surface, naming typed tools.
    pub typed: &'static str,
}

/// The guide, in reading order.
pub const GUIDE: &[Point] = &[
    Point {
        typed: "scry runs unmodified Wayland apps in isolated, headless workspaces. \
                Read the UI as structure first (the accessibility tree) and pixels second.",
    },
    Point {
        typed: "Create a workspace with workspace_create, launch the app with spawn_app, \
                then wait_for_window until it maps.",
    },
    Point {
        typed: "Inspect with get_tree or tree_find; act on their eN refs with click_node \
                or node_action; verify with tree_diff, wait_for_commit, wait_for_idle or \
                capture_window. A call that returned is not proof that the UI changed.",
    },
    Point {
        typed: "Waits are event-driven: use wait_for_window, wait_for_commit or \
                wait_for_idle, and never sleep.",
    },
    Point {
        typed: "Refs go stale when the UI changes (STALE_REF): take a fresh snapshot. \
                Prefer tree_find and tree_diff over re-reading the full tree.",
    },
    Point {
        typed: "Script the portal response with portal_script_set before triggering a \
                file chooser or URI dialog; portal_history shows what each dialog got.",
    },
    Point {
        typed: "Password fields are redacted in every tree result.",
    },
    Point {
        typed: "Pass `workspace` on every workspace-scoped call. Close the workspaces you \
                created with workspace_close unless they are keepOpen.",
    },
    Point {
        typed: "When something fails, call status: its next_steps explain what to do.",
    },
];

/// The guide written for the typed surface: one point per line.
pub fn typed() -> String {
    GUIDE
        .iter()
        .map(|point| point.typed)
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::daemon::router::METHODS;

    /// Snake_case identifiers in `text` (tool names, field names).
    fn identifiers(text: &str) -> Vec<&str> {
        text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|word| word.contains('_') && word.chars().any(|c| c.is_ascii_lowercase()))
            .collect()
    }

    #[test]
    fn typed_guide_names_only_typed_tools() {
        let tools: HashSet<&str> = METHODS.iter().map(|def| def.name).collect();
        // Result fields the guide may name that are not tools.
        let fields = ["next_steps"];
        let guide = typed();
        for word in identifiers(&guide) {
            assert!(
                tools.contains(word) || fields.contains(&word),
                "guide names {word:?}, which is not a typed tool:\n{guide}"
            );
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
