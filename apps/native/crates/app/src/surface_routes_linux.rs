//! Linux surface routing identity for the real controller. GPUI entity ids
//! are stable for the lifetime of the controller and need no AppKit window.
use crate::session::Controller;
use gpui::Context;

impl Controller {
    pub fn shell_window_id(&self, cx: &Context<Self>) -> u64 {
        cx.entity_id().as_u64()
    }
}
