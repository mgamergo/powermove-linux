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
        let height = if self.spec.well { m.field } else { m.control };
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
        Self {
            core: handle.core,
            style: None,
            tokens: handle.tokens,
            motion: Motion::default(),
            sender: handle.sender,
            receiver: handle.receiver,
            focus: cx.focus_handle().tab_stop(true),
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
        self.core.set_value(value, options);
        cx.notify();
    }

    pub fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.core.spec.disabled = !enabled;
        self.core.set_enabled(enabled && !self.style.as_ref().is_some_and(|s| s.disabled || s.hidden));
        cx.notify();
    }

    pub(crate) fn apply_theme(
        &mut self,
        style: Option<(Tokens, pm_design::ResolvedControlStyle)>,
        look: Option<pm_design::look::Styles>,
        cx: &mut Context<Self>,
    ) {
        if let Some((tokens, resolved)) = style {
            self.tokens = tokens;
            self.style = resolved.has_override.then_some(resolved);
            self.set_enabled(!self.core.spec.disabled, cx);
        }
        if let Some(styles) = look {
            self.tokens.look.styles = styles;
            cx.notify();
        }
    }

    pub fn set_label(&mut self, label: &str, cx: &mut Context<Self>) {
        self.core.set_label(label);
        cx.notify();
    }

    pub fn measure(&self) -> (f32, f32) {
        self.core.measure(&self.tokens)
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut App) {
        if self.focus.is_focused(window) {
            return;
        }
        window.focus(&self.focus, cx);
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

    fn on_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let events = self
            .core
            .key_down(&event.keystroke.key, event.keystroke.key_char.as_deref());
        self.dispatch(events, cx);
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
        let (width, height) = self.measure();
        let content = match self.spec().kind {
            Kind::Push | Kind::PopupTrigger => self.push(&kit, cx).into_any_element(),
            Kind::Popup => self.popup(&kit, window, cx).into_any_element(),
            Kind::Checkbox | Kind::Radio => self.check(&kit, cx).into_any_element(),
            Kind::Switch => self.switch(&kit, cx).into_any_element(),
            Kind::Segmented => self.segmented(&kit, cx).into_any_element(),
            Kind::Slider => self.slider(&kit, cx).into_any_element(),
            Kind::Search | Kind::Text => self.field(&kit, window, cx).into_any_element(),
            Kind::Well => self.well(cx).into_any_element(),
        };
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .flex_none()
            .w(px(width))
            .h(px(height))
            .when(!self.core.enabled, |d| d.opacity(0.45))
            .when(self.style.as_ref().is_some_and(|s| s.hidden), |d| d.hidden())
            .child(content)
    }
}

impl GpuiControl {
    fn motion_of(&mut self) -> &mut Motion<u64> {
        &mut self.motion
    }

    fn push(&mut self, kit: &Kit, cx: &mut Context<Self>) -> Stateful<Div> {
        let trigger = matches!(self.spec().kind, Kind::PopupTrigger);
        let kind = if self.spec().destructive {
            Button::Destructive
        } else if self.spec().default || self.spec().tint.is_some() {
            Button::Primary
        } else if self.spec().inline || self.spec().quiet || trigger {
            Button::Quiet
        } else {
            Button::Neutral
        };
        kit.button(
            format!("control.{}", self.spec().identifier),
            self.spec().label.clone(),
            kind,
            self.spec().symbol.as_deref(),
            trigger.then_some("chevron.up.chevron.down"),
        )
        .on_click(cx.listener(|this, _, _, cx| this.press(cx)))
    }

    fn popup(&mut self, kit: &Kit, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = self.tokens.clone();
        let title = self.core.popup_title();
        let bezel_bounds = self.popup_bezel.clone();
        let bezel = kit
            .button(
                format!("control.{}", self.spec().identifier),
                if title.is_empty() {
                    self.spec().label.clone()
                } else {
                    title
                },
                if self.spec().inline {
                    Button::Quiet
                } else {
                    Button::Neutral
                },
                None,
                Some("chevron.up.chevron.down"),
            )
            .size_full()
            .on_prepaint(move |prepaint, _, _| bezel_bounds.set(Some(prepaint.bounds)))
            .on_click(cx.listener(|this, _, _, cx| this.press(cx)));
        let value = self.spec().value.clone();
        let selected = preorder_rows(&self.spec().options)
            .iter()
            .position(|row| row_value(row) == &value);
        let entries = crate::menu::entries_from_options(&self.spec().options);
        let mut preorder = 0;
        let menu_rows = self.popup_entries(kit, &entries, selected, &mut preorder, cx);
        let open = self.core.is_open();
        let bezel_bounds = self.popup_bezel.clone();
        let max_height = (window.viewport_size().height - px(t.metrics.menu_row + t.space.sm))
            .max(px(t.metrics.menu_row));
        div().relative().size_full().child(bezel).when(open, |d| {
            d.child(
                div()
                    .id(format!("control.{}.menu", self.spec().identifier))
                    .absolute()
                    .left(px(0.))
                    .top_full()
                    .pt(px(t.space.xs))
                    .child(deferred(
                        anchored().snap_to_window().child(
                            kit.menu()
                                .id(format!("control.{}.menu.surface", self.spec().identifier))
                                .max_h(max_height)
                                .overflow_y_scroll()
                                .on_mouse_down_out(cx.listener(
                                    move |this, event: &MouseDownEvent, _, cx| {
                                        if bezel_bounds
                                            .get()
                                            .is_none_or(|bounds| !bounds.contains(&event.position))
                                        {
                                            this.dismiss(cx);
                                        }
                                    },
                                ))
                                .children(menu_rows),
                        ),
                    )),
            )
        })
    }

    fn check(&mut self, kit: &Kit, cx: &mut Context<Self>) -> Stateful<Div> {
        let round = matches!(self.spec().kind, Kind::Radio);
        kit.check(
            format!("control.{}", self.spec().identifier),
            self.spec().value == json!(true),
            round,
        )
        .aria_label(self.spec().label.clone())
        .on_click(cx.listener(|this, _, _, cx| this.toggle(cx)))
    }

    fn switch(&mut self, kit: &Kit, cx: &mut Context<Self>) -> Stateful<Div> {
        kit.switch(
            format!("control.{}", self.spec().identifier),
            self.spec().value == json!(true),
        )
        .aria_label(self.spec().label.clone())
        .on_click(cx.listener(|this, _, _, cx| this.toggle(cx)))
    }

    fn segmented(&mut self, kit: &Kit, cx: &mut Context<Self>) -> Stateful<Div> {
        let t = self.tokens.clone();
        let selected = self.spec().value.as_i64().unwrap_or(0);
        let segments = self
            .spec()
            .options
            .iter()
            .enumerate()
            .map(|(index, segment)| {
                let on = index as i64 == selected;
                let label = segment
                    .get("label")
                    .and_then(Value::as_str)
                    .or_else(|| segment.as_str())
                    .unwrap_or("")
                    .to_owned();
                div()
                    .id(index)
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .h_full()
                    .px(px(t.space.md))
                    .rounded(px(t.metrics.control_radius - 2.))
                    .role(Role::RadioButton)
                    .aria_label(label.clone())
                    .text_role(&t, Text::Label)
                    .text_color(rgb(if on {
                        t.colors.text
                    } else {
                        t.colors.secondary
                    }))
                    .when(on, |d| {
                        d.bg(rgb(t.colors.raised)).elevated(&t, Elevation::Raised)
                    })
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.choose_segment(index, cx)))
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        let _ = kit;
        div()
            .id(format!("control.{}", self.spec().identifier))
            .role(Role::RadioGroup)
            .aria_label(self.spec().label.clone())
            .flex()
            .flex_none()
            .items_center()
            .size_full()
            .p(px(2.))
            .rounded(px(t.metrics.control_radius))
            .bg(kit::ink(t.colors.text, t.translucency.hover))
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
        .aria_label(self.spec().label.clone())
        .child(frame)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, event: &MouseDownEvent, _, cx| {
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
        let text = self.spec().value.as_str().unwrap_or("").to_owned();
        let empty = text.is_empty();
        let shown = if empty {
            self.spec().label.clone()
        } else {
            text
        };
        let focused = self.focus.is_focused(window);
        let _ = kit;
        div()
            .id(format!("control.{}", self.spec().identifier))
            .role(Role::TextInput)
            .aria_label(self.spec().label.clone())
            .flex()
            .flex_none()
            .items_center()
            .size_full()
            .px(px(t.space.sm))
            .rounded(px(t.metrics.control_radius))
            .bg(kit::ink(t.colors.text, t.translucency.hover))
            .text_role(&t, Text::Body)
            .text_color(rgb(if empty { t.colors.muted } else { t.colors.text }))
            .when(focused, |d| {
                d.shadow(vec![BoxShadow {
                    color: kit::ink(t.colors.accent, 0.9).into(),
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(1.5),
                    inset: false,
                }])
            })
            .cursor_text()
            .child(shown)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.focus, cx);
                }),
            )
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
        let mut rows = Vec::new();
        for entry in entries {
            let index = *preorder;
            *preorder += 1;
            if entry.children.is_empty() && entry.label.is_empty() {
                rows.push(
                    div()
                        .h(px(t.metrics.border.max(1.)))
                        .mx(px(t.space.sm))
                        .my(px(t.space.xs))
                        .bg(kit::ink(t.colors.text, t.translucency.hover))
                        .into_any_element(),
                );
                continue;
            }
            if entry.header {
                rows.push(kit.menu_heading(entry.label.clone()).into_any_element());
            } else if !entry.children.is_empty() || !entry.label.is_empty() {
                let checked = entry.checked || selected == Some(index);
                let highlighted = self.core.highlight() == Some(index);
                let row = kit
                    .menu_row(
                        format!("control.{}.row{index}", self.spec().identifier),
                        entry.label.clone(),
                        Some(checked),
                        entry.shortcut.as_deref(),
                    )
                    .when(highlighted, |row| {
                        row.bg(kit::ink(t.colors.text, t.translucency.hover))
                    })
                    .when(!entry.enabled, |row| row.opacity(0.4));
                if entry.enabled && entry.children.is_empty() {
                    rows.push(
                        row.on_click(cx.listener(move |this, _, _, cx| this.choose(index, cx)))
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
            .on_click(cx.listener(|this, _, _, cx| this.press(cx)))
    }
}
