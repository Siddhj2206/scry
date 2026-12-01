//! The MCP **tool catalog**: every registered Control API verb described
//! as an MCP tool, and the per-client choice of **tool surface**.
//!
//! The daemon owns the catalog (`tool_catalog` verb); `scry mcp` is a thin
//! proxy that forwards its client's name and serves whatever comes back.
//! Every verb carries its [`ToolMeta`] in its [`MethodDef`], so the MCP
//! surface cannot fall behind the JSON-RPC one.

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::daemon::{
    guide,
    protocol::ErrorResponse,
    router::{METHODS, MethodDef, Scope},
};

/// MCP metadata a verb registers alongside its handler.
///
/// `params` returns the JSON Schema `properties` object for the verb's own
/// parameters; [`tool`] adds the shared `workspace` property for
/// workspace-scoped verbs and closes the schema with
/// `additionalProperties: false`. `readOnlyHint` comes from the verb's
/// [`Scope`].
#[derive(Clone, Copy)]
pub struct ToolMeta {
    /// Agent-facing description.
    pub description: &'static str,
    /// The verb's own parameter properties (a JSON object).
    pub params: fn() -> Value,
    /// Required parameter names (must exist in `params`).
    pub required: &'static [&'static str],
    /// Repeating the call with the same arguments is a no-op.
    pub idempotent: bool,
    /// The call destroys state (`destructiveHint`).
    pub destructive: bool,
    /// The call reaches outside scry (`openWorldHint`).
    pub open_world: bool,
    /// The surfaces (besides [`Surface::All`]) that list this tool.
    pub on: On,
}

/// Which non-`all` surfaces list a tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum On {
    /// Only the typed surface (the default for a verb).
    Typed,
    /// Only the compact surface (`workspaces`, `execute`).
    Compact,
    /// Both surfaces (`status`).
    Both,
}

/// JSON-schema fragments shared by several verbs' `params`.
pub mod schema {
    use serde_json::{Value, json};

    /// A pointer `button` name (default left).
    pub fn button() -> Value {
        json!({"type": "string", "enum": ["left", "right", "middle", "side", "extra", "forward", "back", "task"], "description": "Pointer button (default left)."})
    }

    /// A `window` id.
    pub fn window(description: &str) -> Value {
        json!({"type": "integer", "minimum": 0, "description": description})
    }

    /// A wait's `timeout_ms`.
    pub fn timeout_ms() -> Value {
        json!({"type": "integer", "minimum": 1, "description": "Give up with TIMEOUT after this many milliseconds (default 30000)."})
    }

    /// An AT-SPI2 bound `deadline_ms`.
    pub fn deadline_ms(description: &str) -> Value {
        json!({"type": "integer", "minimum": 1, "description": description})
    }

    /// A node's `ref`.
    pub fn node_ref() -> Value {
        json!({"type": "string", "description": "The eN ref from get_tree or tree_find."})
    }

    /// The `snapshot` a ref belongs to.
    pub fn snapshot(description: &str) -> Value {
        json!({"type": "integer", "minimum": 0, "description": description})
    }

    /// An `{x, y, window?}` point.
    pub fn point(description: &str) -> Value {
        json!({
            "type": "object",
            "properties": {"x": {"type": "number"}, "y": {"type": "number"}, "window": {"type": "integer", "minimum": 0}},
            "required": ["x", "y"],
            "additionalProperties": false,
            "description": description
        })
    }
}

fn no_params() -> Value {
    json!({})
}

impl ToolMeta {
    /// A parameterless, non-idempotent, non-destructive, closed-world tool.
    pub const fn new(description: &'static str) -> Self {
        Self {
            description,
            params: no_params,
            required: &[],
            idempotent: false,
            destructive: false,
            open_world: false,
            on: On::Typed,
        }
    }

    /// Sets the parameter properties and the required names.
    pub const fn params(
        mut self,
        params: fn() -> Value,
        required: &'static [&'static str],
    ) -> Self {
        self.params = params;
        self.required = required;
        self
    }

    /// Marks the tool idempotent.
    pub const fn idempotent(mut self) -> Self {
        self.idempotent = true;
        self
    }

    /// Marks the tool destructive.
    pub const fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }

    /// Marks the tool open-world.
    pub const fn open_world(mut self) -> Self {
        self.open_world = true;
        self
    }

    /// Lists the tool on the compact surface as well as the typed one.
    pub const fn compact(mut self) -> Self {
        self.on = On::Both;
        self
    }

    /// Lists the tool on the compact surface only.
    pub const fn compact_only(mut self) -> Self {
        self.on = On::Compact;
        self
    }
}

/// Which tools a client sees. Also the CLI's `--tools`/`--surface` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Surface {
    /// One tool per Control API verb.
    Typed,
    /// `status`, `workspaces` and `execute`: the typed verbs run as
    /// `execute` steps.
    Compact,
    /// Every tool on every surface.
    All,
}

impl Surface {
    /// The wire name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Typed => "typed",
            Self::Compact => "compact",
            Self::All => "all",
        }
    }

    /// Whether `def` is a tool on this surface.
    pub fn includes(self, def: &MethodDef) -> bool {
        match (self, def.mcp.on) {
            (Self::All, _) | (_, On::Both) => true,
            (Self::Typed, on) => on == On::Typed,
            (Self::Compact, on) => on == On::Compact,
        }
    }
}

/// Picks the surface for a client: an explicit override wins, any named
/// client gets [`Surface::Typed`], and no client (the CLI, health checks)
/// gets [`Surface::All`]. Per-client defaults belong here.
pub fn select_surface(surface: Option<Surface>, client: Option<&str>) -> Surface {
    if let Some(surface) = surface {
        return surface;
    }
    match client {
        Some(name) if !name.is_empty() => Surface::Typed,
        _ => Surface::All,
    }
}

/// The server instructions for a surface: the [agent guide](guide)
/// rendered for it.
pub fn instructions(surface: Surface) -> String {
    match surface {
        // `all` carries every typed tool, so the typed guide holds.
        Surface::Typed | Surface::All => guide::typed(),
        Surface::Compact => guide::compact(),
    }
}

/// One verb as an MCP tool: `{name, description, inputSchema, annotations}`.
pub fn tool(def: &MethodDef) -> Value {
    let meta = &def.mcp;
    let mut properties = Map::new();
    let mut required: Vec<&str> = Vec::new();
    if matches!(def.scope, Scope::Workspace { .. }) {
        properties.insert(
            "workspace".into(),
            json!({
                "type": "string",
                "description": "The workspace id chosen at workspace_create.",
            }),
        );
        required.push("workspace");
    }
    if let Value::Object(own) = (meta.params)() {
        properties.extend(own);
    }
    required.extend(meta.required.iter().copied());

    let read_only = !def.scope.mutating() && !meta.destructive;
    json!({
        "name": def.name,
        "description": meta.description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        },
        "annotations": {
            "readOnlyHint": read_only,
            "destructiveHint": meta.destructive,
            "idempotentHint": read_only || meta.idempotent,
            "openWorldHint": meta.open_world,
        },
    })
}

/// The catalog for a client: `{surface, instructions, tools}`.
pub fn catalog(surface: Option<Surface>, client: Option<&str>) -> Value {
    let surface = select_surface(surface, client);
    let tools: Vec<Value> = METHODS
        .iter()
        .filter(|def| surface.includes(def))
        .map(tool)
        .collect();
    json!({
        "surface": surface.name(),
        "instructions": instructions(surface),
        "tools": tools,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogParams {
    #[serde(default)]
    client: Option<String>,
    #[serde(default)]
    surface: Option<Surface>,
}

/// `tool_catalog` — the tool surface and instructions for a named client.
pub const TOOL_CATALOG: MethodDef = MethodDef {
    name: "tool_catalog",
    scope: Scope::Daemon { mutating: false },
    run: |call| {
        Box::pin(async move {
            let params: CatalogParams = if call.params.is_null() {
                CatalogParams {
                    client: None,
                    surface: None,
                }
            } else {
                serde_json::from_value(call.params).map_err(ErrorResponse::invalid_params)?
            };
            Ok(catalog(params.surface, params.client.as_deref()))
        })
    },
    mcp: ToolMeta::new(
        "Describe the MCP tool surface and instructions a client sees. \
         Mostly for debugging; MCP clients already receive this at connect time.",
    )
    .params(
        || {
            json!({
                "client": {"type": "string", "description": "MCP clientInfo.name to choose the surface for."},
                "surface": {"type": "string", "enum": ["typed", "compact", "all"], "description": "Force a surface."},
            })
        },
        &[],
    ),
};

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn tools(surface: Option<Surface>, client: Option<&str>) -> Vec<Value> {
        catalog(surface, client)["tools"]
            .as_array()
            .unwrap()
            .clone()
    }

    #[test]
    fn catalog_covers_every_registered_verb_exactly_once() {
        let names: Vec<String> = tools(None, None)
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        let unique: HashSet<&String> = names.iter().collect();
        assert_eq!(unique.len(), names.len(), "duplicate tools: {names:?}");
        let registered: HashSet<String> = METHODS.iter().map(|d| d.name.to_string()).collect();
        assert_eq!(
            unique.into_iter().cloned().collect::<HashSet<_>>(),
            registered
        );
        for verb in ["workspace_create", "status", "get_tree", "tool_catalog"] {
            assert!(names.iter().any(|n| n == verb), "missing {verb}");
        }
    }

    /// Asserts JSON Schema hygiene strict MCP clients rely on.
    fn assert_strict_object(tool: &str, schema: &Value) {
        assert_eq!(schema["type"], "object", "{tool}: {schema}");
        assert_eq!(schema["additionalProperties"], false, "{tool}: {schema}");
        let props = schema["properties"].as_object().expect("properties");
        for name in schema["required"].as_array().into_iter().flatten() {
            assert!(
                props.contains_key(name.as_str().unwrap()),
                "{tool}: required {name} not in properties"
            );
        }
        for (name, prop) in props {
            assert!(
                prop.get("type").is_some_and(Value::is_string),
                "{tool}.{name} needs one type: {prop}"
            );
            if let Some(values) = prop.get("enum") {
                let ty = prop["type"].as_str().unwrap();
                for v in values.as_array().unwrap() {
                    let ok = match ty {
                        "string" => v.is_string(),
                        "integer" => v.is_i64() || v.is_u64(),
                        _ => false,
                    };
                    assert!(ok, "{tool}.{name}: enum value {v} is not {ty}");
                }
            }
            if prop["type"] == "object" && prop.get("properties").is_some() {
                assert_strict_object(&format!("{tool}.{name}"), prop);
            }
        }
    }

    #[test]
    fn every_tool_has_a_strict_schema_and_annotations() {
        for tool in tools(None, None) {
            let name = tool["name"].as_str().unwrap();
            assert!(
                tool["description"].as_str().is_some_and(|d| d.len() > 20),
                "{name}: needs a description"
            );
            assert_strict_object(name, &tool["inputSchema"]);
            for hint in [
                "readOnlyHint",
                "destructiveHint",
                "idempotentHint",
                "openWorldHint",
            ] {
                assert!(
                    tool["annotations"][hint].is_boolean(),
                    "{name}: missing {hint}"
                );
            }
        }
    }

    #[test]
    fn annotations_follow_scope_and_behavior() {
        let all = tools(None, None);
        let hints = |verb: &str| {
            all.iter()
                .find(|t| t["name"] == verb)
                .unwrap_or_else(|| panic!("{verb}"))["annotations"]
                .clone()
        };
        assert_eq!(hints("get_tree")["readOnlyHint"], true);
        assert_eq!(hints("status")["readOnlyHint"], true);
        assert_eq!(hints("click_node")["readOnlyHint"], false);
        assert_eq!(hints("workspace_create")["readOnlyHint"], false);
        assert_eq!(hints("workspace_create")["idempotentHint"], true);
        for destructive in ["workspace_close", "output_remove", "portal_script_clear"] {
            assert_eq!(hints(destructive)["destructiveHint"], true, "{destructive}");
            assert_eq!(hints(destructive)["readOnlyHint"], false, "{destructive}");
        }
        assert_eq!(hints("click")["destructiveHint"], false);
        let open_world: Vec<_> = all
            .iter()
            .filter(|t| t["annotations"]["openWorldHint"] == true)
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(open_world, ["spawn_app"]);
    }

    #[test]
    fn workspace_scoped_tools_require_workspace() {
        let all = tools(None, None);
        for verb in [
            "get_tree",
            "click_node",
            "workspace_close",
            "capture_window",
        ] {
            let tool = all.iter().find(|t| t["name"] == verb).unwrap();
            let required = tool["inputSchema"]["required"].as_array().unwrap();
            assert!(required.contains(&json!("workspace")), "{verb}");
        }
    }

    /// The loop tools' descriptions point at the next step of the agent
    /// guide's inspect → act → verify loop.
    #[test]
    fn loop_tool_descriptions_steer_toward_the_loop() {
        let description = |verb: &str| {
            METHODS
                .iter()
                .find(|def| def.name == verb)
                .unwrap_or_else(|| panic!("{verb} not registered"))
                .mcp
                .description
        };
        let steer: &[(&str, &[&str])] = &[
            ("get_tree", &["tree_find", "click_node", "node_action"]),
            ("tree_find", &["click_node", "node_action", "get_tree"]),
            ("tree_diff", &["verify", "snapshot"]),
            ("click_node", &["STALE_REF", "verify", "tree_diff"]),
            ("node_action", &["STALE_REF", "verify", "tree_diff"]),
            ("wait_for_window", &["never sleep"]),
            ("wait_for_commit", &["never sleep"]),
            ("wait_for_idle", &["never sleep"]),
            ("portal_script_set", &["before"]),
        ];
        for (verb, phrases) in steer {
            let text = description(verb);
            for phrase in *phrases {
                assert!(text.contains(phrase), "{verb}: {text:?} lacks {phrase:?}");
            }
        }
    }

    fn names(surface: Surface) -> Vec<String> {
        tools(Some(surface), None)
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn compact_surface_is_status_workspaces_execute() {
        let compact: HashSet<String> = names(Surface::Compact).into_iter().collect();
        assert_eq!(
            compact,
            HashSet::from(["status", "workspaces", "execute"].map(String::from))
        );
        let typed = names(Surface::Typed);
        assert!(!typed.contains(&"execute".to_string()), "{typed:?}");
        assert!(!typed.contains(&"workspaces".to_string()), "{typed:?}");
        assert!(typed.contains(&"status".to_string()));
        let all = names(Surface::All);
        for name in typed.iter().chain(&names(Surface::Compact)) {
            assert_eq!(
                all.iter().filter(|n| *n == name).count(),
                1,
                "{name} in {all:?}"
            );
        }
        assert_eq!(catalog(Some(Surface::Compact), None)["surface"], "compact");
    }

    #[test]
    fn override_wins_over_client_name() {
        assert_eq!(
            select_surface(Some(Surface::Compact), Some("claude-code")),
            Surface::Compact
        );
        assert_eq!(
            select_surface(Some(Surface::Compact), None),
            Surface::Compact
        );
        let surface: Surface = serde_json::from_value(json!("compact")).unwrap();
        assert_eq!(surface, Surface::Compact);
    }

    #[test]
    fn execute_and_workspaces_annotations() {
        let all = tools(Some(Surface::All), None);
        let hints =
            |verb: &str| all.iter().find(|t| t["name"] == verb).unwrap()["annotations"].clone();
        assert_eq!(hints("execute")["readOnlyHint"], false);
        assert_eq!(hints("execute")["idempotentHint"], false);
        assert_eq!(hints("workspaces")["readOnlyHint"], false);
        assert_eq!(hints("workspaces")["destructiveHint"], true);
    }

    #[test]
    fn named_client_gets_typed_and_no_client_gets_all() {
        assert_eq!(select_surface(None, Some("claude-code")), Surface::Typed);
        assert_eq!(select_surface(None, None), Surface::All);
        assert_eq!(select_surface(None, Some("")), Surface::All);
        assert_eq!(
            select_surface(Some(Surface::All), Some("claude-code")),
            Surface::All
        );
        assert_eq!(select_surface(Some(Surface::Typed), None), Surface::Typed);
        assert_eq!(catalog(None, Some("opencode"))["surface"], "typed");
        assert_eq!(catalog(None, None)["surface"], "all");
        assert!(
            catalog(None, None)["instructions"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
    }
}
