//! GPUI presentation of the shared desktop menu model.
use crate::{host_contract::MenuState, keymap, menu};
use gpui::{prelude::*, *};
use pm_design::Tokens;
use std::{rc::Rc, time::Duration};

type Available = dyn Fn(&menu::Item, &App) -> bool;
type Checked = dyn Fn(&menu::Item, &App) -> bool;
type Dispatch = dyn Fn(&menu::Item, &mut Window, &mut App);
type Recent = dyn Fn(&App) -> Vec<(String, String)>;

pub struct MenuBar {
    menus: Vec<(&'static str, Vec<menu::Item>)>,
    keymap_revision: u64,
    open: Option<usize>,
    available: Rc<Available>,
    checked: Option<Rc<Checked>>,
    dispatch: Rc<Dispatch>,
    recent: Rc<Recent>,
    state: Option<Rc<std::cell::RefCell<MenuState>>>,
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

fn flat_rows(
    items: &[menu::Item],
    recent: Vec<(String, String)>,
    state: &MenuState,
) -> Vec<menu::Item> {
    let named = |label: &str, command: String| menu::Item {
        label: label.into(),
        command,
        chord: String::new(),
        role: None,
        args: Vec::new(),
    };
    let mut rows = Vec::new();
    for item in items {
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
        rows.push(row);
        if !item.args.is_empty() {
            continue;
        }
        let children = match item.command.as_str() {
            "openRecent" => recent
                .iter()
                .map(|(id, name)| named(name, format!("openRecentProject:{id}")))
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
                .map(|(id, title)| named(title, format!("panel:toggle:{id}")))
                .collect(),
            "workspaces" => {
                let mut choices: Vec<_> = state
                    .workspaces
                    .iter()
                    .map(|(id, title, _)| named(title, format!("workspace:{id}")))
                    .collect();
                choices.push(named("Save Workspace Copy", "layout:save".into()));
                choices.extend(
                    state
                        .workspaces
                        .iter()
                        .filter(|(_, _, builtin)| !*builtin)
                        .map(|(id, title, _)| {
                            named(
                                &format!("Delete Workspace “{title}”"),
                                format!("layout:delete:{id}"),
                            )
                        }),
                );
                choices.push(named("Reset Workspace", "layout:reset".into()));
                choices
            }
            _ => continue,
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
            menus: menu::menus(),
            keymap_revision: keymap::revision(),
            open: None,
            available: Rc::new(available),
            checked: None,
            dispatch: Rc::new(dispatch),
            recent: Rc::new(recent),
            state: None,
            clipboard_state: None,
            clipboard_watch: 0,
        }
    }

    pub(crate) fn set_state(&mut self, state: Rc<std::cell::RefCell<MenuState>>) {
        self.state = Some(state);
    }

    /// Re-read menu shortcuts after Settings changes the person's keymap.
    pub fn refresh_keymap(&mut self) {
        let revision = keymap::revision();
        if revision != self.keymap_revision {
            self.keymap_revision = revision;
            self.menus = menu::menus();
        }
    }

    /// Menu checkmarks (Loop Playback, Skimming): the host answers them.
    pub fn set_checked(&mut self, checked: impl Fn(&menu::Item, &App) -> bool + 'static) {
        self.checked = Some(Rc::new(checked));
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        self.clipboard_watch = self.clipboard_watch.wrapping_add(1);
        if self.open.take().is_some() {
            cx.notify();
            true
        } else {
            false
        }
    }

    pub fn open_menu(&mut self, index: usize, cx: &mut Context<Self>) {
        self.open = Some(index);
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
                        if bar.open.is_none() || bar.clipboard_watch != serial {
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

    fn popup(
        &self,
        items: &[menu::Item],
        t: &Tokens,
        max_height: Pixels,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let inset = t.space.xs;
        let radius = t.radius.lg;
        let dispatch = &self.dispatch;
        let state = self.state.as_ref().map(|state| state.borrow());
        let rows = flat_rows(
            items,
            (self.recent)(cx),
            state.as_deref().unwrap_or(&MenuState::default()),
        );
        div()
            .id("desktop-menu")
            .role(Role::Menu)
            .overflow_y_scroll()
            .max_h(max_height)
            .min_w(px(255.))
            .p(px(inset))
            .rounded(px(radius))
            .border_1()
            .border_color(rgb(t.colors.hairline))
            .bg(rgb(t.colors.floating))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.dismiss(cx);
            }))
            .children(rows.iter().enumerate().map(|(index, item)| {
                if item.label.is_empty() {
                    return div()
                        .h(px(1.))
                        .my(px(inset))
                        .bg(rgb(t.colors.separator))
                        .into_any_element();
                }
                let enabled = self.item_enabled(item, cx);
                let checked = self
                    .checked
                    .as_ref()
                    .is_some_and(|checked| checked(item, cx));
                let key = linux_chord(&item.chord).map_or_else(String::new, shortcut_label);
                let hint = if matches!(item.command.as_str(), "checkForUpdates" | "newExtension")
                    || (!enabled
                        && matches!(
                            item.command.as_str(),
                            "nextTab"
                                | "previousTab"
                                | "moveTabToNewWindow"
                                | "mergeAllWindows"
                                | "toggleTabOverview:"
                        )) {
                    // Disabled because Linux has no tab model yet: the row
                    // says why, never a silent dead end.
                    "Unavailable on Linux".into()
                } else {
                    key
                };
                let item = item.clone();
                let dispatch = dispatch.clone();
                div()
                    .id(index)
                    .role(Role::MenuItem)
                    .h(px(t.metrics.menu_row))
                    .rounded(px(t.radius.nested(radius, inset)))
                    .px(px(t.space.sm))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(t.space.lg))
                    .text_color(rgb(if enabled {
                        t.colors.text
                    } else {
                        t.colors.muted
                    }))
                    .child(if checked {
                        format!("\u{2713} {}", crate::strings::apply(&item.label))
                    } else {
                        crate::strings::apply(&item.label).into_owned()
                    })
                    .child(div().text_color(rgb(t.colors.secondary)).child(hint))
                    .when(enabled, |row| {
                        row.cursor_pointer()
                            .focusable()
                            .tab_stop(true)
                            .hover_style(|s| s.bg(rgb(t.colors.fill)))
                            .focus_visible_style(|s| s.bg(rgb(t.colors.selected_fill)))
                            .on_click(cx.listener(move |bar, _, window, cx| {
                                bar.dismiss(cx);
                                dispatch(&item, window, cx);
                            }))
                    })
                    .into_any_element()
            }))
    }
}

impl Render for MenuBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = crate::scale();
        let max_height = (window.viewport_size().height - px(t.metrics.menu_row + t.space.sm))
            .max(px(t.metrics.menu_row));
        div()
            .id("desktop-menu-bar")
            .role(Role::MenuBar)
            .flex()
            .px(px(t.space.sm))
            .h(px(t.metrics.menu_row))
            .flex_shrink_0()
            .border_b_1()
            .border_color(rgb(t.colors.hairline))
            .text_size(px(t.typography.body))
            .children(self.menus.iter().enumerate().map(|(index, (name, items))| {
                let open = self.open == Some(index);
                div()
                    .id(*name)
                    .role(Role::MenuItem)
                    .relative()
                    .flex()
                    .items_center()
                    .px(px(t.space.sm))
                    .cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .hover_style(|s| s.bg(rgb(t.colors.fill)))
                    .focus_visible_style(|s| s.bg(rgb(t.colors.selected_fill)))
                    .on_click(cx.listener(move |bar, _, _, cx| {
                        if crate::menu_input::opens_after_activation(open) {
                            bar.open_menu(index, cx);
                        } else {
                            bar.dismiss(cx);
                        }
                    }))
                    .child(crate::strings::apply(name).into_owned())
                    .when(open, |trigger| {
                        trigger.bg(rgb(t.colors.fill)).child(
                            div().absolute().top(relative(1.)).left_0().child(
                                deferred(
                                    anchored()
                                        .snap_to_window()
                                        .child(self.popup(items, t, max_height, cx)),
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
    let mut label = String::new();
    let mut rest = chord.as_str();
    for (modifier, title) in [("ctrl+", "Ctrl+"), ("alt+", "Alt+"), ("shift+", "Shift+")] {
        if let Some(key) = rest.strip_prefix(modifier) {
            label.push_str(title);
            rest = key;
        }
    }
    if let Some(first) = rest.chars().next() {
        label.extend(first.to_uppercase());
        label.push_str(&rest[first.len_utf8()..]);
    }
    label
}
