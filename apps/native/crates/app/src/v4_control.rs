//! The v4 UI-kit control contract: the portable vocabulary everywhere
//! (`pm_shell::control`), plus the AppKit control host on macOS
//! (`pm_shell::native_control`, which re-exports the same vocabulary).
// The portable contract surface, re-exported on Linux ahead of its callers.
#[allow(unused_imports)]
pub use pm_shell::control::*;
pub use pm_shell::native_control::*;

use pm_surface::kit::Component;
use serde_json::{Value, json};

/// A pop-up's rows, with the checkmarks its kit metadata carries (the
/// frozen option shape has only `v`, `label` and `disabled`).
fn native_options(node: &pm_surface::Node) -> Vec<Value> {
    let mut options = node
        .props
        .get("options")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let menu = node
        .props
        .get("metadata")
        .and_then(|m| m.get("pmKit"))
        .and_then(|m| m.get("menu"))
        .and_then(Value::as_array);
    if let Some(menu) = menu {
        for option in options.iter_mut().filter(|o| o.is_object()) {
            let row = menu
                .iter()
                .find(|m| m.get("v").is_some() && m.get("v") == option.get("v"));
            // A row's checkmark and its second line (the menu item subtitle).
            for key in ["checked", "detail"] {
                if let (Some(value), Some(o)) = (
                    row.and_then(|m| m.get(key)).cloned(),
                    option.as_object_mut(),
                ) {
                    o.insert(key.into(), value);
                }
            }
        }
    }
    options
}
/// A native control's rows: a pop-up's options, or a slider's one range.
pub(crate) fn control_options(kind: Kind, node: &pm_surface::Node) -> Vec<Value> {
    if !matches!(kind, Kind::Slider) {
        return native_options(node);
    }
    let n = |k: &str| node.props.get(k).and_then(Value::as_f64);
    let log = node
        .props
        .get("metadata")
        .and_then(|m| m.get("pmKit"))
        .and_then(|m| m.get("log"))
        == Some(&Value::Bool(true));
    vec![
        json!({"min":n("min").unwrap_or(0.),"max":n("max").unwrap_or(1.),"step":n("step").unwrap_or(0.),"log":log}),
    ]
}
pub(crate) fn control_kind(panel: &str, node: &pm_surface::Node) -> Option<Kind> {
    match Component::of(node) {
        Some(Component::PopUpButton)
            if node.props.get("metadata").and_then(|m| m.get("manualMenu"))
                == Some(&Value::Bool(true)) =>
        {
            Some(Kind::PopupTrigger)
        }
        Some(Component::PopUpButton) => Some(Kind::Popup),
        Some(Component::Checkbox | Component::Toggle) => Some(Kind::Checkbox),
        Some(Component::Switch) => Some(Kind::Switch),
        Some(Component::SegmentedControl) => Some(Kind::Segmented),
        Some(Component::PushButton) => Some(Kind::Push),
        // A text field its panel marks as a search (`metadata.search`).
        Some(Component::TextField)
            if node.props.get("metadata").and_then(|m| m.get("search"))
                == Some(&Value::Bool(true)) =>
        {
            Some(Kind::Search)
        }
        Some(Component::Slider) => Some(Kind::Slider),
        // A colour well its panel marks native (Settings).
        Some(Component::ColourWell)
            if node.props.get("metadata").and_then(|m| m.get("native"))
                == Some(&Value::Bool(true)) =>
        {
            Some(Kind::Well)
        }
        Some(Component::ToolbarItem)
            if crate::v4_compile::PanelSpec::of(panel).export_surface
                && node
                    .props
                    .get("metadata")
                    .and_then(|m| m.get("export"))
                    .and_then(|m| m.get("nativeControl"))
                    .and_then(Value::as_str)
                    == Some("NSButton") =>
        {
            Some(Kind::Push)
        }
        _ => None,
    }
}
