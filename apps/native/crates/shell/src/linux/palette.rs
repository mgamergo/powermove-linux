//! The command palette (Ctrl+K): every command the menus hold, found by
//! typing. While it is open its search field has the keyboard, so a letter
//! never reaches the editor as a shortcut.
use super::menu_bar::{linux_chord, shortcut_label};
use crate::{
    host_contract::{Command, MenuState},
    menu,
    text_input::{TextInputKind, TextInputView},
    view::Editor,
};
use gpui::{prelude::*, *};
use pm_design::Tokens;

const WIDTH: f32 = 560.;
const SHOWN_ROWS: f32 = 12.;

pub(crate) struct Row {
    label: String,
    /// The menu it is in, shown beside it and searched with it.
    menu: String,
    shortcut: String,
    name: String,
    args: Vec<serde_json::Value>,
}

/// Every command that would run now, in menu order.
pub(crate) fn rows(state: &MenuState) -> Vec<Row> {
    let shortcut = |name: &str| {
        menu::chord_for(name)
            .and_then(|chord| linux_chord(&chord))
            .map_or_else(String::new, shortcut_label)
    };
    let items = |menu: &'static str, items: Vec<menu::Item>| {
        items
            .into_iter()
            .filter(|item| !item.command.is_empty())
            .map(move |item| (menu.to_owned(), item.command, item.args, item.label))
    };
    let titled = |menu: &str, label: &str, command: String| {
        (menu.to_owned(), command, Vec::new(), label.to_owned())
    };
    let mut seen = std::collections::HashSet::new();
    menu::palette_rows()
        .into_iter()
        .map(|(menu, command, label)| {
            let (name, args) = menu::split_palette_command(&command);
            (menu.to_owned(), name.to_owned(), args, label)
        })
        .chain(items("Add Layer", menu::new_layers()))
        .chain(items("Add 3D Layer", menu::new3d()))
        .chain(items("Timeline Tools", menu::timeline_tools()))
        .chain(items("3D View", menu::view3d()))
        .chain(
            state
                .panels
                .iter()
                .map(|(id, title)| titled("Panels", title, format!("panel:toggle:{id}"))),
        )
        .chain(
            state
                .workspaces
                .iter()
                .map(|(id, title, _)| titled("Workspaces", title, format!("workspace:{id}"))),
        )
        .chain(state.recent.iter().map(|(id, name)| {
            titled("Open Recent", name, format!("openRecentProject:{id}"))
        }))
        .filter(|(_, name, args, _)| {
            !matches!(name.as_str(), "palette" | "checkForUpdates" | "newExtension")
                && !(menu::SUBMENUS.contains(&name.as_str()) && args.is_empty())
                && !state.disabled.contains(name)
                && seen.insert(menu::palette_command(name, args))
        })
        .map(|(menu, name, args, label)| Row {
            label: crate::strings::apply(&label).into_owned(),
            menu: crate::strings::apply(&menu).into_owned(),
            shortcut: if args.is_empty() {
                shortcut(&name)
            } else {
                String::new()
            },
            name,
            args,
        })
        .collect()
}

/// The rows that hold every word of `query`, best first: the label starts
/// with it, a word of the label does, the label holds it, the menu's name
/// helps. Menu order breaks ties.
fn matches(rows: &[Row], query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return (0..rows.len()).collect();
    }
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut found: Vec<(u8, usize)> = rows
        .iter()
        .enumerate()
        .filter_map(|(index, row)| {
            let label = row.label.to_lowercase();
            let menu = row.menu.to_lowercase();
            let rank = if label.starts_with(&query) {
                0
            } else if words
                .iter()
                .all(|word| label.split_whitespace().any(|part| part.starts_with(word)))
            {
                1
            } else if words.iter().all(|word| label.contains(word)) {
                2
            } else if words
                .iter()
                .all(|word| label.contains(word) || menu.contains(word))
            {
                3
            } else {
                return None;
            };
            Some((rank, index))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, index)| index).collect()
}

pub(crate) enum PaletteKey {
    /// The search field's own key.
    Field,
    Used,
    Close,
    Run(Command),
}

pub(crate) struct Palette {
    rows: Vec<Row>,
    field: Entity<TextInputView>,
    query: String,
    selected: usize,
    scroll: ScrollHandle,
    /// What had the keyboard before.
    focused: Option<FocusHandle>,
    _changed: Subscription,
}

impl Palette {
    pub(crate) fn open(rows: Vec<Row>, window: &mut Window, cx: &mut Context<Editor>) -> Self {
        let focused = window.focused(cx);
        let field = cx.new(|cx| {
            let mut field = TextInputView::with_kind(
                TextInputKind::Primary,
                "Search Commands",
                String::new(),
                crate::scale().clone(),
                cx,
            );
            field.set_placeholder("Search Commands");
            field
        });
        field.update(cx, |field, cx| field.focus_input(window, cx));
        let changed = cx.observe(&field, |_, _, cx| cx.notify());
        Self {
            rows,
            field,
            query: String::new(),
            selected: 0,
            scroll: ScrollHandle::new(),
            focused,
            _changed: changed,
        }
    }

    pub(crate) fn restore_focus(&self, window: &mut Window, cx: &mut App) {
        match &self.focused {
            Some(focus) => window.focus(focus, cx),
            None => window.blur(cx),
        }
    }

    pub(crate) fn key(&mut self, event: &KeyDownEvent, cx: &App) -> PaletteKey {
        let stroke = &event.keystroke;
        let found = matches(&self.rows, &self.typed(cx));
        let last = found.len().saturating_sub(1);
        self.follow(cx);
        let selected = match stroke.key.as_str() {
            "escape" => return PaletteKey::Close,
            "k" if stroke.modifiers.secondary() => return PaletteKey::Close,
            "enter" => {
                return found.get(self.selected).map_or(PaletteKey::Used, |row| {
                    let row = &self.rows[*row];
                    PaletteKey::Run(Command {
                        name: row.name.clone(),
                        args: row.args.clone(),
                        token: None,
                    })
                });
            }
            "down" if self.selected >= last => 0,
            "down" => self.selected + 1,
            "up" if self.selected == 0 => last,
            "up" => self.selected - 1,
            "pagedown" => (self.selected + SHOWN_ROWS as usize).min(last),
            "pageup" => self.selected.saturating_sub(SHOWN_ROWS as usize),
            // The keyboard stays in the field.
            "tab" => self.selected,
            _ => return PaletteKey::Field,
        };
        self.selected = selected;
        self.scroll.scroll_to_item(selected);
        PaletteKey::Used
    }

    fn typed(&self, cx: &App) -> String {
        self.field.read(cx).editing_text()
    }

    /// Another query starts again from its best row.
    fn follow(&mut self, cx: &App) {
        let typed = self.typed(cx);
        if typed != self.query {
            self.query = typed;
            self.selected = 0;
            self.scroll.scroll_to_item(0);
        }
    }

    pub(crate) fn element(
        &self,
        t: &Tokens,
        viewport: Size<Pixels>,
        cx: &mut Context<Editor>,
    ) -> impl IntoElement + use<> {
        let typed = self.typed(cx);
        // A query typed since the last key shows its best row as chosen.
        let selected = if typed == self.query { self.selected } else { 0 };
        let found = matches(&self.rows, &typed);
        let (radius, inset) = (t.radius.lg, t.space.xs);
        let inner = px(t.radius.nested(radius, inset));
        let width = px(WIDTH).min(viewport.width - px(t.space.xl * 2.));
        let height = px(t.metrics.menu_row * SHOWN_ROWS).min(viewport.height * 0.6);
        let empty = found.is_empty();
        div()
            .id("command-palette")
            .debug_selector(|| "command-palette".into())
            .role(Role::Dialog)
            .aria_label("Commands")
            .occlude()
            .ml((viewport.width - width) / 2.)
            .mt(px(t.space.xl))
            .w(width)
            .p(px(inset))
            .flex()
            .flex_col()
            .gap(px(inset))
            .rounded(px(radius))
            .border_1()
            .border_color(rgb(t.colors.hairline))
            .bg(rgb(t.colors.floating))
            .shadow(crate::kit::shadows(t, pm_design::Elevation::Menu))
            .text_size(px(t.typography.body))
            .text_color(rgb(t.colors.text))
            .on_mouse_down_out(cx.listener(|editor, _, window, cx| {
                if let Some(host) = editor.host.clone() {
                    host.borrow_mut().close_palette(window, cx);
                }
            }))
            .child(
                div()
                    .px(px(t.space.sm))
                    .py(px(t.space.xs))
                    .rounded(inner)
                    .bg(rgb(t.colors.field))
                    .child(self.field.clone()),
            )
            .child(
                div()
                    .id("command-palette-rows")
                    .role(Role::ListBox)
                    .max_h(height)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(found.into_iter().enumerate().map(|(at, index)| {
                        let row = &self.rows[index];
                        let (name, args) = (row.name.clone(), row.args.clone());
                        div()
                            .id(at)
                            .role(Role::ListBoxOption)
                            .h(px(t.metrics.menu_row))
                            .flex_shrink_0()
                            .px(px(t.space.sm))
                            .rounded(inner)
                            .flex()
                            .items_center()
                            .gap(px(t.space.sm))
                            .cursor_pointer()
                            .when(at == selected, |d| d.bg(rgb(t.colors.selected_fill)))
                            .hover_style(|d| d.bg(rgb(t.colors.hover)))
                            .child(div().truncate().child(row.label.clone()))
                            .child(
                                div()
                                    .flex_1()
                                    .text_color(rgb(t.colors.muted))
                                    .child(row.menu.clone()),
                            )
                            .child(
                                div()
                                    .text_color(rgb(t.colors.secondary))
                                    .child(row.shortcut.clone()),
                            )
                            .on_click(cx.listener(move |editor, _, window, cx| {
                                if let Some(host) = editor.host.clone() {
                                    host.borrow_mut().close_palette(window, cx);
                                }
                                editor.command(
                                    Command {
                                        name: name.clone(),
                                        args: args.clone(),
                                        token: None,
                                    },
                                    window,
                                    cx,
                                );
                            }))
                    }))
                    .when(empty, |list| {
                        list.child(
                            div()
                                .p(px(t.space.sm))
                                .text_color(rgb(t.colors.muted))
                                .child("No commands match"),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{MenuState, Row, matches, rows};

    fn labels(rows: &[Row], query: &str) -> Vec<String> {
        matches(rows, query)
            .into_iter()
            .map(|index| rows[index].label.clone())
            .collect()
    }

    #[test]
    fn typing_finds_commands_by_label_and_menu() {
        let all = rows(&MenuState::default());
        assert_eq!(matches(&all, "  ").len(), all.len());
        assert_eq!(labels(&all, "import fold")[0], "Import Folder…");
        assert_eq!(labels(&all, "IMPORT")[0], "Import Media…");
        assert!(labels(&all, "cube").iter().any(|label| label == "Cube"));
        assert!(labels(&all, "no such command").is_empty());
    }

    #[test]
    fn rows_leave_out_what_cannot_run() {
        let state = MenuState {
            disabled: ["export".to_owned()].into(),
            panels: vec![("mixer".into(), "Audio Mixer".into())],
            ..Default::default()
        };
        let all = rows(&state);
        let has = |name: &str| all.iter().any(|row| row.name == name);
        assert!(has("panel:toggle:mixer") && has("import"));
        assert!(!has("export") && !has("palette") && !has("openRecent"));
    }
}
