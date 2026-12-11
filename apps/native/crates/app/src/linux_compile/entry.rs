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
use gpui::{AnyWindowHandle, App, AppContext, Entity, Global, WeakEntity, Window};
use std::{cell::RefCell, rc::Rc};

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

/// Routes a window-manager close through the controller's command surface so
/// unsaved-work and kernel session close handling cannot be bypassed.
pub fn install_close_guard(
    host: Rc<RefCell<pm_shell::Host>>,
    window: &mut Window,
    cx: &App,
) {
    window.on_window_should_close(cx, move |_, _| {
        host.borrow().request_close();
        false
    });
}

/// Opens another compile-shell editor window owned by the same kernel,
/// engine, profile and MCP host as the current one. This is the Linux form of
/// the product controller's multi-window handoff: every window has its own
/// controller and shell host, while document state remains kernel-owned.
pub fn open_in_new_window(pending: Pending, cx: &mut App) {
    // Project Library calls here while its controller is already updating.
    // The factory reads that controller for the shared kernel/profile, so it
    // must wait until the caller's update ends.
    cx.defer(move |cx| open_in_new_window_now(pending, cx));
}

fn open_in_new_window_now(pending: Pending, cx: &mut App) {
    let Some(source) = editors(cx).into_iter().next() else {
        crate::error_log::shared(cx)
            .borrow_mut()
            .push("Open", "No editor window is open to receive this project.");
        return;
    };
    let (kernel, engine, profile, electron, mcp) = {
        let source = source.read(cx);
        (
            source.kernel.clone(),
            source.engine.clone(),
            source.profile.clone(),
            source.electron.clone(),
            source.mcp.clone(),
        )
    };
    let entity_slot = Rc::new(RefCell::new(None));
    let opened = {
        let entity_slot = entity_slot.clone();
        pm_shell::linux::open_integrated(
            gpui::WindowOptions::default(),
            move |host, window, cx| {
                install_close_guard(host.clone(), window, cx);
                let entity = cx.new(|cx| {
                    Controller::new(
                        kernel.clone(),
                        engine.clone(),
                        profile.clone(),
                        electron.clone(),
                        mcp.clone(),
                        host,
                        cx,
                    )
                });
                *entity_slot.borrow_mut() = Some(entity.clone());
                Rc::new(crate::session::Bridge(entity)) as Rc<dyn pm_shell::integration::Integration>
            },
            cx,
        )
    };
    match opened {
        Ok(window) => {
            let window: AnyWindowHandle = window.into();
            let entity = entity_slot.borrow().clone();
            if let Some(entity) = entity {
                register(&entity, window, cx);
                entity.update(cx, |controller, cx| controller.initialize(Some(pending), cx));
            }
        }
        Err(error) => {
            let message = format!("Could not open another editor window: {error}");
            crate::error_log::shared(cx)
                .borrow_mut()
                .push("Open", &message);
        }
    }
}

/// Linux has no OS tab groups in this shell; a tab handoff opens its own
/// compile-shell window instead.
pub fn open_in_new_tab(pending: Pending, _leader: u64, cx: &mut App) {
    open_in_new_window(pending, cx);
}
