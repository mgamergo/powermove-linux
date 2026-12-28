//! GPUI controls for the portable control vocabulary (`crate::control`), used
//! on Linux where no AppKit host exists. Native look is not the goal here:
//! behavioral parity is — the same values in, the same events out, keyboard
//! reachable, labelled for assistive technology. Drawing follows the `kit`
//! vocabulary the shell already uses where a view per control cannot work.
use crate::control::{ControlSpec, ControlSpecData, Kind, Range, row_title, row_value};
use crate::kit::{self, Button, Kit, Recipes};
use crate::motion::Motion;
use gpui::{prelude::*, *};
use pm_design::{Elevation, Text, Tokens};
use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;

/// The control's state machine, independent of GPUI: what value it holds,
/// whether its menu is open or its knob is held, and which events an
/// interaction sends. Direct-dispatch tests drive it without a windowing
/// harness; [`GpuiControl`] is the thin entity over it.
pub struct ControlCore {
    spec: ControlSpecData,
    enabled: bool,
    /// A pop-up's menu is open.
    open: bool,
    /// A slider drag in progress; its value goes out when the drag ends.
    sliding: Option<f64>,
    /// The pop-up row the keyboard sits on, while the menu is open.
    highlight: Option<usize>,
}

/// Rows in the menu model's preorder: every row counts, then its children.
/// Pop-up choices and keyboard highlight use the same indexing as
/// `menu::entries_from_options`, so separators, headings and nested rows do
/// not shift a row's value away from its index.
fn preorder_rows(options: &[Value]) -> Vec<&Value> {
    let mut rows = Vec::new();
    fn visit<'a>(option: &'a Value, rows: &mut Vec<&'a Value>) {
        rows.push(option);
        if let Some(children) = option.get("children").and_then(Value::as_array) {
            for child in children {
                visit(child, rows);
            }
        }
    }
    for option in options {
        visit(option, &mut rows);
    }
    rows
}

fn menu_inert(row: &Value) -> bool {
    row.is_null()
        || row.get("separator") == Some(&Value::Bool(true))
        || row.get("header") == Some(&Value::Bool(true))
        || row.get("disabled") == Some(&Value::Bool(true))
        || row.get("enabled") == Some(&Value::Bool(false))
        || row
            .get("children")
            .and_then(Value::as_array)
            .is_some_and(|children| !children.is_empty())
}

impl ControlCore {
    pub fn new(spec: ControlSpec<'_>) -> Self {
        let disabled = spec.disabled;
        Self {
            spec: ControlSpecData::from(spec),
            enabled: !disabled,
            open: false,
            sliding: None,
            highlight: None,
        }
    }

    pub fn spec(&self) -> &ControlSpecData {
        &self.spec
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn set_value(&mut self, value: Value, options: Vec<Value>) {
        self.spec.value = value;
        if !options.is_empty() || matches!(self.spec.kind, Kind::Popup | Kind::Segmented) {
            self.spec.options = options;
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn set_label(&mut self, label: &str) {
        self.spec.label = label.to_owned();
    }

    /// The size the control wants, mirroring the AppKit host's rules: pop-ups
    /// and fields take the value column, buttons fit their title, toggles
    /// their fixed metric.
    pub fn measure(&self, t: &Tokens) -> (f32, f32) {
        let m = &t.metrics;
        let height = match self.spec.kind {
            Kind::Switch => 20.,
            Kind::Checkbox | Kind::Radio => 16.,
            _ if self.spec.well => m.field,
            _ => m.control,
        };
        let width = match self.spec.kind {
            Kind::Popup | Kind::PopupTrigger => {
                if self.spec.inline {
                    let title = self.popup_title();
                    m.hit
                        .max(title.len() as f32 * t.typography.body * 0.6 + m.control)
                } else {
                    m.value_column
                }
            }
            Kind::Slider | Kind::Search | Kind::Text => m.value_column,
            Kind::Push => {
                let label = &self.spec.label;
                (label.len() as f32 * t.typography.body * 0.62 + 2. * t.space.lg).max(m.hit)
            }
            Kind::Checkbox | Kind::Radio => 16.,
            Kind::Switch => 36.,
            Kind::Segmented => {
                let segments = self.spec.options.len().max(1) as f32;
                segments * m.hit.max(m.value_column / segments)
            }
            Kind::Well => m.hit,
        };
        (width, height)
    }

    pub fn popup_title(&self) -> String {
        preorder_rows(&self.spec.options)
            .into_iter()
            .find(|row| row_value(row) == &self.spec.value)
            .map(row_title)
            .unwrap_or_else(|| self.spec.value.as_str().unwrap_or(""))
            .to_owned()
    }

    /// A push button pressed: the event is `null`. A pop-up bezel opens or
    /// closes its menu instead (its rows send the value).
    pub fn press(&mut self) -> Vec<Value> {
        if !self.enabled {
            return Vec::new();
        }
        if matches!(self.spec.kind, Kind::Popup) {
            self.open = !self.open;
            if self.open {
                self.seat_highlight();
            } else {
                self.highlight = None;
            }
            return Vec::new();
        }
        vec![Value::Null]
    }

    /// A checkbox, radio button or switch flipped: the event is the new state.
    pub fn toggle(&mut self) -> Vec<Value> {
        if !self.enabled {
            return Vec::new();
        }
        if matches!(self.spec.kind, Kind::Radio) && self.spec.value == json!(true) {
            // A radio button does not switch itself off; its group does.
            return Vec::new();
        }
        let on = self.spec.value != json!(true);
        self.spec.value = json!(on);
        vec![json!(on)]
    }

    /// A pop-up row chosen by index: the event is the row's value.
    pub fn choose(&mut self, index: usize) -> Vec<Value> {
        self.open = false;
        self.highlight = None;
        if !self.enabled {
            return Vec::new();
        }
        let Some(row) = preorder_rows(&self.spec.options)
            .get(index)
            .map(|row| (*row).clone())
        else {
            return Vec::new();
        };
        if menu_inert(&row) {
            return Vec::new();
        }
        let value = row_value(&row).clone();
        self.spec.value = value.clone();
        vec![value]
    }

    /// A segment chosen by index: the event is the index.
    pub fn choose_segment(&mut self, index: usize) -> Vec<Value> {
        if !self.enabled || index >= self.spec.options.len() {
            return Vec::new();
        }
        // AppKit disables the segment itself: a disabled row cannot be
        // chosen by pointer or keyboard.
        if self.spec.options[index].get("disabled") == Some(&Value::Bool(true)) {
            return Vec::new();
        }
        self.spec.value = json!(index as i64);
        vec![json!(index as i64)]
    }

    /// A slider pulled to `position` in the range's units (ln units for a
    /// logarithmic range), as the AppKit slider's `doubleValue` reports it.
    /// The value is held until [`end_slide`](Self::end_slide): the system
    /// slider is not continuous, so its panel value goes out when the button
    /// releases the knob.
    pub fn slide_to(&mut self, position: f64) {
        if !self.enabled {
            return;
        }
        let range = Range::of(&self.spec.options);
        let (low, high) = (range.position(range.min), range.position(range.max));
        let position = position.clamp(low.min(high), low.max(high));
        self.sliding = Some(position);
        self.spec.value = json!(range.value(position));
    }

    /// The fraction of the track a value-space position sits at, for drawing
    /// and for translating pointer x into position.
    pub fn track_fraction(&self, position: f64) -> f64 {
        let range = Range::of(&self.spec.options);
        let (low, high) = (range.position(range.min), range.position(range.max));
        let span = high - low;
        if span <= 0. {
            return 0.;
        }
        ((position - low) / span).clamp(0., 1.)
    }

    /// The value-space position at a fraction of the track.
    pub fn position_at(&self, fraction: f64) -> f64 {
        let range = Range::of(&self.spec.options);
        let (low, high) = (range.position(range.min), range.position(range.max));
        low + fraction.clamp(0., 1.) * (high - low)
    }

    /// The drag released: the value goes out once.
    pub fn end_slide(&mut self) -> Vec<Value> {
        if self.sliding.take().is_some() {
            vec![self.spec.value.clone()]
        } else {
            Vec::new()
        }
    }

    /// One keyboard step on a slider: the event goes out at once.
    pub fn nudge(&mut self, up: bool) -> Vec<Value> {
        if !self.enabled {
            return Vec::new();
        }
        let range = Range::of(&self.spec.options);
        let value = range.nudge(self.spec.value.as_f64().unwrap_or(range.min), up);
        self.spec.value = json!(value);
        vec![json!(value)]
    }

    /// Text typed into a search or plain field: the event is the whole text.
    /// A code field (`symbol` is `code`) keeps at most six ASCII digits.
    pub fn insert_text(&mut self, text: &str) -> Vec<Value> {
        if !self.enabled {
            return Vec::new();
        }
        let mut whole = self.spec.value.as_str().unwrap_or("").to_owned();
        whole.push_str(text);
        self.replace_text(&whole)
    }

    pub fn delete_backward(&mut self) -> Vec<Value> {
        if !self.enabled {
            return Vec::new();
        }
        let mut whole = self.spec.value.as_str().unwrap_or("").to_owned();
        whole.pop();
        self.replace_text(&whole)
    }

    fn replace_text(&mut self, text: &str) -> Vec<Value> {
        let digits = self.spec.symbol.as_deref() == Some("code");
        let text: String = if digits {
            text.chars().filter(char::is_ascii_digit).take(6).collect()
        } else {
            text.to_owned()
        };
        if self.spec.value == json!(text) {
            return Vec::new();
        }
        self.spec.value = json!(text.clone());
        vec![json!(text)]
    }

    /// A navigation/commit key in a field: the event is `{"key": …}`.
    pub fn key(&mut self, key: &str) -> Vec<Value> {
        vec![json!({"key": key})]
    }

    /// The pop-up's menu dismissed without a choice.
    pub fn dismiss(&mut self) {
        self.open = false;
        self.highlight = None;
    }

    /// The pop-up row the keyboard sits on, for the menu's highlight.
    pub fn highlight(&self) -> Option<usize> {
        self.highlight
    }

    pub(crate) fn set_highlight(&mut self, index: Option<usize>) {
        self.highlight = index;
    }

    /// A row the keyboard can sit on: not a section header, not disabled.
    fn selectable(&self, index: usize) -> bool {
        preorder_rows(&self.spec.options)
            .get(index)
            .is_some_and(|row| !menu_inert(row))
    }

    /// The highlight seated where a menu opens: the chosen row, or the
    /// first row a key can land on.
    fn seat_highlight(&mut self) {
        let rows = preorder_rows(&self.spec.options);
        let chosen = rows
            .iter()
            .position(|row| row_value(row) == &self.spec.value)
            .filter(|index| self.selectable(*index));
        self.highlight = chosen.or_else(|| (0..rows.len()).find(|i| self.selectable(*i)));
    }

    /// The highlight stepped through the rows a key can land on, wrapping
    /// at the menu's ends as a pull-down's arrows do.
    fn step_highlight(&mut self, forward: bool) {
        let count = preorder_rows(&self.spec.options).len();
        if count == 0 {
            return;
        }
        let start = self
            .highlight
            .unwrap_or(if forward { count - 1 } else { 0 });
        for step in 1..=count {
            let index = if forward {
                (start + step) % count
            } else {
                (start + count - step) % count
            };
            if self.selectable(index) {
                self.highlight = Some(index);
                return;
            }
        }
    }

    /// The control key event mapping, portable across hosts. Returns the
    /// events the key sends.
    pub fn key_down(&mut self, key: &str, typed: Option<&str>) -> Vec<Value> {
        if !self.enabled {
            return Vec::new();
        }
        match self.spec.kind {
            Kind::Slider => match key {
                "left" | "down" => self.nudge(false),
                "right" | "up" => self.nudge(true),
                _ => Vec::new(),
            },
            Kind::Checkbox | Kind::Radio | Kind::Switch => {
                if key == "space" || key == "enter" {
                    self.toggle()
                } else {
                    Vec::new()
                }
            }
            Kind::Push | Kind::PopupTrigger => {
                if key == "space" || key == "enter" {
                    self.press()
                } else {
                    Vec::new()
                }
            }
            Kind::Popup => match key {
                "enter" | "space" | "down" if !self.open => {
                    self.open = true;
                    self.seat_highlight();
                    Vec::new()
                }
                "escape" => {
                    self.dismiss();
                    Vec::new()
                }
                "up" if self.open => {
                    self.step_highlight(false);
                    Vec::new()
                }
                "down" if self.open => {
                    self.step_highlight(true);
                    Vec::new()
                }
                "enter" | "space" if self.open => match self.highlight {
                    Some(index) => self.choose(index),
                    None => Vec::new(),
                },
                _ => Vec::new(),
            },
            Kind::Search | Kind::Text => {
                let plain = matches!(self.spec.kind, Kind::Text);
                match key {
                    "enter" => self.key("Enter"),
                    "escape" => self.key("Escape"),
                    "down" if !plain => self.key("ArrowDown"),
                    "tab" if plain => self.key("Tab"),
                    "backspace" => self.delete_backward(),
                    _ => match typed {
                        Some(typed) if !typed.chars().any(char::is_control) => {
                            self.insert_text(typed)
                        }
                        _ => Vec::new(),
                    },
                }
            }
            Kind::Segmented => match key {
                "left" => self.step_segment(false),
                "right" => self.step_segment(true),
                _ => Vec::new(),
            },
            Kind::Well => {
                if key == "space" || key == "enter" {
                    self.press()
                } else {
                    Vec::new()
                }
            }
        }
    }

    fn step_segment(&mut self, forward: bool) -> Vec<Value> {
        let count = self.spec.options.len();
        if count == 0 {
            return Vec::new();
        }
        let current = self.spec.value.as_i64().unwrap_or(0).max(0) as usize;
        let next = if forward {
            (current + 1).min(count - 1)
        } else {
            current.saturating_sub(1)
        };
        if next != current {
            self.choose_segment(next)
        } else {
            Vec::new()
        }
    }
}

/// One control before and after it is drawn: the state machine and the
/// event channel, in one ownership chain. A surface (or the `PlatformControl`
/// seam) drives the handle headless — tests, measurement, model echoes —
/// then moves it into [`GpuiControl`], the entity that draws and dispatches
/// it. The same channel carries every event either way, so a receiver taken
/// before the entity exists still reports the pointer and keyboard's events.
pub struct ControlHandle {
    /// The control's state machine.
    pub core: ControlCore,
    /// The design tokens measurement uses.
    pub tokens: Tokens,
    /// The event channel's sending half, shared with the entity.
    pub sender: async_channel::Sender<Value>,
    /// The control's events: a pop-up's row value, a switch's state, a
    /// segment's index, a field's text and its `{"key": …}` navigation.
    pub receiver: async_channel::Receiver<Value>,
}

impl ControlHandle {
    pub fn new(spec: ControlSpec<'_>, tokens: &Tokens) -> Self {
        let (sender, receiver) = async_channel::bounded(32);
        Self {
            core: ControlCore::new(spec),
            tokens: tokens.clone(),
            sender,
            receiver,
        }
    }

    fn send(&mut self, events: Vec<Value>) {
        for event in events {
            let _ = self.sender.try_send(event);
        }
    }

    // -- Direct dispatch: the same interactions the entity's pointer and
    // keyboard wiring performs, for a control not (yet) drawn. --

    pub fn press(&mut self) {
        let events = self.core.press();
        self.send(events);
    }
    pub fn toggle(&mut self) {
        let events = self.core.toggle();
        self.send(events);
    }
    pub fn choose(&mut self, index: usize) {
        let events = self.core.choose(index);
        self.send(events);
    }
    pub fn choose_segment(&mut self, index: usize) {
        let events = self.core.choose_segment(index);
        self.send(events);
    }
    pub fn slide_to(&mut self, position: f64) {
        self.core.slide_to(position);
    }
    pub fn end_slide(&mut self) {
        let events = self.core.end_slide();
        self.send(events);
    }
    pub fn nudge(&mut self, up: bool) {
        let events = self.core.nudge(up);
        self.send(events);
    }
    pub fn insert_text(&mut self, text: &str) {
        let events = self.core.insert_text(text);
        self.send(events);
    }
    pub fn key_down(&mut self, key: &str, typed: Option<&str>) {
        let events = self.core.key_down(key, typed);
        self.send(events);
    }
}

/// A control built from a [`ControlSpec`]: one focusable, labelled element
/// that reports the same values the AppKit control reports (a pop-up its
/// row's value, a switch its state, a search its text and navigation keys).
pub struct GpuiControl {
    core: ControlCore,
    style: Option<pm_design::ResolvedControlStyle>,
    tokens: Tokens,
    motion: Motion<u64>,
    sender: async_channel::Sender<Value>,
    receiver: async_channel::Receiver<Value>,
    focus: FocusHandle,
    tab_index: isize,
    editor: Option<Entity<crate::text_input::TextInputView>>,
    _editor_sub: Option<Subscription>,
    display: Option<String>,
    row_source: Option<Rc<dyn Fn() -> Vec<Value>>>,
    fill_width: bool,
    popup_width: Option<f32>,
    popup_minimum: Option<f32>,
    /// The slider's frame in window coordinates, recorded at paint.
    track: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// An open pop-up's bezel in window coordinates, recorded at paint:
    /// pressing it is not a mouse-down outside its menu.
    popup_bezel: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl EventEmitter<Value> for GpuiControl {}

impl GpuiControl {
    /// The entity over a control handle: the same core and channel the
    /// handle drove, so events already subscribed keep flowing once the
    /// control is drawn.
    pub fn new(handle: ControlHandle, cx: &mut Context<Self>) -> Self {
        let kind = handle.core.spec().kind;
        let enabled = !handle.core.spec().disabled;
        let (editor, editor_sub) = if matches!(kind, Kind::Search | Kind::Text) {
            let label = handle.core.spec().label.clone();
            let initial = handle.core.spec().value.as_str().unwrap_or("").to_owned();
            let tokens = handle.tokens.clone();
            let editor = cx.new(|cx| {
                let mut ed = crate::text_input::TextInputView::with_kind(
                    crate::text_input::TextInputKind::DenseText,
                    &label,
                    initial,
                    tokens,
                    cx,
                );
                ed.set_placeholder(&label);
                ed.set_key_events(true);
                ed.set_disabled(!enabled);
                ed
            });
            let sub = cx.subscribe(&editor, |this, ed, event: &crate::text_input::TextEvent, cx| {
                if !this.core.enabled {
                    return;
                }
                match event {
                    crate::text_input::TextEvent::Changed(text) => {
                        let digits = this.core.spec.symbol.as_deref() == Some("code");
                        let filtered: String = if digits {
                            text.chars().filter(char::is_ascii_digit).take(6).collect()
                        } else {
                            text.clone()
                        };
                        if filtered != *text {
                            ed.update(cx, |e, cx| e.replace_edit_text(&filtered, cx));
                        }
                        if this.core.spec.value != json!(filtered) {
                            this.core.spec.value = json!(filtered.clone());
                            this.emit(json!(filtered), cx);
                        }
                        cx.notify();
                    }
                    crate::text_input::TextEvent::Submitted(_) => {
                        this.emit(json!({"key": "Enter"}), cx);
                    }
                    crate::text_input::TextEvent::Cancelled => {
                        let current = ed.read(cx).editing_text();
                        if this.core.spec.value != json!(current) {
                            this.core.spec.value = json!(current.clone());
                            this.emit(json!(current), cx);
                        }
                        this.emit(json!({"key": "Escape"}), cx);
                        cx.notify();
                    }
                    crate::text_input::TextEvent::Key("down")
                        if this.core.spec.kind == Kind::Search =>
                    {
                        this.emit(json!({"key": "ArrowDown"}), cx);
                    }
                    crate::text_input::TextEvent::Key("tab")
                        if this.core.spec.kind == Kind::Text =>
                    {
                        this.emit(json!({"key": "Tab"}), cx);
                    }
                    _ => {}
                }
            });
            (Some(editor), Some(sub))
        } else {
            (None, None)
        };
        Self {
            core: handle.core,
            style: None,
            tokens: handle.tokens,
            motion: Motion::default(),
            sender: handle.sender,
            receiver: handle.receiver,
            focus: cx.focus_handle().tab_stop(enabled),
            tab_index: 0,
            editor,
            _editor_sub: editor_sub,
            display: None,
            row_source: None,
            fill_width: false,
            popup_width: None,
            popup_minimum: None,
            track: Rc::default(),
            popup_bezel: Rc::default(),
        }
    }

    pub fn spec(&self) -> &ControlSpecData {
        self.core.spec()
    }

    /// The control's events as a stream: the same shapes the AppKit control
    /// sends its surface. Entity events carry them too (`cx.emit`).
    pub fn events(&self) -> async_channel::Receiver<Value> {
        self.receiver.clone()
    }

    pub fn set_value(&mut self, value: Value, options: Vec<Value>, cx: &mut Context<Self>) {
        if let Some(editor) = &self.editor {
            let text = value.as_str().unwrap_or("");
            if editor.read(cx).editing_text() != text {
                editor.update(cx, |ed, cx| ed.set_value(text, cx));
            }
        }
        self.core.set_value(value, options);
        cx.notify();
    }

    pub fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.core.spec.disabled = !enabled;
        let effective = enabled && !self.style.as_ref().is_some_and(|s| s.disabled || s.hidden);
        self.core.set_enabled(effective);
        self.sync_focus_stop(cx);
        cx.notify();
    }

    pub(crate) fn set_tab_index(&mut self, index: isize, cx: &mut Context<Self>) {
        if self.tab_index == index {
            return;
        }
        self.tab_index = index;
        self.sync_focus_stop(cx);
    }

    fn sync_focus_stop(&mut self, cx: &mut Context<Self>) {
        let stop = self.core.enabled && self.tab_index >= 0;
        self.focus = self
            .focus
            .clone()
            .tab_stop(stop)
            .tab_index(self.tab_index.max(0));
        if let Some(editor) = &self.editor {
            let disabled = !self.core.enabled;
            let index = self.tab_index;
            editor.update(cx, |ed, _| {
                ed.set_disabled(disabled);
                ed.set_tab_index(index);
            });
        }
    }

    pub(crate) fn apply_theme(
        &mut self,
        style: Option<(Tokens, pm_design::ResolvedControlStyle)>,
        look: Option<pm_design::look::Styles>,
        cx: &mut Context<Self>,
    ) {
        if let Some((tokens, resolved)) = style {
            self.tokens = tokens.clone();
            self.style = resolved.has_override.then_some(resolved);
            if let Some(editor) = &self.editor {
                editor.update(cx, |ed, _| ed.tokens = tokens);
            }
            self.set_enabled(!self.core.spec.disabled, cx);
        }
        if let Some(styles) = look {
            self.tokens.look.styles = styles;
            cx.notify();
        }
    }

    pub fn set_label(&mut self, label: &str, cx: &mut Context<Self>) {
        self.core.set_label(label);
        if let Some(editor) = &self.editor {
            editor.update(cx, |ed, _| {
                ed.set_label(label);
                ed.set_placeholder(label);
            });
        }
        cx.notify();
    }

    pub(crate) fn set_display(&mut self, display: Option<String>) {
        self.display = display;
    }

    pub(crate) fn set_row_source(&mut self, source: Option<Rc<dyn Fn() -> Vec<Value>>>) {
        self.row_source = source;
    }

    pub(crate) fn set_fill_width(&mut self, fill: bool) {
        self.fill_width = fill;
    }

    pub(crate) fn set_popup_width(&mut self, width: Option<f32>, minimum: Option<f32>) {
        self.popup_width = width;
        self.popup_minimum = minimum;
    }

    pub(crate) fn set_text_value(&mut self, text: String, cx: &mut Context<Self>) {
        if let Some(editor) = &self.editor {
            editor.update(cx, |ed, cx| ed.set_value(&text, cx));
        }
        self.core.spec.value = Value::String(text);
        cx.notify();
    }

    pub fn measure(&self) -> (f32, f32) {
        self.core.measure(&self.tokens)
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut App) {
        if let Some(editor) = &self.editor {
            editor.update(cx, |ed, cx| ed.focus_input(window, cx));
            return;
        }
        if self.focus.is_focused(window) {
            return;
        }
        window.focus(&self.focus, cx);
    }

    pub(crate) fn is_editing_text(&self, cx: &App) -> bool {
        self.editor.as_ref().is_some_and(|ed| ed.read(cx).is_editing())
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    fn emit(&self, value: Value, cx: &mut Context<Self>) {
        let _ = self.sender.try_send(value.clone());
        cx.emit(value);
    }

    fn dispatch(&mut self, events: Vec<Value>, cx: &mut Context<Self>) {
        for value in events {
            self.emit(value, cx);
        }
        cx.notify();
    }

    // -- Direct dispatch: what the pointer and keyboard wiring calls, and
    // what tests drive without injecting input events. --

    pub fn press(&mut self, cx: &mut Context<Self>) {
        if matches!(self.core.spec.kind, Kind::Popup)
            && !self.core.is_open()
            && let Some(source) = &self.row_source
        {
            let rows = source();
            if !rows.is_empty() {
                self.core.spec.options = rows;
            }
        }
        let events = self.core.press();
        self.dispatch(events, cx);
    }

    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        let events = self.core.toggle();
        self.dispatch(events, cx);
    }

    pub fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        let events = self.core.choose(index);
        self.dispatch(events, cx);
    }

    pub fn choose_segment(&mut self, index: usize, cx: &mut Context<Self>) {
        let events = self.core.choose_segment(index);
        self.dispatch(events, cx);
    }

    pub fn slide_to(&mut self, position: f64, cx: &mut Context<Self>) {
        self.core.slide_to(position);
        cx.notify();
    }

    pub fn end_slide(&mut self, cx: &mut Context<Self>) {
        let events = self.core.end_slide();
        self.dispatch(events, cx);
    }

    pub fn nudge(&mut self, up: bool, cx: &mut Context<Self>) {
        let events = self.core.nudge(up);
        self.dispatch(events, cx);
    }

    pub fn insert_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let events = self.core.insert_text(text);
        self.dispatch(events, cx);
    }

    pub fn delete_backward(&mut self, cx: &mut Context<Self>) {
        let events = self.core.delete_backward();
        self.dispatch(events, cx);
    }

    pub fn key(&mut self, key: &str, cx: &mut Context<Self>) {
        let events = self.core.key(key);
        self.dispatch(events, cx);
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.core.dismiss();
        cx.notify();
    }

    fn set_highlight(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        if self.core.highlight() != index {
            self.core.set_highlight(index);
            cx.notify();
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let m = &event.keystroke.modifiers;
        if m.control || m.platform || m.alt {
            return;
        }
        let key = event.keystroke.key.as_str();
        if matches!(self.core.spec.kind, Kind::Popup)
            && !self.core.is_open()
            && matches!(key, "enter" | "space" | "down")
            && let Some(source) = &self.row_source
        {
            let rows = source();
            if !rows.is_empty() {
                self.core.spec.options = rows;
            }
        }
        let was_open = self.core.is_open();
        let prev_highlight = self.core.highlight();
        let events = self
            .core
            .key_down(key, event.keystroke.key_char.as_deref());
        let handled = !events.is_empty()
            || self.core.is_open() != was_open
            || self.core.highlight() != prev_highlight;
        self.dispatch(events, cx);
        if handled {
            cx.stop_propagation();
        }
    }

    fn slider_position(&self, window_x: Pixels) -> f64 {
        let Some(track) = self.track.get() else {
            return 0.;
        };
        let width = f32::from(track.size.width);
        if width <= 0. {
            return 0.;
        }
        f64::from((f32::from(window_x) - f32::from(track.left())) / width).clamp(0., 1.)
    }
}

impl Render for GpuiControl {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.motion.frame(window);
        let mut kit = Kit::new(&self.tokens, &self.motion, Self::motion_of, window, cx);
        kit.native_style = self.style.clone();
        let kind = self.spec().kind;
        let (width, height) = self.measure();
        let stretch = self.fill_width
            || (self.spec().well && matches!(kind, Kind::Popup | Kind::PopupTrigger))
            || kind == Kind::Search;
        let content = match kind {
            Kind::Push => self.push(&kit, cx).into_any_element(),
            Kind::PopupTrigger => self.popup_trigger(&kit, cx).into_any_element(),
            Kind::Popup => self.popup(&kit, window, cx).into_any_element(),
            Kind::Checkbox | Kind::Radio => self.check(&kit, cx).into_any_element(),
            Kind::Switch => self.switch(&kit, cx).into_any_element(),
            Kind::Segmented => self.segmented(&kit, cx).into_any_element(),
            Kind::Slider => self.slider(&kit, cx).into_any_element(),
            Kind::Search | Kind::Text => self.field(&kit, window, cx).into_any_element(),
            Kind::Well => self.well(cx).into_any_element(),
        };
        let keyboard_focused = self.editor.is_none()
            && self.core.enabled
            && self.focus.is_focused(window)
            && window.last_input_was_keyboard();
        let focus_radius = match kind {
            Kind::Switch | Kind::Radio => None,
            Kind::Checkbox | Kind::Well => Some(self.tokens.radius.xs),
            _ if self.spec().well => Some(self.tokens.metrics.inner_radius),
            _ => Some(self.tokens.metrics.control_radius),
        };
        let mut root = div().h(px(height));
        if self.editor.is_none() {
            root = root
                .track_focus(&self.focus)
                .on_key_down(cx.listener(Self::on_key));
        }
        if keyboard_focused {
            let (ring_color, ring_width, _) = self.tokens.focus_ring();
            root = match focus_radius {
                Some(r) => root.rounded(px(r)),
                None => root.rounded_full(),
            }
            .shadow(vec![BoxShadow {
                color: kit::ink(ring_color, 1.).into(),
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(ring_width),
                inset: false,
            }]);
        }
        if let Some(fixed) = self.popup_width {
            root = root.flex_none().w(px(fixed));
        } else if stretch {
            root = root.w_full().min_w_0();
        } else if matches!(
            kind,
            Kind::Push | Kind::PopupTrigger | Kind::Popup | Kind::Segmented
        ) {
            root = root.flex_none().w(px(self.natural_width(window)));
        } else {
            root = root.flex_none().w(px(width));
        }
        root.when(
            !self.core.enabled && !matches!(kind, Kind::Push | Kind::Popup | Kind::PopupTrigger),
            |d| d.opacity(0.45),
        )
            .when(self.style.as_ref().is_some_and(|s| s.hidden), |d| d.hidden())
            .child(content)
    }
}

impl GpuiControl {
    fn motion_of(&mut self) -> &mut Motion<u64> {
        &mut self.motion
    }

    fn text_width(&self, text: &str, size: f32, weight: FontWeight, window: &Window) -> f32 {
        if text.is_empty() {
            return 0.;
        }
        let style = window.text_style();
        let font = Font {
            family: pm_design::TEXT_FONT.into(),
            weight,
            ..style.font()
        };
        let run = TextRun {
            len: text.len(),
            font,
            color: style.color,
            ..Default::default()
        };
        f32::from(
            window
                .text_system()
                .shape_line(text.to_owned().into(), px(size), &[run])
                .width,
        )
        .ceil()
    }

    fn natural_width(&self, window: &Window) -> f32 {
        let t = &self.tokens;
        let m = &t.metrics;
        match self.spec().kind {
            Kind::Popup | Kind::PopupTrigger => {
                let title = self.popup_display_title();
                let (pl, pr, gap) = if self.spec().well {
                    (m.gap, t.space.sm, t.space.sm)
                } else if self.spec().inline || self.spec().quiet {
                    (t.space.sm, t.space.sm, t.space.xs)
                } else {
                    (t.space.lg, t.space.md, t.space.md)
                };
                let text_w = self.text_width(
                    &title,
                    t.typography.body,
                    FontWeight(t.typography.regular_weight),
                    window,
                );
                (text_w + pl + pr + gap + m.symbol_inline + 2.)
                    .max(self.popup_minimum.unwrap_or(m.hit))
            }
            Kind::Push => {
                let pad_x = if self.spec().inline || self.spec().quiet {
                    t.space.md
                } else {
                    t.space.lg
                };
                let text_w = self.text_width(
                    &self.spec().label,
                    t.typography.label,
                    FontWeight(t.typography.medium_weight),
                    window,
                );
                let icon_w = if self.spec().symbol.is_some() {
                    m.symbol_inline + t.space.xs
                } else {
                    0.
                };
                (text_w + 2. * pad_x + icon_w + 2.).max(m.hit)
            }
            Kind::Segmented => {
                let well = self.spec().well;
                let pad_label = if well { t.space.md } else { t.space.lg };
                let count = self.spec().options.len();
                let items_w: f32 = self
                    .spec()
                    .options
                    .iter()
                    .map(|seg| {
                        let sym = seg
                            .get("symbol")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty());
                        if sym.is_some() {
                            m.symbol_inline + 2. * t.space.md
                        } else {
                            let label = seg
                                .get("label")
                                .and_then(Value::as_str)
                                .or_else(|| seg.as_str())
                                .unwrap_or("");
                            self.text_width(
                                label,
                                t.typography.label,
                                FontWeight(t.typography.medium_weight),
                                window,
                            ) + 2. * pad_label
                        }
                    })
                    .sum();
                let gaps = count.saturating_sub(1) as f32 * t.space.hair;
                (items_w + gaps + 2. * t.space.hair + 2.).max(m.hit)
            }
            _ => self.measure().0,
        }
    }

    fn popup_display_title(&self) -> String {
        let title = self
            .display
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.core.popup_title());
        if title.is_empty() {
            self.spec().label.clone()
        } else {
            title
        }
    }

    fn push(&mut self, kit: &Kit, cx: &mut Context<Self>) -> Stateful<Div> {
        let t = &self.tokens;
        let id = format!("control.{}", self.spec().identifier);
        if !self.core.enabled {
            let mut d = div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .gap(px(t.space.xs))
                .h_full()
                .px(px(if self.spec().inline || self.spec().quiet {
                    t.space.md
                } else {
                    t.space.lg
                }))
                .rounded(px(t.metrics.control_radius))
                .whitespace_nowrap()
                .text_role(t, Text::Label)
                .text_color(rgb(t.colors.muted))
                .role(Role::Button)
                .aria_label(self.spec().label.clone())
                .aria_disabled(true)
                .when(!(self.spec().inline || self.spec().quiet), |d| {
                    d.bg(kit::ink(t.colors.text, t.translucency.hover))
                        .border_1()
                        .border_color(rgb(t.colors.separator))
                })
                .children(
                    self.spec()
                        .symbol
                        .as_deref()
                        .map(|s| kit.symbol(s, t.metrics.symbol_inline, crate::symbol::Weight::Medium, t.colors.muted)),
                )
                .child(self.spec().label.clone());
            if self.fill_width {
                d = d.w_full();
            }
            return d;
        }
        let kind = if self.spec().destructive {
            Button::Destructive
        } else if self.spec().default || self.spec().tint.is_some() {
            Button::Primary
        } else if self.spec().inline || self.spec().quiet {
            Button::Quiet
        } else {
            Button::Neutral
        };
        kit.button(
            id,
            self.spec().label.clone(),
            kind,
            self.spec().symbol.as_deref(),
            None,
        )
        .h_full()
        .when(self.fill_width, |d| d.w_full())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|this, _, _, cx| this.press(cx)))
    }

    fn popup_bezel(&self, kit: &Kit, title: String, id: String) -> Stateful<Div> {
        let t = &self.tokens;
        let (c, m) = (&t.colors, &t.metrics);
        let well = self.spec().well;
        let inline = self.spec().inline;
        let quiet = self.spec().quiet;
        let radius = if well {
            m.inner_radius
        } else {
            m.control_radius
        };
        let fg = if !self.core.enabled {
            c.muted
        } else if quiet {
            c.secondary
        } else {
            c.text
        };
        let chevron_color = if !self.core.enabled {
            c.muted
        } else {
            c.secondary
        };
        let (pl, pr, gap) = if well {
            (m.gap, t.space.sm, t.space.sm)
        } else if inline || quiet {
            (t.space.sm, t.space.sm, t.space.xs)
        } else {
            (t.space.lg, t.space.md, t.space.md)
        };
        let k = kit::key(&id);
        let d = div()
            .id(id)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(gap))
            .h_full()
            .when(self.fill_width || well || self.popup_width.is_some(), |d| d.w_full())
            .pl(px(pl))
            .pr(px(pr))
            .rounded(px(radius))
            .text_role(t, Text::Body)
            .text_color(rgb(fg))
            .role(Role::Button)
            .aria_label(self.spec().label.clone())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_nowrap()
                    .truncate()
                    .child(title),
            )
            .child(kit.symbol(
                "chevron.up.chevron.down",
                m.symbol_inline,
                crate::symbol::Weight::Medium,
                chevron_color,
            ));
        let d = if well || inline || quiet {
            let text = c.text;
            let pressed = t.translucency.pressed;
            d.when(self.core.enabled, |d| {
                d.active_style(move |s| s.bg(kit::ink(text, pressed)))
            })
        } else if !self.core.enabled {
            d.bg(kit::ink(c.text, t.translucency.hover))
                .border_1()
                .border_color(rgb(c.separator))
        } else {
            let (raised, text, pressed) = (c.raised, c.text, t.translucency.pressed);
            d.bg(rgb(raised))
                .elevated(t, Elevation::Raised)
                .active_style(move |s| s.bg(rgb(pm_design::mix(raised, text, pressed))))
        };
        if self.core.enabled {
            kit.wash(d, k, radius)
        } else {
            d
        }
    }

    fn popup_trigger(&mut self, kit: &Kit, cx: &mut Context<Self>) -> Stateful<Div> {
        let id = format!("control.{}", self.spec().identifier);
        let title = self.popup_display_title();
        let d = self
            .popup_bezel(kit, title, id)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if this.core.enabled {
                        window.focus(&this.focus, cx);
                    }
                    cx.stop_propagation();
                }),
            );
        if self.core.enabled {
            d.on_click(cx.listener(|this, _, _, cx| this.press(cx)))
        } else {
            d
        }
    }

    fn popup(&mut self, kit: &Kit, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = self.tokens.clone();
        let title = self.popup_display_title();
        let bezel_bounds = self.popup_bezel.clone();
        let id = format!("control.{}", self.spec().identifier);
        let bezel = self
            .popup_bezel(kit, title, id)
            .on_prepaint(move |prepaint, _, _| bezel_bounds.set(Some(prepaint.bounds)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if this.core.enabled {
                        window.focus(&this.focus, cx);
                    }
                    cx.stop_propagation();
                }),
            )
            .when(self.core.enabled, |d| {
                d.on_click(cx.listener(|this, _, _, cx| this.press(cx)))
            });
        let value = self.spec().value.clone();
        let selected = preorder_rows(&self.spec().options)
            .iter()
            .position(|row| row_value(row) == &value);
        let entries = crate::menu::entries_from_options(&self.spec().options);
        let mut preorder = 0;
        let menu_rows = self.popup_entries(kit, &entries, selected, &mut preorder, cx);
        let open = self.core.is_open();
        let bezel_bounds = self.popup_bezel.clone();
        let menu_min_w = bezel_bounds
            .get()
            .map_or(160., |b| f32::from(b.size.width).max(160.));
        let max_height = (window.viewport_size().height - px(t.metrics.menu_row + t.space.sm))
            .max(px(t.metrics.menu_row));
        div()
            .relative()
            .h_full()
            .when(self.fill_width || self.spec().well || self.popup_width.is_some(), |d| d.w_full())
            .child(bezel)
            .when(open, |d| {
                d.child(
                    div()
                        .id(format!("control.{}.menu", self.spec().identifier))
                        .absolute()
                        .left(px(0.))
                        .top_full()
                        .pt(px(t.space.xs))
                        .child(
                            deferred(
                                anchored().snap_to_window().child(
                                    kit.menu()
                                        .id(format!(
                                            "control.{}.menu.surface",
                                            self.spec().identifier
                                        ))
                                        .min_w(px(menu_min_w))
                                        .max_h(max_height)
                                        .overflow_y_scroll()
                                        .on_mouse_down_out(cx.listener(
                                            move |this, event: &MouseDownEvent, _, cx| {
                                                if bezel_bounds.get().is_none_or(|bounds| {
                                                    !bounds.contains(&event.position)
                                                }) {
                                                    this.dismiss(cx);
                                                }
                                            },
                                        ))
                                        .children(menu_rows),
                                ),
                            )
                            .priority(2),
                        ),
                )
            })
    }

    fn check(&mut self, kit: &Kit, cx: &mut Context<Self>) -> Stateful<Div> {
        let round = matches!(self.spec().kind, Kind::Radio);
        let d = kit
            .check(
                format!("control.{}", self.spec().identifier),
                self.spec().value == json!(true),
                round,
            )
            .aria_label(self.spec().label.clone())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        if self.core.enabled {
            d.on_click(cx.listener(|this, _, _, cx| this.toggle(cx)))
        } else {
            d
        }
    }

    fn switch(&mut self, kit: &Kit, cx: &mut Context<Self>) -> Stateful<Div> {
        let d = kit
            .switch(
                format!("control.{}", self.spec().identifier),
                self.spec().value == json!(true),
            )
            .aria_label(self.spec().label.clone())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        if self.core.enabled {
            d.on_click(cx.listener(|this, _, _, cx| this.toggle(cx)))
        } else {
            d
        }
    }

    fn segmented(&mut self, kit: &Kit, cx: &mut Context<Self>) -> Stateful<Div> {
        let t = self.tokens.clone();
        let selected = self.spec().value.as_i64().unwrap_or(-1);
        let well = self.spec().well;
        let outer_radius = if well {
            t.metrics.inner_radius
        } else {
            t.metrics.control_radius
        };
        let inner_radius = t.radius.nested(outer_radius, t.space.hair);
        let fill_width = self.fill_width;
        let enabled = self.core.enabled;
        let segments = self
            .spec()
            .options
            .iter()
            .enumerate()
            .map(|(index, segment)| {
                let on = index as i64 == selected;
                let seg_disabled = !enabled
                    || segment.get("disabled") == Some(&Value::Bool(true));
                let label = segment
                    .get("label")
                    .and_then(Value::as_str)
                    .or_else(|| segment.as_str())
                    .unwrap_or("")
                    .to_owned();
                let symbol = segment
                    .get("symbol")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let fg = if seg_disabled {
                    t.colors.faint
                } else if on {
                    t.colors.text
                } else {
                    t.colors.secondary
                };
                let hover_bg = t.colors.hover;
                let mut item = div()
                    .id(index)
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(fill_width, |d| d.flex_1())
                    .when(!fill_width, |d| d.flex_none())
                    .h_full()
                    .px(px(if symbol.is_some() || well {
                        t.space.md
                    } else {
                        t.space.lg
                    }))
                    .rounded(px(inner_radius))
                    .whitespace_nowrap()
                    .role(Role::RadioButton)
                    .aria_label(label.clone())
                    .aria_selected(on)
                    .text_role(&t, Text::Label)
                    .text_color(rgb(fg))
                    .when(on, |d| {
                        d.bg(rgb(t.colors.raised))
                            .elevated(&t, Elevation::Raised)
                    })
                    .when(!on && !seg_disabled, |d| {
                        d.hover_style(move |s| s.bg(rgb(hover_bg)))
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            if this.core.enabled && !seg_disabled {
                                window.focus(&this.focus, cx);
                            }
                            cx.stop_propagation();
                        }),
                    );
                if let Some(sym) = symbol {
                    item = item.child(kit.symbol(
                        sym,
                        t.metrics.symbol_inline,
                        crate::symbol::Weight::Medium,
                        fg,
                    ));
                } else {
                    item = item.child(label);
                }
                if !seg_disabled {
                    item = item
                        .on_click(cx.listener(move |this, _, _, cx| this.choose_segment(index, cx)));
                }
                item.into_any_element()
            })
            .collect::<Vec<_>>();
        let track_bg = if t.scheme == pm_design::Scheme::Dark {
            t.colors.window
        } else {
            t.colors.panel_secondary
        };
        div()
            .id(format!("control.{}", self.spec().identifier))
            .role(Role::RadioGroup)
            .aria_label(self.spec().label.clone())
            .flex()
            .items_center()
            .gap(px(t.space.hair))
            .h_full()
            .when(fill_width, |d| d.w_full())
            .when(!fill_width, |d| d.flex_none())
            .p(px(t.space.hair))
            .rounded(px(outer_radius))
            .bg(rgb(track_bg))
            .border_1()
            .border_color(rgb(t.colors.separator))
            .children(segments)
    }

    fn slider(&mut self, kit: &Kit, cx: &mut Context<Self>) -> Stateful<Div> {
        let range = Range::of(&self.spec().options);
        let value = self.spec().value.as_f64().unwrap_or(range.min);
        let fraction = self.core.track_fraction(range.position(value));
        let track = self.track.clone();
        let frame = canvas(|_, _, _| (), move |bounds, _, _, _| track.set(Some(bounds)))
            .absolute()
            .inset_0();
        kit.slider(
            format!("control.{}", self.spec().identifier),
            fraction as f32,
        )
        .w_full()
        .aria_label(self.spec().label.clone())
        .child(frame)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                if this.core.enabled {
                    window.focus(&this.focus, cx);
                }
                cx.stop_propagation();
                let position = this
                    .core
                    .position_at(this.slider_position(event.position.x));
                this.slide_to(position, cx);
            }),
        )
        .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
            if this.core.sliding.is_none() {
                return;
            }
            if event.pressed_button == Some(MouseButton::Left) {
                let position = this
                    .core
                    .position_at(this.slider_position(event.position.x));
                this.slide_to(position, cx);
            } else {
                // The button came up outside the hitbox: mouse-up never
                // reaches the control, so the move that first reports the
                // release ends the drag and commits the value.
                this.end_slide(cx);
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| this.end_slide(cx)),
        )
    }

    fn field(&mut self, kit: &Kit, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let t = self.tokens.clone();
        let text = self
            .editor
            .as_ref()
            .map(|ed| ed.read(cx).editing_text())
            .unwrap_or_else(|| self.spec().value.as_str().unwrap_or("").to_owned());
        let empty = text.is_empty();
        let focused = self
            .editor
            .as_ref()
            .is_some_and(|ed| ed.read(cx).is_editing_in(window))
            && self.core.enabled;
        let is_search = self.spec().kind == Kind::Search;
        let shortcut = (is_search && empty)
            .then(|| self.spec().symbol.clone())
            .flatten();
        let show_clear = is_search && !empty && self.core.enabled;
        let mut d = div()
            .id(format!("control.{}", self.spec().identifier))
            .role(Role::TextInput)
            .aria_label(self.spec().label.clone())
            .flex()
            .items_center()
            .gap(px(t.space.sm))
            .size_full()
            .px(px(t.space.md))
            .rounded(px(t.metrics.control_radius))
            .bg(rgb(t.colors.field))
            .text_role(&t, Text::Body)
            .text_color(rgb(t.colors.text))
            .when(!focused, |d| {
                d.shadow(vec![kit::shadow(
                    kit::ink(t.colors.hairline, 1.),
                    0.,
                    0.,
                    t.metrics.border,
                    true,
                )])
            })
            .when(focused, |d| d.shadow(kit::editing_edge(&t)))
            .when(self.core.enabled, |d| d.cursor_text())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    if this.core.enabled {
                        this.focus_input(window, cx);
                    }
                }),
            );
        if is_search {
            d = d.child(kit.symbol(
                "magnifyingglass",
                t.metrics.symbol_inline,
                crate::symbol::Weight::Regular,
                t.colors.muted,
            ));
        }
        if let Some(editor) = &self.editor {
            d = d.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .child(editor.clone()),
            );
        }
        if show_clear {
            d = d.child(
                div()
                    .id(format!("control.{}.clear", self.spec().identifier))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(t.metrics.symbol_panel))
                    .rounded(px(t.radius.xs))
                    .cursor_pointer()
                    .role(Role::Button)
                    .aria_label("Clear")
                    .child(kit.symbol(
                        "xmark",
                        t.metrics.symbol_inline - 2.,
                        crate::symbol::Weight::Medium,
                        t.colors.muted,
                    ))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(ed) = &this.editor {
                            ed.update(cx, |e, cx| e.set_value("", cx));
                        }
                        if this.core.spec.value != json!("") {
                            this.core.spec.value = json!("");
                            this.emit(json!(""), cx);
                        }
                        cx.notify();
                    })),
            );
        } else if let Some(hint) = shortcut {
            d = d.child(
                div()
                    .flex_none()
                    .text_role(&t, Text::Caption)
                    .text_color(rgb(t.colors.faint))
                    .child(hint),
            );
        }
        d
    }

    /// Rows of the pop-up's menu in the shared menu model. The model owns
    /// separators, headings, enabling, checks and nested ordering; the index
    /// counted beside it is the option preorder index `choose` reports.
    fn popup_entries(
        &self,
        kit: &Kit,
        entries: &[crate::menu::MenuEntry],
        selected: Option<usize>,
        preorder: &mut usize,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = self.tokens.clone();
        let row_radius = t.radius.nested(t.radius.lg, t.space.xs);
        let hover_bg = t.colors.fill_strong;
        let mut rows = Vec::new();
        for entry in entries {
            let index = *preorder;
            *preorder += 1;
            if entry.children.is_empty() && entry.label.is_empty() {
                rows.push(
                    div()
                        .h(px(t.metrics.border.max(1.)))
                        .mx(px(t.space.md))
                        .my(px(t.space.xs))
                        .bg(rgb(t.colors.separator))
                        .into_any_element(),
                );
                continue;
            }
            if entry.header {
                rows.push(kit.menu_heading(entry.label.clone()).into_any_element());
            } else if !entry.children.is_empty() || !entry.label.is_empty() {
                let checked = entry.checked || selected == Some(index);
                let highlighted = self.core.highlight() == Some(index);
                let destructive = preorder_rows(&self.spec().options)
                    .get(index)
                    .is_some_and(|raw| raw.get("destructive") == Some(&Value::Bool(true)));
                let row = kit
                    .menu_row(
                        format!("control.{}.row{index}", self.spec().identifier),
                        entry.label.clone(),
                        Some(checked),
                        entry.shortcut.as_deref(),
                    )
                    .rounded(px(row_radius))
                    .whitespace_nowrap()
                    .when(destructive, |row| row.text_color(rgb(t.colors.danger)))
                    .when(highlighted, |row| row.bg(rgb(hover_bg)))
                    .when(!entry.enabled, |row| row.opacity(0.4));
                if entry.enabled && entry.children.is_empty() {
                    rows.push(
                        row.on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                            if *hovered {
                                this.set_highlight(Some(index), cx);
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| this.choose(index, cx)))
                        .into_any_element(),
                    );
                } else {
                    rows.push(row.into_any_element());
                }
            }
            rows.extend(self.popup_entries(kit, &entry.children, selected, preorder, cx));
        }
        rows
    }

    fn well(&mut self, cx: &mut Context<Self>) -> Stateful<Div> {
        let t = self.tokens.clone();
        let colour = self
            .spec()
            .value
            .as_str()
            .and_then(crate::control::hex_rgba)
            .unwrap_or(0x000000ff);
        div()
            .id(format!("control.{}", self.spec().identifier))
            .flex_none()
            .size_full()
            .rounded(px(t.radius.xs))
            .bg(rgba(colour))
            .shadow(vec![BoxShadow {
                color: kit::ink(t.colors.text, 0.28).into(),
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(0.5),
                inset: true,
            }])
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if this.core.enabled {
                        window.focus(&this.focus, cx);
                    }
                    cx.stop_propagation();
                }),
            )
            .on_click(cx.listener(|this, _, _, cx| this.press(cx)))
    }
}
