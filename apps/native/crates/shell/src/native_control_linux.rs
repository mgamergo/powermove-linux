//! Linux host for the portable control vocabulary.
//!
//! The macOS host stages AppKit controls beside GPUI. Linux already has a
//! behavioral GPUI implementation in `control_gpui`; this adapter exposes it
//! through the narrow `native_control` surface the v4 panel host shares with
//! macOS. Menu rows, values, keyboard reachability and enabled state are real;
//! AppKit-only snapshot/occlusion hooks are inert because no foreign control
//! is staged.
pub use crate::control::{ControlSpec, Kind};
use crate::control_gpui::{ControlHandle, GpuiControl};
use gpui::{prelude::*, *};
use serde_json::Value;
use std::{cell::{Cell, RefCell}, rc::Rc};

#[derive(Clone, Copy, PartialEq)]
pub struct BuildSnapshot {
    pub revision: Option<u64>,
    pub ready: Option<f32>,
    pub filter: Option<Filter>,
}

pub(crate) fn reveal_paint(build: Option<BuildSnapshot>) -> (Vec<Filter>, f32) {
    let filters = build
        .and_then(|b| b.filter)
        .filter(|filter| !filter.is_identity())
        .into_iter()
        .collect();
    let alpha = if build.is_some_and(|b| b.revision.is_none() && b.ready.is_none()) {
        0.
    } else {
        1.
    };
    (filters, alpha)
}

/// Lists a pop-up's rows when its menu opens.
pub type RowSource = Rc<dyn Fn() -> Vec<Value>>;

/// The Linux control host. Its entity events are the same values the macOS
/// host emits, because both implementations consume the portable control
/// vocabulary.
pub struct NativeControl {
    inner: Entity<GpuiControl>,
    pending_style: Option<Box<(pm_design::Tokens, pm_design::ResolvedControlStyle)>>,
    pending_look: Option<pm_design::look::Styles>,
    width: f32,
    height: f32,
    pub fill: bool,
    stretch: bool,
    build: Option<BuildSnapshot>,
    rows: Option<RowSource>,
    display: Option<String>,
    placeholder: RefCell<Option<String>>,
    focus_pending: Cell<bool>,
    host_revision: Option<u64>,
    pending_host_value: Option<String>,
    search_value: Option<Value>,
    kind: Kind,
    menu_open: bool,
    popup_width: Option<f32>,
    popup_minimum: Option<f32>,
    tab_index: isize,
    _subscription: Subscription,
}

impl EventEmitter<Value> for NativeControl {}

impl NativeControl {
    pub fn new(
        spec: ControlSpec<'_>,
        tokens: &pm_design::Tokens,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let kind = spec.kind;
        let search_value = matches!(kind, Kind::Search | Kind::Text).then(|| spec.value.clone());
        let handle = ControlHandle::new(spec, tokens);
        let (width, height) = handle.core.measure(tokens);
        let inner = cx.new(|cx| GpuiControl::new(handle, cx));
        let subscription = cx.subscribe(&inner, |_, _, value, cx| cx.emit(value.clone()));
        Self {
            inner,
            pending_style: None,
            pending_look: None,
            width,
            height,
            fill: false,
            stretch: false,
            build: None,
            rows: None,
            display: None,
            placeholder: RefCell::new(None),
            focus_pending: Cell::new(false),
            host_revision: None,
            pending_host_value: None,
            search_value,
            kind,
            menu_open: false,
            popup_width: None,
            popup_minimum: None,
            tab_index: 0,
            _subscription: subscription,
        }
    }

    pub fn apply_look(&mut self, styles: &pm_design::look::Styles) {
        self.pending_look = Some(*styles);
    }

    pub fn apply_resolved_style(
        &mut self,
        style: &pm_design::ResolvedControlStyle,
        tokens: &pm_design::Tokens,
    ) {
        self.pending_style = Some(Box::new((tokens.clone(), style.clone())));
    }

    pub fn set_build_snapshot(&mut self, build: Option<BuildSnapshot>) -> bool {
        let build = build.filter(|b| b.ready.unwrap_or(0.) < 1.);
        if self.build == build {
            return false;
        }
        self.build = build;
        true
    }

    pub fn snapshot_pending(&self) -> bool {
        false
    }

    pub fn width(&self) -> f32 {
        self.popup_width.unwrap_or(self.width)
    }

    pub fn height(&self) -> f32 {
        self.height
    }

    pub fn focus(&self) {
        self.focus_pending.set(true);
    }

    pub fn set_tab_index(&mut self, index: isize) {
        self.tab_index = index;
    }

    pub fn host_text(&mut self, text: &str, revision: u64) {
        if self.host_revision.is_none_or(|prev| revision > prev) {
            self.host_revision = Some(revision);
            self.pending_host_value = Some(text.to_owned());
        }
    }

    pub fn focused(&self) -> bool {
        false
    }

    pub fn keep(&self) {}

    pub fn overhang(&self) -> f32 {
        0.
    }

    /// A search/text control's empty-text hint. The entity update happens at
    /// the next render, matching the underlying GPUI control's context rules.
    pub fn placeholder(&self, text: &str) {
        *self.placeholder.borrow_mut() = Some(text.to_owned());
    }

    pub fn key(&self, _key: &str) -> bool {
        false
    }

    pub fn retitle(&mut self, title: &str, cx: &mut Context<Self>) {
        self.inner.update(cx, |control, cx| {
            control.set_label(title, cx);
        });
    }

    pub fn popup_width(&mut self, width: Option<f32>, minimum: Option<f32>) {
        self.popup_width = width;
        self.popup_minimum = minimum;
    }

    pub fn menu_open(&mut self, open: bool) {
        self.menu_open = open;
    }

    pub fn display(&mut self, title: Option<&str>) {
        self.display = title.map(compact_percent);
    }

    pub fn fill_rows(&mut self, source: Option<RowSource>) {
        self.rows = source.map(|source| {
            Rc::new(move || compact_option_percents(source())) as RowSource
        });
    }

    pub fn is_popup(&self) -> bool {
        matches!(self.kind, Kind::Popup | Kind::PopupTrigger)
    }

    pub fn is_search(&self) -> bool {
        self.kind == Kind::Search
    }

    pub fn stretches(&self) -> bool {
        self.stretch
    }

    pub fn stretch(&mut self) {
        self.stretch = true;
    }

    pub fn update(
        &mut self,
        value: &Value,
        options: &[Value],
        disabled: bool,
        cx: &mut Context<Self>,
    ) {
        let rows = self
            .rows
            .as_ref()
            .map(|source| source())
            .filter(|rows| !rows.is_empty())
            .unwrap_or_else(|| {
                if self.is_popup() {
                    compact_option_percents(options.to_vec())
                } else {
                    options.to_vec()
                }
            });
        let host_override = self.pending_host_value.take();
        let update_value = if let Some(text) = host_override {
            let v = Value::String(text);
            if matches!(self.kind, Kind::Search | Kind::Text) {
                self.search_value = Some(v.clone());
            }
            Some(v)
        } else if matches!(self.kind, Kind::Search | Kind::Text) {
            let editing = self.inner.read(cx).is_editing_text(cx);
            let host_clear = self.kind == Kind::Search
                && value.as_str() == Some("")
                && self.inner.read(cx).spec().value.as_str() != Some("");
            let unchanged = self.search_value.as_ref() == Some(value);
            if (!unchanged && !editing) || host_clear {
                self.search_value = Some(value.clone());
                Some(value.clone())
            } else {
                None
            }
        } else {
            Some(value.clone())
        };
        let display = self.display.clone();
        let row_source = self.rows.clone();
        let popup_width = self.popup_width;
        let popup_minimum = self.popup_minimum;
        let tab_index = self.tab_index;
        self.inner.update(cx, |control, cx| {
            control.set_display(display);
            control.set_row_source(row_source);
            control.set_popup_width(popup_width, popup_minimum);
            control.set_tab_index(tab_index, cx);
            if let Some(value) = update_value {
                control.set_value(value, rows, cx);
            }
            control.set_enabled(!disabled, cx);
        });
        let (width, height) = self.inner.read(cx).measure();
        self.width = width;
        self.height = height;
        cx.notify();
    }
}

impl Render for NativeControl {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let fill_width = self.fill || self.stretch;
        let display = self.display.clone();
        let row_source = self.rows.clone();
        let popup_width = self.popup_width;
        let popup_minimum = self.popup_minimum;
        let placeholder = self.placeholder.borrow_mut().take();
        let pending_style = self.pending_style.take().map(|s| *s);
        let pending_look = self.pending_look.take();
        let host_value = self.pending_host_value.take();
        if let Some(text) = &host_value
            && matches!(self.kind, Kind::Search | Kind::Text)
        {
            self.search_value = Some(Value::String(text.clone()));
        }
        let focus_now = self.focus_pending.replace(false);
        let tab_index = self.tab_index;
        self.inner.update(cx, |control, cx| {
            control.set_fill_width(fill_width);
            control.set_display(display);
            control.set_row_source(row_source);
            control.set_popup_width(popup_width, popup_minimum);
            control.set_tab_index(tab_index, cx);
            if pending_style.is_some() || pending_look.is_some() {
                control.apply_theme(pending_style, pending_look, cx);
            }
            if let Some(placeholder) = placeholder {
                control.set_label(&placeholder, cx);
            }
            if let Some(text) = host_value {
                control.set_text_value(text, cx);
            }
            if focus_now {
                control.focus_input(window, cx);
            }
        });
        let (filters, alpha) = reveal_paint(self.build);
        div()
            .when(fill_width || self.kind == Kind::Search, |div| div.w_full())
            .filter(filters)
            .opacity(alpha)
            .child(self.inner.clone())
    }
}

/// No AppKit overlay exists on Linux; GPUI paint order already occludes it.
pub fn occlude_native_overlay(_bounds: Bounds<Pixels>, _window: &Window) {}

pub fn native_occlusion_backdrop() -> AnyElement {
    div().into_any_element()
}

fn compact_percent(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut prev_digit = false;
    while let Some(ch) = chars.next() {
        if ch == ' ' && prev_digit && chars.peek() == Some(&'%') {
            prev_digit = false;
            continue;
        }
        prev_digit = ch.is_ascii_digit();
        out.push(ch);
    }
    out
}

fn compact_option_percents(mut rows: Vec<Value>) -> Vec<Value> {
    for row in &mut rows {
        if let Some(obj) = row.as_object_mut() {
            if let Some(label) = obj.get("label").and_then(Value::as_str)
                && label.contains(" %")
            {
                let compacted = compact_percent(label);
                obj.insert("label".into(), Value::String(compacted));
            }
            if let Some(Value::Array(items)) = obj.get_mut("items") {
                let taken = std::mem::take(items);
                *items = compact_option_percents(taken);
            }
        }
    }
    rows
}
