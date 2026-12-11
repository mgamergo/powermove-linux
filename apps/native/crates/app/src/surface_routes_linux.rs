//! Linux surface routing identity for the real controller. GPUI entity ids
//! are stable for the lifetime of the controller and need no AppKit window.
use crate::session::Controller;
use gpui::{Context, prelude::*};

impl Controller {
    pub fn shell_window_id(&self, cx: &Context<Self>) -> u64 {
        cx.entity_id().as_u64()
    }
}

impl Controller {
    /// The real Linux Home surface, mounted lazily for this controller.
    pub(crate) fn library(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Entity<crate::project_library::ProjectLibrary>> {
        if self.library.is_none() {
            let owner = cx.entity();
            let window_key = self.shell_window_id(cx);
            self.library = Some(crate::project_library::mount(
                &owner,
                window_key,
                self.kernel.clone(),
                self.profile.clone(),
                self.compile_sheet_host.clone(),
                self.compile_alert_host.clone(),
                cx,
            ));
        }
        self.library.clone()
    }

    /// Home is asked for over this window's project (toolbar, File ▸ Projects…).
    pub(crate) fn show_home(&mut self, cx: &mut Context<Self>) {
        self.home = true;
        if let Some(library) = self.library(cx) {
            library.update(cx, |home, cx| {
                let _ = home.library_controller_mut().refresh();
                home.pump(cx);
            });
        }
        cx.notify();
    }

    /// Brings Home's controller-owned visibility and library worker state up
    /// to date, without creating the element that only a shell frame may own.
    /// Returns `(shown, appeared_this_frame)`.
    pub(crate) fn sync_home_visibility(&mut self, cx: &mut Context<Self>) -> (bool, bool) {
        let shown = self.home_shown();
        let appeared = shown && !self.home_visible;
        if shown != self.home_visible
            && let Some(wake) = &self.playback_wake
        {
            let _ = wake.try_send(());
        }
        self.home_visible = shown;
        self.host.borrow().set_home(shown);
        if !shown {
            if let Some(library) = self.library.clone() {
                library.update(cx, |home, cx| home.set_visible(false, cx));
            }
            return (false, false);
        }
        self.builtins.timeline_place = None;
        self.builtins.viewer_place = None;
        if let Some(library) = self.library(cx) {
            library.update(cx, |home, cx| {
                home.set_visible(true, cx);
                if appeared {
                    home.activate_library(cx);
                    let _ = home.library_controller_mut().refresh();
                    home.pump(cx);
                }
            });
        }
        (true, appeared)
    }

    /// Home for the shell to draw in place of the docks, or `None`.
    pub(crate) fn home_element(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let (shown, appeared) = self.sync_home_visibility(cx);
        if !shown {
            return None;
        }
        let library = self.library.clone()?;
        if appeared {
            let focus = library.read(cx).focus_handle();
            window.focus(&focus, cx);
            if self.session.is_none() {
                self.host.borrow().set_home_title();
            }
        }
        Some(library.into_any_element())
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
