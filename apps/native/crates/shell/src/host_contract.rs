//! Platform-independent values exchanged by the editor and its window host.

#[derive(Clone, Debug)]
pub struct Command {
    pub name: String,
    pub args: Vec<serde_json::Value>,
    pub token: Option<u64>,
}

/// Snapshot of an editor window's shell state for menus, toolbar and palette.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MenuState {
    /// Window ▸ Panels: id and title.
    pub panels: Vec<(String, String)>,
    /// Active composition layers offered by the command palette (shared:
    /// equal lists compare by pointer, every frame).
    pub palette_layers: crate::integration::Names,
    pub palette_effects: crate::integration::Names,
    pub open: Vec<String>,
    /// Window ▸ Workspace: id, name, built-in (built-ins first).
    pub workspaces: Vec<(String, String, bool)>,
    pub workspace: String,
    pub sidebar: bool,
    pub inspector: bool,
    pub tool: String,
    /// Commands that cannot run now: menu rows dim, the palette omits them.
    pub disabled: std::collections::BTreeSet<String>,
    /// Local workspace history (undo, redo) while the shell owns focus.
    pub workspace_history: [bool; 2],
    pub interface_history: [bool; 2],
    #[cfg(target_os = "linux")]
    pub project_history: [Option<String>; 2],
    /// Why Add Default Transition is disabled at the current cut.
    pub transition_refusal: Option<String>,
    /// Toggles that are on: their menu rows carry a checkmark.
    pub checked: std::collections::BTreeSet<String>,
    /// Recent projects (library id, name), newest first: the project
    /// name's menu lists them.
    pub recent: Vec<(String, String)>,
}

#[derive(Clone, Default)]
pub(crate) struct NativePanelGeometry {
    pub bodies: Vec<(String, crate::layout::Rect)>,
    pub clips: Vec<(String, crate::layout::Rect)>,
    pub fades: Vec<(String, [f64; 2])>,
}

pub(crate) const TOOLS: [(&str, &str, &str); 8] = [
    ("toolSelect", "cursorarrow", "Select (V)"),
    ("toolAnchor", "scope", "Anchor (Y)"),
    ("toolShape", "square.on.circle", "Shape (Q)"),
    ("toolPen", "pencil.tip", "Pen (G)"),
    #[cfg(target_os = "linux")]
    ("toolText", "textformat", "Text (Ctrl+T)"),
    #[cfg(not(target_os = "linux"))]
    ("toolText", "textformat", "Text (⌘T)"),
    ("toolHand", "hand.raised", "Hand (H)"),
    ("toolZoom", "magnifyingglass", "Zoom (Z)"),
    ("toolRotate", "rotate.right", "Rotate (W)"),
];
