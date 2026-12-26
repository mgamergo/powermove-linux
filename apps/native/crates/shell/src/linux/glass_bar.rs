//! GPUI timeline review controls. All measurements use the same text system
//! as the timeline so the cut card can fit in the available track width.
use crate::symbol::{Weight, symbol};
use gpui::{prelude::*, *};
use std::sync::Arc;

pub const MARGIN: f64 = 10.;

pub enum Item<'a> {
    Symbol(&'a str, &'a str),
    Text(&'a str),
    /// A title led by its symbol ("↓ Latest").
    Titled(&'a str, &'a str),
}

/// What leads a status capsule's label.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Lead {
    #[default]
    None,
    /// The system's small spinner: work is under way.
    Spinner,
    /// An SF Symbol, in the label's tone.
    Symbol(String),
}

pub struct GlassBar {
    id: String,
    text: Arc<WindowTextSystem>,
    tokens: pm_design::Tokens,
    buttons: Vec<(Option<String>, String, f32)>,
    room: f32,
    label: String,
    detail: String,
    color: Option<u32>,
    fitted: f32,
}

impl EventEmitter<usize> for GlassBar {}

impl GlassBar {
    pub fn new(
        label: &str,
        items: &[Item<'_>],
        identifier: &str,
        t: &pm_design::Tokens,
        window: &Window,
        _cx: &mut Context<Self>,
    ) -> Self {
        let mut bar = Self {
            id: identifier.to_owned(),
            text: window.text_system().clone(),
            tokens: t.clone(),
            buttons: Vec::new(),
            room: f32::MAX,
            label: String::new(),
            detail: String::new(),
            color: None,
            fitted: 0.,
        };
        bar.buttons = items
            .iter()
            .map(|item| match *item {
                Item::Text(s) => (None, s.to_owned(), bar.measure(s, t.typography.body) + 20.),
                Item::Symbol(icon, s) => (Some(icon.to_owned()), s.to_owned(), 34.),
                Item::Titled(icon, s) => (
                    Some(icon.to_owned()),
                    s.to_owned(),
                    bar.measure(s, t.typography.body) + 38.,
                ),
            })
            .collect();
        bar.set_label(label);
        bar
    }

    fn measure(&self, s: &str, size: f32) -> f32 {
        if s.is_empty() {
            return 0.;
        }
        let text = s.replace(['\r', '\n'], " ");
        let run = TextRun {
            len: text.len(),
            font: font(pm_design::TEXT_FONT),
            color: Hsla::default(),
            background_color: None,
            underline: None,
            strikethrough: None,
            letter_spacing: None,
        };
        f32::from(self.text.shape_line(text.into(), px(size), &[run]).width).ceil()
    }

    pub fn set_label(&mut self, label: &str) {
        self.set_lines(label, "", None);
    }

    pub fn set_status(&mut self, _lead: Lead, color: Option<u32>, _stacked: bool) {
        self.color = color;
    }

    pub fn set_lines(&mut self, label: &str, detail: &str, color: Option<u32>) {
        self.color = color;
        if label == self.label && detail == self.detail {
            return;
        }
        self.label = label.to_owned();
        self.detail = detail.to_owned();
        self.fitted = self
            .measure(label, self.tokens.typography.body)
            .max(self.measure(detail, self.tokens.typography.minimum));
    }

    pub fn set_text_room(&mut self, room: f64) {
        self.room = (room as f32).max(60.);
    }

    pub fn size(&self) -> (f32, f32) {
        let actions = self.buttons.iter().map(|item| item.2).sum::<f32>();
        let margin = MARGIN as f32 * 2.;
        (
            margin + 25. + self.fitted.min(self.room) + actions,
            margin + self.height(),
        )
    }

    pub fn height(&self) -> f32 {
        if self.detail.is_empty() { 36. } else { 48. }
    }

    // GPUI replays its own cached elements with the parent.
    pub fn keep(&self) {}
}

impl Render for GlassBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = &self.tokens;
        let c = &t.colors;
        let (w, h) = self.size();
        let label = div()
            .min_w(px(0.))
            .flex_1()
            .flex()
            .flex_col()
            .child(div().truncate().child(self.label.clone()))
            .when(!self.detail.is_empty(), |d| {
                d.child(
                    div()
                        .truncate()
                        .text_size(px(t.typography.minimum))
                        .text_color(rgb(self.color.unwrap_or(c.secondary)))
                        .child(self.detail.clone()),
                )
            });
        let controls = self
            .buttons
            .iter()
            .enumerate()
            .map(|(i, (icon, name, width))| {
                let content = match icon {
                    Some(icon) => symbol(
                        icon,
                        t.metrics.symbol_inline,
                        Weight::Medium,
                        c.text,
                        window,
                    ),
                    None => name.clone().into_any_element(),
                };
                div()
                    .id(("review-action", i))
                    .role(Role::Button)
                    .aria_label(name.clone())
                    .focusable()
                    .tab_stop(true)
                    .w(px(*width))
                    .h(px(28.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .hover_style(|s| s.bg(rgb(c.hover)))
                    .focus_visible_style(|s| s.bg(rgb(c.selected_fill)))
                    .child(content)
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(i)))
            });
        div()
            .id(self.id.clone())
            .w(px(w))
            .h(px(h))
            .p(px(MARGIN as f32))
            .child(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .pl(px(14.))
                    .pr(px(4.))
                    .bg(rgb(c.floating))
                    .rounded_full()
                    .shadow_md()
                    .text_size(px(t.typography.body))
                    .text_color(rgb(c.text))
                    .child(label)
                    .child(div().w(px(7.)))
                    .children(controls),
            )
    }
}
