//! The command palette (Ctrl+K): every command the menus hold, found by
//! typing. While it is open its search field has the keyboard, so a letter
//! never reaches the editor as a shortcut.
use crate::{
    host_contract::{Command, MenuState},
    kit::{Recipes, well_edge},
    menu,
    symbol::{Weight, symbol},
    text_input::{TextInputKind, TextInputView},
    view::Editor,
};
use gpui::{prelude::*, *};
use pm_design::{Elevation, Tokens};
use std::cell::{Cell, RefCell};

const SHOWN_ROWS: usize = 12;

pub(crate) struct Row {
    label: String,
    /// The menu it is in, shown as a section heading and searched with it.
    menu: String,
    shortcut: String,
    name: String,
    args: Vec<serde_json::Value>,
}

/// Every command that would run now, in menu order.
pub(crate) fn rows(state: &MenuState) -> Vec<Row> {
    let shortcut = |name: &str| {
        menu::chord_for(name)
            .map(|chord| menu::linux_shortcut(&chord))
            .unwrap_or_default()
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

/// Groups matched row indices by section (`row.menu`), keeping each section
/// whole at the position of its best match.
fn grouped_sections<'a>(rows: &'a [Row], found: &[usize]) -> Vec<(&'a str, Vec<usize>)> {
    let mut sections: Vec<(&'a str, Vec<usize>)> = Vec::new();
    for &index in found {
        let heading = rows[index].menu.as_str();
        if let Some((_, list)) = sections.iter_mut().find(|(name, _)| *name == heading) {
            list.push(index);
        } else {
            sections.push((heading, vec![index]));
        }
    }
    sections
}

enum DisplayItem<'a> {
    Heading(&'a str, bool),
    Row { selectable: usize, row_index: usize },
}

fn display_items<'a>(rows: &'a [Row], found: &[usize]) -> (Vec<DisplayItem<'a>>, Vec<usize>) {
    let sections = grouped_sections(rows, found);
    let mut items = Vec::with_capacity(found.len() + sections.len());
    let mut order = Vec::with_capacity(found.len());
    for (si, (heading, indices)) in sections.into_iter().enumerate() {
        items.push(DisplayItem::Heading(heading, si == 0));
        for row_index in indices {
            let selectable = order.len();
            order.push(row_index);
            items.push(DisplayItem::Row {
                selectable,
                row_index,
            });
        }
    }
    (items, order)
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
    query: RefCell<String>,
    selected: Cell<usize>,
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
            field.set_placeholder("Search commands…");
            field
        });
        field.update(cx, |field, cx| field.focus_input(window, cx));
        let changed = cx.observe(&field, |_, _, cx| cx.notify());
        Self {
            rows,
            field,
            query: RefCell::default(),
            selected: Cell::new(0),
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

    pub(crate) fn set_selected(&self, index: usize) {
        self.selected.set(index);
    }

    pub(crate) fn key(&self, event: &KeyDownEvent, cx: &App) -> PaletteKey {
        let stroke = &event.keystroke;
        let found = matches(&self.rows, &self.typed(cx));
        let (items, order) = display_items(&self.rows, &found);
        let last = order.len().saturating_sub(1);
        self.follow(cx);
        let current = self.selected.get().min(last);
        let selected = match stroke.key.as_str() {
            "escape" => return PaletteKey::Close,
            "k" if stroke.modifiers.secondary() => return PaletteKey::Close,
            "enter" => {
                return order.get(current).map_or(PaletteKey::Used, |row| {
                    let row = &self.rows[*row];
                    PaletteKey::Run(Command {
                        name: row.name.clone(),
                        args: row.args.clone(),
                        token: None,
                    })
                });
            }
            "down" if current >= last => 0,
            "down" => current + 1,
            "up" if current == 0 => last,
            "up" => current - 1,
            "home" => 0,
            "end" => last,
            "pagedown" => (current + SHOWN_ROWS).min(last),
            "pageup" => current.saturating_sub(SHOWN_ROWS),
            // The keyboard stays in the field.
            "tab" => current,
            _ => return PaletteKey::Field,
        };
        self.selected.set(selected);
        if let Some(visual_index) = items.iter().position(|item| {
            matches!(
                item,
                DisplayItem::Row { selectable, .. } if *selectable == selected
            )
        }) {
            self.scroll.scroll_to_item(visual_index);
        }
        PaletteKey::Used
    }

    fn typed(&self, cx: &App) -> String {
        self.field.read(cx).editing_text()
    }

    /// Another query starts again from its best row.
    fn follow(&self, cx: &App) {
        let typed = self.typed(cx);
        if typed != *self.query.borrow() {
            self.query.replace(typed);
            self.selected.set(0);
            self.scroll.scroll_to_item(0);
        }
    }

    pub(crate) fn element(
        &self,
        t: &Tokens,
        viewport: Size<Pixels>,
        window: &Window,
        cx: &mut Context<Editor>,
    ) -> impl IntoElement + use<> {
        self.follow(cx);
        let typed = self.typed(cx);
        let found = matches(&self.rows, &typed);
        let (items, order) = display_items(&self.rows, &found);
        let selected = self.selected.get().min(order.len().saturating_sub(1));
        let radius = t.radius.xl;
        let inset = t.space.sm;
        let inner = px(t.radius.nested(radius, inset));
        let row_inset = t.space.md + t.space.hair;
        let width = px(t.metrics.palette_width).min(viewport.width - px(t.space.xl * 2.));
        let height = px(t.metrics.palette_height).min(viewport.height * 0.6);
        let empty = order.is_empty();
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
            .gap(px(t.space.xs))
            .corner(t, radius)
            .border_1()
            .border_color(rgb(t.colors.hairline))
            .bg(rgb(t.colors.floating))
            .elevated(t, Elevation::Menu)
            .font_family(pm_design::TEXT_FONT)
            .text_size(px(t.typography.body))
            .text_color(rgb(t.colors.text))
            .on_mouse_down_out(cx.listener(|editor, _, window, cx| {
                if let Some(host) = editor.host.clone() {
                    host.borrow_mut().close_palette(window, cx);
                }
            }))
            .child(
                div()
                    .h(px(t.metrics.control + t.space.sm))
                    .px(px(row_inset))
                    .flex()
                    .items_center()
                    .gap(px(t.space.md))
                    .rounded(inner)
                    .bg(rgb(t.colors.field))
                    .shadow(well_edge(t))
                    .child(symbol(
                        "magnifyingglass",
                        t.metrics.symbol_panel,
                        Weight::Regular,
                        t.colors.muted,
                        window,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .h(px((t.typography.body * t.typography.dense_leading).round()))
                            .child(self.field.clone()),
                    ),
            )
            .child(
                div()
                    .h(px(t.metrics.border))
                    .mx(px(t.space.xs))
                    .bg(rgb(t.colors.separator)),
            )
            .child(
                div()
                    .id("command-palette-rows")
                    .role(Role::ListBox)
                    .max_h(height)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(items.into_iter().enumerate().map(|(at, item)| match item {
                        DisplayItem::Heading(heading, first) => div()
                            .id(("palette-heading", at))
                            .h(px(t.metrics.row - t.space.xs))
                            .flex_shrink_0()
                            .px(px(row_inset))
                            .when(!first, |d| d.mt(px(t.space.xs)))
                            .flex()
                            .items_center()
                            .text_size(px(t.typography.minimum))
                            .font_weight(FontWeight(t.typography.medium_weight))
                            .text_color(rgb(t.colors.muted))
                            .child(heading.to_owned())
                            .into_any_element(),
                        DisplayItem::Row {
                            selectable,
                            row_index,
                        } => {
                            let row = &self.rows[row_index];
                            let (name, args) = (row.name.clone(), row.args.clone());
                            let lit = selectable == selected;
                            div()
                                .id(("palette-row", selectable))
                                .role(Role::ListBoxOption)
                                .aria_selected(lit)
                                .h(px(t.metrics.menu_row))
                                .flex_shrink_0()
                                .px(px(row_inset))
                                .rounded(inner)
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(t.space.lg))
                                .cursor_pointer()
                                .when(lit, |d| d.bg(rgb(t.colors.selected_fill)))
                                .on_hover(cx.listener(move |editor, hovered: &bool, _, cx| {
                                    if *hovered
                                        && let Some(host) = &editor.host
                                    {
                                        host.borrow().set_palette_selected(selectable);
                                        cx.notify();
                                    }
                                }))
                                .child(
                                    div()
                                        .min_w(px(0.))
                                        .flex_1()
                                        .truncate()
                                        .child(row.label.clone()),
                                )
                                .when(!row.shortcut.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .text_size(px(t.typography.minimum))
                                            .text_color(rgb(t.colors.faint))
                                            .child(row.shortcut.clone()),
                                    )
                                })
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
                                .into_any_element()
                        }
                    }))
                    .when(empty, |list| {
                        list.child(
                            div()
                                .h(px(t.metrics.menu_row))
                                .px(px(row_inset))
                                .flex()
                                .items_center()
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
