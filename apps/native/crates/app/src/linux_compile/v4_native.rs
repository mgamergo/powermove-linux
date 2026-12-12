//! Native surface popups use one Linux shell menu per editor window.
//! Rows carry per-menu numeric receipts, never executable payload commands.
use gpui::{App, Context, Window};
use serde_json::Value;

pub(crate) use crate::v4_menu::children;
pub use crate::v4_menu::{Place, effect_options, menu_item};

type Choose = Box<dyn FnOnce(Option<usize>, &mut App)>;

pub(crate) struct PendingMenu {
    token: String,
    choose: Choose,
}

const PREFIX: &str = "linux.native.menu.";

fn menu_rows(options: &[Value], token: &str) -> Vec<pm_shell::MenuEntry> {
    fn receipts(rows: &mut [pm_shell::MenuEntry], token: &str, index: &mut usize) {
        for row in rows {
            let current = *index;
            *index += 1;
            if !row.children.is_empty() {
                row.command.clear();
                receipts(&mut row.children, token, index);
            } else if row.enabled && !row.header && !row.label.is_empty() {
                row.command = format!("{PREFIX}{token}.{current}");
            } else {
                row.command.clear();
            }
        }
    }
    let mut rows = pm_shell::menu::entries_from_options(options);
    receipts(&mut rows, token, &mut 0);
    rows
}

pub fn menu(
    window: &mut Window,
    options: &[Value],
    cx: &mut App,
    choose: impl FnOnce(Option<usize>, &mut App) + 'static,
) {
    menu_at(window, options, Place::Pointer, cx, choose);
}

pub fn menu_at(
    window: &mut Window,
    options: &[Value],
    place: Place,
    cx: &mut App,
    choose: impl FnOnce(Option<usize>, &mut App) + 'static,
) {
    let token = pm_kernel::new_id("menu");
    let rows = menu_rows(options, &token);
    let at = match place {
        Place::Pointer => window.mouse_position(),
        Place::Below(bounds) => bounds.bottom_left(),
        Place::Above(bounds) => {
            let tokens = pm_shell::scale();
            let height = rows.len() as f32 * tokens.metrics.menu_row + 2. * tokens.space.xs;
            bounds.origin - gpui::point(gpui::px(0.), gpui::px(height))
        }
    };
    let id = window.window_handle().window_id().as_u64();
    // Some callers are already updating the controller. Re-enter only after
    // their update has finished, including cancellation and replacement.
    cx.defer(move |cx| {
        let Some(editor) = crate::entry::editor(id, cx).filter(|_| !rows.is_empty()) else {
            choose(None, cx);
            return;
        };
        editor.update(cx, |controller, cx| {
            let cancel = format!("{PREFIX}{token}.cancel");
            let pending = PendingMenu {
                token,
                choose: Box::new(choose),
            };
            if let Some(old) = controller.builtins.native_menu.replace(pending) {
                cx.defer(move |cx| (old.choose)(None, cx));
            }
            let host = std::rc::Rc::downgrade(&controller.host);
            controller.host.borrow().context_menu_with_cancel(
                &rows,
                at.x.into(),
                at.y.into(),
                Some(std::rc::Rc::new(move || {
                    if let Some(host) = host.upgrade() {
                        host.borrow().send_command(&cancel, vec![]);
                    }
                })),
            );
            cx.notify();
        });
    });
}

pub(crate) fn answer(
    controller: &mut crate::session::Controller,
    name: &str,
    cx: &mut Context<crate::session::Controller>,
) -> bool {
    let Some((token, index)) = name.strip_prefix(PREFIX).and_then(|s| s.rsplit_once('.')) else {
        return false;
    };
    let menu = &mut controller.builtins.native_menu;
    if let Some(pending) = menu.take_if(|pending| pending.token == token) {
        let index = index.parse().ok();
        cx.defer(move |cx| (pending.choose)(index, cx));
        cx.notify();
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_popup_uses_preorder_and_never_executes_a_published_command() {
        let options = serde_json::json!([
            {"header":true, "label":"Title"}, null,
            {"label":"Parent", "children":[{"label":"Child","command":"quit"}]},
            {"label":"Disabled", "disabled":true, "id":"closeWindow"},
            {"label":"Last", "checked":true},
        ]);
        let rows = menu_rows(options.as_array().unwrap(), "token");
        assert!(rows[0].command.is_empty());
        assert_eq!(rows[2].children[0].command, "linux.native.menu.token.3");
        assert!(rows[4].checked);
        assert_eq!(rows[4].command, "linux.native.menu.token.5");
        assert!(rows[3].command.is_empty());
    }
}
