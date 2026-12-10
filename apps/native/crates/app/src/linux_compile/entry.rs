#[derive(Debug)]
pub enum Pending {
    File(std::path::PathBuf),
    ReceivedFile(std::path::PathBuf, bool),
    Library(String),
    Session(pm_kernel::session::SessionHandle),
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
