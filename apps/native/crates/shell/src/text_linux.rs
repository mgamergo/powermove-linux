//! Linux text host behind the shared `pm_shell::text` surface.
//!
//! The implementation is the proven GPUI input in `text_input`: real editing,
//! IME, selection, undo, secure zeroization and commit/cancel events. AppKit
//! snapshot and slot-staging hooks are inert because Linux stages no foreign
//! text control.
use crate::text_input::{TextInputKind, TextInputView};
use gpui::{prelude::*, *};
use crate::text_input::PasteHandler;

pub use crate::text_input::TextEvent;
pub type NumberReader = std::rc::Rc<dyn Fn(&str, &str) -> Option<String>>;

/// What sits at a field's left edge: a short label (`R`, `#`) or a symbol.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldPrefix {
    Text(SharedString),
    Symbol(SharedString),
}
impl FieldPrefix {
    pub fn element(&self, t: &pm_design::Tokens, window: &Window) -> gpui::Div {
        let square = div()
            .absolute()
            .left_0()
            .top_0()
            .size(px(t.metrics.field))
            .flex()
            .items_center()
            .justify_center();
        match self {
            Self::Text(text) => square
                .text_size(px(t.typography.label))
                .text_color(rgb(t.colors.muted))
                .child(text.clone()),
            Self::Symbol(name) => square.child(crate::symbol::symbol(
                name,
                t.metrics.symbol_inline,
                crate::symbol::Weight::Regular,
                t.colors.muted,
                window,
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextKind {
    Primary,
    Multiline,
    DenseText,
    DenseNumber,
    Form,
    FormNumber,
    Canvas,
    Composer,
}

impl TextKind {
    pub fn number(self) -> bool {
        matches!(self, Self::DenseNumber | Self::FormNumber)
    }

    fn input_kind(self) -> TextInputKind {
        match self {
            Self::Primary => TextInputKind::Primary,
            Self::Multiline => TextInputKind::Multiline,
            Self::DenseText => TextInputKind::DenseText,
            Self::DenseNumber => TextInputKind::DenseNumber,
            Self::Form => TextInputKind::Form,
            Self::FormNumber => TextInputKind::FormNumber,
            Self::Canvas => TextInputKind::Canvas,
            Self::Composer => TextInputKind::Composer,
        }
    }
}

pub fn available(_window: &Window) -> bool {
    true
}

pub struct TextField {
    inner: Entity<TextInputView>,
    kind: TextKind,
    value: String,
    editing: String,
    unit: Option<SharedString>,
    prefix: Option<FieldPrefix>,
    number_reader: Option<NumberReader>,
    build: Option<crate::native_control::BuildSnapshot>,
    focus_pending: Option<FocusRequest>,
    focused: bool,
    escape_cancels: bool,
    paste_handler: Option<PasteHandler>,
    composer_epoch: Option<u64>,
    composer_optimistic: bool,
    submitted: Option<String>,
    host_value: u64,
    pending_fill: Option<bool>,
    pending_placeholder: Option<String>,
    pending_tokens: Option<pm_design::Tokens>,
    bare: bool,
    recessed: bool,
    disabled: bool,
    segment: bool,
    inline_name: bool,
    filled: bool,
    ink: Option<u32>,
    padding: Option<Edges<Pixels>>,
    width: std::rc::Rc<std::cell::Cell<f32>>,
    _subscription: Subscription,
    _multiline_observer: Option<Subscription>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RestingFit {
    Full,
    HideUnit,
    ValueOnly,
}

/// Priority when a resting numeric field is narrower than its content:
/// drop the unit first, then the leading icon/letter, and only then let the
/// number truncate with an ellipsis.
fn fit_resting_number(
    available: f32,
    value_w: f32,
    unit_w: f32,
    prefix_w: f32,
    pad_left: f32,
    pad_right: f32,
) -> RestingFit {
    if available <= 0. {
        return RestingFit::Full;
    }
    let lead = if prefix_w > 0. { prefix_w } else { pad_left };
    let val = value_w.ceil() + 2.;
    let unit = if unit_w > 0. { unit_w.ceil() + 1. } else { 0. };
    if lead + val + unit + pad_right <= available {
        return RestingFit::Full;
    }
    if unit_w > 0. && lead + val + pad_right <= available {
        return RestingFit::HideUnit;
    }
    RestingFit::ValueOnly
}

#[derive(Clone, Copy)]
enum FocusRequest {
    AtEnd,
    Plain,
    SelectAll,
    SelectTo(usize),
}

impl EventEmitter<TextEvent> for TextField {}
pub use crate::text_input::{unit_gap, with_unit};

impl TextField {
    pub fn new(
        kind: TextKind,
        label: &str,
        value: &str,
        tokens: pm_design::Tokens,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let inner = cx.new(|cx| {
            TextInputView::with_kind(kind.input_kind(), label, value.to_owned(), tokens, cx)
        });
        let subscription = cx.subscribe(&inner, |this, _, event: &TextEvent, cx| {
            let mut outgoing = event.clone();
            match event {
                TextEvent::Changed(text) => {
                    this.focused = true;
                    this.editing = text.clone();
                    if this.kind == TextKind::Composer {
                        this.value = text.clone();
                    }
                }
                TextEvent::Committed(text) => {
                    let resolved = this
                        .number_reader
                        .as_ref()
                        .and_then(|reader| reader(text, &this.value))
                        .unwrap_or_else(|| text.clone());
                    this.value = resolved.clone();
                    this.editing = resolved.clone();
                    outgoing = TextEvent::Committed(resolved);
                }
                TextEvent::Submitted(text) => {
                    this.value = text.clone();
                    this.editing = text.clone();
                }
                TextEvent::Cancelled | TextEvent::Blurred => {
                    this.focused = false;
                    this.editing = this.value.clone();
                }
                _ => {}
            }
            cx.emit(outgoing);
        });
        let multiline_observer = matches!(kind, TextKind::Multiline | TextKind::Composer)
            .then(|| cx.observe(&inner, |_, _, cx| cx.notify()));
        Self {
            inner,
            kind,
            value: value.to_owned(),
            editing: value.to_owned(),
            unit: None,
            prefix: None,
            number_reader: None,
            build: None,
            focus_pending: None,
            focused: false,
            escape_cancels: false,
            paste_handler: None,
            composer_epoch: None,
            composer_optimistic: false,
            submitted: None,
            host_value: 0,
            pending_fill: None,
            pending_placeholder: None,
            pending_tokens: None,
            bare: false,
            recessed: false,
            disabled: false,
            segment: false,
            inline_name: false,
            filled: false,
            ink: None,
            padding: None,
            width: std::rc::Rc::default(),
            _subscription: subscription,
            _multiline_observer: multiline_observer,
        }
    }

    pub fn code_editor(&mut self, family: &str) {
        self.set_code(family);
        self.set_fill(true);
    }

    pub fn set_code(&mut self, _family: &str) {}

    pub fn set_ink(&mut self, ink: Option<u32>) {
        self.ink = ink;
    }

    pub fn set_fill(&mut self, fill: bool) {
        self.filled = fill;
        self.pending_fill = Some(fill);
    }

    pub fn set_escape_cancels(&mut self, cancels: bool) {
        self.escape_cancels = cancels;
    }

    pub fn set_bare(&mut self, bare: bool) {
        self.bare = bare;
    }

    pub fn set_recessed(&mut self, recessed: bool) {
        self.recessed = recessed;
    }

    pub fn set_disabled(&mut self, disabled: bool, cx: &mut Context<Self>) {
        if self.disabled == disabled {
            return;
        }
        self.disabled = disabled;
        if disabled {
            self.focus_pending = None;
            self.focused = false;
        }
        self.inner.update(cx, |input, cx| {
            input.set_disabled(disabled);
            cx.notify();
        });
        cx.notify();
    }

    pub fn set_inline_name(&mut self, inline: bool) {
        self.inline_name = inline;
    }

    pub fn set_unit(&mut self, unit: Option<SharedString>) {
        self.unit = unit;
    }

    pub fn set_prefix(&mut self, prefix: Option<FieldPrefix>) {
        self.prefix = prefix;
    }

    pub fn set_segment(&mut self, segment: bool) {
        self.segment = segment;
    }

    pub fn set_padding(&mut self, padding: Option<Edges<Pixels>>) {
        self.padding = padding;
    }

    pub fn host_set(&self, revision: u64) -> bool {
        self.host_value != revision
    }

    pub fn put_in_composer(
        &mut self,
        text: &str,
        epoch: u64,
        revision: u64,
        _caret: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.host_value = revision;
        self.set_composer_value(text, epoch, None, cx);
    }

    pub fn set_number_reader(&mut self, reader: NumberReader) {
        self.number_reader = Some(reader);
    }

    pub fn set_stepper(&mut self, _on: bool) {}

    pub fn snapshot_pending(&self) -> bool {
        false
    }

    pub fn set_build_snapshot(
        &mut self,
        build: Option<crate::native_control::BuildSnapshot>,
    ) -> bool {
        let build = build.filter(|b| b.ready.unwrap_or(0.) < 1. && self.kind != TextKind::Canvas);
        if self.build == build {
            return false;
        }
        self.build = build;
        true
    }

    pub fn set_paste_handler(&mut self, handler: PasteHandler) {
        self.paste_handler = Some(handler);
    }

    pub fn set_placeholder(&mut self, text: &str) {
        self.pending_placeholder = Some(text.to_owned());
    }

    pub fn keep(&self) {}

    pub fn set_label(&self, _label: &str) {}

    pub fn set_host_navigation(&self, _enabled: bool) {}

    pub fn value(&self) -> &str {
        &self.value
    }

    pub fn is_editing(&self) -> bool {
        self.focus_pending.is_some() || self.focused || self.editing != self.value
    }

    pub fn editing_text(&self) -> String {
        self.editing.clone()
    }

    pub fn replace_text(&mut self, value: &str, cx: &mut Context<Self>) {
        self.editing = value.to_owned();
        self.value = value.to_owned();
        self.inner.update(cx, |input, cx| {
            input.replace_edit_text(value, cx);
        });
        cx.notify();
    }

    pub fn has_keyboard(&self) -> bool {
        self.focus_pending.is_none() && (self.focused || self.editing != self.value)
    }

    pub fn is_focused_in(&self, window: &Window, cx: &App) -> bool {
        self.inner.read(cx).is_editing_in(window)
    }

    pub fn begin_editing_at_end(&mut self, cx: &mut Context<Self>) {
        self.focus_pending = Some(FocusRequest::AtEnd);
        cx.notify();
    }

    pub fn begin_editing(&mut self, cx: &mut Context<Self>) {
        self.focus_pending = Some(FocusRequest::Plain);
        cx.notify();
    }

    pub fn blur(&mut self, cx: &mut Context<Self>) {
        self.focus_pending = None;
        self.focused = false;
        // Render sees focus loss and commits. There is no window handle here,
        // so clearing the request is the portable part the adapter can own.
        cx.notify();
    }

    pub fn begin_editing_selecting_all(&mut self, cx: &mut Context<Self>) {
        self.focus_pending = Some(FocusRequest::SelectAll);
        cx.notify();
    }

    pub fn begin_editing_selecting_to(&mut self, end: usize, cx: &mut Context<Self>) {
        self.focus_pending = Some(FocusRequest::SelectTo(end));
        cx.notify();
    }

    pub fn set_tokens(&mut self, tokens: pm_design::Tokens) {
        self.pending_tokens = Some(tokens);
    }

    pub fn set_value_from_host(&mut self, value: &str, revision: u64, cx: &mut Context<Self>) {
        if revision > self.host_value {
            self.host_value = revision;
        }
        self.value = value.to_owned();
        self.editing = value.to_owned();
        self.inner.update(cx, |input, cx| {
            input.replace_from_host(value, revision, cx);
        });
    }

    pub fn composer_height_capped(&self, _window: &mut Window, max_lines: f32) -> f32 {
        let line = 20.;
        (self.editing.lines().count().max(1) as f32).min(max_lines) * line + 14.
    }

    pub fn composer_height(&self, window: &mut Window) -> f32 {
        self.composer_height_capped(window, 6.)
    }

    pub fn composer_submission(&mut self) -> Option<String> {
        let text = self.editing.clone();
        self.submitted = Some(text.clone());
        Some(text)
    }

    pub fn composer_epoch(&self) -> Option<u64> {
        self.composer_epoch
    }

    pub fn set_composer_value(
        &mut self,
        value: &str,
        epoch: u64,
        sending: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let previous = self.composer_epoch.replace(epoch);
        if sending.is_some() {
            if !self.composer_optimistic && self.editing == sending.unwrap_or_default() {
                self.composer_optimistic = true;
                self.replace_text(value, cx);
            }
            return;
        }
        if std::mem::take(&mut self.composer_optimistic) {
            self.submitted = None;
            if self.editing.is_empty() {
                self.replace_text(value, cx);
            }
            return;
        }
        if previous.is_some_and(|previous| previous < epoch) || self.editing.is_empty() {
            self.replace_text(value, cx);
        }
    }

    pub fn set_value(&mut self, value: &str, cx: &mut Context<Self>) {
        self.value = value.to_owned();
        self.editing = value.to_owned();
        self.inner
            .update(cx, |input, cx| input.set_value(value, cx));
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(handler) = self.paste_handler.take() {
            self.inner.update(cx, |input, _| input.paste_handler = Some(handler));
        }
        if let Some(fill) = self.pending_fill.take() {
            self.inner.update(cx, |input, _| input.set_fill(fill));
        }
        if let Some(placeholder) = self.pending_placeholder.take() {
            self.inner
                .update(cx, |input, _| input.set_placeholder(&placeholder));
        }
        if let Some(tokens) = self.pending_tokens.take() {
            self.inner.update(cx, |input, _| input.tokens = tokens);
        }
        if let Some(request) = self.focus_pending.take() {
            self.inner.update(cx, |input, input_cx| {
                input.focus_input(window, input_cx);
                match request {
                    FocusRequest::AtEnd => input.begin_editing_at_end(input_cx),
                    FocusRequest::Plain => {}
                    FocusRequest::SelectAll => input.begin_editing_selecting_all(input_cx),
                    FocusRequest::SelectTo(end) => {
                        input.set_selection_utf16(0..end, input_cx);
                    }
                }
            });
        }
        let (filters, alpha) = crate::native_control::reveal_paint(self.build);
        let tokens = self.inner.read(cx).tokens.clone();
        let editing = !self.disabled && self.inner.read(cx).is_editing_in(window);
        self.focused = editing;
        let multiline = matches!(self.kind, TextKind::Multiline | TextKind::Composer);
        let has_prefix = self.prefix.is_some();
        let numeric = self.kind.number();
        let ink = if self.disabled {
            tokens.colors.muted
        } else {
            self.ink.unwrap_or(tokens.colors.text)
        };

        if multiline {
            let center_well = self.kind == TextKind::Multiline
                && !self.filled
                && !self.bare
                && self
                    .padding
                    .is_none_or(|p| f32::from(p.top) == 0. && f32::from(p.bottom) == 0.);
            self.inner
                .update(cx, |input, _| input.set_center_single_line(center_well));
            let single_line = center_well && self.inner.read(cx).is_single_line();
            let pad = if self.kind == TextKind::Composer {
                Edges {
                    top: px(tokens.space.lg),
                    right: px(tokens.space.lg),
                    bottom: px(tokens.space.xs),
                    left: px(tokens.space.lg),
                }
            } else if center_well {
                let lr = self.padding.map_or(
                    (px(tokens.metrics.gap), px(tokens.metrics.gap)),
                    |p| (p.left, p.right),
                );
                let tb = if single_line {
                    px(0.)
                } else {
                    px(tokens.space.xs)
                };
                Edges {
                    top: tb,
                    right: lr.1,
                    bottom: tb,
                    left: lr.0,
                }
            } else {
                self.padding.unwrap_or_else(|| Edges {
                    top: px(tokens.space.xs),
                    right: px(tokens.metrics.gap),
                    bottom: px(tokens.space.xs),
                    left: px(tokens.metrics.gap),
                })
            };
            return div()
                .relative()
                .w_full()
                .filter(filters)
                .opacity(alpha)
                .pt(pad.top)
                .pr(pad.right)
                .pb(pad.bottom)
                .pl(pad.left)
                .text_color(rgb(ink))
                .text_size(px(tokens.typography.body))
                .font_family(pm_design::TEXT_FONT)
                .when(!self.bare && !self.segment, |d| {
                    let over = crate::kit::ink(tokens.colors.text, tokens.translucency.selected);
                    d.rounded(px(tokens.metrics.control_radius))
                        .bg(rgb(tokens.colors.field))
                        .shadow(if editing {
                            crate::kit::editing_edge(&tokens)
                        } else {
                            crate::kit::well_edge(&tokens)
                        })
                        .when(!editing, |d| d.hover_style(move |s| s.bg(over)))
                })
                .child(self.inner.clone())
                .into_any_element();
        }

        let resting_number = !editing && numeric && !self.value.is_empty();
        let resting_with_unit = !editing && !self.value.is_empty() && self.unit.is_some();
        let pad_left_plain = if self.bare { 0. } else { tokens.metrics.gap };
        let pad_right_full = if self.bare { 0. } else { tokens.metrics.gap };
        let fit = if resting_number {
            let measure = |text: &str| -> f32 {
                let style = window.text_style();
                let mut font = style.font();
                font.family = pm_design::TEXT_FONT.into();
                font.features = crate::kit::tabular();
                let run = TextRun {
                    len: text.len(),
                    font,
                    color: style.color,
                    ..Default::default()
                };
                f32::from(
                    window
                        .text_system()
                        .shape_line(
                            text.to_owned().into(),
                            px(tokens.typography.body),
                            &[run],
                        )
                        .width,
                )
            };
            let value_w = measure(&self.value);
            let unit_w = self.unit.as_deref().map_or(0., |u| {
                unit_gap(u, tokens.space.xs) + measure(u)
            });
            let prefix_w = if has_prefix { tokens.metrics.field } else { 0. };
            fit_resting_number(
                self.width.get(),
                value_w,
                unit_w,
                prefix_w,
                pad_left_plain,
                pad_right_full,
            )
        } else {
            RestingFit::Full
        };
        let show_prefix = has_prefix && fit != RestingFit::ValueOnly;
        let show_unit = self.unit.is_some() && fit == RestingFit::Full;
        let pl = if self.bare {
            0.
        } else if show_prefix {
            tokens.metrics.field
        } else {
            tokens.metrics.gap
        };
        let pr = if self.bare {
            0.
        } else if resting_number && fit == RestingFit::ValueOnly {
            tokens.space.xs
        } else {
            tokens.metrics.gap
        };
        let height = if self.inline_name {
            f32::from(window.line_height())
        } else if self.bare {
            (tokens.typography.body * 1.35).ceil()
        } else {
            tokens.metrics.field
        };

        let mut root = div()
            .relative()
            .w_full()
            .h(px(height))
            .pl(px(pl))
            .pr(px(pr))
            .flex()
            .items_center()
            .filter(filters)
            .opacity(alpha)
            .text_color(rgb(ink))
            .text_size(px(tokens.typography.body))
            .font_family(pm_design::TEXT_FONT)
            .when(numeric, |d| d.font_features(crate::kit::tabular()))
            .when(!self.bare && !self.segment, |d| {
                let bg = if self.recessed {
                    if tokens.scheme == pm_design::Scheme::Dark {
                        tokens.colors.window
                    } else {
                        tokens.colors.panel_secondary
                    }
                } else {
                    tokens.colors.field
                };
                let over = if self.recessed {
                    crate::kit::ink(tokens.colors.text, tokens.translucency.hover)
                } else {
                    crate::kit::ink(tokens.colors.text, tokens.translucency.selected)
                };
                d.rounded(px(tokens.metrics.inner_radius))
                    .bg(rgb(bg))
                    .when(self.recessed && !editing, |d| {
                        d.border_1().border_color(rgb(tokens.colors.separator))
                    })
                    .when(!self.recessed || editing, |d| {
                        d.shadow(if editing {
                            crate::kit::editing_edge(&tokens)
                        } else {
                            crate::kit::well_edge(&tokens)
                        })
                    })
                    .when(!editing, |d| d.hover_style(move |s| s.bg(over)))
            })
            .children(
                self.prefix
                    .as_ref()
                    .filter(|_| show_prefix)
                    .map(|p| p.element(&tokens, window)),
            );

        if numeric {
            let width_cell = self.width.clone();
            let entity = cx.entity().downgrade();
            root = root.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), _, cx| {
                        let w = f32::from(bounds.size.width);
                        if (width_cell.get() - w).abs() > 0.5 {
                            width_cell.set(w);
                            let _ = entity.update(cx, |_, cx| cx.notify());
                        }
                    },
                )
                .absolute()
                .inset_0(),
            );
        }

        if resting_number || resting_with_unit {
            let mut row = div()
                .flex()
                .items_center()
                .w_full()
                .h_full()
                .overflow_hidden()
                .child(
                    div()
                        .when(!show_unit, |d| d.flex_1())
                        .min_w_0()
                        .whitespace_nowrap()
                        .truncate()
                        .child(self.value.clone()),
                );
            if show_unit && let Some(unit) = self.unit.clone() {
                let gap = unit_gap(&unit, tokens.space.xs);
                row = row.child(
                    div()
                        .flex_none()
                        .ml(px(gap))
                        .text_color(rgb(tokens.colors.muted))
                        .child(unit),
                );
            }
            root = root.child(row).child(
                div()
                    .absolute()
                    .inset_0()
                    .opacity(0.)
                    .child(self.inner.clone()),
            );
        } else {
            root = root
                .child(div().flex_1().min_w_0().h_full().child(self.inner.clone()))
                .children(self.unit.clone().map(|unit| {
                    let gap = unit_gap(&unit, tokens.space.xs);
                    div()
                        .flex_none()
                        .ml(px(gap))
                        .text_color(rgb(tokens.colors.muted))
                        .child(unit)
                }));
        }
        root.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn resting_number_hides_unit_then_prefix_before_ellipsizing() {
        // Scale "100%" with 24px prefix, 22px value, 12px unit, 8px right pad:
        // full needs 66px, without unit needs 54px, value only needs 38px.
        assert_eq!(fit_resting_number(80., 22., 12., 24., 8., 8.), RestingFit::Full);
        assert_eq!(fit_resting_number(62., 22., 12., 24., 8., 8.), RestingFit::HideUnit);
        assert_eq!(fit_resting_number(48., 22., 12., 24., 8., 8.), RestingFit::ValueOnly);

        // Position Y "360" with keyframe (no unit): full needs 54px; at 45px drops prefix "Y".
        assert_eq!(fit_resting_number(65., 22., 0., 24., 8., 8.), RestingFit::Full);
        assert_eq!(fit_resting_number(45., 22., 0., 24., 8., 8.), RestingFit::ValueOnly);

        // Long value "-1234.56" (56px): drops both unit and prefix so truncate() ellipsizes.
        assert_eq!(fit_resting_number(60., 56., 12., 24., 8., 8.), RestingFit::ValueOnly);

        // Tight decimal "42.72" (32px): at 65px drops prefix rather than keeping icon and clipping digits.
        assert_eq!(fit_resting_number(65., 32., 0., 24., 8., 8.), RestingFit::ValueOnly);
        assert_eq!(fit_resting_number(70., 32., 0., 24., 8., 8.), RestingFit::Full);
    }
}
