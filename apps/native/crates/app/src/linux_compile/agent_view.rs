//! Linux GPUI presentation helpers and rich floating pickers for the Agent panel.
//!
//! Owns the Agent composer focus/radius framing and the anchored GPUI menus for
//! threads (with search, status, selection, delete and empty state), models,
//! reasoning effort, access modes (with muted descriptions) and typed pickers.
use crate::session::Controller;
use gpui::{prelude::*, *};
use pm_builtins::{Builtins, PlatformRequest};
use pm_design::{Elevation, Text, Tokens};
use pm_shell::kit::{self, Recipes};
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Clone, Copy, Default)]
pub(crate) struct AgentNodeState {
    pub(crate) composer_focused: bool,
    pub(crate) send_ready: bool,
    pub(crate) connect_with_composer: bool,
}

/// Styles Agent panel surfaces on Linux (12px composer with neutral focus edge,
/// round orange Send / round raised Stop buttons, and framed suggestion rows)
/// without changing the shared TSX contract tested across platforms.
pub(crate) fn decorate_agent_node(
    mut element: Stateful<Div>,
    tokens: &Tokens,
    semantic: Option<&str>,
    parent_semantic: Option<&str>,
    symbol: Option<&str>,
    state: AgentNodeState,
) -> Stateful<Div> {
    if semantic == Some("agent-composer") {
        element = element.rounded(px(tokens.radius.lg)).mt(px(tokens.space.md));
        if state.composer_focused {
            element = element.border_color(rgb(tokens.colors.focus));
        }
    } else if semantic == Some("agent-conversation-content") && state.connect_with_composer {
        element = element
            .pt(px(tokens.metrics.gap))
            .pb(px(tokens.metrics.inset));
    } else if matches!(symbol, Some("composer.send" | "arrow.turn.down.right" | "text.append"))
        && parent_semantic == Some("agent-send")
    {
        element = element
            .rounded_full()
            .bg(rgb(if state.send_ready {
                tokens.colors.accent
            } else {
                tokens.colors.composer_send_idle
            }));
    } else if symbol == Some("composer.stop") && parent_semantic == Some("agent-stop") {
        element = element
            .rounded_full()
            .bg(rgb(tokens.colors.raised))
            .border(px(tokens.metrics.border))
            .border_color(rgb(tokens.colors.hairline));
    } else if parent_semantic == Some("agent-suggestions") {
        element = element
            .min_h(px(tokens.metrics.inspector_row))
            .px(px(tokens.space.lg))
            .bg(rgb(tokens.colors.fill))
            .border(px(tokens.metrics.border))
            .border_color(rgb(tokens.colors.hairline))
            .rounded(px(tokens.radius.md));
    }
    element
}

/// Overrides the glyph ink for the Linux round orange Send button so its arrow
/// stays high-contrast white on the accent circle.
pub(crate) fn agent_symbol_ink(
    tokens: &Tokens,
    symbol: &str,
    parent_semantic: Option<&str>,
    send_ready: bool,
) -> Option<u32> {
    if matches!(symbol, "composer.send" | "arrow.turn.down.right" | "text.append")
        && parent_semantic == Some("agent-send")
    {
        return Some(if send_ready {
            tokens.colors.selected_text
        } else {
            tokens.colors.muted
        });
    }
    if symbol == "composer.stop" && parent_semantic == Some("agent-stop") {
        return Some(tokens.colors.text);
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PickerKind {
    Threads,
    Chooser,
    Effort,
    Model,
    Access,
    Add,
    Typed,
}

impl PickerKind {
    fn from_request(input: &Value) -> Self {
        if input["typed"].is_string() {
            return Self::Typed;
        }
        match input["picker"].as_str() {
            Some("threads") => Self::Threads,
            Some("chooser") => {
                if input["menu"].as_str() == Some("effort") {
                    Self::Effort
                } else {
                    Self::Chooser
                }
            }
            Some("model") => Self::Model,
            Some("access") => Self::Access,
            Some("add") => Self::Add,
            _ => Self::Model,
        }
    }
}

#[derive(Clone, Debug)]
struct MenuOption {
    index: usize,
    kind: Option<String>,
    label: String,
    detail: String,
    time: String,
    category: Option<String>,
    icon: Option<String>,
    value: Value,
    delete_value: Option<Value>,
    checked: bool,
    disabled: bool,
    informational: bool,
    stays: bool,
    separator_after: bool,
}

impl MenuOption {
    fn from_value(index: usize, v: &Value) -> Option<Self> {
        let label = v["label"].as_str()?.to_owned();
        let kind = v["kind"].as_str().map(str::to_owned);
        let informational = v["informational"] == true
            || matches!(kind.as_deref(), Some("heading" | "status"));
        let disabled = informational
            || v["disabled"] == true
            || v["value"].as_str().is_none_or(|s| s.is_empty());
        Some(Self {
            index,
            kind,
            label,
            detail: v["detail"].as_str().unwrap_or_default().to_owned(),
            time: v["time"].as_str().unwrap_or_default().to_owned(),
            category: v["category"].as_str().map(str::to_owned),
            icon: v["icon"].as_str().map(str::to_owned),
            value: v["value"].clone(),
            delete_value: v["deleteValue"].as_str().map(|s| json!(s)),
            checked: v["checked"] == true,
            disabled,
            informational,
            stays: v["stays"] == true,
            separator_after: v["separatorAfter"] == true,
        })
    }
}

#[derive(Clone)]
struct MenuRequestData {
    runtime: Arc<Builtins>,
    request_id: u64,
    kind: PickerKind,
    anchor: Option<Bounds<Pixels>>,
    searchable: bool,
    placeholder: String,
    options: Vec<MenuOption>,
    usage: Vec<(String, String)>,
}

/// Anchored GPUI floating picker for all Agent panel menus on Linux.
pub(crate) struct AgentMenuView {
    controller: WeakEntity<Controller>,
    data: MenuRequestData,
    query: String,
    highlighted: Option<usize>,
    scroll_to_highlighted: bool,
    dismissed: bool,
    scroll: ScrollHandle,
}

impl AgentMenuView {
    fn new(
        controller: WeakEntity<Controller>,
        data: MenuRequestData,
        _cx: &mut Context<Self>,
    ) -> Self {
        let highlighted = first_selectable(&data.options, "");
        Self {
            controller,
            data,
            query: String::new(),
            highlighted,
            scroll_to_highlighted: true,
            dismissed: false,
            scroll: ScrollHandle::new(),
        }
    }

    fn update_data(&mut self, data: MenuRequestData, keep_request: bool, cx: &mut Context<Self>) {
        if keep_request {
            self.data.options = data.options;
            self.data.usage = data.usage;
            self.data.searchable = data.searchable;
        } else {
            self.data = data;
        }
        self.highlighted = first_selectable(&self.data.options, &self.query);
        self.scroll_to_highlighted = true;
        cx.notify();
    }

    fn visible_options(&self) -> Vec<&MenuOption> {
        let q = self.query.trim().to_lowercase();
        self.data
            .options
            .iter()
            .filter(|opt| {
                if matches!(opt.kind.as_deref(), Some("harness")) {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                if opt.informational {
                    return false;
                }
                opt.label.to_lowercase().contains(&q) || opt.detail.to_lowercase().contains(&q)
            })
            .collect()
    }

    fn harnesses(&self) -> Vec<&MenuOption> {
        self.data
            .options
            .iter()
            .filter(|opt| opt.kind.as_deref() == Some("harness"))
            .collect()
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let selectable: Vec<usize> = self
            .visible_options()
            .into_iter()
            .filter(|o| !o.disabled)
            .map(|o| o.index)
            .collect();
        if selectable.is_empty() {
            self.highlighted = None;
            return;
        }
        let next = match self
            .highlighted
            .and_then(|h| selectable.iter().position(|&i| i == h))
        {
            Some(pos) => {
                let len = selectable.len() as isize;
                selectable[((pos as isize + delta).rem_euclid(len)) as usize]
            }
            None => selectable[0],
        };
        self.highlighted = Some(next);
        self.scroll_to_highlighted = true;
        cx.notify();
    }

    fn choose_index(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.dismissed {
            return;
        }
        let Some(opt) = self.data.options.iter().find(|o| o.index == index) else {
            return;
        };
        if opt.disabled {
            return;
        }
        let value = opt.value.clone();
        let stays = opt.stays;
        let runtime = self.data.runtime.clone();
        let request_id = self.data.request_id;
        let controller = self.controller.clone();
        runtime.platform_reply(request_id, Ok(value));
        if !stays {
            self.dismissed = true;
            cx.defer(move |cx| {
                let _ = controller.update(cx, |c, cx| {
                    c.builtins.agent_menu = None;
                    cx.notify();
                });
            });
        }
    }

    fn choose_delete(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.dismissed {
            return;
        }
        let Some(value) = self
            .data
            .options
            .iter()
            .find(|o| o.index == index)
            .and_then(|o| o.delete_value.clone())
        else {
            return;
        };
        let runtime = self.data.runtime.clone();
        let request_id = self.data.request_id;
        let controller = self.controller.clone();
        self.dismissed = true;
        runtime.platform_reply(request_id, Ok(value));
        cx.defer(move |cx| {
            let _ = controller.update(cx, |c, cx| {
                c.builtins.agent_menu = None;
                cx.notify();
            });
        });
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        if self.dismissed {
            return;
        }
        self.dismissed = true;
        let runtime = self.data.runtime.clone();
        let request_id = self.data.request_id;
        let controller = self.controller.clone();
        runtime.platform_reply(request_id, Ok(Value::Null));
        cx.defer(move |cx| {
            let _ = controller.update(cx, |c, cx| {
                c.builtins.agent_menu = None;
                cx.notify();
            });
        });
    }

    pub(crate) fn handle_key(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let m = &event.keystroke.modifiers;
        if m.control || m.alt || m.platform {
            return false;
        }
        match event.keystroke.key.as_str() {
            "escape" => {
                self.dismiss(cx);
                true
            }
            "up" => {
                self.step(-1, cx);
                true
            }
            "down" => {
                self.step(1, cx);
                true
            }
            "left" | "right" if self.query.is_empty() => {
                let harnesses = self.harnesses();
                if harnesses.len() >= 2 {
                    let active = harnesses.iter().position(|h| h.checked).unwrap_or(0);
                    let delta: isize = if event.keystroke.key == "left" { -1 } else { 1 };
                    let next =
                        ((active as isize + delta).rem_euclid(harnesses.len() as isize)) as usize;
                    let idx = harnesses[next].index;
                    self.choose_index(idx, cx);
                    true
                } else {
                    false
                }
            }
            "enter" => {
                if let Some(index) = self.highlighted {
                    self.choose_index(index, cx);
                } else {
                    self.dismiss(cx);
                }
                true
            }
            "backspace" if self.data.searchable => {
                self.query.pop();
                self.highlighted = first_selectable(&self.data.options, &self.query);
                self.scroll_to_highlighted = true;
                cx.notify();
                true
            }
            _ if self.data.searchable => {
                if let Some(ch) = event.keystroke.key_char.as_deref()
                    && !ch.is_empty()
                    && !ch.chars().any(char::is_control)
                {
                    self.query.push_str(ch);
                    self.highlighted = first_selectable(&self.data.options, &self.query);
                    self.scroll_to_highlighted = true;
                    cx.notify();
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    fn menu_width(&self, t: &Tokens) -> f32 {
        match self.data.kind {
            PickerKind::Threads => 284.,
            PickerKind::Access => 300.,
            PickerKind::Chooser => t.metrics.chooser_list.min(300.),
            PickerKind::Model => 260.,
            PickerKind::Effort => 164.,
            PickerKind::Add => 210.,
            PickerKind::Typed => 272.,
        }
    }

    fn estimated_height(&self, t: &Tokens) -> f32 {
        let mut h = t.space.xs * 2.;
        if self.data.searchable {
            h += t.metrics.control + t.space.sm;
        }
        if !self.harnesses().is_empty() {
            h += t.metrics.control + t.space.sm;
        }
        if self.data.kind == PickerKind::Access {
            h += 24.;
        }
        let visible = self.visible_options();
        if visible.is_empty() {
            h += 52.;
        } else {
            let mut last_cat: Option<&str> = None;
            for opt in &visible {
                if let Some(cat) = opt.category.as_deref()
                    && Some(cat) != last_cat
                {
                    if last_cat.is_some() {
                        h += 9.;
                    }
                    h += 24.;
                    last_cat = Some(cat);
                }
                if opt.informational {
                    h += 24.;
                } else if !opt.detail.is_empty() {
                    h += 50.;
                } else {
                    h += t.metrics.row;
                }
                if opt.separator_after || (self.data.kind == PickerKind::Threads && opt.value.as_str() == Some("new")) {
                    h += 9.;
                }
            }
        }
        if !self.data.usage.is_empty() {
            h += 30.;
        }
        h.min(t.metrics.chooser_height)
    }

    fn position(&self, viewport: Size<Pixels>, t: &Tokens) -> Point<Pixels> {
        let width = self.menu_width(t);
        let height = self.estimated_height(t);
        let margin = t.space.md;
        let gap = t.space.sm;
        let vw = f32::from(viewport.width);
        let vh = f32::from(viewport.height);
        let (x, y) = if let Some(anchor) = self.data.anchor {
            let ax = f32::from(anchor.origin.x);
            let ay = f32::from(anchor.origin.y);
            let ab = f32::from(anchor.bottom());
            let prefer_below = self.data.kind == PickerKind::Threads;
            let y = if prefer_below {
                if ab + gap + height + margin <= vh {
                    ab + gap
                } else {
                    (ay - height - gap).max(margin)
                }
            } else if ay - height - gap >= margin {
                ay - height - gap
            } else {
                (ab + gap).min((vh - height - margin).max(margin))
            };
            let x = ax.min((vw - width - margin).max(margin)).max(margin);
            (x, y)
        } else {
            (
                (vw - width - margin).max(margin),
                (vh - height - 80.).max(margin),
            )
        };
        point(px(x), px(y))
    }
}

fn first_selectable(options: &[MenuOption], query: &str) -> Option<usize> {
    let q = query.trim().to_lowercase();
    options
        .iter()
        .find(|o| {
            !o.disabled
                && o.kind.as_deref() != Some("harness")
                && (q.is_empty()
                    || o.label.to_lowercase().contains(&q)
                    || o.detail.to_lowercase().contains(&q))
        })
        .map(|o| o.index)
}

impl Render for AgentMenuView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = pm_shell::scale().clone();
        let width = self.menu_width(&t);
        let radius = t.radius.lg;
        let inset = t.space.xs;
        let row_radius = t.radius.nested(radius, inset);
        let pos = self.position(window.viewport_size(), &t);
        let harnesses: Vec<MenuOption> = self.harnesses().into_iter().cloned().collect();
        let visible: Vec<MenuOption> = self.visible_options().into_iter().cloned().collect();
        let show_check_col = visible.iter().any(|o| !o.informational)
            && self.data.kind != PickerKind::Add
            && self.data.kind != PickerKind::Typed;
        let is_threads = self.data.kind == PickerKind::Threads;
        let is_access = self.data.kind == PickerKind::Access;

        let mut list_items: Vec<AnyElement> = Vec::new();
        let mut highlighted_child: Option<usize> = None;
        if is_access {
            list_items.push(
                div()
                    .px(px(t.space.md))
                    .pt(px(t.space.xs))
                    .pb(px(t.space.xs))
                    .text_role(&t, Text::Caption)
                    .text_color(rgb(t.colors.muted))
                    .child("How should agent actions be approved?")
                    .into_any_element(),
            );
        }

        if visible.is_empty() {
            let empty_msg = if !self.query.trim().is_empty() {
                if is_threads {
                    format!("No threads match “{}”.", self.query.trim())
                } else {
                    format!("No matches for “{}”.", self.query.trim())
                }
            } else if is_threads {
                "No threads yet".to_owned()
            } else {
                "No options available".to_owned()
            };
            list_items.push(
                div()
                    .px(px(t.space.lg))
                    .py(px(t.space.xl))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_role(&t, Text::Body)
                    .text_color(rgb(t.colors.muted))
                    .child(empty_msg)
                    .into_any_element(),
            );
        } else {
            let mut last_category: Option<String> = None;
            for opt in visible {
                if let Some(cat) = &opt.category
                    && last_category.as_deref() != Some(cat.as_str())
                {
                    if last_category.is_some() {
                        list_items.push(
                            div()
                                .h(px(t.metrics.border.max(1.)))
                                .mx(px(t.space.sm))
                                .my(px(t.space.xs))
                                .bg(rgb(t.colors.separator))
                                .into_any_element(),
                        );
                    }
                    list_items.push(
                        div()
                            .px(px(t.space.md))
                            .pt(px(t.space.sm))
                            .pb(px(t.space.hair))
                            .text_role(&t, Text::Caption)
                            .text_color(rgb(t.colors.muted))
                            .child(cat.clone())
                            .into_any_element(),
                    );
                    last_category = Some(cat.clone());
                }

                if opt.informational {
                    let is_status = opt.kind.as_deref() == Some("status");
                    list_items.push(
                        div()
                            .px(px(t.space.md))
                            .pt(px(if is_status { t.space.sm } else { t.space.sm }))
                            .pb(px(if is_status { t.space.xs } else { t.space.hair }))
                            .text_role(&t, if is_status { Text::Body } else { Text::Caption })
                            .text_color(rgb(t.colors.muted))
                            .child(opt.label.clone())
                            .into_any_element(),
                    );
                    continue;
                }

                let index = opt.index;
                let highlighted = self.highlighted == Some(index);
                let is_action = opt.kind.as_deref() == Some("action");
                let is_add = opt.kind.as_deref() == Some("add");
                let is_new_thread = is_threads && opt.value.as_str() == Some("new");
                let is_full_access = is_access && opt.value.as_str() == Some("full");

                // Split trailing " · Working…" from thread labels so status renders muted on the right.
                let (display_label, trailing_status) = if is_threads
                    && let Some((head, tail)) = opt.label.rsplit_once(" · ")
                {
                    (head.to_owned(), Some(tail.to_owned()))
                } else {
                    (opt.label.clone(), None)
                };

                let title_color = if opt.disabled {
                    t.colors.faint
                } else if is_full_access {
                    t.colors.warning
                } else if is_action {
                    t.colors.accent_text
                } else {
                    t.colors.text
                };

                let row_bg = if opt.checked && is_threads {
                    Some(t.colors.selected_fill)
                } else if highlighted {
                    Some(t.colors.hover)
                } else {
                    None
                };

                let has_detail = !opt.detail.is_empty();
                let group_name: SharedString = format!("agent-menu-row-{index}").into();
                let mut row = div()
                    .id(("agent-menu-row", index))
                    .group(group_name.clone())
                    .role(Role::MenuItem)
                    .flex()
                    .items_center()
                    .gap(px(t.space.sm))
                    .min_h(px(t.metrics.row))
                    .when(has_detail, |d| d.py(px(t.space.sm)).items_start())
                    .px(px(t.space.md))
                    .rounded(px(row_radius))
                    .when_some(row_bg, |d, bg| d.bg(rgb(bg)));

                if show_check_col {
                    let check_slot = div()
                        .flex_none()
                        .w(px(t.metrics.symbol_inline))
                        .h(px(t.metrics.symbol_inline))
                        .when(has_detail, |d| d.mt(px(2.)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(opt.checked, |d| {
                            d.child(pm_shell::symbol::symbol(
                                "checkmark",
                                t.metrics.symbol_inline,
                                pm_shell::symbol::Weight::Medium,
                                t.colors.text,
                                window,
                            ))
                        })
                        .when(!opt.checked && is_new_thread, |d| {
                            d.child(pm_shell::symbol::symbol(
                                "plus",
                                t.metrics.symbol_inline,
                                pm_shell::symbol::Weight::Regular,
                                t.colors.secondary,
                                window,
                            ))
                        });
                    row = row.child(check_slot);
                }

                if let Some(icon) = opt.icon.as_deref() {
                    row = row.child(pm_shell::symbol::symbol(
                        icon,
                        t.metrics.symbol_panel,
                        pm_shell::symbol::Weight::Regular,
                        t.colors.secondary,
                        window,
                    ));
                } else if is_full_access {
                    row = row.child(
                        div()
                            .flex_none()
                            .mt(px(2.))
                            .child(pm_shell::symbol::symbol(
                                "exclamationmark.triangle.fill",
                                t.metrics.symbol_inline,
                                pm_shell::symbol::Weight::Regular,
                                t.colors.warning,
                                window,
                            )),
                    );
                } else if is_add {
                    row = row.child(pm_shell::symbol::symbol(
                        "gearshape",
                        t.metrics.symbol_inline,
                        pm_shell::symbol::Weight::Regular,
                        t.colors.muted,
                        window,
                    ));
                }

                let text_col = if has_detail {
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(t.space.hair))
                        .child(
                            div()
                                .text_role(&t, Text::Body)
                                .text_color(rgb(title_color))
                                .child(display_label),
                        )
                        .child(
                            div()
                                .text_role(&t, Text::Caption)
                                .text_color(rgb(t.colors.muted))
                                .child(opt.detail.clone()),
                        )
                        .into_any_element()
                } else {
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .truncate()
                        .text_role(&t, Text::Body)
                        .text_color(rgb(title_color))
                        .child(display_label)
                        .into_any_element()
                };
                row = row.child(text_col);

                let trailing_meta = trailing_status.or_else(|| {
                    (!opt.time.is_empty()).then(|| opt.time.clone())
                });
                if let Some(status) = trailing_meta {
                    row = row.child(
                        div()
                            .flex_none()
                            .text_role(&t, Text::Caption)
                            .font_features(kit::tabular())
                            .text_color(rgb(t.colors.muted))
                            .child(status),
                    );
                }

                if opt.delete_value.is_some() {
                    let del_hover = t.colors.fill_strong;
                    row = row.child(
                        div()
                            .id(("agent-menu-del", index))
                            .flex_none()
                            .size(px(t.metrics.hit))
                            .rounded(px(t.radius.xs))
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(0.)
                            .group_hover_style(group_name.clone(), |s| s.opacity(1.))
                            .hover_style(move |s| s.bg(rgb(del_hover)))
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.choose_delete(index, cx);
                            }))
                            .child(pm_shell::symbol::symbol(
                                "trash",
                                t.metrics.symbol_inline,
                                pm_shell::symbol::Weight::Regular,
                                t.colors.muted,
                                window,
                            )),
                    );
                }

                if !opt.disabled {
                    let hover_bg = t.colors.hover;
                    row = row
                        .cursor_pointer()
                        .hover_style(move |s| s.bg(rgb(hover_bg)))
                        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                            if *hovered && this.highlighted != Some(index) {
                                this.highlighted = Some(index);
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.choose_index(index, cx);
                        }));
                }

                if highlighted {
                    highlighted_child = Some(list_items.len());
                }
                list_items.push(row.into_any_element());

                if opt.separator_after || is_new_thread {
                    list_items.push(
                        div()
                            .h(px(t.metrics.border.max(1.)))
                            .mx(px(t.space.sm))
                            .my(px(t.space.xs))
                            .bg(rgb(t.colors.separator))
                            .into_any_element(),
                    );
                }
            }
        }

        let mut card = div()
            .id("agent-menu-surface")
            .role(Role::Menu)
            .w(px(width))
            .flex()
            .flex_col()
            .p(px(inset))
            .rounded(px(radius))
            .bg(rgb(t.colors.floating))
            .border(px(t.metrics.border))
            .border_color(rgb(t.colors.hairline))
            .shadow(kit::shadows(&t, Elevation::Menu))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.dismiss(cx)));

        if !harnesses.is_empty() {
            let track_r = t.metrics.control_radius;
            let seg_r = t.radius.nested(track_r, t.space.hair);
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(t.space.hair))
                    .p(px(t.space.hair))
                    .mb(px(t.space.xs))
                    .rounded(px(track_r))
                    .bg(rgb(t.colors.fill))
                    .children(harnesses.into_iter().map(|h| {
                        let idx = h.index;
                        let active = h.checked;
                        let hover_bg = t.colors.hover;
                        div()
                            .id(("agent-menu-harness", idx))
                            .flex_1()
                            .h(px(t.metrics.hit))
                            .px(px(t.space.sm))
                            .rounded(px(seg_r))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(t.space.xs))
                            .text_role(&t, Text::Label)
                            .text_color(rgb(if active {
                                t.colors.text
                            } else {
                                t.colors.secondary
                            }))
                            .when(active, |d| d.bg(rgb(t.colors.fill_strong)))
                            .when(!active, |d| d.hover_style(move |s| s.bg(rgb(hover_bg))))
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.choose_index(idx, cx);
                            }))
                            .children(h.icon.as_deref().map(|icon| {
                                pm_shell::symbol::symbol(
                                    icon,
                                    t.metrics.symbol_inline,
                                    pm_shell::symbol::Weight::Regular,
                                    if active { t.colors.text } else { t.colors.secondary },
                                    window,
                                )
                            }))
                            .child(h.label)
                    })),
            );
        }

        if self.data.searchable {
            let empty = self.query.is_empty();
            let shown = if empty {
                self.data.placeholder.clone()
            } else {
                self.query.clone()
            };
            card = card.child(
                div()
                    .id("agent-menu-search")
                    .flex()
                    .items_center()
                    .gap(px(t.space.sm))
                    .h(px(t.metrics.control))
                    .px(px(t.space.md))
                    .mb(px(t.space.xs))
                    .rounded(px(row_radius))
                    .bg(rgb(t.colors.field))
                    .border(px(t.metrics.border))
                    .border_color(rgb(t.colors.hairline))
                    .child(pm_shell::symbol::symbol(
                        "magnifyingglass",
                        t.metrics.symbol_inline,
                        pm_shell::symbol::Weight::Regular,
                        t.colors.muted,
                        window,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .overflow_hidden()
                            .text_role(&t, Text::Body)
                            .text_color(rgb(if empty {
                                t.colors.faint
                            } else {
                                t.colors.text
                            }))
                            .child(div().min_w_0().whitespace_nowrap().truncate().child(shown))
                            .when(!empty, |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .ml(px(1.))
                                        .w(px(1.))
                                        .h(px((t.typography.body * 1.2).round()))
                                        .bg(rgb(t.colors.text)),
                                )
                            }),
                    ),
            );
        }

        if self.scroll_to_highlighted {
            self.scroll_to_highlighted = false;
            if let Some(child_idx) = highlighted_child {
                self.scroll.scroll_to_item(child_idx);
            }
        }

        let max_list_h = (t.metrics.chooser_height - 64.).max(160.);
        card = card.child(
            div()
                .id("agent-menu-list")
                .flex()
                .flex_col()
                .max_h(px(max_list_h))
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .children(list_items),
        );

        if !self.data.usage.is_empty() {
            card = card.child(
                div()
                    .mt(px(t.space.xs))
                    .pt(px(t.space.xs))
                    .px(px(t.space.md))
                    .border_t(px(t.metrics.border))
                    .border_color(rgb(t.colors.separator))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(t.space.md))
                    .children(self.data.usage.iter().map(|(k, v)| {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(t.space.xs))
                            .text_role(&t, Text::Caption)
                            .child(div().text_color(rgb(t.colors.muted)).child(k.clone()))
                            .child(div().text_color(rgb(t.colors.secondary)).child(v.clone()))
                    })),
            );
        }

        div()
            .id("agent-menu-backdrop")
            .absolute()
            .left(pos.x)
            .top(pos.y)
            .child(deferred(anchored().position(pos).snap_to_window().child(card)).priority(3))
    }
}

impl Controller {
    pub(crate) fn open_agent_menu(
        &mut self,
        runtime: &Arc<Builtins>,
        request: &PlatformRequest,
        cx: &mut Context<Self>,
    ) {
        let kind = PickerKind::from_request(&request.input);
        let raw_options = if request.input["typed"] == "names" {
            self.agent_project_name_options()
        } else {
            request.input["options"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        };
        let options: Vec<MenuOption> = raw_options
            .iter()
            .enumerate()
            .filter_map(|(i, v)| MenuOption::from_value(i, v))
            .collect();
        let usage: Vec<(String, String)> = request.input["usage"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|pair| {
                Some((pair[0].as_str()?.to_owned(), pair[1].as_str()?.to_owned()))
            })
            .collect();
        let anchor = request.input["anchor"].as_u64().and_then(|id| {
            let view = self.builtins.views.get(&request.panel)?;
            if request.input["typed"].is_string() {
                view.read(cx).semantic_bounds("agent-composer")
            } else {
                view.read(cx).anchor_bounds(id)
            }
        });
        let searchable = request.input["search"] == true
            || kind == PickerKind::Threads
            || kind == PickerKind::Typed
            || (kind == PickerKind::Chooser && options.iter().filter(|o| o.kind.as_deref() == Some("model")).count() > 6);
        let placeholder = request.input["placeholder"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(match kind {
                PickerKind::Threads => "Search threads…",
                PickerKind::Chooser | PickerKind::Model => "Search models…",
                _ => "Search…",
            })
            .to_owned();

        let data = MenuRequestData {
            runtime: runtime.clone(),
            request_id: request.id,
            kind,
            anchor,
            searchable,
            placeholder,
            options,
            usage,
        };

        if request.input["refresh"] == true {
            if let Some(menu) = &self.builtins.agent_menu
                && !menu.read(cx).dismissed
            {
                menu.update(cx, |m, cx| m.update_data(data, true, cx));
            }
            runtime.platform_reply(request.id, Ok(Value::Null));
            return;
        }

        if request.input["update"] == true {
            if let Some(menu) = &self.builtins.agent_menu
                && !menu.read(cx).dismissed
            {
                menu.update(cx, |m, cx| m.update_data(data, false, cx));
                cx.notify();
            } else {
                runtime.platform_reply(request.id, Ok(Value::Null));
            }
            return;
        }

        // Replace any previously open menu cleanly.
        if let Some(previous) = self.builtins.agent_menu.take() {
            let (prev_rt, prev_id) = previous.read_with(cx, |m, _| {
                (m.data.runtime.clone(), m.data.request_id)
            });
            prev_rt.platform_reply(prev_id, Ok(Value::Null));
        }

        if data.options.is_empty() && kind != PickerKind::Threads {
            runtime.platform_reply(request.id, Ok(Value::Null));
            return;
        }

        // Dismiss any plain shell context menu that might be open.
        self.host.borrow().dismiss_transients();

        let weak = cx.entity().downgrade();
        let entity = cx.new(|cx| AgentMenuView::new(weak, data, cx));
        self.builtins.agent_menu = Some(entity);
        cx.notify();
    }

    pub(crate) fn agent_menu_active(&self) -> bool {
        self.builtins.agent_menu.is_some()
    }

    pub(crate) fn agent_menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(menu) = self.builtins.agent_menu.clone() else {
            return false;
        };
        menu.update(cx, |m, cx| m.handle_key(event, window, cx))
    }

    pub(crate) fn agent_menu_overlay(&self) -> Option<AnyElement> {
        self.builtins
            .agent_menu
            .clone()
            .map(|m| m.into_any_element())
    }

    fn agent_project_name_options(&self) -> Vec<Value> {
        self.published
            .as_ref()
            .map(|p| crate::project_actions::project_names(p, &self.asset_names()))
            .unwrap_or_default()
            .into_iter()
            .map(|(category, name)| json!({"label": name, "value": name, "category": category}))
            .collect()
    }
}
