//! The native tool surface extends the pinned catalog. Keep the original and
//! the tagged contracts available for compatibility checks.
use crate::{Error, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::OnceLock};

#[derive(Deserialize)]
struct Replacements {
    tools: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NativeOptions {
    overlays: HashMap<String, ToolOptions>,
    command_fields: serde_json::Map<String, Value>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct ToolOptions {
    note: Option<String>,
    description_suffix: String,
    properties: serde_json::Map<String, Value>,
}

pub fn catalog() -> &'static Value {
    static VALUE: OnceLock<Value> = OnceLock::new();
    VALUE.get_or_init(|| {
        let mut value: Value =
            serde_json::from_str(include_str!("../fixtures/catalog-main-c7f46a056.json"))
                .expect("frozen catalog");
        let tools = value["tools"].as_array_mut().unwrap();
        for source in [
            include_str!("../fixtures/studio3d-native-catalog.json"),
            include_str!("../fixtures/project-native-catalog.json"),
            include_str!("../fixtures/media-native-catalog.json"),
            include_str!("../fixtures/viewer-handles-native-catalog.json"),
            include_str!("../fixtures/extension-session-native-catalog.json"),
        ] {
            let group: Replacements = serde_json::from_str(source).expect("native tool contracts");
            for replacement in group.tools {
                let tool = tools
                    .iter_mut()
                    .find(|t| t["name"] == replacement["name"])
                    .expect("native replacement must target a pinned tool");
                *tool = replacement;
            }
        }
        // The frozen catalog predates the retirement of agent project notes.
        tools.retain(|tool| tool["name"] != "project_memory");
        for tool in tools.iter_mut() {
            let description = tool["description"].as_str().unwrap_or_default();
            let guidance = match tool["name"].as_str() {
                Some("get_project_state") => description
                    .trim_start_matches(
                        "Honor the project memory index (goal, rules, open items and latest decisions); use project_memory for details. ",
                    )
                    .to_owned(),
                Some("edit_layer_strips") => description.replace(
                    "Locks and protected hand edits are respected; locked layers must be unlocked in the editor.",
                    "To unlock a layer, first send a state patch containing only locked: false.",
                ),
                _ => continue,
            };
            tool["description"] = json!(guidance);
        }
        let mut options: NativeOptions =
            serde_json::from_str(include_str!("../fixtures/native-options.json"))
                .expect("native tool options");
        for tool in tools {
            let name = tool["name"].as_str().unwrap();
            let composition = COMPOSITION_TOOLS.contains(&name);
            let captions = name == "generate_captions";
            let is_project_state = name == "get_project_state";
            let is_apply_commands = name == "apply_commands";
            let overlay = options.overlays.remove(name);
            let properties = tool["inputSchema"]["properties"].as_object_mut().unwrap();
            if composition {
                properties.insert("compositionId".into(), json!({
                    "type":"string", "minLength":1,
                    "description":"Target composition ID from get_project_state.compositions. Omit for the open composition. Does not navigate the editor."
                }));
            }
            if is_project_state {
                properties.insert("comments".into(), json!({
                    "type":"boolean",
                    "description":"Also return commentThreads: every comment thread of the project, open and resolved, with its messages."
                }));
            }
            if captions {
                let presets: Vec<_> = pm_captions::caption_presets().iter().map(|p| &p.id).collect();
                properties["style"]["enum"] = json!(presets);
            }
            if let Some(overlay) = overlay {
                properties.extend(overlay.properties);
                let description = tool["description"].as_str().unwrap();
                let prefix = overlay
                    .note
                    .map(|note| format!("{note}\n\n"))
                    .unwrap_or_default();
                let suffix = if is_apply_commands {
                    overlay
                        .description_suffix
                        .replace(
                            "neither opens it;",
                            "neither opens it (open_composition {target} does);",
                        )
                        .replace(
                            " Use add_marker only when requested or when a few sparse structural cues would help.",
                            "",
                        )
                } else {
                    overlay.description_suffix
                };
                tool["description"] = Value::String(format!("{prefix}{description}{suffix}"));
            }
        }
        assert!(
            options.overlays.is_empty(),
            "native options must target pinned tools"
        );

        let commands = value["commandFields"].as_object_mut().unwrap();
        for (command, fields) in options.command_fields {
            let target = commands
                .entry(command)
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .unwrap();
            let Value::Array(fields) = fields else {
                panic!("command fields must be arrays")
            };
            target.extend(fields);
        }
        // The frozen catalog predates the removal of composition markers.
        commands.remove("add_marker");
        commands.remove("remove_marker");
        commands.insert(
            "group_layers".into(),
            json!(["type", "targets", "name", "smartControls"]),
        );
        commands.insert(
            "set_smart_controls".into(),
            json!(["type", "target", "controls"]),
        );
        commands.insert(
            "stretch_smart_group".into(),
            json!(["type", "target", "factor"]),
        );
        commands.insert(
            "add_svg".into(),
            json!(["type", "svg", "name", "from", "duration", "position", "scale"]),
        );
        commands.insert(
            "reply_comment".into(),
            json!(["type", "comment", "text"]),
        );
        commands.insert(
            "set_comment_status".into(),
            json!(["type", "comment", "status"]),
        );
        commands.insert("open_composition".into(), json!(["type", "target"]));
        value["app"].as_array_mut().unwrap().extend(
            ["panel_begin", "panel_build", "export_project"].map(Value::from),
        );
        value
    })
}

pub fn legacy_catalog() -> &'static Value {
    static LEGACY: OnceLock<Value> = OnceLock::new();
    LEGACY.get_or_init(|| {
        serde_json::from_str(include_str!("../fixtures/catalog-v1.2.0.json"))
            .expect("legacy catalog")
    })
}
pub fn tools() -> &'static Vec<Value> {
    catalog()["tools"].as_array().unwrap()
}
pub fn spec(name: &str) -> Option<&'static Value> {
    callable_tools().find(|t| t["name"] == name)
}
pub(crate) fn callable_tools() -> impl Iterator<Item = &'static Value> {
    tools().iter().chain(native_tools())
}
/// Complete callable catalog, including legacy tools omitted from tools/list.
pub fn served_tools() -> Vec<Value> {
    callable_tools().cloned().collect()
}
/// Tools the native app serves beside the pinned main catalog (which they
/// are not part of): the window's commands, by id.
pub fn native_tools() -> &'static Vec<Value> {
    static NATIVE: OnceLock<Vec<Value>> = OnceLock::new();
    NATIVE.get_or_init(|| {
        let mut tools: Vec<Value> =
            serde_json::from_str(include_str!("../fixtures/native-tools.json"))
                .expect("native tools");
        let mut lab: Value =
            serde_json::from_str(include_str!("../fixtures/effect-lab-native-tool.json"))
                .expect("native effect lab tool");
        if cfg!(target_os = "linux") {
            lab["description"] = Value::String(lab["description"].as_str().unwrap().replace(
                "a built-in, installed, or staged effect",
                "a built-in effect on Linux",
            ));
            lab["inputSchema"]["properties"]
                .as_object_mut()
                .unwrap()
                .remove("extensionId");
        }
        tools.push(lab);
        tools
    })
}

pub fn permits(subset: &str, name: &str) -> bool {
    if name == "render_effect_lab" {
        return matches!(subset, "app" | "inspection");
    }
    // An app run changes its window's interface and checks it there; the app
    // refuses a window with a project open.
    if subset == "app" && ["panel_begin", "panel_build", "capture_panel"].contains(&name) {
        return true;
    }
    catalog()[subset]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n == name)
}
/// Every public tool name, run_script included: in-app runs are allowed
/// these, so they reach scripts as every other agent does.
pub fn names() -> Vec<String> {
    let mut names: Vec<String> = tools()
        .iter()
        .chain(native_tools())
        .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
        .collect();
    names.push(crate::script::TOOL.to_owned());
    names
}
/// What an internal Editor run may call: inspection, plus edits that go through
/// its own session, so the provider's shell and files stay out of reach.
pub fn composition_names() -> Vec<String> {
    const EDITS: &[&str] = &[
        crate::script::TOOL,
        "start_session",
        "finish_session",
        "rollback_changes",
        "select_layers",
        "apply_commands",
        "edit_layer_strips",
        "edit_video",
        "edit_3d",
        "update_svg_from_file",
        "fork_builtin_extension",
        "stage_fork_rebase",
        "publish_extensions",
        "panel_begin",
        "panel_build",
    ];
    names()
        .into_iter()
        .filter(|name| permits("inspection", name) || EDITS.contains(&name.as_str()))
        .collect()
}
pub fn validate(name: &str, args: &Value) -> Result<()> {
    let schema =
        &spec(name).ok_or_else(|| Error::invalid(format!("Unknown tool: {name}")))?["inputSchema"];
    validate_value(schema, args, "arguments")
}
/// Arguments against a tool listing's own schema (one outside the catalog).
pub fn validate_schema(schema: &Value, args: &Value) -> Result<()> {
    validate_value(schema, args, "arguments")
}
fn validate_value(s: &Value, v: &Value, path: &str) -> Result<()> {
    // The error says what the schema takes, so the next call can be right.
    let bad = || Error::invalid(format!("Invalid {path}: expected {}", expected(s)));
    if let Some(variants) = s["oneOf"].as_array()
        && variants
            .iter()
            .filter(|s| validate_value(s, v, path).is_ok())
            .count()
            != 1
    {
        // An object naming one variant's `type` gets that variant's error.
        if let Some(kind) = v.get("type").filter(|t| t.is_string())
            && let Some(variant) = variants
                .iter()
                .find(|s| s["properties"]["type"]["enum"] == json!([kind]))
        {
            validate_value(variant, v, path)?;
        }
        return Err(bad());
    }
    let matches = |t: &str| match t {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        "number" => v.is_number(),
        "integer" => v.as_f64().is_some_and(|n| n.fract() == 0.0),
        _ => false,
    };
    if let Some(t) = s["type"].as_str() {
        if !matches(t) {
            return Err(bad());
        }
    } else if let Some(ts) = s["type"].as_array()
        && !ts.iter().any(|t| t.as_str().is_some_and(matches))
    {
        return Err(bad());
    }
    if let Some(values) = s["enum"].as_array()
        && !values.contains(v)
    {
        return Err(bad());
    }
    if let Some(o) = v.as_object() {
        if let Some(required) = s["required"].as_array() {
            for k in required {
                let k = k.as_str().unwrap();
                if !o.contains_key(k) {
                    return Err(Error::invalid(format!(
                        "Missing {path}.{k}: expected {}",
                        expected(&s["properties"][k])
                    )));
                }
            }
        }
        for (k, value) in o {
            if let Some(child) = s["properties"].get(k) {
                validate_value(child, value, &format!("{path}.{k}"))?;
            } else if s["additionalProperties"] == false {
                return Err(Error::invalid(format!(
                    "Unknown {path}.{k}: expected {}",
                    expected(s)
                )));
            }
        }
    }
    if let Some(a) = v.as_array() {
        if s["minItems"].as_u64().is_some_and(|n| a.len() < n as usize)
            || s["maxItems"].as_u64().is_some_and(|n| a.len() > n as usize)
        {
            return Err(bad());
        }
        if s["uniqueItems"] == true && a.iter().enumerate().any(|(i, v)| a[..i].contains(v)) {
            return Err(bad());
        }
        for (i, value) in a.iter().enumerate() {
            if s.get("items").is_some() {
                validate_value(&s["items"], value, &format!("{path}[{i}]"))?;
            }
        }
    }
    if let Some(t) = v.as_str() {
        let len = t.encode_utf16().count(); // JSON Schema as consumed by the shipped JS host.
        if s["minLength"].as_u64().is_some_and(|n| len < n as usize)
            || s["maxLength"].as_u64().is_some_and(|n| len > n as usize)
        {
            return Err(bad());
        }
        if let Some(p) = s["pattern"].as_str()
            && !regex::Regex::new(p).map_err(|_| bad())?.is_match(t)
        {
            return Err(bad());
        }
    }
    if let Some(n) = v.as_f64()
        && (s["minimum"].as_f64().is_some_and(|b| n < b)
            || s["maximum"].as_f64().is_some_and(|b| n > b)
            || s["exclusiveMinimum"].as_f64().is_some_and(|b| n <= b))
    {
        return Err(bad());
    }
    Ok(())
}

/// A schema in a line: `{type: "solid", color}` for an object (optional
/// keys end in `?`), `one of …` for variants and enums, else the type and
/// its bounds.
fn expected(s: &Value) -> String {
    if let Some(variants) = s["oneOf"].as_array() {
        let each = variants.iter().map(expected).collect::<Vec<_>>();
        return format!("one of {}", each.join(" | "));
    }
    if let Some(values) = s["enum"].as_array() {
        let each = values.iter().map(Value::to_string).collect::<Vec<_>>();
        return format!("one of {}", each.join(", "));
    }
    if let Some(properties) = s["properties"].as_object() {
        let required = s["required"].as_array().cloned().unwrap_or_default();
        let fields = properties
            .iter()
            .map(|(k, p)| match p["enum"].as_array().map(Vec::as_slice) {
                Some([only]) => format!("{k}: {only}"),
                _ if required.contains(&json!(k)) => k.clone(),
                _ => format!("{k}?"),
            })
            .collect::<Vec<_>>();
        return format!("{{{}}}", fields.join(", "));
    }
    let kind = match &s["type"] {
        Value::String(t) => t.clone(),
        Value::Array(ts) => ts
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" or "),
        _ => "a value".into(),
    };
    let mut out = kind;
    let bound = |a: &str, b: &str| match (s[a].as_f64(), s[b].as_f64()) {
        (Some(lo), Some(hi)) => Some(format!("{lo} to {hi}")),
        (Some(lo), None) => Some(format!("at least {lo}")),
        (None, Some(hi)) => Some(format!("at most {hi}")),
        (None, None) => None,
    };
    if let Some(range) = bound("minimum", "maximum") {
        out += &format!(" from {range}");
    }
    if let Some(range) = bound("minLength", "maxLength") {
        out += &format!(" of {range} characters");
    }
    if let Some(range) = bound("minItems", "maxItems") {
        out += &format!(" with {range} items");
    }
    if let Some(pattern) = s["pattern"].as_str() {
        out += &format!(" matching {pattern}");
    }
    out
}

/// Tools with concrete bodies/adapters. HOST_BACKED tools need an injected
/// native worker capabilities; without them they still fail explicitly.
pub const IMPLEMENTED: &[&str] = &[
    "list_projects",
    "create_project",
    "open_project",
    "start_session",
    "finish_session",
    "manage_project",
    "save_project",
    "export_project",
    "get_project_state",
    "get_timeline",
    "select_layers",
    "apply_commands",
    "edit_layer_strips",
    "rollback_changes",
    "get_panel_layout",
    "inspect_creative_workspace",
    "inspect_creative_extension",
    "get_3d_scene",
    "edit_3d",
    "check_project",
    "list_media",
    "manage_media",
    "edit_video",
    "render_frames",
    "probe_media",
    "sample_media_frames",
    "media_contact_sheet",
    "media_waveform",
    "export_video",
    "export_status",
    "export_captions",
    "transcribe_media",
    "generate_captions",
    "import_media",
    "replace_media",
    "import_media_to_timeline",
    "update_svg_from_file",
    "thread_list",
    "thread_read",
    "validate_effect",
    "fork_builtin_extension",
    "stage_fork_rebase",
    "publish_extensions",
    "store_search",
    "store_extension",
    "store_source",
    "open_panel",
    "get_panel_state",
    "interact_panel",
    "capture_panel",
    "computer_use_panel",
    "panel_begin",
    "panel_build",
    "set_panel_layout",
    "get_workspace_state",
    "thread_launch",
    "thread_send",
    "thread_cancel",
];
pub fn backing(name: &str) -> &'static str {
    match name {
        "start_session" | "finish_session" | "rollback_changes" => {
            "kernel history marks, guarded restore and squash; isolated workspace"
        }
        "get_project_state" | "get_timeline" | "select_layers" | "apply_commands" => {
            "pm-kernel document/commands/selection"
        }
        "edit_layer_strips" => "pm-kernel timing/layers and atomic id-keyed operations",
        "list_projects" | "create_project" | "open_project" | "manage_project" | "save_project" => {
            "pm-kernel library/shell/PMV writer"
        }
        "render_frames"
        | "export_video"
        | "probe_media"
        | "sample_media_frames"
        | "media_contact_sheet"
        | "media_waveform"
        | "transcribe_media" => "engine-service/media jobs",
        "validate_effect" => "native effect registration checks and pm-glsl compilation",
        "get_panel_layout" => "pm-kernel saved workspace and winning panel registrations",
        "set_panel_layout" => {
            "workspace editing state and external workspace Undo/Redo continuation host"
        }
        "get_workspace_state" => {
            "macOS shell viewport, renderer diagnostics, projects-screen state and full extension-health records"
        }
        "capture_panel" => {
            "macOS registered panel renderer, encoded pixels and stable capture target validation"
        }
        "computer_use_panel" => {
            "macOS panel input/capture host, observed pixel bounds and stable target validation"
        }
        "open_panel" | "get_panel_state" | "interact_panel" => {
            "macOS shell/remote-DOM panel host, fresh semantic refs and stable element IDs"
        }
        "store_search" | "store_extension" | "store_source" => {
            "native Store same-origin bounded HTTP transport (search/detail/release/tree/file)"
        }
        n if n.starts_with("store_") => {
            "Store install/publish host: verified artifacts, durable StoreKernel, permission/trust, provenance, local-tree hashes and native publish confirmation"
        }
        "get_3d_scene" | "check_project" => {
            "pm-kernel evaluated composition/3D/source-timing queries and optional live media registry"
        }
        "edit_video" => "pm-kernel guarded id-keyed layer edits and source-aware timing adapter",
        "export_captions" => "native caption text exporter",
        "edit_3d" => "pm-scene3d and guarded kernel Studio document commands",
        "generate_captions" => "kernel caption commands and transcription runtime",
        "list_media" => {
            "pm-kernel asset/folder/reference snapshot and optional live media registry"
        }
        "manage_media" => "pm-kernel guarded asset/folder edits and native media Undo",
        "replace_media" | "import_media" | "import_media_to_timeline" | "update_svg_from_file" => {
            "durable media import/version service: verified bytes, fingerprints, retained versions and native Undo"
        }
        "fork_builtin_extension" | "stage_fork_rebase" | "publish_extensions" => {
            "the app's extension host: shipped built-in sources, native compiler, isolated activation and reload"
        }
        "inspect_creative_workspace" | "inspect_creative_extension" => {
            "creative-app inventory service"
        }
        _ => "agent runtime, user MCP servers and scripting sandbox",
    }
}

/// Tools whose model and timeline are relative to a composition.
pub const COMPOSITION_TOOLS: &[&str] = &[
    "get_project_state",
    "apply_commands",
    "render_frames",
    "check_project",
    "select_layers",
    "edit_layer_strips",
    "edit_video",
    "edit_3d",
    "get_timeline",
    "get_3d_scene",
    "export_captions",
    "export_video",
    "generate_captions",
    "import_media_to_timeline",
    "media_waveform",
    "transcribe_media",
    "sample_media_frames",
    "media_contact_sheet",
];
#[cfg(test)]
mod panel_build_tools_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn panel_build_is_discoverable_and_validates_progress() {
        assert!(names().iter().any(|n| n == "panel_begin"));
        assert!(permits("app", "panel_begin"));
        assert!(!permits("inspection", "panel_begin"));
        assert!(validate("panel_begin", &json!({"title":"Grade", "placement":{"beside":"inspector"}, "planned":[{"kind":"slider","label":"Exposure"}]})).is_ok());
        assert!(
            validate(
                "panel_build",
                &json!({"build_id":"build", "event":"commit", "row":1})
            )
            .is_ok()
        );
        assert!(
            validate(
                "panel_build",
                &json!({"build_id":"build", "event":"pretend"})
            )
            .is_err()
        );
        assert!(
            validate(
                "panel_build",
                &json!({"build_id":"build", "event":"commit", "row":-1})
            )
            .is_err()
        );
    }

    /// A missing argument says what it takes (w188: create_project without
    /// a name answered only "Missing arguments.name"; open_project's
    /// recovery sent as a bare string named no shape).
    #[test]
    fn a_missing_or_wrong_argument_says_what_it_takes() {
        let message = |tool: &str, args: Value| validate(tool, &args).unwrap_err().message;
        assert_eq!(
            message("create_project", json!({})),
            "Missing arguments.name: expected string of 1 to 120 characters"
        );
        let recovery = message(
            "open_project",
            json!({"projectId":"P1","recovery":"recover"}),
        );
        assert!(
            recovery.starts_with("Invalid arguments.recovery: expected {ticket, decision}"),
            "{recovery}"
        );
    }
}
