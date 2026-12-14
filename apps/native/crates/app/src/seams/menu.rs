//! Portable menu contract: chrome menus are `pm_shell::MenuEntry` trees
//! shown for a window at a point. `popup` hangs the menu from the control
//! that opened it; `context` opens it at the pointer. Entries carry their
//! command identity, so the menu is fire-and-forget: a choice dispatches
//! the entry's command through the host's command path.
//!
//! The v4 surface menu contract is a different, older shape — rows are
//! `serde_json` values and the caller receives the chosen preorder index
//! (`crate::v4_menu`). macOS keeps constructing those with `v4_native`
//! (NSMenu); on Linux they reduce to entries with
//! `pm_shell::menu::entries_from_options`.
// Seam contracts compile on both platforms ahead of their callers;
// surface migrations consume them in later chunks.
#![allow(dead_code)]

use crate::seams::window::WindowRef;

/// A menu presenter for one window.
pub trait NativeMenu {
    fn popup(&mut self, owner: &WindowRef, entries: Vec<pm_shell::MenuEntry>, at: (f32, f32));
    fn context(&mut self, owner: &WindowRef, entries: Vec<pm_shell::MenuEntry>, at: (f32, f32));
}

/// The Linux presenter: the shell host's context-menu support. Both
/// placements use the host's popup — the host anchors it at the point and
/// dispatches a chosen row's command; dismissal replaces any open menu,
/// as the system menu would.
#[cfg(target_os = "linux")]
pub struct LinuxMenu {
    pub host: std::rc::Rc<std::cell::RefCell<pm_shell::Host>>,
}

#[cfg(target_os = "linux")]
impl NativeMenu for LinuxMenu {
    fn popup(&mut self, _owner: &WindowRef, entries: Vec<pm_shell::MenuEntry>, at: (f32, f32)) {
        self.host.borrow().context_menu(&entries, at.0, at.1);
    }

    fn context(&mut self, owner: &WindowRef, entries: Vec<pm_shell::MenuEntry>, at: (f32, f32)) {
        self.popup(owner, entries, at);
    }
}
