//! Linux surface routing identity for the real controller. GPUI entity ids
//! are stable for the lifetime of the controller and need no AppKit window.
use crate::session::Controller;
use gpui::Context;

impl Controller {
    pub fn shell_window_id(&self, cx: &Context<Self>) -> u64 {
        cx.entity_id().as_u64()
    }
}

impl Controller {
    /// Home/library mounting is outside the compile closure.
    pub(crate) fn library(
        &mut self,
        _cx: &mut Context<Self>,
    ) -> Option<gpui::Entity<crate::project_library::ProjectLibrary>> {
        None
    }

    /// Poster rendering requires the macOS render-cache worker, which is
    /// outside this closure. No poster write is claimed.
    pub(crate) fn write_poster(&mut self, _cx: &mut Context<Self>) {}

    /// Settled-frame capture is not exposed by the neutral Linux runtime yet,
    /// so there is no last-frame write to wait for.
    pub(crate) fn keep_last_frame(
        &mut self,
        _deadline: Option<std::time::Duration>,
        _cx: &mut Context<Self>,
    ) -> Option<async_channel::Receiver<()>> {
        None
    }

    pub(crate) fn keep_or_watch_last_frame(&mut self, _cx: &mut Context<Self>) {}

    /// Back to the project behind Home; a window without one keeps Home.
    pub(crate) fn hide_home(&mut self, cx: &mut Context<Self>) {
        self.home = false;
        cx.notify();
    }

    pub(crate) fn home_shown(&self) -> bool {
        self.home
            || (self.session.is_none()
                && !self.opening
                && !self.reopening
                && self.opening_name.is_none()
                && !self.recovery_pending)
    }
}
