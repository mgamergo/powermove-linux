pub enum Pending {
    File(std::path::PathBuf),
    ReceivedFile(
        std::path::PathBuf,
        std::sync::Arc<dyn crate::seams::file_drop::DropLease>,
    ),
    Library(String),
    Session(pm_kernel::session::SessionHandle),
    /// A project the Project Library's worker already opened.
    Adopt {
        reply: Box<pm_kernel::session::ShellReply>,
        name: String,
        file: Option<std::path::PathBuf>,
        created: bool,
    },
}

use crate::session::Controller;
use gpui::{AnyWindowHandle, App, Entity, Global, WeakEntity};

#[derive(Default)]
struct Entries {
    editors: Vec<(WeakEntity<Controller>, AnyWindowHandle)>,
}
impl Global for Entries {}

/// Called for every controller-backed editor window the shell creates.
pub fn register(controller: &Entity<Controller>, window: AnyWindowHandle, cx: &mut App) {
    let entries = cx.default_global::<Entries>();
    entries
        .editors
        .retain(|(editor, _)| editor.upgrade().is_some());
    entries.editors.push((controller.downgrade(), window));
}

/// The editor in the window with this id, if it is still open.
pub fn editor(window: u64, cx: &App) -> Option<Entity<Controller>> {
    cx.try_global::<Entries>()?
        .editors
        .iter()
        .find(|(_, w)| w.window_id().as_u64() == window)
        .and_then(|(editor, _)| editor.upgrade())
}

/// Every editor window's controller that is still open.
pub fn editors(cx: &App) -> Vec<Entity<Controller>> {
    cx.try_global::<Entries>()
        .map(|entries| {
            entries
                .editors
                .iter()
                .filter_map(|(editor, _)| editor.upgrade())
                .collect()
        })
        .unwrap_or_default()
}

/// Every open editor's controller with its window.
pub fn editor_windows(cx: &App) -> Vec<(Entity<Controller>, AnyWindowHandle)> {
    cx.try_global::<Entries>()
        .map(|entries| {
            entries
                .editors
                .iter()
                .filter_map(|(editor, window)| Some((editor.upgrade()?, *window)))
                .collect()
        })
        .unwrap_or_default()
}

/// New-window creation is outside the Linux compile closure. Record the
/// refusal in the Error Log rather than dropping the project silently.
pub fn open_in_new_window(_pending: Pending, cx: &mut App) {
    crate::error_log::shared(cx).borrow_mut().push(
        "Open",
        "Opening another editor window is outside the Linux compile closure.",
    );
}

/// Linux has no OS tab groups in this shell; this is the same truthful
/// unavailable result as opening another compile-shell window.
pub fn open_in_new_tab(pending: Pending, _leader: u64, cx: &mut App) {
    open_in_new_window(pending, cx);
}
