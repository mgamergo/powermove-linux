//! Synthetic headless UI kit validator, used by the JSX wire tests.
use accesskit::Action;
use pm_design::{Accessibility, Scheme, Tokens};
use pm_surface::{
    Surface,
    kit::{Layout, Panel, focus_order},
};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use std::{
    io::{self, BufRead},
    sync::Arc,
};

#[derive(Deserialize)]
struct Inspection<'a> {
    #[serde(borrow)]
    commit: &'a RawValue,
    appearance: Option<u64>,
    focus: Option<u64>,
}

fn tokens(flags: u64) -> Tokens {
    Tokens::new(
        if flags & 1 == 0 {
            Scheme::Dark
        } else {
            Scheme::Light
        },
        Accessibility {
            increase_contrast: flags & 2 != 0,
            reduce_transparency: flags & 4 != 0,
            reduce_motion: flags & 8 != 0,
        },
    )
}

fn accessibility(panel: &Panel) -> Vec<Value> {
    panel.accessibility.nodes.iter().map(|(id, node)| {
        let actions: Vec<_> = [Action::Focus, Action::Click, Action::Expand, Action::Collapse, Action::SetValue]
            .into_iter().filter(|a| node.supports_action(*a)).map(|a| format!("{a:?}")).collect();
        json!({
            "id": id.0, "role": format!("{:?}", node.role()),
            "label": node.label(), "help": node.description(), "disabled": node.is_disabled(),
            "selected": node.is_selected(), "value": node.value(), "numericValue": node.numeric_value(),
            "toggled": format!("{:?}", node.toggled()), "expanded": node.is_expanded(),
            "children": node.children().iter().map(|id| id.0).collect::<Vec<_>>(),
            "actions": actions, "rowCount": node.row_count(),
        })
    }).collect()
}

fn main() {
    let inspect = std::env::args().any(|arg| arg == "--inspect");
    let mut surface = Surface::default();
    let defaults = tokens(0);
    for line in io::stdin().lock().lines() {
        let line = line.expect("stdin");
        let (commit, appearance, focus) = if inspect {
            let request: Inspection = serde_json::from_str(&line).expect("inspection request");
            (request.commit.get(), request.appearance, request.focus)
        } else {
            (line.as_str(), None, None)
        };
        match surface.apply_json(commit) {
            Ok(wire_diagnostics) => {
                let custom = appearance.map(tokens);
                let panel = Panel::prepare(
                    Arc::new(surface.clone()),
                    custom.as_ref().unwrap_or(&defaults),
                    &Layout::new(),
                    focus,
                    appearance.is_some(),
                );
                let mut response = json!({
                    "accepted": true, "revision": panel.revision,
                    "diagnostics": panel.diagnostics, "wireDiagnostics": wire_diagnostics,
                    "components": panel.components.keys().collect::<Vec<_>>(),
                    "accessibilityNodes": panel.accessibility.nodes.len(),
                    "focusOrder": focus_order(&surface), "nodes": surface.nodes(),
                });
                if inspect {
                    response["ax"] = accessibility(&panel).into();
                }
                println!("{}", pm_surface::inspection_json(response));
            }
            Err(error) => println!(
                "{}",
                json!({"accepted": false, "error": error, "revision": surface.revision()})
            ),
        }
    }
}
