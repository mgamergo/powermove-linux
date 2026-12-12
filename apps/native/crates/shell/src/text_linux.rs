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
    inline_name: bool,
    ink: Option<u32>,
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
            match event {
                TextEvent::Changed(text) => {
                    this.editing = text.clone();
                    if this.kind == TextKind::Composer {
                        this.value = text.clone();
                    }
                }
                TextEvent::Committed(text) | TextEvent::Submitted(text) => {
                    this.value = text.clone();
                    this.editing = text.clone();
                }
                TextEvent::Cancelled | TextEvent::Blurred => {
                    this.editing = this.value.clone();
                }
                _ => {}
            }
            cx.emit(event.clone());
        });
        Self {
            inner,
            kind,
            value: value.to_owned(),
            editing: value.to_owned(),
            unit: None,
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
            inline_name: false,
            ink: None,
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

    pub fn set_inline_name(&mut self, inline: bool) {
        self.inline_name = inline;
    }

    pub fn set_unit(&mut self, unit: Option<SharedString>) {
        self.unit = unit;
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

    pub fn keep(&self, _window: &Window) {}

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
        div()
            .w_full()
            .filter(filters)
            .opacity(alpha)
            .when(self.unit.is_some(), |row| row.flex().items_center())
            .child(self.inner.clone())
            .children(self.unit.clone().map(|unit| {
                let gap = unit_gap(&unit, self.inner.read(cx).tokens.space.hair);
                div().flex_none().ml(px(gap)).child(unit)
            }))
    }
}
