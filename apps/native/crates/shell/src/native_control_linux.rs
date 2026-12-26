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
use std::{cell::RefCell, rc::Rc};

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
    host_revision: Option<u64>,
    host_value: Option<String>,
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
            host_revision: None,
            host_value: None,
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
        self.width
    }

    pub fn height(&self) -> f32 {
        self.height
    }

    pub fn focus(&self) {
        // Focusing needs the window. v4 focus paths render before they focus;
        // on Linux keyboard focus remains with the GPUI focus handle inside
        // the child control, so this contract method is intentionally inert.
    }

    pub fn set_tab_index(&mut self, index: isize) {
        self.tab_index = index;
    }

    pub fn host_text(&mut self, text: &str, revision: u64) {
        if revision >= self.host_revision.unwrap_or(0) {
            self.host_revision = Some(revision);
            self.host_value = Some(text.to_owned());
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
        self.display = title.map(str::to_owned);
    }

    pub fn fill_rows(&mut self, source: Option<RowSource>) {
        self.rows = source;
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
            .unwrap_or_else(|| options.to_vec());
        let value = self
            .host_value
            .as_ref()
            .map(|text| Value::String(text.clone()))
            .unwrap_or_else(|| value.clone());
        self.inner.update(cx, |control, cx| {
            control.set_value(value, rows, cx);
            control.set_enabled(!disabled, cx);
        });
        let (width, height) = self.inner.read(cx).measure();
        self.width = width;
        self.height = height;
        cx.notify();
    }
}

impl Render for NativeControl {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.pending_style.is_some() || self.pending_look.is_some() {
            self.inner.update(cx, |control, cx| {
                control.apply_theme(self.pending_style.take().map(|s| *s), self.pending_look.take(), cx);
            });
        }
        if let Some(placeholder) = self.placeholder.borrow_mut().take() {
            self.inner.update(cx, |control, cx| {
                control.set_label(&placeholder, cx);
            });
        }
        let (filters, alpha) = reveal_paint(self.build);
        div()
            .when(self.fill || self.stretch, |div| div.w_full())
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
