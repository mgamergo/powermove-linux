//! Linux compile-shell menu seam for the shared v4 view.
//!
//! The shared view only reaches `menu` on an AppKit window. Keeping this
//! adapter compiling preserves that product boundary while GPUI-native menu
//! presentation is integrated; an unreachable/headless request closes as no
//! choice rather than pretending one was made.
use gpui::{App, Window};
use serde_json::Value;

pub(crate) use crate::v4_menu::children;
pub use crate::v4_menu::{Place, effect_options, menu_item};

pub fn menu(
    _window: &mut Window,
    _options: &[Value],
    cx: &mut App,
    choose: impl FnOnce(Option<usize>, &mut App) + 'static,
) {
    cx.defer(move |cx| choose(None, cx));
}

pub fn menu_at(
    _window: &mut Window,
    _options: &[Value],
    _place: Place,
    cx: &mut App,
    choose: impl FnOnce(Option<usize>, &mut App) + 'static,
) {
    cx.defer(move |cx| choose(None, cx));
}
