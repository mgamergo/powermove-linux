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
    segment: bool,
    inline_name: bool,
    ink: Option<u32>,
    padding: Option<Edges<Pixels>>,
    _subscription: Subscription,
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
                    this.editing = this.value.clone();
                }
                _ => {}
            }
            cx.emit(outgoing);
        });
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
            segment: false,
            inline_name: false,
            ink: None,
            padding: None,
            _subscription: subscription,
        }
    }

    pub fn code_editor(&mut self, family: &str) {
        self.set_code(family);
        self.pending_fill = Some(true);
    }

    pub fn set_code(&mut self, _family: &str) {}

    pub fn set_ink(&mut self, ink: Option<u32>) {
        self.ink = ink;
    }

    pub fn set_fill(&mut self, fill: bool) {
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
        self.focus_pending.is_some() || self.editing != self.value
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
        self.focus_pending.is_none() && self.is_editing()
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
        let editing = self.inner.read(cx).is_editing_in(window);
        let multiline = matches!(self.kind, TextKind::Multiline | TextKind::Composer);
        let has_prefix = self.prefix.is_some();
        let numeric = self.kind.number();
        let ink = self.ink.unwrap_or(tokens.colors.text);

        if multiline {
            let pad = self.padding.unwrap_or_else(|| {
                if self.kind == TextKind::Composer {
                    Edges {
                        top: px(tokens.metrics.text_padding),
                        right: px(tokens.metrics.text_padding),
                        bottom: px(tokens.space.xs),
                        left: px(tokens.metrics.text_padding),
                    }
                } else {
                    Edges {
                        top: px(tokens.space.xs),
                        right: px(tokens.metrics.gap),
                        bottom: px(tokens.space.xs),
                        left: px(tokens.metrics.gap),
                    }
                }
            });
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

        let pl = if self.bare {
            0.
        } else if has_prefix {
            tokens.metrics.field
        } else {
            tokens.metrics.gap
        };
        let pr = if self.bare { 0. } else { tokens.metrics.gap };
        let height = if self.inline_name {
            f32::from(window.line_height())
        } else if self.bare {
            (tokens.typography.body * 1.35).ceil()
        } else {
            tokens.metrics.field
        };
        let resting_with_unit = !editing && !self.value.is_empty() && self.unit.is_some();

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
            .children(self.prefix.as_ref().map(|p| p.element(&tokens, window)));

        if resting_with_unit {
            let unit = self.unit.clone().unwrap_or_default();
            let gap = unit_gap(&unit, tokens.space.xs);
            root = root
                .child(
                    div()
                        .flex()
                        .items_center()
                        .w_full()
                        .h_full()
                        .overflow_hidden()
                        .child(
                            div()
                                .min_w_0()
                                .whitespace_nowrap()
                                .truncate()
                                .child(self.value.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .ml(px(gap))
                                .text_color(rgb(tokens.colors.muted))
                                .child(unit),
                        ),
                )
                .child(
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
