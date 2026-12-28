//! GPUI presentation of the shared desktop menu model.
use crate::{
    host_contract::MenuState,
    keymap,
    kit::Recipes,
    menu,
    symbol::{Weight, symbol},
};
use gpui::{prelude::*, *};
use pm_design::{Elevation, Tokens};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

type Available = dyn Fn(&menu::Item, &App) -> bool;
type Checked = dyn Fn(&menu::Item, &App) -> bool;
type Dispatch = dyn Fn(&menu::Item, &mut Window, &mut App);
type Recent = dyn Fn(&App) -> Vec<(String, String)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuOpen {
    None,
    /// One top-level menu bar dropdown, with an optional open submenu row.
    Top {
        menu: usize,
        submenu: Option<usize>,
    },
    /// Collapsed compact menu root listing all top-level menus, with an
    /// optional selected top-level menu and nested submenu row.
    Collapsed {
        menu: Option<usize>,
        submenu: Option<usize>,
    },
}

pub struct MenuBar {
    menus: Vec<(&'static str, Vec<menu::Item>)>,
    keymap_revision: u64,
    open: MenuOpen,
    collapsed: Rc<Cell<bool>>,
    last_collapsed: bool,
    popup_bounds: Rc<RefCell<Vec<Bounds<Pixels>>>>,
    available: Rc<Available>,
    checked: Option<Rc<Checked>>,
    dispatch: Rc<Dispatch>,
    recent: Rc<Recent>,
    state: Option<Rc<RefCell<MenuState>>>,
    clipboard_state: Option<(bool, u64)>,
    clipboard_watch: u64,
}

fn clipboard_state(cx: &App) -> (bool, u64) {
    (cx.owns_clipboard(), cx.clipboard_write_generation())
}

fn menu_has_paste(items: &[menu::Item]) -> bool {
    items
        .iter()
        .any(|item| matches!(item.command.as_str(), "pasteLayers" | "contextPaste"))
}

fn named_item(label: &str, command: String) -> menu::Item {
    menu::Item {
        label: label.into(),
        command,
        chord: String::new(),
        role: None,
        args: Vec::new(),
    }
}

fn dynamic_children(
    item: &menu::Item,
    recent: &[(String, String)],
    state: &MenuState,
) -> Option<Vec<menu::Item>> {
    if !item.args.is_empty() {
        return None;
    }
    Some(match item.command.as_str() {
        "openRecent" => recent
            .iter()
            .map(|(id, name)| named_item(name, format!("openRecentProject:{id}")))
            .collect(),
        "newFile" => menu::new_file(),
        "tools" => menu::tools(),
        "timelineTools" => menu::timeline_tools(),
        "newLayers" => menu::new_layers(),
        "view3d" => menu::view3d(),
        "new3d" => menu::new3d(),
        "panels" => state
            .panels
            .iter()
            .map(|(id, title)| named_item(title, format!("panel:toggle:{id}")))
            .collect(),
        "workspaces" => {
            let mut choices: Vec<_> = state
                .workspaces
                .iter()
                .map(|(id, title, _)| named_item(title, format!("workspace:{id}")))
                .collect();
            choices.push(named_item("Save Workspace Copy", "layout:save".into()));
            choices.extend(
                state
                    .workspaces
                    .iter()
                    .filter(|(_, _, builtin)| !*builtin)
                    .map(|(id, title, _)| {
                        named_item(
                            &format!("Delete Workspace “{title}”"),
                            format!("layout:delete:{id}"),
                        )
                    }),
            );
            choices.push(named_item("Reset Workspace", "layout:reset".into()));
            choices
        }
        _ => return None,
    })
}

fn resolved_item(item: &menu::Item, state: &MenuState) -> menu::Item {
    let mut row = item.clone();
    let history = match item.command.as_str() {
        "contextUndo" => Some(0),
        "contextRedo" => Some(1),
        _ => None,
    };
    if let Some(i) = history {
        let detail = if state.interface_history[i] {
            Some("Interface changes")
        } else if state.workspace_history[i] {
            Some("Move Panel")
        } else {
            state.project_history[i].as_deref()
        };
        if let Some(detail) = detail {
            row.label = format!("{} {detail}", row.label);
        }
    }
    row
}

#[cfg(test)]
fn flat_rows(
    items: &[menu::Item],
    recent: Vec<(String, String)>,
    state: &MenuState,
) -> Vec<menu::Item> {
    let mut rows = Vec::new();
    for item in items {
        rows.push(resolved_item(item, state));
        let Some(children) = dynamic_children(item, &recent, state) else {
            continue;
        };
        rows.extend(children.into_iter().map(|mut child| {
            if !child.label.is_empty() {
                child.label = format!("  {}", child.label);
            }
            child
        }));
    }
    rows
}

fn linux_menus() -> Vec<(&'static str, Vec<menu::Item>)> {
    menu::menus()
        .into_iter()
        .map(|(title, items)| {
            let mut filtered: Vec<menu::Item> = Vec::with_capacity(items.len());
            for item in items {
                if item.label.is_empty() {
                    if filtered.last().is_some_and(|prev| !prev.label.is_empty()) {
                        filtered.push(item);
                    }
                    continue;
                }
                if menu::linux_supported(&item.command) {
                    filtered.push(item);
                }
            }
            while filtered.last().is_some_and(|item| item.label.is_empty()) {
                filtered.pop();
            }
            (title, filtered)
        })
        .filter(|(_, items)| !items.is_empty())
        .collect()
}

impl MenuBar {
    pub fn new(
        available: impl Fn(&menu::Item, &App) -> bool + 'static,
        dispatch: impl Fn(&menu::Item, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self::with_recent(available, dispatch, |_| Vec::new())
    }

    pub fn with_recent(
        available: impl Fn(&menu::Item, &App) -> bool + 'static,
        dispatch: impl Fn(&menu::Item, &mut Window, &mut App) + 'static,
        recent: impl Fn(&App) -> Vec<(String, String)> + 'static,
    ) -> Self {
        Self {
            menus: linux_menus(),
            keymap_revision: keymap::revision(),
            open: MenuOpen::None,
            collapsed: Rc::new(Cell::new(false)),
            last_collapsed: false,
            popup_bounds: Rc::default(),
            available: Rc::new(available),
            checked: None,
            dispatch: Rc::new(dispatch),
            recent: Rc::new(recent),
            state: None,
            clipboard_state: None,
            clipboard_watch: 0,
        }
    }

    pub(crate) fn set_state(&mut self, state: Rc<RefCell<MenuState>>) {
        self.state = Some(state);
    }

    pub(crate) fn set_collapsed_flag(&mut self, collapsed: Rc<Cell<bool>>) {
        self.last_collapsed = collapsed.get();
        self.collapsed = collapsed;
    }

    fn record_popup_bounds(&self) -> AnyElement {
        let rects = self.popup_bounds.clone();
        canvas(
            |_, _, _| (),
            move |bounds, _, _, _| {
                rects.borrow_mut().push(bounds);
            },
        )
        .absolute()
        .inset_0()
        .into_any_element()
    }

    /// Re-read menu shortcuts after Settings changes the person's keymap.
    pub fn refresh_keymap(&mut self) {
        let revision = keymap::revision();
        if revision != self.keymap_revision {
            self.keymap_revision = revision;
            self.menus = linux_menus();
        }
    }

    /// Menu checkmarks (Loop Playback, Skimming): the host answers them.
    pub fn set_checked(&mut self, checked: impl Fn(&menu::Item, &App) -> bool + 'static) {
        self.checked = Some(Rc::new(checked));
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        self.clipboard_watch = self.clipboard_watch.wrapping_add(1);
        if self.open != MenuOpen::None {
            self.open = MenuOpen::None;
            cx.notify();
            true
        } else {
            false
        }
    }

    pub fn open_menu(&mut self, index: usize, cx: &mut Context<Self>) {
        self.open = MenuOpen::Top {
            menu: index,
            submenu: None,
        };
        if self
            .menus
            .get(index)
            .is_some_and(|(_, items)| menu_has_paste(items))
        {
            self.watch_clipboard(cx);
        } else {
            self.clipboard_watch = self.clipboard_watch.wrapping_add(1);
        }
        cx.notify();
    }

    fn open_collapsed(&mut self, menu_index: Option<usize>, cx: &mut Context<Self>) {
        self.open = MenuOpen::Collapsed {
            menu: menu_index,
            submenu: None,
        };
        if menu_index
            .and_then(|i| self.menus.get(i))
            .is_some_and(|(_, items)| menu_has_paste(items))
        {
            self.watch_clipboard(cx);
        } else {
            self.clipboard_watch = self.clipboard_watch.wrapping_add(1);
        }
        cx.notify();
    }

    fn watch_clipboard(&mut self, cx: &mut Context<Self>) {
        self.clipboard_watch = self.clipboard_watch.wrapping_add(1);
        let serial = self.clipboard_watch;
        self.clipboard_state = Some(clipboard_state(cx));
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let keep = this
                    .update(cx, |bar, cx| {
                        if bar.open == MenuOpen::None || bar.clipboard_watch != serial {
                            return false;
                        }
                        let state = clipboard_state(cx);
                        if bar.clipboard_state != Some(state) {
                            bar.clipboard_state = Some(state);
                        }
                        // Foreign-to-foreign clipboard writes change neither
                        // local ownership nor the local write generation. Redraw
                        // while this transient menu is open so its async probe can
                        // observe the current foreign clipboard.
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    fn item_enabled(&self, item: &menu::Item, cx: &App) -> bool {
        (self.available)(item, cx)
            && !(menu::SUBMENUS.contains(&item.command.as_str()) && item.args.is_empty())
    }

    /// Resolve only commands the host can actually handle. Control is GPUI's
    /// platform-standard modifier on Linux.
    pub fn shortcut(
        &self,
        event: &KeyDownEvent,
        available: impl Fn(&menu::Item) -> bool,
    ) -> Option<menu::Item> {
        let key = &event.keystroke;
        let modifiers = key.modifiers;
        if !modifiers.secondary()
            || modifiers.platform
            || event.is_held
            || event.prefer_character_input
        {
            return None;
        }
        let chord = format!(
            "ctrl+{}{}{}",
            if modifiers.alt { "alt+" } else { "" },
            if modifiers.shift { "shift+" } else { "" },
            key.key
        );
        self.menus
            .iter()
            .flat_map(|(_, items)| items)
            .find(|item| {
                linux_chord(&item.chord).as_deref() == Some(chord.as_str()) && available(item)
            })
            .cloned()
    }

    /// `submenu`: `Some(active)` enables nested submenus with `active` open;
    /// `None` renders a leaf submenu without further nesting.
    fn render_items(
        &self,
        id: (&'static str, usize),
        items: &[menu::Item],
        submenu: Option<Option<usize>>,
        t: &Tokens,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let max_height =
            (window.viewport_size().height - px(t.space.md * 2.)).max(px(t.metrics.row * 4.));
        let inset = t.space.xs;
        let max_inner_h =
            (max_height - px(inset * 2. + t.metrics.border * 2.)).max(px(t.metrics.row));
        let radius = t.radius.lg;
        let row_inset = t.space.md + t.space.hair;
        let row_radius = t.radius.nested(radius, inset);
        let dispatch = &self.dispatch;
        let recent = (self.recent)(cx);
        let state_ref = self.state.as_ref().map(|s| s.borrow());
        let default_state = MenuState::default();
        let state = state_ref.as_deref().unwrap_or(&default_state);
        let resolved: Vec<menu::Item> = items.iter().map(|i| resolved_item(i, state)).collect();
        let has_checks = resolved.iter().any(|item| {
            !item.label.is_empty()
                && self
                    .checked
                    .as_ref()
                    .is_some_and(|checked| checked(item, cx))
        });

        let list = div()
            .id(("menu-scroll", id.1))
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .max_h(max_inner_h)
            .children(resolved.iter().enumerate().map(|(index, item)| {
                if item.label.is_empty() {
                    return div()
                        .flex_shrink_0()
                        .h(px(t.metrics.border))
                        .my(px(inset))
                        .mx(px(row_inset))
                        .bg(rgb(t.colors.separator))
                        .into_any_element();
                }
                let children = submenu
                    .is_some()
                    .then(|| dynamic_children(item, &recent, state))
                    .flatten();
                if let Some(sub_items) = children {
                    let has_children = !sub_items.is_empty();
                    let sub_open = has_children && submenu.flatten() == Some(index);
                    let sub_scroll_key = (id.1 + 1) * 1000 + index;
                    let row = div()
                        .id(("menu-sub", index))
                        .role(Role::MenuItem)
                        .relative()
                        .flex_shrink_0()
                        .h(px(t.metrics.row))
                        .rounded(px(row_radius))
                        .px(px(row_inset))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(t.space.lg))
                        .text_color(rgb(if has_children {
                            t.colors.text
                        } else {
                            t.colors.faint
                        }))
                        .when(sub_open, |r| r.bg(rgb(t.colors.selected_fill)))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(t.space.sm))
                                .min_w(px(0.))
                                .when(has_checks, |d| d.child(div().w(px(t.metrics.symbol_inline))))
                                .child(
                                    div()
                                        .truncate()
                                        .child(crate::strings::apply(&item.label).into_owned()),
                                ),
                        )
                        .child(symbol(
                            "chevron.right",
                            t.metrics.symbol_inline,
                            Weight::Medium,
                            if has_children {
                                t.colors.muted
                            } else {
                                t.colors.faint
                            },
                            window,
                        ))
                        .when(has_children, |row| {
                            row.cursor_pointer()
                                .focusable()
                                .tab_stop(true)
                                .hover_style(|s| s.bg(rgb(t.colors.selected_fill)))
                                .focus_visible_style(|s| s.bg(rgb(t.colors.selected_fill)))
                                .on_hover(cx.listener(move |bar, hovered: &bool, _, cx| {
                                    if *hovered {
                                        match &mut bar.open {
                                            MenuOpen::Top { submenu, .. }
                                            | MenuOpen::Collapsed { submenu, .. } => {
                                                if *submenu != Some(index) {
                                                    *submenu = Some(index);
                                                    cx.notify();
                                                }
                                            }
                                            MenuOpen::None => {}
                                        }
                                    }
                                }))
                                .on_click(cx.listener(move |bar, _, _, cx| {
                                    match &mut bar.open {
                                        MenuOpen::Top { submenu, .. }
                                        | MenuOpen::Collapsed { submenu, .. } => {
                                            *submenu = if *submenu == Some(index) {
                                                None
                                            } else {
                                                Some(index)
                                            };
                                            cx.notify();
                                        }
                                        MenuOpen::None => {}
                                    }
                                }))
                        })
                        .when(sub_open, |row| {
                            row.child(
                                div()
                                    .absolute()
                                    .left(relative(1.))
                                    .top(px(-inset))
                                    .pl(px(t.space.xs))
                                    .child(
                                        deferred(
                                            anchored()
                                                .snap_to_window_with_margin(Edges::all(px(
                                                    t.space.md,
                                                )))
                                                .child(self.render_items(
                                                    ("desktop-submenu", sub_scroll_key),
                                                    &sub_items,
                                                    None,
                                                    t,
                                                    window,
                                                    cx,
                                                )),
                                        )
                                        .priority(3),
                                    ),
                            )
                        });
                    return row.into_any_element();
                }

                let enabled = self.item_enabled(item, cx);
                let checked = self
                    .checked
                    .as_ref()
                    .is_some_and(|checked| checked(item, cx));
                let key = linux_chord(&item.chord).map_or_else(String::new, shortcut_label);
                let hint = if item.command == "newExtension"
                    || (!enabled
                        && matches!(
                            item.command.as_str(),
                            "nextTab"
                                | "previousTab"
                                | "moveTabToNewWindow"
                                | "mergeAllWindows"
                                | "toggleTabOverview:"
                        ))
                {
                    "Unavailable on Linux".into()
                } else {
                    key
                };
                let item = item.clone();
                let dispatch = dispatch.clone();
                div()
                    .id(("menu-row", index))
                    .role(Role::MenuItem)
                    .flex_shrink_0()
                    .h(px(t.metrics.row))
                    .rounded(px(row_radius))
                    .px(px(row_inset))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(t.space.xl))
                    .text_color(rgb(if enabled {
                        t.colors.text
                    } else {
                        t.colors.faint
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(t.space.sm))
                            .min_w(px(0.))
                            .when(has_checks, |d| {
                                d.child(
                                    div()
                                        .w(px(t.metrics.symbol_inline))
                                        .flex_none()
                                        .text_size(px(t.typography.body))
                                        .text_color(rgb(if enabled {
                                            t.colors.text
                                        } else {
                                            t.colors.faint
                                        }))
                                        .when(checked, |c| c.child("\u{2713}")),
                                )
                            })
                            .child(
                                div()
                                    .truncate()
                                    .child(crate::strings::apply(&item.label).into_owned()),
                            ),
                    )
                    .when(!hint.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_none()
                                .text_size(px(t.typography.minimum))
                                .text_color(rgb(t.colors.faint))
                                .child(hint),
                        )
                    })
                    .when(enabled, |row| {
                        row.cursor_pointer()
                            .focusable()
                            .tab_stop(true)
                            .hover_style(|s| s.bg(rgb(t.colors.selected_fill)))
                            .focus_visible_style(|s| s.bg(rgb(t.colors.selected_fill)))
                            .when(submenu.is_some(), |row| {
                                row.on_hover(cx.listener(move |bar, hovered: &bool, _, cx| {
                                    if *hovered {
                                        match &mut bar.open {
                                            MenuOpen::Top { submenu, .. }
                                            | MenuOpen::Collapsed { submenu, .. }
                                                if submenu.is_some() =>
                                            {
                                                *submenu = None;
                                                cx.notify();
                                            }
                                            _ => {}
                                        }
                                    }
                                }))
                            })
                            .on_click(cx.listener(move |bar, _, window, cx| {
                                bar.dismiss(cx);
                                dispatch(&item, window, cx);
                            }))
                    })
                    .into_any_element()
            }));

        div()
            .id(id)
            .role(Role::Menu)
            .relative()
            .occlude()
            .child(self.record_popup_bounds())
            .flex()
            .flex_col()
            .max_h(max_height)
            .min_w(px(t.metrics.column_least + t.space.xl))
            .p(px(inset))
            .corner(t, radius)
            .border_1()
            .border_color(rgb(t.colors.hairline))
            .bg(rgb(t.colors.floating))
            .elevated(t, Elevation::Menu)
            .font_family(pm_design::TEXT_FONT)
            .text_size(px(t.typography.body))
            .child(list)
    }

    fn popup(
        &self,
        menu_index: usize,
        items: &[menu::Item],
        open_submenu: Option<usize>,
        t: &Tokens,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        self.render_items(
            ("desktop-menu", menu_index),
            items,
            Some(open_submenu),
            t,
            window,
            cx,
        )
        .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
            if this
                .popup_bounds
                .borrow()
                .iter()
                .any(|bounds| bounds.contains(&event.position))
            {
                return;
            }
            this.dismiss(cx);
        }))
    }

    fn collapsed_popup(
        &self,
        open_menu: Option<usize>,
        open_submenu: Option<usize>,
        t: &Tokens,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let max_height =
            (window.viewport_size().height - px(t.space.md * 2.)).max(px(t.metrics.row * 4.));
        let inset = t.space.xs;
        let max_inner_h =
            (max_height - px(inset * 2. + t.metrics.border * 2.)).max(px(t.metrics.row));
        let radius = t.radius.lg;
        let row_inset = t.space.md + t.space.hair;
        let row_radius = t.radius.nested(radius, inset);
        let list = div()
            .id("desktop-collapsed-scroll")
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .max_h(max_inner_h)
            .children(self.menus.iter().enumerate().map(|(index, (name, items))| {
                let active = open_menu == Some(index);
                div()
                    .id(("collapsed-menu-row", index))
                    .role(Role::MenuItem)
                    .relative()
                    .flex_shrink_0()
                    .h(px(t.metrics.row))
                    .rounded(px(row_radius))
                    .px(px(row_inset))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(t.space.lg))
                    .cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .text_color(rgb(t.colors.text))
                    .when(active, |r| r.bg(rgb(t.colors.selected_fill)))
                    .hover_style(|s| s.bg(rgb(t.colors.selected_fill)))
                    .focus_visible_style(|s| s.bg(rgb(t.colors.selected_fill)))
                    .on_hover(cx.listener(move |bar, hovered: &bool, _, cx| {
                        if *hovered && open_menu != Some(index) {
                            bar.open_collapsed(Some(index), cx);
                        }
                    }))
                    .on_click(cx.listener(move |bar, _, _, cx| {
                        bar.open_collapsed(Some(index), cx);
                    }))
                    .child(crate::strings::apply(name).into_owned())
                    .child(symbol(
                        "chevron.right",
                        t.metrics.symbol_inline,
                        Weight::Medium,
                        t.colors.muted,
                        window,
                    ))
                    .when(active, |row| {
                        row.child(
                            div()
                                .absolute()
                                .left(relative(1.))
                                .top(px(-inset))
                                .pl(px(t.space.xs))
                                .child(
                                    deferred(
                                        anchored()
                                            .snap_to_window_with_margin(Edges::all(px(t.space.md)))
                                            .child(self.render_items(
                                                ("desktop-menu", index),
                                                items,
                                                Some(open_submenu),
                                                t,
                                                window,
                                                cx,
                                            )),
                                    )
                                    .priority(2),
                                ),
                        )
                    })
            }));
        div()
            .id("desktop-collapsed-menu")
            .role(Role::Menu)
            .relative()
            .occlude()
            .child(self.record_popup_bounds())
            .flex()
            .flex_col()
            .max_h(max_height)
            .min_w(px(t.metrics.toolbar_title_width + t.space.xxl))
            .p(px(inset))
            .corner(t, radius)
            .border_1()
            .border_color(rgb(t.colors.hairline))
            .bg(rgb(t.colors.floating))
            .elevated(t, Elevation::Menu)
            .font_family(pm_design::TEXT_FONT)
            .text_size(px(t.typography.body))
            .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                if this
                    .popup_bounds
                    .borrow()
                    .iter()
                    .any(|bounds| bounds.contains(&event.position))
                {
                    return;
                }
                this.dismiss(cx);
            }))
            .child(list)
    }
}

impl Render for MenuBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = crate::scale();
        self.popup_bounds.borrow_mut().clear();
        let collapsed = self.collapsed.get();
        if collapsed != self.last_collapsed {
            self.last_collapsed = collapsed;
            self.clipboard_watch = self.clipboard_watch.wrapping_add(1);
            self.open = MenuOpen::None;
        }
        if collapsed {
            let (open, open_menu, open_submenu) = match self.open {
                MenuOpen::Collapsed { menu, submenu } => (true, menu, submenu),
                MenuOpen::Top { menu, submenu } => (true, Some(menu), submenu),
                MenuOpen::None => (false, None, None),
            };
            return div()
                .id("desktop-menu-bar")
                .role(Role::MenuBar)
                .flex()
                .flex_none()
                .items_center()
                .h(px(t.metrics.control))
                .font_family(pm_design::TEXT_FONT)
                .text_size(px(t.typography.body))
                .child(
                    div()
                        .id("desktop-menu-compact")
                        .role(Role::MenuItem)
                        .aria_label("Menu")
                        .relative()
                        .flex()
                        .items_center()
                        .gap(px(t.space.sm))
                        .h(px(t.metrics.control))
                        .px(px(t.space.md))
                        .rounded(px(t.radius.sm))
                        .cursor_pointer()
                        .focusable()
                        .tab_stop(true)
                        .text_color(rgb(if open {
                            t.colors.text
                        } else {
                            t.colors.secondary
                        }))
                        .when(open, |d| d.bg(rgb(t.colors.selected_fill)))
                        .hover_style(|s| s.bg(rgb(t.colors.hover)).text_color(rgb(t.colors.text)))
                        .focus_visible_style(|s| s.bg(rgb(t.colors.selected_fill)))
                        .on_click(cx.listener(move |bar, _, _, cx| {
                            if crate::menu_input::opens_after_activation(open) {
                                bar.open_collapsed(None, cx);
                            } else {
                                bar.dismiss(cx);
                            }
                        }))
                        .child(symbol(
                            "list.bullet",
                            t.metrics.symbol_inline,
                            Weight::Medium,
                            if open {
                                t.colors.text
                            } else {
                                t.colors.secondary
                            },
                            window,
                        ))
                        .child("Menu")
                        .when(open, |trigger| {
                            trigger.child(
                                div()
                                    .absolute()
                                    .top(relative(1.))
                                    .left_0()
                                    .pt(px(t.space.xs))
                                    .child(
                                        deferred(
                                            anchored()
                                                .snap_to_window_with_margin(Edges::all(px(
                                                    t.space.md,
                                                )))
                                                .child(self.collapsed_popup(
                                                    open_menu,
                                                    open_submenu,
                                                    t,
                                                    window,
                                                    cx,
                                                )),
                                        )
                                        .priority(1),
                                    ),
                            )
                        }),
                );
        }

        let any_open = matches!(self.open, MenuOpen::Top { .. });
        div()
            .id("desktop-menu-bar")
            .role(Role::MenuBar)
            .flex()
            .flex_none()
            .items_center()
            .h(px(t.metrics.control))
            .font_family(pm_design::TEXT_FONT)
            .text_size(px(t.typography.body))
            .children(self.menus.iter().enumerate().map(|(index, (name, items))| {
                let (open, open_submenu) = match self.open {
                    MenuOpen::Top { menu, submenu } if menu == index => (true, submenu),
                    _ => (false, None),
                };
                div()
                    .id(*name)
                    .role(Role::MenuItem)
                    .relative()
                    .flex()
                    .items_center()
                    .h(px(t.metrics.control))
                    .px(px(t.space.md))
                    .rounded(px(t.radius.sm))
                    .cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .text_color(rgb(if open {
                        t.colors.text
                    } else {
                        t.colors.secondary
                    }))
                    .when(open, |d| d.bg(rgb(t.colors.selected_fill)))
                    .hover_style(|s| s.bg(rgb(t.colors.hover)).text_color(rgb(t.colors.text)))
                    .focus_visible_style(|s| s.bg(rgb(t.colors.selected_fill)))
                    .on_hover(cx.listener(move |bar, hovered: &bool, _, cx| {
                        if *hovered && any_open && !open {
                            bar.open_menu(index, cx);
                        }
                    }))
                    .on_click(cx.listener(move |bar, _, _, cx| {
                        if crate::menu_input::opens_after_activation(open) {
                            bar.open_menu(index, cx);
                        } else {
                            bar.dismiss(cx);
                        }
                    }))
                    .child(crate::strings::apply(name).into_owned())
                    .when(open, |trigger| {
                        trigger.child(
                            div()
                                .absolute()
                                .top(relative(1.))
                                .left_0()
                                .pt(px(t.space.xs))
                                .child(
                                    deferred(
                                        anchored()
                                            .snap_to_window_with_margin(Edges::all(px(t.space.md)))
                                            .child(self.popup(
                                                index,
                                                items,
                                                open_submenu,
                                                t,
                                                window,
                                                cx,
                                            )),
                                    )
                                    .priority(1),
                                ),
                        )
                    })
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::{MenuBar, flat_rows, menu_has_paste};
    use crate::menu;

    #[test]
    fn only_menus_containing_paste_watch_the_clipboard() {
        let paste = menu::Item {
            label: "Paste".into(),
            command: "pasteLayers".into(),
            chord: String::new(),
            role: None,
            args: Vec::new(),
        };
        let copy = menu::Item {
            label: "Copy".into(),
            command: "copyLayers".into(),
            chord: String::new(),
            role: None,
            args: Vec::new(),
        };
        assert!(menu_has_paste(&[copy.clone(), paste]));
        assert!(!menu_has_paste(&[copy]));
    }

    #[test]
    fn refresh_keymap_replaces_cached_menu_shortcuts() {
        let mut bar = MenuBar::new(|_, _| true, |_, _, _| {});
        let chord = |bar: &MenuBar| {
            bar.menus
                .iter()
                .flat_map(|(_, items)| items.iter())
                .find(|item| item.command == "closeWindow")
                .map(|item| item.chord.clone())
        };
        let before = chord(&bar).unwrap();
        crate::keymap::set_user(&[crate::keymap::Assign {
            command: "closeWindow".into(),
            args: vec![],
            keys: vec!["ctrl+shift+w".into()],
        }]);
        bar.refresh_keymap();
        let after = chord(&bar).unwrap();
        assert_ne!(before, after);
        assert_eq!(after, "ctrl+shift+w");
    }

    #[test]
    fn studio_views_keep_their_group_and_value() {
        let menus = crate::menu::menus();
        let view = menus
            .iter()
            .find(|(_, items)| items.iter().any(|item| item.command == "view3d"))
            .unwrap();
        let rows = flat_rows(&view.1, vec![], &Default::default());
        for (group, value) in [
            ("views", "4"),
            ("look", "free"),
            ("tool", "light"),
            ("tier", "refine"),
        ] {
            assert!(rows.iter().any(|item| item.command == "studio.view"
                && item.args == [serde_json::json!(group), serde_json::json!(value)]));
        }
    }

    #[test]
    fn editor_menus_use_current_panels_workspaces_and_local_history() {
        let state = super::MenuState {
            panels: vec![("agent".into(), "Agent".into())],
            workspaces: vec![
                ("base".into(), "Base".into(), true),
                ("saved".into(), "Saved".into(), false),
            ],
            project_history: [Some("Trim".into()), None],
            workspace_history: [false, true],
            ..Default::default()
        };
        let items: Vec<_> = menu::menus()
            .into_iter()
            .flat_map(|(_, items)| items)
            .collect();
        let rows = flat_rows(&items, vec![], &state);
        let has = |command: &str| rows.iter().any(|row| row.command == command);
        assert!(has("panel:toggle:agent") && has("workspace:base"));
        assert!(has("layout:delete:saved") && !has("layout:delete:base"));
        assert!(has("toolSelect") && has("newCamera"));
        assert!(rows.iter().any(|row| row.label == "Undo Trim"));
        assert!(rows.iter().any(|row| row.label == "Redo Move Panel"));
    }

    #[test]
    fn add_3d_layer_expands_to_argument_bearing_rows() {
        let parent = menu::Item {
            label: "Add 3D Layer".into(),
            command: "new3d".into(),
            chord: String::new(),
            role: None,
            args: Vec::new(),
        };
        let rows = flat_rows(&[parent], Vec::new(), &Default::default());
        let cube = rows
            .iter()
            .find(|row| row.label == "  Cube")
            .expect("flattened Cube row");
        assert_eq!(cube.command, "new3d");
        assert_eq!(cube.args, vec![serde_json::json!("box")]);
        assert!(rows.iter().any(|row| row.label == "  Sphere"));
    }
}

pub(super) fn linux_chord(accelerator: &str) -> Option<String> {
    let chord = keymap::from_accelerator(accelerator)?;
    // A Command+Control combination shares one physical key on Linux.
    if let Some(rest) = chord.strip_prefix("cmd+") {
        return Some(format!(
            "ctrl+{}",
            rest.strip_prefix("ctrl+").unwrap_or(rest)
        ));
    }
    Some(chord)
}

pub(super) fn shortcut_label(chord: String) -> String {
    menu::linux_shortcut(&chord)
}
