//! Portable shell text input contract and the Linux GPUI implementation.
//!
//! The contract is platform-neutral; the GPUI implementation keeps the
//! Wayland/X11 input-method and secure-paste behavior proven by the Linux
//! panel field. macOS implementation is the delegation adapter at the end of
//! this file over the existing AppKit-backed `text::TextField`.
use gpui::{prelude::*, *};
#[cfg(target_os = "linux")]
pub use pm_surface::kit::NumberFacts;
#[cfg(target_os = "linux")]
use pm_surface::kit::NumericMotion;
#[cfg(target_os = "linux")]
use std::{cell::RefCell, ops::Range, rc::Rc};
#[cfg(target_os = "linux")]
use zeroize::{Zeroize, Zeroizing};

/// The shell text control's product shape.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextInputKind {
    #[default]
    Primary,
    Form,
    FormNumber,
    DenseText,
    DenseNumber,
    Multiline,
    Canvas,
    Composer,
    Secure,
}

impl TextInputKind {
    pub fn multiline(self) -> bool {
        matches!(self, Self::Multiline | Self::Canvas | Self::Composer)
    }

    pub fn secure(self) -> bool {
        self == Self::Secure
    }

    pub fn number(self) -> bool {
        matches!(self, Self::FormNumber | Self::DenseNumber)
    }
}

/// Portable editing events. Linux secure fields report masked text in these
/// events; callers that submit a secret read it through the zeroizing editing
/// API rather than receiving it in an event payload.
#[derive(Clone, Debug, PartialEq)]
pub enum TextEvent {
    Changed(String),
    Committed(String),
    Cancelled,
    /// UTF-16 selection offsets, used by canvas text.
    Selection {
        start: usize,
        end: usize,
    },
    Key(&'static str),
    Blurred,
    Submitted(String),
}

/// Compile-time text-input contract. GPUI entities need their context for
/// notifications, so the mutating methods take `Context<Self>` where the
/// platform implementation needs one; the seam remains a small compile-time
/// adapter rather than a dynamic plugin.
pub trait TextInput: Sized {
    fn value(&self) -> String;
    fn editing_text(&self) -> String;
    fn is_editing(&self) -> bool;
    fn set_value(&mut self, value: &str);
    fn replace_from_host(&mut self, value: &str, revision: u64);
    fn set_placeholder(&mut self, value: &str);
    fn set_enabled(&mut self, enabled: bool);
    fn focus(&mut self, window: &mut Window, cx: &mut App);
    fn blur(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn events(&self) -> async_channel::Receiver<TextEvent>;
    /// Secure fields zeroize every owned copy. For non-secure fields this is
    /// semantically a clear, with the same owned-buffer wiping.
    fn wipe(&mut self);
}

#[cfg(target_os = "linux")]
#[derive(Clone, Debug)]
pub enum Edit {
    Input(String),
    Commit(String),
    Key(String),
    Enter,
    Cancel,
    /// A numeric commit was invalid and the field restored its last value.
    Revert(String),
    Scrub(f64),
    FinishScrub(f64),
}

#[cfg(target_os = "linux")]
struct NumberDrag {
    facts: NumberFacts,
    motion: NumericMotion,
    value: Option<f64>,
}

/// One restorable editing state. `Zeroizing` means secure snapshots are wiped
/// when the undo or redo stack drops them.
#[cfg(target_os = "linux")]
struct EditSnapshot {
    text: Zeroizing<String>,
    anchor: usize,
    cursor: usize,
}

#[cfg(target_os = "linux")]
pub(crate) type PasteHandler = Rc<dyn Fn(&ClipboardItem) -> bool>;

#[cfg(target_os = "linux")]
pub struct TextInputView {
    pub(crate) paste_handler: Option<PasteHandler>,
    pub focus: FocusHandle,
    tab_index: isize,
    pub text: Zeroizing<String>,
    pub placeholder: String,
    label: String,
    kind: TextInputKind,
    key_events: bool,
    pub disabled: bool,
    /// Show a mask instead of the secret being edited.
    pub secure: bool,
    pub number: Option<NumberFacts>,
    drag: Option<NumberDrag>,
    pub tokens: pm_design::Tokens,
    fill: bool,
    center_single_line: bool,
    saved: Zeroizing<String>,
    anchor: usize,
    cursor: usize,
    marked: Option<Range<usize>>,
    composing: bool,
    editing: bool,
    host_value: u64,
    undo: Vec<EditSnapshot>,
    redo: Vec<EditSnapshot>,
    events_tx: async_channel::Sender<TextEvent>,
    events_rx: async_channel::Receiver<TextEvent>,
    measured_width: Rc<std::cell::Cell<f32>>,
    wrapped_lines: usize,
    min_lines: usize,
    max_lines: usize,
    #[cfg(target_os = "linux")]
    scroll_y: Rc<std::cell::Cell<f32>>,
    #[cfg(target_os = "linux")]
    max_scroll: Rc<std::cell::Cell<f32>>,
    #[cfg(target_os = "linux")]
    follow_caret: Rc<std::cell::Cell<bool>>,
    /// UTF-16 offset and colour of a host diagnostic mark (a parser error).
    diagnostic: Option<(usize, u32)>,
    layout: Rc<RefCell<Option<(Bounds<Pixels>, ShapedText)>>>,
}

#[cfg(target_os = "linux")]
impl EventEmitter<Edit> for TextInputView {}
#[cfg(target_os = "linux")]
impl EventEmitter<TextEvent> for TextInputView {}

#[cfg(target_os = "linux")]
impl TextInputView {
    /// Back-compatible dense panel field constructor.
    pub fn new(text: String, tokens: pm_design::Tokens, cx: &mut Context<Self>) -> Self {
        Self::with_kind(TextInputKind::DenseText, "", text, tokens, cx)
    }

    /// A portable shell input. `Secure` starts in secure mode; number kinds do
    /// not invent numeric limits—the host supplies `NumberFacts` when it has them.
    pub fn with_kind(
        kind: TextInputKind,
        label: &str,
        text: String,
        tokens: pm_design::Tokens,
        cx: &mut Context<Self>,
    ) -> Self {
        let len = text.len();
        let (events_tx, events_rx) = async_channel::unbounded();
        Self {
            paste_handler: None,
            focus: cx.focus_handle().tab_stop(true),
            tab_index: 0,
            saved: Zeroizing::new(text.clone()),
            text: Zeroizing::new(text),
            placeholder: String::new(),
            label: label.to_owned(),
            kind,
            key_events: false,
            disabled: false,
            secure: kind.secure(),
            number: None,
            drag: None,
            tokens,
            fill: false,
            center_single_line: false,
            anchor: len,
            cursor: len,
            marked: None,
            composing: false,
            editing: false,
            host_value: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            events_tx,
            events_rx,
            measured_width: Rc::default(),
            wrapped_lines: 1,
            min_lines: 1,
            max_lines: if kind == TextInputKind::Composer { 8 } else { 6 },
            #[cfg(target_os = "linux")]
            scroll_y: Rc::default(),
            #[cfg(target_os = "linux")]
            max_scroll: Rc::default(),
            #[cfg(target_os = "linux")]
            follow_caret: Rc::default(),
            diagnostic: None,
            layout: Rc::default(),
        }
    }

    pub fn kind(&self) -> TextInputKind {
        self.kind
    }

    pub fn editing_text(&self) -> String {
        self.text.as_str().to_owned()
    }

    /// A zeroizing copy of the edit, for secure submission paths.
    pub fn editing_text_zeroizing(&self) -> Zeroizing<String> {
        self.text.clone()
    }

    /// A zeroizing copy with surrounding whitespace removed, without first
    /// putting the secret in an unprotected owned `String`.
    pub fn trimmed_zeroizing(&self) -> Zeroizing<String> {
        let trimmed = self.text.trim();
        let mut out = Zeroizing::new(String::with_capacity(trimmed.len()));
        out.push_str(trimmed);
        out
    }

    pub fn set_label(&mut self, label: &str) {
        self.label = label.to_owned();
    }

    pub fn set_prefix(&mut self, _prefix: Option<crate::text::FieldPrefix>) {}

    /// Draw the shell field fill behind the text. Most dense hosts already
    /// paint their own well; multiline document fields set this themselves.
    pub fn set_fill(&mut self, fill: bool) {
        self.fill = fill;
    }

    pub fn set_center_single_line(&mut self, center: bool) {
        self.center_single_line = center;
    }

    pub fn is_single_line(&self) -> bool {
        self.min_lines <= 1 && self.line_count() <= 1 && self.wrapped_lines <= 1
    }

    pub fn set_placeholder(&mut self, placeholder: &str) {
        self.placeholder = placeholder.to_owned();
    }

    /// Emit uncommitted navigation keys for embedding in a composite control.
    /// Ordinary panel fields leave them bubbling to the panel.
    pub fn set_key_events(&mut self, key_events: bool) {
        self.key_events = key_events;
    }

    pub fn set_disabled(&mut self, disabled: bool) {
        self.disabled = disabled;
        self.focus = self
            .focus
            .clone()
            .tab_stop(!self.disabled && self.tab_index >= 0)
            .tab_index(self.tab_index.max(0));
    }

    pub fn set_tab_index(&mut self, index: isize) {
        self.tab_index = index;
        self.focus = self
            .focus
            .clone()
            .tab_stop(!self.disabled && index >= 0)
            .tab_index(index.max(0));
    }

    pub fn set_value(&mut self, text: &str, cx: &mut Context<Self>) {
        self.set(text.to_owned());
        self.saved = self.text.clone();
        self.clear_history();
        cx.notify();
    }

    /// Replace the visible edit without committing it. Host-driven stepping
    /// uses this while the field keeps the keyboard.
    pub fn replace_edit_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.set(text.to_owned());
        cx.notify();
    }

    /// The committed/model value, as opposed to the in-progress edit.
    pub fn value(&self) -> String {
        self.saved.as_str().to_owned()
    }

    /// Focused state as observed by the most recent render. Prefer
    /// `is_editing_in` when a window is available.
    pub fn is_editing(&self) -> bool {
        self.editing
    }

    pub fn is_editing_in(&self, window: &Window) -> bool {
        self.focus.is_focused(window) && !self.disabled
    }

    pub fn line_count(&self) -> usize {
        self.text.split('\n').count().max(1)
    }

    /// Keep exactly `lines` visible in a multiline editor; its text scrolls
    /// inside that height. Single-line inputs ignore this presentation hint.
    pub fn set_visible_lines(&mut self, lines: usize) {
        let lines = lines.max(1);
        self.min_lines = lines;
        self.max_lines = lines;
    }

    /// Clamp a multiline field's height between these line counts.
    pub fn set_line_bounds(&mut self, min_lines: usize, max_lines: usize) {
        self.min_lines = min_lines.max(1);
        self.max_lines = max_lines.max(self.min_lines);
    }

    /// Mark one UTF-16 position with an underline in `rgb`; `None` clears it.
    pub fn set_diagnostic_mark(
        &mut self,
        utf16_offset: Option<usize>,
        rgb: u32,
        cx: &mut Context<Self>,
    ) {
        let mark = utf16_offset.map(|offset| (offset, rgb));
        if self.diagnostic != mark {
            self.diagnostic = mark;
            cx.notify();
        }
    }

    fn diagnostic_bytes(&self) -> Option<(Range<usize>, u32)> {
        if self.secure {
            return None;
        }
        let (at, rgb) = self.diagnostic?;
        let units = utf8_to_utf16_offset(&self.text, self.text.len());
        if units == 0 {
            return None;
        }
        let at = at.min(units - 1);
        let start = utf16_to_utf8_offset(&self.text, at);
        let mut end = utf16_to_utf8_offset(&self.text, at + 1);
        if end <= start {
            end = self.text[start..]
                .chars()
                .next()
                .map_or(self.text.len(), |ch| start + ch.len_utf8());
        }
        Some((start..end, rgb))
    }

    /// UTF-8 byte selection, the representation the editing model stores.
    pub fn selection_bytes(&self) -> Range<usize> {
        self.selection()
    }

    /// UTF-16 selection, the representation input methods and the portable
    /// selection event use.
    pub fn selection_utf16(&self) -> Range<usize> {
        self.to_utf16(self.selection())
    }

    pub fn set_selection_utf16(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let bytes = self.from_utf16(range);
        self.anchor = bytes.start;
        self.cursor = bytes.end;
        let range = self.selection_utf16();
        self.emit_portable(
            TextEvent::Selection {
                start: range.start,
                end: range.end,
            },
            cx,
        );
        cx.notify();
    }

    /// Replace the value from its host. Host revisions are monotonic: a new
    /// host value wins even while editing; stale answers never replace input.
    pub fn replace_from_host(&mut self, value: &str, revision: u64, cx: &mut Context<Self>) {
        if revision < self.host_value {
            return;
        }
        let authoritative = revision > self.host_value;
        if authoritative {
            self.host_value = revision;
        }
        if self.is_editing() && !authoritative {
            return;
        }
        if self.text.as_str() != value {
            self.set(value.to_owned());
            self.clear_history();
            cx.notify();
        }
        self.saved = self.text.clone();
    }

    pub fn focus_input(&mut self, window: &mut Window, cx: &mut App) {
        if !self.disabled {
            window.focus(&self.focus, cx);
            self.editing = true;
        }
    }

    pub fn blur_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_editing = self.editing || self.focus.is_focused(window);
        if self.focus.is_focused(window) {
            window.blur(cx);
        }
        if !was_editing {
            return;
        }
        self.commit(cx);
        self.editing = false;
        self.emit_portable(TextEvent::Blurred, cx);
        cx.notify();
    }

    pub fn begin_editing_at_end(&mut self, cx: &mut Context<Self>) {
        self.anchor = self.text.len();
        self.cursor = self.anchor;
        #[cfg(target_os = "linux")]
        self.follow_caret.set(true);
        cx.notify();
    }

    pub fn begin_editing_selecting_all(&mut self, cx: &mut Context<Self>) {
        self.anchor = 0;
        self.cursor = self.text.len();
        cx.notify();
    }

    pub fn sync(&mut self, published: String, focused: bool) {
        if self.saved.as_str() != published.as_str() && !focused && self.drag.is_none() {
            self.set(published.clone());
            self.clear_history();
        }
        self.saved = Zeroizing::new(published);
    }

    fn snapshot(&self) -> EditSnapshot {
        EditSnapshot {
            text: self.text.clone(),
            anchor: self.anchor,
            cursor: self.cursor,
        }
    }

    fn clear_history(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    fn push_undo(&mut self) {
        const UNDO_LIMIT: usize = 128;
        self.undo.push(self.snapshot());
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    fn restore(&mut self, snapshot: EditSnapshot) {
        self.set_zeroizing(snapshot.text);
        self.anchor = snapshot.anchor.min(self.text.len());
        self.cursor = snapshot.cursor.min(self.text.len());
    }

    /// Undo one model edit. Host replacements clear editing history, matching
    /// the native composer's rule that undo never resurrects text the field no
    /// longer owns.
    pub fn undo_edit(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(snapshot) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.snapshot());
        self.restore(snapshot);
        self.edited(cx);
        true
    }

    pub fn redo_edit(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(snapshot) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.snapshot());
        self.restore(snapshot);
        self.edited(cx);
        true
    }

    fn set(&mut self, text: String) {
        self.set_zeroizing(Zeroizing::new(text));
    }

    fn set_zeroizing(&mut self, text: Zeroizing<String>) {
        self.text = text;
        self.anchor = self.text.len();
        self.cursor = self.anchor;
        self.marked = None;
        self.composing = false;
    }

    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }

    fn from_utf16(&self, range: Range<usize>) -> Range<usize> {
        utf16_to_utf8_offset(&self.text, range.start)..utf16_to_utf8_offset(&self.text, range.end)
    }

    fn to_utf16(&self, range: Range<usize>) -> Range<usize> {
        utf8_to_utf16_offset(&self.text, range.start)..utf8_to_utf16_offset(&self.text, range.end)
    }

    fn normalize_insert(&self, text: &str) -> String {
        if self.kind.multiline() {
            text.to_owned()
        } else {
            text.replace(['\r', '\n'], " ")
        }
    }

    fn replace(&mut self, range: Range<usize>, text: &str) -> Range<usize> {
        self.push_undo();
        self.replace_without_undo(range, text)
    }

    fn replace_without_undo(&mut self, range: Range<usize>, text: &str) -> Range<usize> {
        let start = range.start;
        if self.secure {
            // Never grow the secure allocation in place: reallocation copies the
            // partial key and frees the old bytes before anything can wipe it.
            // Normalize straight into the fresh allocation too, so no temporary
            // plain `String` owns a partial key. Newlines are one byte, so the
            // normalized insert length is the source length.
            let len = self.text.len() - (range.end - range.start) + text.len();
            let mut next = Zeroizing::new(String::with_capacity(len));
            next.push_str(&self.text[..range.start]);
            let mut inserted = 0;
            for ch in text.chars() {
                let ch = if !self.kind.multiline() && (ch == '\r' || ch == '\n') {
                    ' '
                } else {
                    ch
                };
                next.push(ch);
                inserted += ch.len_utf8();
            }
            next.push_str(&self.text[range.end..]);
            self.text.zeroize();
            self.text = next;
            self.cursor = start + inserted;
        } else {
            let text = self.normalize_insert(text);
            self.text.replace_range(range, &text);
            self.cursor = start + text.len();
        }
        self.anchor = self.cursor;
        start..self.cursor
    }

    pub fn commit(&mut self, cx: &mut Context<Self>) {
        if self.text != self.saved && self.marked.is_none() {
            let valid_number = self.text.trim().parse::<f64>().is_ok_and(f64::is_finite);
            if (self.kind.number() || self.number.is_some()) && !valid_number {
                self.set_zeroizing(self.saved.clone());
                cx.emit(Edit::Revert(self.public_text()));
                self.emit_portable(TextEvent::Cancelled, cx);
                cx.notify();
                return;
            }
            self.saved = self.text.clone();
            let text = self.public_text();
            cx.emit(Edit::Commit(text.clone()));
            self.emit_portable(TextEvent::Committed(text), cx);
        }
    }

    fn public_text(&self) -> String {
        if self.secure {
            "*".repeat(self.text.len())
        } else {
            self.text.as_str().to_owned()
        }
    }

    pub fn wipe(&mut self) {
        self.text.zeroize();
        self.text.clear();
        self.saved.zeroize();
        self.saved.clear();
        self.undo.clear();
        self.redo.clear();
        self.anchor = 0;
        self.cursor = 0;
        self.marked = None;
    }

    fn emit_portable(&self, event: TextEvent, cx: &mut Context<Self>) {
        // Compatibility users of the panel field subscribe to `Edit` entity
        // events, not this channel. Do not accumulate a second unconsumed copy
        // of every keystroke unless a portable receiver has actually been taken.
        if self.events_tx.receiver_count() > 1 {
            let _ = self.events_tx.try_send(event.clone());
        }
        cx.emit(event);
    }

    fn edited(&self, cx: &mut Context<Self>) {
        #[cfg(target_os = "linux")]
        self.follow_caret.set(true);
        let text = self.public_text();
        cx.emit(Edit::Input(text.clone()));
        self.emit_portable(TextEvent::Changed(text), cx);
        cx.notify();
    }

    fn emit_canvas_selection(&self, cx: &mut Context<Self>) {
        if self.kind == TextInputKind::Canvas {
            let range = self.selection_utf16();
            self.emit_portable(
                TextEvent::Selection {
                    start: range.start,
                    end: range.end,
                },
                cx,
            );
        }
    }

    fn scrub(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let Some(drag) = &mut self.drag else { return };
        let n = drag.facts;
        let Some(value) = drag.motion.sample(
            event.position.x.into(),
            None,
            self.tokens.metrics.drag_threshold.into(),
            n,
            event.modifiers.shift,
            event.modifiers.alt,
        ) else {
            return;
        };
        if drag.value == Some(value) {
            return;
        }
        drag.value = Some(value);
        self.set(n.text(value));
        cx.emit(Edit::Scrub(value));
        cx.notify();
    }

    fn end_scrub(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else { return };
        if let Some(value) = drag.value {
            cx.emit(Edit::FinishScrub(value));
        } else {
            window.focus(&self.focus, cx);
            self.anchor = 0;
            self.cursor = self.text.len();
        }
        cx.notify();
    }

    fn paste_text(&self, item: &ClipboardItem) -> Option<Zeroizing<String>> {
        if self.paste_handler.as_ref().is_some_and(|handle| handle(item)) {
            return None;
        }
        item.text().map(Zeroizing::new)
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "linux")]
        self.follow_caret.set(true);
        let stroke = &event.keystroke;
        let modifiers = stroke.modifiers;
        if modifiers.secondary() && !modifiers.alt && !modifiers.shift && self.marked.is_none() {
            match stroke.key.as_str() {
                "a" => {
                    self.anchor = 0;
                    self.cursor = self.text.len();
                }
                "c" | "x" => {
                    if !self.secure {
                        let selected = self.selection();
                        if !selected.is_empty() {
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                self.text[selected.clone()].to_owned(),
                            ));
                            if stroke.key == "x" {
                                self.replace(selected, "");
                                self.edited(cx);
                            }
                        }
                    }
                }
                "v" if !self.secure && self.paste_handler.is_some() => {
                    let read = cx.read_from_clipboard_async();
                    let cursor = (self.anchor, self.cursor, self.host_value);
                    cx.spawn(async move |this, cx| {
                        if let Ok(Some(item)) = read.await {
                            let _ = this.update(cx, |field, cx| {
                                if field.secure || field.disabled || field.marked.is_some()
                                    || cursor != (field.anchor, field.cursor, field.host_value)
                                {
                                    return;
                                }
                                if let Some(text) = field.paste_text(&item) {
                                    field.replace(field.selection(), &text);
                                    field.edited(cx);
                                    cx.notify();
                                }
                            });
                        }
                    }).detach();
                }
                "v" => {
                    let text = if self.secure {
                        cx.read_secure_text_from_clipboard()
                    } else {
                        cx.read_from_clipboard()
                            .and_then(|item| item.text())
                            .map(Zeroizing::new)
                    };
                    if let Some(text) = text {
                        self.replace(self.selection(), &text);
                        self.edited(cx);
                    }
                }
                "z" => {
                    if !self.undo_edit(cx) {
                        return;
                    }
                }
                "y" => {
                    if !self.redo_edit(cx) {
                        return;
                    }
                }
                "backspace" => {
                    let selection = self.selection();
                    let range = if !selection.is_empty() {
                        selection
                    } else {
                        word_before(&self.text, self.cursor)..self.cursor
                    };
                    if !range.is_empty() {
                        self.replace(range, "");
                        self.edited(cx);
                    }
                }
                "delete" => {
                    let selection = self.selection();
                    let range = if !selection.is_empty() {
                        selection
                    } else {
                        self.cursor..word_after(&self.text, self.cursor)
                    };
                    if !range.is_empty() {
                        self.replace(range, "");
                        self.edited(cx);
                    }
                }
                "left" | "right" => {
                    self.cursor = if stroke.key == "left" {
                        word_before(&self.text, self.cursor)
                    } else {
                        word_after(&self.text, self.cursor)
                    };
                    self.anchor = self.cursor;
                    self.emit_canvas_selection(cx);
                }
                _ => return,
            }
        } else if (modifiers.secondary() || modifiers.alt)
            && !modifiers.platform
            && self.marked.is_none()
        {
            match stroke.key.as_str() {
                "left" | "right" => {
                    self.cursor = if stroke.key == "left" {
                        word_before(&self.text, self.cursor)
                    } else {
                        word_after(&self.text, self.cursor)
                    };
                    if !modifiers.shift {
                        self.anchor = self.cursor;
                    }
                    self.emit_canvas_selection(cx);
                }
                "backspace" => {
                    let selection = self.selection();
                    let range = if !selection.is_empty() {
                        selection
                    } else {
                        word_before(&self.text, self.cursor)..self.cursor
                    };
                    if !range.is_empty() {
                        self.replace(range, "");
                        self.edited(cx);
                    }
                }
                "delete" => {
                    let selection = self.selection();
                    let range = if !selection.is_empty() {
                        selection
                    } else {
                        self.cursor..word_after(&self.text, self.cursor)
                    };
                    if !range.is_empty() {
                        self.replace(range, "");
                        self.edited(cx);
                    }
                }
                _ => return,
            }
        } else if !modifiers.secondary()
            && !modifiers.alt
            && !modifiers.platform
            && self.marked.is_none()
        {
            let selection = self.selection();
            let before = self.text[..self.cursor]
                .char_indices()
                .next_back()
                .map_or(0, |(index, _)| index);
            let after = self.text[self.cursor..]
                .chars()
                .next()
                .map_or(self.cursor, |ch| self.cursor + ch.len_utf8());
            match stroke.key.as_str() {
                "left" | "right" | "home" | "end" => {
                    self.cursor = match stroke.key.as_str() {
                        "home" => 0,
                        "end" => self.text.len(),
                        "left" if modifiers.shift || selection.is_empty() => before,
                        "right" if modifiers.shift || selection.is_empty() => after,
                        "left" => selection.start,
                        _ => selection.end,
                    };
                    if !modifiers.shift {
                        self.anchor = self.cursor;
                    }
                    self.emit_canvas_selection(cx);
                }
                "backspace" | "delete" => {
                    let range = if !selection.is_empty() {
                        selection
                    } else if stroke.key == "backspace" {
                        before..self.cursor
                    } else {
                        self.cursor..after
                    };
                    if !range.is_empty() {
                        self.replace(range, "");
                        self.edited(cx);
                    }
                }
                "enter" => {
                    if self.kind == TextInputKind::Composer && !modifiers.shift {
                        self.commit(cx);
                        let text = self.public_text();
                        cx.emit(Edit::Enter);
                        self.emit_portable(TextEvent::Submitted(text), cx);
                    } else if self.kind.multiline() {
                        self.replace(self.selection(), "\n");
                        self.edited(cx);
                    } else {
                        self.commit(cx);
                        let text = self.public_text();
                        cx.emit(Edit::Enter);
                        self.emit_portable(TextEvent::Submitted(text), cx);
                    }
                }
                "escape" => {
                    self.set_zeroizing(self.saved.clone());
                    cx.emit(Edit::Cancel);
                    self.emit_portable(TextEvent::Cancelled, cx);
                }
                "up" | "down" if self.key_events => {
                    let key = if modifiers.shift {
                        format!("shift{}", stroke.key)
                    } else {
                        stroke.key.clone()
                    };
                    if let Some(portable) = portable_key(&key) {
                        self.emit_portable(TextEvent::Key(portable), cx);
                    }
                    cx.emit(Edit::Key(key));
                }
                "tab" if self.key_events => {
                    let key = if modifiers.shift { "backtab" } else { "tab" };
                    self.emit_portable(TextEvent::Key(key), cx);
                    cx.emit(Edit::Key(key.to_owned()));
                }
                _ => return,
            }
        } else {
            return;
        }
        cx.notify();
        cx.stop_propagation();
    }
}

#[cfg(target_os = "linux")]
impl TextInput for TextInputView {
    fn value(&self) -> String {
        self.value()
    }

    fn editing_text(&self) -> String {
        self.editing_text()
    }

    fn is_editing(&self) -> bool {
        self.is_editing()
    }

    fn set_value(&mut self, value: &str) {
        self.set(value.to_owned());
        self.saved = self.text.clone();
        self.clear_history();
    }

    fn replace_from_host(&mut self, value: &str, revision: u64) {
        if revision < self.host_value {
            return;
        }
        let authoritative = revision > self.host_value;
        if authoritative {
            self.host_value = revision;
        }
        if self.is_editing() && !authoritative {
            return;
        }
        if self.text.as_str() != value {
            self.set(value.to_owned());
            self.clear_history();
        }
        self.saved = self.text.clone();
    }

    fn set_placeholder(&mut self, value: &str) {
        self.set_placeholder(value);
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.disabled = !enabled;
    }

    fn focus(&mut self, window: &mut Window, cx: &mut App) {
        self.focus_input(window, cx);
    }

    fn blur(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.blur_input(window, cx);
    }

    fn events(&self) -> async_channel::Receiver<TextEvent> {
        self.events_rx.clone()
    }

    fn wipe(&mut self) {
        self.wipe();
    }
}

#[cfg(target_os = "linux")]
fn portable_key(key: &str) -> Option<&'static str> {
    Some(match key {
        "commit" => "commit",
        "bold" => "bold",
        "italic" => "italic",
        "larger" => "larger",
        "smaller" => "smaller",
        "larger10" => "larger10",
        "smaller10" => "smaller10",
        "alignLeft" => "alignLeft",
        "alignCenter" => "alignCenter",
        "alignRight" => "alignRight",
        "up" => "up",
        "down" => "down",
        "shiftup" | "shiftUp" => "shiftUp",
        "shiftdown" | "shiftDown" => "shiftDown",
        "tab" => "tab",
        "backtab" => "backtab",
        "escape" => "escape",
        _ => return None,
    })
}

#[cfg(target_os = "linux")]
impl EntityInputHandler for TextInputView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let bytes = self.from_utf16(range);
        *adjusted = Some(self.to_utf16(bytes.clone()));
        if self.secure {
            let units = utf8_to_utf16_offset(&self.text, bytes.end)
                .saturating_sub(utf8_to_utf16_offset(&self.text, bytes.start));
            return Some("*".repeat(units));
        }
        self.text.get(bytes).map(str::to_owned)
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.to_utf16(self.selection()),
            reversed: self.cursor < self.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.clone().map(|range| self.to_utf16(range))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.take().is_some() {
            self.composing = false;
            self.edited(cx);
        }
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        let text = if self.secure {
            // Secure paste deliberately bypasses clipboard-item caching and
            // metadata conversion. The item argument is dropped unread.
            let _ = item;
            cx.read_secure_text_from_clipboard()
        } else {
            self.paste_text(&item)
        };
        if let Some(text) = text {
            self.replace_text_in_range(None, &text, window, cx);
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range
            .map(|range| self.from_utf16(range))
            .or(self.marked.take())
            .unwrap_or_else(|| self.selection());
        self.marked = None;
        if self.composing {
            self.composing = false;
            self.replace_without_undo(range, text);
        } else {
            self.replace(range, text);
        }
        self.edited(cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range
            .map(|range| self.from_utf16(range))
            .or(self.marked.take())
            .unwrap_or_else(|| self.selection());
        if !self.composing {
            self.push_undo();
            self.composing = true;
        }
        let marked = self.replace_without_undo(range, text);
        if let Some(selection) = selection {
            let slice = &self.text[marked.clone()];
            self.anchor = marked.start + utf16_to_utf8_offset(slice, selection.start);
            self.cursor = marked.start + utf16_to_utf8_offset(slice, selection.end);
        }
        self.marked = (!marked.is_empty()).then_some(marked);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.layout.borrow();
        let Some((bounds, text)) = layout.as_ref() else {
            return Some(bounds);
        };
        let range = self.from_utf16(range);
        let line_height = px(self.tokens.typography.body * 1.3);
        let a = text.visual_position_for_byte_index(range.start, line_height)?;
        let b = text.visual_position_for_byte_index(range.end, line_height)?;
        Some(Bounds::new(
            bounds.origin + point(a.x.min(b.x), a.y.min(b.y)),
            size((a.x - b.x).abs().max(px(1.)), line_height),
        ))
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(utf8_to_utf16_offset(&self.text, self.text.len()))
    }

    fn accepts_text_input(&self, _: &mut Window, _: &mut Context<Self>) -> bool {
        !self.disabled
    }

    fn text_input_configuration(
        &mut self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> TextInputConfiguration {
        TextInputConfiguration {
            password: self.secure,
            ..Default::default()
        }
    }

    fn text_input_editable_range(
        &mut self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        Some(0..utf8_to_utf16_offset(&self.text, self.text.len()))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let layout = self.layout.borrow();
        let (bounds, text) = layout.as_ref()?;
        let pos = text
            .closest_byte_index_for_pixel_point(
                point - bounds.origin,
                px(self.tokens.typography.body * 1.3),
            )
            .unwrap_or_else(|edge| edge)
            .min(self.text.len());
        Some(utf8_to_utf16_offset(&self.text, pos))
    }

    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bytes = self.from_utf16(range);
        self.anchor = bytes.start;
        self.cursor = bytes.end;
        cx.notify();
    }
}

#[cfg(target_os = "linux")]
impl Render for TextInputView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let style = window.text_style();
        let focused = self.focus.is_focused(window) && !self.disabled;
        if self.editing && !focused {
            self.commit(cx);
            self.emit_portable(TextEvent::Blurred, cx);
        }
        #[cfg(target_os = "linux")]
        if !self.editing && focused {
            self.follow_caret.set(true);
        }
        self.editing = focused;
        let tokens = &self.tokens;
        let multiline = self.kind.multiline();
        let composer = self.kind == TextInputKind::Composer;
        let font_px = if composer {
            tokens.typography.reading
        } else {
            tokens.typography.body
        };
        let line_mult = if composer {
            tokens.typography.reading_leading
        } else {
            1.3
        };
        let placeholder = self.text.is_empty() && (!focused || composer);
        let masked;
        let content = if placeholder {
            &self.placeholder
        } else if self.secure {
            masked = "*".repeat(self.text.len());
            &masked
        } else {
            &self.text
        };
        let mut font = style.font();
        if self.kind.number() || self.number.is_some() {
            font.features = crate::kit::tabular();
        }
        let run = TextRun {
            len: content.len(),
            font,
            color: if placeholder {
                rgb_to_hsla(rgb(if composer {
                    tokens.colors.faint
                } else {
                    tokens.colors.muted
                }))
            } else {
                style.color
            },
            ..Default::default()
        };
        let measured = self.measured_width.get();
        let wrap_width = (multiline && !self.secure && measured > 0.).then(|| px(measured));
        let text = window
            .text_system()
            .shape_text(
                content.to_owned(),
                px(font_px),
                &[run],
                wrap_width,
                (!multiline).then_some(1),
            )
            .ok();
        let visual_lines = text.as_ref().map_or(1, |text| text.line_count());
        if visual_lines != self.wrapped_lines {
            self.wrapped_lines = visual_lines;
            cx.notify();
        }
        let line_height = px(font_px * line_mult);
        let center_single_line = self.center_single_line;
        let line_count = self.line_count();
        let selected = self.selection();
        let cursor = self.cursor;
        let accent = tokens.colors.focus;
        let selection = tokens.colors.selected_fill;
        let diagnostic = self.diagnostic_bytes();
        let layout = self.layout.clone();
        let measured_width = self.measured_width.clone();
        #[cfg(target_os = "linux")]
        let scroll_y = self.scroll_y.clone();
        #[cfg(target_os = "linux")]
        let max_scroll = self.max_scroll.clone();
        #[cfg(target_os = "linux")]
        let follow_caret = self.follow_caret.clone();
        let focus = self.focus.clone();
        let field = cx.entity();
        let width_field = field.clone();
        let track_scrub = self.drag.is_some();
        div()
            .id("panel-field")
            .role(Role::TextInput)
            .track_focus(&self.focus)
            .when(!self.label.is_empty(), |e| e.aria_label(self.label.clone()))
            .aria_value(self.public_text())
            .aria_disabled(self.disabled)
            .w_full()
            .when(!multiline, |e| {
                #[cfg(target_os = "linux")]
                {
                    e.h_full().min_h(if self.fill {
                        px(tokens.metrics.field)
                    } else {
                        line_height
                    })
                }
                #[cfg(not(target_os = "linux"))]
                {
                    e.h(px(tokens.metrics.field))
                }
            })
            .when(multiline, |e| {
                let lines = self
                    .line_count()
                    .max(self.wrapped_lines)
                    .clamp(self.min_lines, self.max_lines) as f32;
                #[cfg(target_os = "linux")]
                let extra = if lines > 1. { 0. } else { tokens.space.xs * 2. };
                #[cfg(not(target_os = "linux"))]
                let extra = if self.center_single_line && lines > 1. {
                    0.
                } else {
                    tokens.space.xs * 2.
                };
                e.h(px((lines * font_px * line_mult + extra)
                    .max(tokens.metrics.field)))
            })
            .when(self.fill, |e| {
                e.bg(rgb(tokens.colors.field)).rounded(px(6.))
            })
            .relative()
            .overflow_hidden()
            .when(multiline, |e| {
                #[cfg(target_os = "linux")]
                {
                    e.on_scroll_wheel(cx.listener(
                        move |field, event: &ScrollWheelEvent, _, cx| {
                            let limit = field.max_scroll.get();
                            if limit <= 0. {
                                return;
                            }
                            let delta = f32::from(event.delta.pixel_delta(line_height).y);
                            let next = (field.scroll_y.get() - delta).clamp(0., limit);
                            if (next - field.scroll_y.get()).abs() > 0.5 {
                                field.scroll_y.set(next);
                                field.follow_caret.set(false);
                                cx.notify();
                            }
                            cx.stop_propagation();
                        },
                    ))
                }
                #[cfg(not(target_os = "linux"))]
                {
                    e
                }
            })
            .when(!self.disabled, |e| {
                e.when_else(
                    self.number.is_some() && !focused,
                    |element| element.cursor(CursorStyle::ResizeLeftRight),
                    |element| element.cursor_text(),
                )
                .on_key_down(cx.listener(TextInputView::key))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |field, event: &MouseDownEvent, window, cx| {
                        if let Some(facts) = field.number
                            && !field.focus.is_focused(window)
                            && event.click_count == 1
                        {
                            window.prevent_default();
                            cx.stop_propagation();
                            field.drag = Some(NumberDrag {
                                facts,
                                motion: NumericMotion::new(event.position.x.into(), facts.value),
                                value: None,
                            });
                            cx.notify();
                            return;
                        }
                        let all = !field.focus.is_focused(window) || event.click_count > 1;
                        window.focus(&field.focus, cx);
                        field.editing = true;
                        if all {
                            field.anchor = 0;
                            field.cursor = field.text.len();
                        } else if let Some(at) =
                            field.character_index_for_point(event.position, window, cx)
                        {
                            field.cursor = utf16_to_utf8_offset(&field.text, at);
                            if !event.modifiers.shift {
                                field.anchor = field.cursor;
                            }
                        }
                        #[cfg(target_os = "linux")]
                        field.follow_caret.set(true);
                        field.emit_canvas_selection(cx);
                        cx.notify();
                        cx.stop_propagation();
                    }),
                )
            })
            .child(
                canvas(
                    |_, _, _| (),
                    move |mut bounds, (), window, cx| {
                        if multiline {
                            let width = f32::from(bounds.size.width);
                            if (measured_width.get() - width).abs() > 0.5 {
                                measured_width.set(width);
                                let _ = width_field.update(cx, |_, cx| cx.notify());
                            }
                        }
                        if track_scrub {
                            let source = field.downgrade();
                            let move_field = source.clone();
                            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                                if phase == DispatchPhase::Capture {
                                    let _ =
                                        move_field.update(cx, |field, cx| field.scrub(event, cx));
                                }
                            });
                            window.on_mouse_event(
                                move |event: &MouseUpEvent, phase, window, cx| {
                                    if phase == DispatchPhase::Capture
                                        && event.button == MouseButton::Left
                                    {
                                        let _ = source
                                            .update(cx, |field, cx| field.end_scrub(window, cx));
                                        cx.stop_propagation();
                                    }
                                },
                            );
                        }
                        if focused {
                            window.handle_input(
                                &focus,
                                ElementInputHandler::new(bounds, field),
                                cx,
                            );
                        }
                        let Some(text) = text else { return };
                        #[cfg(target_os = "linux")]
                        let clip_bounds = bounds;
                        let position =
                            |index| text.visual_position_for_byte_index(index, line_height);
                        let x = |index| position(index).map_or(px(0.), |p| p.x);
                        let offset = if focused {
                            (x(cursor) - bounds.size.width + px(2.)).max(px(0.))
                        } else {
                            px(0.)
                        };
                        bounds.origin.x -= offset;
                        #[cfg(target_os = "linux")]
                        {
                            let content_height = px(visual_lines as f32 * f32::from(line_height));
                            let limit =
                                f32::from((content_height - clip_bounds.size.height).max(px(0.)));
                            max_scroll.set(limit);
                            if !multiline
                                || (center_single_line && visual_lines <= 1 && line_count <= 1)
                            {
                                let y_pad = ((bounds.size.height - line_height) / 2.).max(px(0.));
                                bounds.origin.y += y_pad;
                                scroll_y.set(0.);
                            } else {
                                let mut y_scroll = scroll_y.get().clamp(0., limit);
                                if focused
                                    && follow_caret.replace(false)
                                    && let Some(p) = position(cursor)
                                {
                                    let top = f32::from(p.y);
                                    let bottom = f32::from(p.y + line_height);
                                    let view_h = f32::from(clip_bounds.size.height);
                                    if bottom > y_scroll + view_h {
                                        y_scroll = (bottom - view_h).clamp(0., limit);
                                    } else if top < y_scroll {
                                        y_scroll = top.clamp(0., limit);
                                    }
                                }
                                scroll_y.set(y_scroll);
                                bounds.origin.y -= px(y_scroll);
                            }
                        }
                        #[cfg(not(target_os = "linux"))]
                        if !multiline
                            || (center_single_line && visual_lines <= 1 && line_count <= 1)
                        {
                            let y_pad = ((bounds.size.height - line_height) / 2.).max(px(0.));
                            bounds.origin.y += y_pad;
                        } else {
                            let caret_bottom = position(cursor)
                                .map_or(px(0.), |p| p.y + line_height - bounds.size.height);
                            bounds.origin.y -= caret_bottom.max(px(0.));
                        }
                        let paint_text = |window: &mut Window| {
                                if focused {
                                    if placeholder {
                                        let shade = Bounds::new(
                                            bounds.origin + point(px(0.), px(2.)),
                                            size(px(1.), (line_height - px(4.)).max(px(1.))),
                                        );
                                        window.paint_quad(
                                            PaintQuad::new(shade).background(rgb(accent)),
                                        );
                                    } else if selected.is_empty() {
                                        if let Some(caret) = position(cursor) {
                                            let shade = Bounds::new(
                                                bounds.origin + point(caret.x, caret.y + px(2.)),
                                                size(px(1.), (line_height - px(4.)).max(px(1.))),
                                            );
                                            window.paint_quad(
                                                PaintQuad::new(shade).background(rgb(accent)),
                                            );
                                        }
                                    } else {
                                        for line in text.visual_lines() {
                                            let start = selected.start.max(line.text_range.start);
                                            let end = selected.end.min(line.text_range.end);
                                            if start >= end {
                                                continue;
                                            }
                                            let Some(a) = position(start) else { continue };
                                            let b = position(end);
                                            let right = if let Some(b) = b
                                                && b.y <= a.y
                                            {
                                                b.x
                                            } else {
                                                line.offset + line.advance_width
                                            };
                                            let shade = Bounds::new(
                                                bounds.origin
                                                    + point(a.x.min(right), a.y + px(2.)),
                                                size(
                                                    (a.x - right).abs().max(px(1.)),
                                                    (line_height - px(4.)).max(px(1.)),
                                                ),
                                            );
                                            window.paint_quad(
                                                PaintQuad::new(shade).background(rgb(selection)),
                                            );
                                        }
                                    }
                                }
                                if let Some((bytes, mark_rgb)) = diagnostic {
                                    if let Some(a) = position(bytes.start) {
                                        let right = position(bytes.end)
                                            .filter(|b| b.y <= a.y + px(1.))
                                            .map_or(a.x + px(4.), |b| b.x.max(a.x + px(3.)));
                                        let underline = Bounds::new(
                                            bounds.origin + point(a.x, a.y + line_height - px(3.)),
                                            size((right - a.x).max(px(3.)), px(2.)),
                                        );
                                        window.paint_quad(
                                            PaintQuad::new(underline).background(rgb(mark_rgb)),
                                        );
                                    }
                                }
                                let _ = text.paint(
                                    bounds.origin,
                                    line_height,
                                    TextAlign::Left,
                                    None,
                                    window,
                                    cx,
                                );
                        };
                        #[cfg(target_os = "linux")]
                        window.with_content_mask(
                            Some(ContentMask {
                                bounds: clip_bounds,
                                ..Default::default()
                            }),
                            paint_text,
                        );
                        #[cfg(not(target_os = "linux"))]
                        paint_text(window);
                        layout.replace(Some((bounds, text)));
                    },
                )
                .size_full(),
            )
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn ime_replaces_a_utf16_range_and_commits_once() {
        let mut app = TestAppContext::single();
        let field = app.add_window(|_, cx| {
            TextInputView::new("A😺Z".to_owned(), pm_shell::scale().clone(), cx)
        });
        field
            .update(&mut app, |field, window, cx| {
                field.replace_and_mark_text_in_range(Some(1..3), "k", Some(1..1), window, cx);
                field.replace_and_mark_text_in_range(None, "かな", Some(2..2), window, cx);
                assert_eq!(field.marked_text_range(window, cx), Some(1..3));
                assert_eq!(field.text.as_str(), "AかなZ");
                field.replace_text_in_range(None, "仮名", window, cx);
                assert_eq!(field.marked_text_range(window, cx), None);
                assert_eq!(field.text.as_str(), "A仮名Z");
                for character in ["r", "a", "p", "i", "d"] {
                    field.replace_text_in_range(None, character, window, cx);
                }
                assert_eq!(field.text.as_str(), "A仮名rapidZ");
            })
            .unwrap();
    }

    fn ctrl(key: &str) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Modifiers {
                    control: true,
                    ..Default::default()
                },
                key: key.into(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        }
    }

    #[::core::prelude::v1::test]
    fn composer_paste_consumes_attachments_and_keeps_ordinary_text() {
        let mut app = TestAppContext::single();
        let field = app.add_window(|_, cx| {
            let mut field = TextInputView::with_kind(
                TextInputKind::Composer, "", String::new(), pm_shell::scale().clone(), cx,
            );
            field.paste_handler = Some(Rc::new(|item| item.text().as_deref() == Some("attachment")));
            field
        });
        field.update(&mut app, |field, window, cx| {
            field.paste(ClipboardItem::new_string("attachment".into()), window, cx);
            field.paste(ClipboardItem::new_string("ordinary".into()), window, cx);
            assert_eq!(field.text.as_str(), "ordinary");
        }).unwrap();
    }

    #[::core::prelude::v1::test]
    fn secure_copy_and_cut_are_refused_but_paste_is_accepted() {
        let mut app = TestAppContext::single();
        let field = app.add_window(|_, cx| {
            let mut field =
                TextInputView::new("fake-secret-key".to_owned(), pm_shell::scale().clone(), cx);
            field.secure = true;
            field
        });
        app.write_to_clipboard(ClipboardItem::new_string_with_metadata(
            "sentinel".into(),
            "panel-metadata".into(),
        ));
        field
            .update(&mut app, |field, window, cx| {
                field.key(&ctrl("a"), window, cx);
                field.key(&ctrl("c"), window, cx);
                assert_eq!(field.text.as_str(), "fake-secret-key");
                field.key(&ctrl("x"), window, cx);
                assert_eq!(field.text.as_str(), "fake-secret-key");
            })
            .unwrap();
        let item = app.read_from_clipboard().expect("sentinel clipboard item");
        assert_eq!(item.text(), Some("sentinel".into()));
        assert_eq!(item.metadata().map(String::as_str), Some("panel-metadata"));
        app.write_to_clipboard(ClipboardItem::new_string("pasted\nkey".into()));
        field
            .update(&mut app, |field, window, cx| {
                field.key(&ctrl("v"), window, cx);
                assert_eq!(field.text.as_str(), "pasted key");
            })
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn secure_text_queries_do_not_reveal_the_secret() {
        let mut app = TestAppContext::single();
        let field = app.add_window(|_, cx| {
            let mut field =
                TextInputView::new("fake-secret-key".to_owned(), pm_shell::scale().clone(), cx);
            field.secure = true;
            field
        });
        field
            .update(&mut app, |field, window, cx| {
                let mut adjusted = None;
                let len = "fake-secret-key".len();
                assert_eq!(
                    field.text_for_range(0..len, &mut adjusted, window, cx),
                    Some("*".repeat(len))
                );
                assert_eq!(adjusted, Some(0..len));
                assert!(field.text_input_configuration(window, cx).password);
                field.set_zeroizing(Zeroizing::new("A😺Z".to_owned()));
                assert_eq!(
                    field.text_for_range(1..3, &mut adjusted, window, cx),
                    Some("**".into())
                );
                field.set_zeroizing(Zeroizing::new("fake-secret-key".to_owned()));
                field.secure = false;
                assert!(!field.text_input_configuration(window, cx).password);
                assert_eq!(
                    field.text_for_range(0..len, &mut adjusted, window, cx),
                    Some("fake-secret-key".into())
                );
            })
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn wipe_clears_the_committed_copy_as_well_as_the_edit() {
        let mut app = TestAppContext::single();
        let field = app.add_window(|_, cx| {
            let mut field =
                TextInputView::new("fake-secret-key".to_owned(), pm_shell::scale().clone(), cx);
            field.secure = true;
            field
        });
        field
            .update(&mut app, |field, window, cx| {
                field.commit(cx);
                field.wipe();
                assert_eq!(field.text.as_str(), "");
                field.key(
                    &KeyDownEvent {
                        keystroke: Keystroke {
                            modifiers: Modifiers::default(),
                            key: "escape".into(),
                            key_char: None,
                        },
                        is_held: false,
                        prefer_character_input: false,
                    },
                    window,
                    cx,
                );
                assert_eq!(field.text.as_str(), "");
            })
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn edit_undo_redo_and_selection_use_the_same_utf16_model() {
        let mut app = TestAppContext::single();
        let field = app.add_window(|_, cx| {
            TextInputView::new("A😺Z".to_owned(), pm_shell::scale().clone(), cx)
        });
        field
            .update(&mut app, |field, window, cx| {
                field.set_selection_utf16(0..3, cx);
                assert_eq!(field.selection_bytes(), 0..5);
                assert_eq!(field.selection_utf16(), 0..3);
                field.replace_text_in_range(None, "B", window, cx);
                assert_eq!(field.text.as_str(), "BZ");
                assert!(field.undo_edit(cx));
                assert_eq!(field.text.as_str(), "A😺Z");
                assert!(field.redo_edit(cx));
                assert_eq!(field.text.as_str(), "BZ");
                assert!(field.undo_edit(cx));
                assert!(!field.undo_edit(cx));
                assert!(field.redo_edit(cx));
                assert_eq!(field.text.as_str(), "BZ");
            })
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn headless_focus_edit_commit_and_blur_emit_portable_events() {
        let mut app = TestAppContext::single();
        let events = std::rc::Rc::new(std::cell::RefCell::new(None));
        let install = events.clone();
        let field = app.add_window(|_, cx| {
            let field = TextInputView::new(String::new(), pm_shell::scale().clone(), cx);
            *install.borrow_mut() = Some(field.events());
            field
        });
        let events = events.borrow_mut().take().unwrap();
        field
            .update(&mut app, |field, window, cx| {
                assert!(!field.is_editing_in(window));
                field.focus_input(window, cx);
                assert!(field.is_editing_in(window));
                field.replace_text_in_range(None, "hello", window, cx);
                field.blur_input(window, cx);
                assert!(!field.focus.is_focused(window));
                assert_eq!(field.value(), "hello");
            })
            .unwrap();
        assert_eq!(events.try_recv(), Ok(TextEvent::Changed("hello".into())));
        assert_eq!(events.try_recv(), Ok(TextEvent::Committed("hello".into())));
        assert_eq!(events.try_recv(), Ok(TextEvent::Blurred));
    }

    #[::core::prelude::v1::test]
    fn multiline_input_preserves_and_counts_lines() {
        let mut app = TestAppContext::single();
        let field = app.add_window(|_, cx| {
            TextInputView::with_kind(
                TextInputKind::Multiline,
                "Notes",
                String::new(),
                pm_shell::scale().clone(),
                cx,
            )
        });
        field
            .update(&mut app, |field, window, cx| {
                field.replace_text_in_range(
                    None,
                    "one
two

four",
                    window,
                    cx,
                );
                assert_eq!(
                    field.text.as_str(),
                    "one
two

four"
                );
                assert_eq!(field.line_count(), 4);
            })
            .unwrap();

        let single = app
            .add_window(|_, cx| TextInputView::new(String::new(), pm_shell::scale().clone(), cx));
        single
            .update(&mut app, |field, window, cx| {
                field.replace_text_in_range(
                    None, "one
two", window, cx,
                );
                assert_eq!(field.text.as_str(), "one two");
                assert_eq!(field.line_count(), 1);
            })
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn secure_wipe_drops_undo_and_redo_copies() {
        let mut app = TestAppContext::single();
        let field = app.add_window(|_, cx| {
            TextInputView::with_kind(
                TextInputKind::Secure,
                "API key",
                "fake-key-for-zeroize".to_owned(),
                pm_shell::scale().clone(),
                cx,
            )
        });
        field
            .update(&mut app, |field, window, cx| {
                field.replace_text_in_range(None, "-suffix", window, cx);
                assert!(!field.undo.is_empty());
                field.wipe();
                assert!(field.text.is_empty());
                assert!(field.saved.is_empty());
                assert!(field.undo.is_empty());
                assert!(field.redo.is_empty());
                assert!(!field.undo_edit(cx));
                assert!(!field.redo_edit(cx));
            })
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn ime_composition_is_one_undo_step() {
        let mut app = TestAppContext::single();
        let field = app.add_window(|_, cx| {
            TextInputView::new("A😺Z".to_owned(), pm_shell::scale().clone(), cx)
        });
        field
            .update(&mut app, |field, window, cx| {
                field.replace_and_mark_text_in_range(Some(1..3), "k", Some(1..1), window, cx);
                field.replace_and_mark_text_in_range(None, "かな", Some(2..2), window, cx);
                field.replace_text_in_range(None, "仮名", window, cx);
                assert_eq!(field.text.as_str(), "A仮名Z");
                assert!(field.undo_edit(cx));
                assert_eq!(field.text.as_str(), "A😺Z");
                assert!(!field.undo_edit(cx));
            })
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn diagnostic_marks_never_copy_or_measure_secure_text() {
        let mut app = TestAppContext::single();
        let field = app.add_window(|_, cx| {
            TextInputView::with_kind(
                TextInputKind::Secure,
                "Key",
                "secret".to_owned(),
                pm_shell::scale().clone(),
                cx,
            )
        });
        field
            .update(&mut app, |field, _, _| {
                field.diagnostic = Some((0, 0xff0000));
                assert_eq!(field.diagnostic_bytes(), None);
            })
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn ordinary_focus_loss_commits_and_emits_blurred() {
        let mut app = TestAppContext::single();
        let events = std::rc::Rc::new(std::cell::RefCell::new(None));
        let install = events.clone();
        let (field, cx) = app.add_window_view(|_, cx| {
            let field = TextInputView::new(String::new(), pm_shell::scale().clone(), cx);
            *install.borrow_mut() = Some(field.events());
            field
        });
        let events = events.borrow_mut().take().unwrap();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            field.update(cx, |field, field_cx| {
                field.focus_input(window, field_cx);
                field.replace_text_in_range(None, "hello", window, field_cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        cx.update(|window, cx| window.blur(cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        field.read_with(cx, |field, _| {
            assert!(!field.is_editing());
            assert_eq!(field.value(), "hello");
        });
        assert_eq!(events.try_recv(), Ok(TextEvent::Changed("hello".into())));
        assert_eq!(events.try_recv(), Ok(TextEvent::Committed("hello".into())));
        assert_eq!(events.try_recv(), Ok(TextEvent::Blurred));
    }

    #[::core::prelude::v1::test]
    fn invalid_number_commit_cancels_and_restores_the_saved_value() {
        let mut app = TestAppContext::single();
        let field = app.add_window(|_, cx| {
            let mut field = TextInputView::with_kind(
                TextInputKind::DenseNumber,
                "Number",
                "2".to_owned(),
                pm_shell::scale().clone(),
                cx,
            );
            field.number = Some(NumberFacts {
                value: 2.,
                step: 1.,
                speed: 1.,
                min: 0.,
                max: 10.,
                precision: None,
            });
            field
        });
        field
            .update(&mut app, |field, window, cx| {
                field.replace_text_in_range(Some(0..1), "abc", window, cx);
                field.commit(cx);
                assert_eq!(field.text.as_str(), "2");
                field.replace_text_in_range(Some(0..1), "3", window, cx);
                field.commit(cx);
                assert_eq!(field.value(), "3");
            })
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn host_revisions_replace_while_stale_revisions_do_not() {
        let mut app = TestAppContext::single();
        let field = app.add_window(|_, cx| {
            TextInputView::new("old".to_owned(), pm_shell::scale().clone(), cx)
        });
        field
            .update(&mut app, |field, window, cx| {
                field.editing = true;
                field.replace_from_host("newer", 2, cx);
                assert_eq!(field.text.as_str(), "newer");
                assert_eq!(field.value(), "newer");
                field.key(
                    &KeyDownEvent {
                        keystroke: Keystroke {
                            modifiers: Modifiers::default(),
                            key: "escape".into(),
                            key_char: None,
                        },
                        is_held: false,
                        prefer_character_input: false,
                    },
                    window,
                    cx,
                );
                assert_eq!(field.text.as_str(), "newer");
                field.replace_from_host("stale", 1, cx);
                assert_eq!(field.text.as_str(), "newer");
                field.editing = false;
                field.replace_from_host("stale", 1, cx);
                assert_eq!(field.text.as_str(), "newer");
                field.replace_from_host("newest", 3, cx);
                assert_eq!(field.text.as_str(), "newest");
            })
            .unwrap();
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn portable_from_native(event: &gpui_macos::native_text::TextEvent) -> TextEvent {
    use gpui_macos::native_text::TextEvent as Native;
    match event {
        Native::Changed(value) => TextEvent::Changed(value.clone()),
        Native::Committed(value) => TextEvent::Committed(value.clone()),
        Native::Cancelled => TextEvent::Cancelled,
        Native::Selection { start, end } => TextEvent::Selection {
            start: *start,
            end: *end,
        },
        Native::Key(key) => TextEvent::Key(*key),
        Native::Blurred => TextEvent::Blurred,
        Native::Submitted(value) => TextEvent::Submitted(value.clone()),
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn native_kind(kind: TextInputKind) -> Option<gpui_macos::native_text::TextKind> {
    use gpui_macos::native_text::TextKind;
    Some(match kind {
        TextInputKind::Primary => TextKind::Primary,
        TextInputKind::Form => TextKind::Form,
        TextInputKind::FormNumber => TextKind::FormNumber,
        TextInputKind::DenseText => TextKind::DenseText,
        TextInputKind::DenseNumber => TextKind::DenseNumber,
        TextInputKind::Multiline => TextKind::Multiline,
        TextInputKind::Canvas => TextKind::Canvas,
        TextInputKind::Composer => TextKind::Composer,
        // The existing macOS shell text slot has no secure editor. Secure
        // fields must keep using the explicit NSSecureTextField path until
        // that native capability is extracted move-only; adapting one to an
        // echoing field would be a security regression.
        TextInputKind::Secure => return None,
    })
}

fn word_before(text: &str, cursor: usize) -> usize {
    let mut chars = text[..cursor].char_indices().rev().peekable();
    while chars.peek().is_some_and(|(_, ch)| ch.is_whitespace()) {
        chars.next();
    }
    let Some((_, first)) = chars.peek().copied() else {
        return 0;
    };
    let is_word = first.is_alphanumeric() || first == '_';
    let mut start = cursor;
    for (idx, ch) in chars {
        if ch.is_whitespace() || (ch.is_alphanumeric() || ch == '_') != is_word {
            break;
        }
        start = idx;
    }
    start
}

fn word_after(text: &str, cursor: usize) -> usize {
    let mut chars = text[cursor..].char_indices().peekable();
    while chars.peek().is_some_and(|(_, ch)| ch.is_whitespace()) {
        chars.next();
    }
    let Some((_, first)) = chars.peek().copied() else {
        return text.len();
    };
    let is_word = first.is_alphanumeric() || first == '_';
    for (rel, ch) in chars {
        if ch.is_whitespace() || (ch.is_alphanumeric() || ch == '_') != is_word {
            return cursor + rel;
        }
    }
    text.len()
}

/// The room between a value and its unit: a hairline (`34 px`), none for a
/// sign or ratio whose unit belongs to the number (`3:1`, `50%`, `45°`, `2×`).
pub fn unit_gap(unit: &str, hair: f32) -> f32 {
    if unit.starts_with([':', '%', '°', '×']) { 0. } else { hair }
}
/// A value and its unit as one line of text (`34 px`, `3:1`).
pub fn with_unit(text: &str, unit: &str) -> String {
    if unit_gap(unit, 1.) == 0. { format!("{text}{unit}") } else { format!("{text} {unit}") }
}

#[cfg(test)]
mod unit_tests {
    #[test]
    fn a_ratio_unit_sits_on_its_number() {
        assert_eq!(super::with_unit("3", ":1"), "3:1");
        assert_eq!(super::with_unit("34", "px"), "34 px");
        assert_eq!(super::unit_gap(":1", 1.), 0.);
        assert_eq!(super::unit_gap("dB", 1.), 1.);
    }
}
