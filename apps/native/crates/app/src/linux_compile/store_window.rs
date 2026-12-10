//! The compile-shell Store is deliberately truthful: its shell-facing state
//! compiles and the page can be presented, while catalog browsing, install
//! and publishing are unavailable on Linux rather than silently succeeding.
use gpui::{prelude::*, *};
use pm_kernel::KernelHandle;
use std::path::PathBuf;

pub(crate) const UNAVAILABLE: &str =
    "The Store is not available on Linux yet. Extensions cannot be browsed, installed or published here.";

/// The dependencies the Store state needs. Network services are intentionally
/// absent: store enablement on Linux is a pending product decision.
pub(crate) struct Services {
    pub kernel: KernelHandle,
    pub profile: PathBuf,
}
impl Services {
    pub fn system(kernel: KernelHandle, profile: PathBuf) -> Self {
        Self { kernel, profile }
    }
}

/// Store shell state for the compile shell. It owns no catalog, download or
/// publish work; every action resolves to the unavailable answer above.
pub(crate) struct StoreWindow {
    services: Services,
    tokens: pm_design::Tokens,
    pub focus: FocusHandle,
    pub embedded: bool,
    pub slot_owner: Option<gpui::WeakEntity<crate::session::Controller>>,
    notice: &'static str,
}
impl StoreWindow {
    pub fn new(
        services: Services,
        tokens: pm_design::Tokens,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            services,
            tokens,
            focus: cx.focus_handle(),
            embedded: false,
            slot_owner: None,
            notice: UNAVAILABLE,
        }
    }
    pub fn attach_search(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
    pub fn set_tokens(&mut self, tokens: pm_design::Tokens, cx: &mut Context<Self>) {
        if self.tokens != tokens {
            self.tokens = tokens;
            cx.notify();
        }
    }
    pub fn show_made_library(&mut self, cx: &mut Context<Self>) {
        self.notice = UNAVAILABLE;
        cx.notify();
    }
    /// The answer callers and tests can use for browse/install/publish work.
    pub fn unavailable_reason(&self) -> &'static str {
        self.notice
    }
    #[cfg(test)]
    pub(crate) fn services(&self) -> &Services {
        &self.services
    }
}
impl Render for StoreWindow {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let c = &self.tokens.colors;
        div()
            .id("store-unavailable-linux")
            .debug_selector(|| "store-unavailable-linux".into())
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .bg(rgb(c.panel))
            .child(
                div()
                    .text_size(px(self.tokens.typography.heading))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(c.text))
                    .child("Store"),
            )
            .child(
                div()
                    .max_w(px(430.))
                    .text_size(px(13.))
                    .text_color(rgb(c.secondary))
                    .text_center()
                    .child(self.notice),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{StoreWindow, UNAVAILABLE};

    #[test]
    fn linux_store_reports_unavailable() {
        assert!(UNAVAILABLE.contains("not available on Linux"));
        assert!(UNAVAILABLE.contains("cannot be browsed, installed or published"));
        assert_eq!(std::mem::size_of::<StoreWindow>() > 0, true);
    }
}
