//! Anchored v2 colour editor. Pointer work stays native; no JS round trip.
use crate::colour_model::Color;
const SETTINGS_STOP: usize = 3;
const NOTATION_STOP: usize = 21;
const VALUE_STOP: usize = 22;
const VALUE_COPY_STOP: usize = 23;
const STOP_COUNT: usize = 24;
thread_local! {static PREFERENCES: std::cell::Cell<(bool, &'static str, u8)> = const { std::cell::Cell::new((false,"Hex",0)) };}
#[cfg(target_os = "linux")]
use pm_shell::text_input::{Edit as FieldEdit, TextInputView as PickerField};
use gpui::{prelude::*, *};
use pm_shell::kit::{Button, Kit, Recipes};
#[cfg(target_os = "macos")]
use pm_shell::text::{TextEvent, TextField as PickerField, TextKind};

pub struct SampleRequest {
    receiver: async_channel::Receiver<Result<[f32; 4], String>>,
    cancel: Box<dyn FnOnce() -> Option<async_channel::Receiver<()>> + Send>,
}

impl SampleRequest {
    pub fn uncancellable(receiver: async_channel::Receiver<Result<[f32; 4], String>>) -> Self {
        Self {
            receiver,
            cancel: Box::new(|| None),
        }
    }

    fn cancellable(
        receiver: async_channel::Receiver<Result<[f32; 4], String>>,
        cancel: impl FnOnce() -> Option<async_channel::Receiver<()>> + Send + 'static,
    ) -> Self {
        Self {
            receiver,
            cancel: Box::new(cancel),
        }
    }
}

pub type SampleSource = std::rc::Rc<dyn Fn(Point<Pixels>, &App) -> Result<SampleRequest, String>>;

/// Portal-backed screen colour sampler. xdg-desktop-portal's PickColor dialog
/// owns the compositor interaction on both Wayland and X11, so no pointer or
/// keystroke injection is involved. The first tuple channel is sRGB red.
#[cfg(target_os = "linux")]
pub fn portal_sample_source() -> Option<SampleSource> {
    Some(std::rc::Rc::new(|_, _| {
        let (send, receive) = async_channel::bounded(1);
        let (cancel_send, cancel) = async_channel::bounded(1);
        let (done_send, done) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let result = pollster::block_on(portal_pick_colour(cancel));
            if let Some(result) = result {
                let _ = send.try_send(result);
            }
            let _ = done_send.try_send(());
        });
        Ok(SampleRequest::cancellable(receive, move || {
            let _ = cancel_send.try_send(());
            Some(done)
        }))
    }))
}

#[cfg(target_os = "linux")]
async fn portal_pick_colour(
    cancel: async_channel::Receiver<()>,
) -> Option<Result<[f32; 4], String>> {
    use ashpd::{
        desktop::{Color, Response},
        zbus::{self, export::futures_core::Stream, zvariant},
    };
    use std::{
        cell::{Cell, RefCell},
        collections::HashMap,
        future::poll_fn,
        pin::Pin,
        rc::Rc,
        task::Poll,
    };

    async fn run(
        close_target: Rc<RefCell<Option<(zbus::Connection, String)>>>,
        requested: Rc<Cell<bool>>,
    ) -> Result<Option<Result<[f32; 4], String>>, String> {
        let connection = zbus::Connection::session()
            .await
            .map_err(|error| error.to_string())?;
        static TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let token = format!(
            "powermove_{}_{}",
            std::process::id(),
            TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let unique = connection
            .unique_name()
            .ok_or("The portal connection has no unique name")?
            .trim_start_matches(':')
            .replace('.', "_");
        let request_path = format!("/org/freedesktop/portal/desktop/request/{unique}/{token}");
        *close_target.borrow_mut() = Some((connection.clone(), request_path.clone()));
        let request = zbus::Proxy::new(
            &connection,
            "org.freedesktop.portal.Desktop",
            request_path.as_str(),
            "org.freedesktop.portal.Request",
        )
        .await
        .map_err(|error| error.to_string())?;
        let mut responses = request
            .receive_signal("Response")
            .await
            .map_err(|error| error.to_string())?;
        let portal = zbus::Proxy::new(
            &connection,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Screenshot",
        )
        .await
        .map_err(|error| error.to_string())?;
        let options = HashMap::from([("handle_token", zvariant::Value::new(token))]);
        portal
            .call_method("PickColor", &("", options))
            .await
            .map_err(|error| error.to_string())?;
        requested.set(true);
        let message = poll_fn(|cx| Pin::new(&mut responses).poll_next(cx)).await;
        match message {
            None => Err("The portal closed without a colour".to_owned()),
            Some(message) => {
                let response = message
                    .body()
                    .deserialize::<Response<Color>>()
                    .map_err(|error| error.to_string())?;
                match response {
                    Response::Ok(color) => Ok(Some(Ok([
                        color.red() as f32,
                        color.green() as f32,
                        color.blue() as f32,
                        1.,
                    ]))),
                    Response::Err(error) => Ok(Some(Err(error.to_string()))),
                }
            }
        }
    }

    let close_target = Rc::new(RefCell::new(None));
    let requested = Rc::new(Cell::new(false));
    let mut operation = Box::pin(run(close_target.clone(), requested.clone()));
    let mut cancelled = Box::pin(cancel.recv());
    let outcome = poll_fn(|cx| {
        if let Poll::Ready(result) = operation.as_mut().poll(cx) {
            return Poll::Ready(Ok(result));
        }
        if cancelled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(()));
        }
        Poll::Pending
    })
    .await;
    match outcome {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => Some(Err(error)),
        Err(()) => {
            if !requested.get() {
                let (send, receive) = async_channel::bounded(1);
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    let _ = send.try_send(());
                });
                let mut startup_timeout = Box::pin(async move {
                    let _ = receive.recv().await;
                });
                poll_fn(|cx| {
                    if requested.get() {
                        return Poll::Ready(());
                    }
                    if operation.as_mut().poll(cx).is_ready()
                        || startup_timeout.as_mut().poll(cx).is_ready()
                    {
                        return Poll::Ready(());
                    }
                    Poll::Pending
                })
                .await;
            }
            drop(operation);
            let target = close_target.borrow().clone();
            if requested.get()
                && let Some((connection, request_path)) = target
            {
                let close = Box::pin(async move {
                    if let Ok(request) = zbus::Proxy::new(
                        &connection,
                        "org.freedesktop.portal.Desktop",
                        request_path.as_str(),
                        "org.freedesktop.portal.Request",
                    )
                    .await
                    {
                        let _: Result<zbus::Message, _> = request.call_method("Close", &()).await;
                    }
                });
                let (send, receive) = async_channel::bounded(1);
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    let _ = send.try_send(());
                });
                let timeout = Box::pin(async move {
                    let _ = receive.recv().await;
                });
                let mut close = close;
                let mut timeout = timeout;
                poll_fn(|cx| {
                    if close.as_mut().poll(cx).is_ready() || timeout.as_mut().poll(cx).is_ready() {
                        Poll::Ready(())
                    } else {
                        Poll::Pending
                    }
                })
                .await;
            }
            None
        }
    }
}

/// macOS's own colour sampler: the pointer becomes the system's magnifying
/// eyedropper over the whole screen (v1's Electron EyeDropper did the same).
/// The receiver gets the picked colour in extended sRGB, or an error when the
/// person cancels (Esc). `None` when the system has no sampler.
#[cfg(target_os = "macos")]
fn screen_sampler() -> Option<async_channel::Receiver<Result<[f32; 4], String>>> {
    use objc2_app_kit::{NSColor, NSColorSampler, NSColorSpace};
    objc2::runtime::AnyClass::get(c"NSColorSampler")?;
    let (tx, rx) = async_channel::bounded(1);
    let handler = block2::RcBlock::new(move |color: *mut NSColor| {
        // SAFETY: AppKit passes a valid colour, or nil on cancel.
        let picked = unsafe { color.as_ref() }
            .and_then(|c| c.colorUsingColorSpace(&NSColorSpace::extendedSRGBColorSpace()))
            .map(|c| {
                [
                    c.redComponent() as f32,
                    c.greenComponent() as f32,
                    c.blueComponent() as f32,
                    c.alphaComponent() as f32,
                ]
            })
            .ok_or_else(|| String::new());
        let _ = tx.try_send(picked);
    });
    let sampler = NSColorSampler::new();
    // SAFETY: the handler is called once, on the main thread; the sampler
    // retains itself until the session ends.
    unsafe { sampler.showSamplerWithSelectionHandler(&handler) };
    Some(rx)
}
#[cfg(not(target_os = "macos"))]
fn screen_sampler() -> Option<async_channel::Receiver<Result<[f32; 4], String>>> {
    None
}

#[derive(Clone, Debug)]
pub enum Edit {
    Begin,
    Value(String),
    Finish(bool),
    CancelDrag,
    Sample,
}
#[derive(Clone, Copy)]
enum Track {
    Plane,
    Alpha,
    Hue,
}
#[derive(Clone, Copy)]
struct Drag {
    track: Track,
    bounds: Bounds<Pixels>,
    color: Color,
    hue: f32,
    was_active: bool,
}

pub struct Picker {
    /// Full precision picker state. Read this on `Edit::Value` when a caller
    /// stores normalized RGBA rather than the document hex representation.
    pub color: Color,
    previous: Color,
    hue: f32,
    pub sampling: bool,
    /// The system sampler owns the pointer: clicks don't sample the viewer.
    screen_sampling: bool,
    sample_source: Option<SampleSource>,
    sample_cancel: Option<Box<dyn FnOnce() -> Option<async_channel::Receiver<()>> + Send>>,
    sample_cleanup: Option<async_channel::Receiver<()>>,
    sample_closing: bool,
    finish_closing: bool,
    generation: u64,
    status: String,
    stops: Vec<FocusHandle>,
    focus_index: usize,
    draft: Option<(usize, String)>,
    window: AnyWindowHandle,
    menu: Option<bool>,
    menu_index: usize,
    menu_anchors: std::rc::Rc<std::cell::RefCell<[Option<Bounds<Pixels>>; 2]>>,
    bounds: std::rc::Rc<std::cell::RefCell<Bounds<Pixels>>>,
    active: bool,
    p3: bool,
    notation: &'static str,
    hue_mode: u8,
    drag: Option<Drag>,
    cancelled_press: bool,
    focus: FocusHandle,
    fields: Vec<Entity<PickerField>>,
    subscriptions: Vec<Subscription>,
    tokens: pm_design::Tokens,
    motion: pm_shell::motion::Motion<u64>,
    #[cfg(test)]
    renders: usize,
}
impl EventEmitter<Edit> for Picker {}
impl Picker {
    pub fn new(
        color: Color,
        tokens: pm_design::Tokens,
        window: &mut Window,
        sample_source: Option<SampleSource>,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        let (p3, notation, hue_mode) = PREFERENCES.get();
        let mut p = Self {
            color,
            previous: color,
            hue: if p3 {
                color.p3().hsv()[0]
            } else {
                color.clipped().hsv()[0]
            },
            sampling: false,
            screen_sampling: false,
            sample_source,
            sample_cancel: None,
            sample_cleanup: None,
            sample_closing: false,
            finish_closing: false,
            generation: 0,
            status: String::new(),
            stops: (0..STOP_COUNT)
                .map(|_| cx.focus_handle().tab_stop(true))
                .collect(),
            focus_index: VALUE_STOP,
            draft: None,
            window: window.window_handle(),
            menu: None,
            menu_index: 0,
            menu_anchors: Default::default(),
            bounds: Default::default(),
            active: false,
            p3,
            notation,
            hue_mode,
            drag: None,
            cancelled_press: false,
            focus,
            fields: vec![],
            subscriptions: vec![],
            tokens,
            motion: Default::default(),
            #[cfg(test)]
            renders: 0,
        };
        #[cfg(target_os = "macos")]
        if pm_shell::text::available(window) {
            for i in 0..10 {
                let value = p.channel_text(i);
                let t = p.tokens.clone();
                let field = cx.new(|cx| {
                    PickerField::new(
                        if i == 9 {
                            TextKind::DenseText
                        } else {
                            TextKind::DenseNumber
                        },
                        &p.channel_label(i),
                        &value,
                        t,
                        window,
                        cx,
                    )
                });
                field.update(cx, |f, _| f.set_host_navigation(true));
                p.subscriptions
                    .push(cx.subscribe(&field, move |p, _, event, cx| match event {
                        TextEvent::Key("focus") => p.focus_index = Self::field_stop(i),
                        TextEvent::Changed(text) => {
                            p.focus_index = Self::field_stop(i);
                            p.draft = Some((i, text.clone()));
                        }
                        TextEvent::Key(key @ ("up" | "down" | "shiftUp" | "shiftDown"))
                            if i < 9 =>
                        {
                            let n = p.fields[i]
                                .read(cx)
                                .editing_text()
                                .parse::<f32>()
                                .unwrap_or(p.row_values(i / 3)[i % 3]);
                            let step = if i == 1 {
                                0.001
                            } else if p.p3 && i >= 3 {
                                0.01
                            } else {
                                1.
                            };
                            let d = if matches!(*key, "up" | "shiftUp") {
                                1.
                            } else {
                                -1.
                            } * if key.starts_with("shift") { 10. } else { 1. };
                            p.input(i, &format!("{}", n + d * step), cx);
                        }
                        TextEvent::Key("tab") => {
                            if p.draft.as_ref().is_some_and(|(index, _)| *index == i) {
                                let text = p.fields[i].read(cx).editing_text();
                                p.input(i, &text, cx);
                            }
                            p.navigate(1, cx);
                        }
                        TextEvent::Key("backtab") => {
                            if p.draft.as_ref().is_some_and(|(index, _)| *index == i) {
                                let text = p.fields[i].read(cx).editing_text();
                                p.input(i, &text, cx);
                            }
                            p.navigate(-1, cx);
                        }
                        TextEvent::Key("escape") | TextEvent::Cancelled => {
                            if p.sampling {
                                p.cancel_sample(cx);
                            } else {
                                p.finish(false, cx);
                            }
                        }
                        TextEvent::Submitted(s) => {
                            if p.draft.as_ref().is_some_and(|(index, _)| *index == i) {
                                p.input(i, s, cx);
                            }
                            if p.status.is_empty() {
                                if i == 9 {
                                    p.finish(true, cx);
                                } else {
                                    p.navigate(1, cx);
                                }
                            }
                        }
                        TextEvent::Committed(s)
                            if p.draft.as_ref().is_some_and(|(index, _)| *index == i) =>
                        {
                            p.input(i, s, cx);
                            if !p.status.is_empty() {
                                p.status.clear();
                                p.draft = None;
                                p.sync_fields(cx);
                            }
                        }
                        _ => {}
                    }));
                p.fields.push(field);
            }
        }
        #[cfg(target_os = "linux")]
        {
            for i in 0..10 {
                let value = p.channel_text(i);
                let t = p.tokens.clone();
                let label = p.channel_label(i);
                let field = cx.new(|cx| {
                    let mut field = PickerField::new(value, t, cx);
                    field.set_label(&label);
                    field.set_key_events(true);
                    field
                });
                p.stops[Self::field_stop(i)] = field.read(cx).focus.clone();
                p.subscriptions
                    .push(cx.subscribe(&field, move |p, _, event, cx| match event {
                        FieldEdit::Input(text) => {
                            p.focus_index = Self::field_stop(i);
                            p.draft = Some((i, text.clone()));
                        }
                        FieldEdit::Key(key)
                            if i < 9
                                && matches!(
                                    key.as_str(),
                                    "up" | "down" | "shiftup" | "shiftdown"
                                ) =>
                        {
                            let key = key.as_str();
                            let n = p.fields[i]
                                .read(cx)
                                .editing_text()
                                .parse::<f32>()
                                .unwrap_or(p.row_values(i / 3)[i % 3]);
                            let step = if i == 1 {
                                0.001
                            } else if p.p3 && i >= 3 {
                                0.01
                            } else {
                                1.
                            };
                            let d = if matches!(key, "up" | "shiftup") {
                                1.
                            } else {
                                -1.
                            } * if key.starts_with("shift") { 10. } else { 1. };
                            p.input(i, &format!("{}", n + d * step), cx);
                        }
                        FieldEdit::Key(key) if key == "tab" || key == "backtab" => {
                            if p.draft.as_ref().is_some_and(|(index, _)| *index == i) {
                                let text = p.fields[i].read(cx).editing_text();
                                p.input(i, &text, cx);
                            }
                            p.navigate(if key == "tab" { 1 } else { -1 }, cx);
                        }
                        FieldEdit::Cancel => {
                            if p.sampling {
                                p.cancel_sample(cx);
                            } else {
                                p.finish(false, cx);
                            }
                        }
                        FieldEdit::Enter => {
                            if p.draft.as_ref().is_some_and(|(index, _)| *index == i) {
                                let text = p.fields[i].read(cx).editing_text();
                                p.input(i, &text, cx);
                            }
                            if p.status.is_empty() {
                                if i == 9 {
                                    p.finish(true, cx);
                                } else {
                                    p.navigate(1, cx);
                                }
                            }
                        }
                        FieldEdit::Commit(s)
                            if p.draft.as_ref().is_some_and(|(index, _)| *index == i) =>
                        {
                            p.input(i, s, cx);
                        }
                        _ => {}
                    }));
                p.fields.push(field);
            }
        }
        for index in 0..p.stops.len() {
            let stop = p.stops[index].clone();
            p.subscriptions
                .push(cx.on_focus(&stop, window, move |p, _, cx| {
                    p.focus_index = index;
                    if let Some(i) = (0..10).find(|i| Self::field_stop(*i) == index) {
                        if let Some(f) = p.fields.get(i) {
                            f.update(cx, |f, cx| f.begin_editing_selecting_all(cx));
                        }
                    }
                }));
        }
        p.focus.focus(window, cx);
        #[cfg(target_os = "linux")]
        p.stops[VALUE_STOP].clone().focus(window, cx);
        if let Some(f) = p.fields.get(9) {
            f.update(cx, |f, cx| f.begin_editing_selecting_all(cx));
        }
        p
    }
    fn focus_value(&mut self, cx: &mut Context<Self>) {
        self.focus_index = VALUE_STOP;
        let handle = self.stops[VALUE_STOP].clone();
        let field = self.fields.get(9).cloned();
        let window = self.window;
        let generation = self.generation;
        let weak = cx.entity().downgrade();
        cx.defer(move |cx| {
            if !weak
                .read_with(cx, |p, _| {
                    p.generation == generation && p.focus_index == VALUE_STOP
                })
                .unwrap_or(false)
            {
                return;
            }
            let _ = window.update(cx, |_, w, cx| {
                handle.focus(w, cx);
                if let Some(field) = field {
                    field.update(cx, |f, cx| f.begin_editing_selecting_all(cx));
                }
            });
        });
    }
    fn begin_sample(&mut self, cx: &mut Context<Self>) {
        if self.sampling || self.sample_closing {
            return;
        }
        self.sampling = true;
        self.generation += 1;
        self.status.clear();
        cx.emit(Edit::Sample);
        cx.notify();
        if !cfg!(test) && let Some(rx) = screen_sampler() {
            self.screen_sampling = true;
            let generation = self.generation;
            cx.spawn(async move |this, cx| {
                let result = rx.recv().await;
                let _ = this.update(cx, |p, cx| {
                    if !p.sampling || p.generation != generation {
                        return;
                    }
                    match result {
                        // Esc: the sampler is gone; nothing changes.
                        Ok(Err(e)) if e.is_empty() => p.cancel_sample(cx),
                        other => p.resolve_sample(generation, other, cx),
                    }
                });
            })
            .detach();
        }
        #[cfg(target_os = "linux")]
        if self.sample_source.is_some() {
            self.screen_sampling = true;
            // The portal already asks the user to pick a pixel. Opening it
            // directly avoids a misleading extra click inside this window.
            self.request_sample(point(px(0.), px(0.)), cx);
        }
    }

    fn cancel_sample(&mut self, cx: &mut Context<Self>) {
        if self.sample_closing {
            return;
        }
        self.screen_sampling = false;
        let cleanup = self.sample_cancel.take().and_then(|cancel| cancel());
        self.generation += 1;
        if let Some(cleanup) = cleanup {
            self.sample_closing = true;
            self.sample_cleanup = Some(cleanup.clone());
            self.status = "Closing the colour sampler".into();
            cx.spawn(async move |this, cx| {
                let _ = cleanup.recv().await;
                let _ = this.update(cx, |p, cx| {
                    p.sampling = false;
                    p.sample_closing = false;
                    p.sample_cleanup = None;
                    p.status.clear();
                    p.focus_value(cx);
                    cx.notify();
                });
            })
            .detach();
        } else {
            self.sampling = false;
            self.status.clear();
            self.focus_value(cx);
        }
        cx.notify();
    }
    fn request_sample(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        let result = self
            .sample_source
            .as_ref()
            .ok_or_else(|| "Composition viewer unavailable".to_owned())
            .and_then(|source| source(at, cx));
        let generation = self.generation;
        match result {
            Ok(request) => {
                self.sample_cancel = Some(request.cancel);
                let rx = request.receiver;
                cx.spawn(async move |this, cx| {
                    let result = rx.recv().await;
                    let _ = this.update(cx, |p, cx| p.resolve_sample(generation, result, cx));
                })
                .detach();
            }
            Err(error) => self.resolve_sample(generation, Ok(Err(error)), cx),
        }
    }
    fn resolve_sample(
        &mut self,
        generation: u64,
        result: Result<Result<[f32; 4], String>, async_channel::RecvError>,
        cx: &mut Context<Self>,
    ) {
        if !self.sampling || self.generation != generation {
            return;
        }
        self.sampling = false;
        self.sample_cancel = None;
        self.screen_sampling = false;
        match result {
            Ok(Ok(mut c)) => {
                // Electron's eyedropper changes RGB, retaining the chosen opacity.
                c[3] = self.color.0[3];
                self.set(Color(c), cx);
            }
            Ok(Err(e)) => self.status = e,
            Err(_) => self.status = "Could not sample that color".into(),
        }
        self.focus_value(cx);
        cx.notify();
    }
    fn copy_value(&mut self, cx: &mut Context<Self>) {
        self.apply_active(cx);
        let text = match self.notation {
            "Hex" => self.color.hex(),
            "Display P3" => format!("color(display-p3 {})", self.color.draft("Display P3")),
            mode => format!("{}({})", mode.to_lowercase(), self.color.draft(mode)),
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }
    fn copy_row(&mut self, row: usize, cx: &mut Context<Self>) {
        self.apply_active(cx);
        let mode = if self.p3 {
            ["OKLCH", "OKLab", "P3"][row]
        } else {
            ["OKLCH", "HSL", "RGB"][row]
        };
        let text = match mode {
            "P3" => format!("color(display-p3 {})", self.color.format("Display P3")),
            "OKLab" => {
                let [l, a, b] = self.color.oklab();
                format!("oklab({:.1}% {a:.3} {b:.3})", l * 100.)
            }
            _ => format!("{}({})", mode.to_lowercase(), self.color.format(mode)),
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }
    fn apply_active(&mut self, cx: &mut Context<Self>) {
        if let Some((i, text)) = self.draft.clone()
            && text != self.channel_text(i)
        {
            self.input(i, &text, cx);
        }
    }
    fn modes(&self) -> &'static [&'static str] {
        if self.menu == Some(true) {
            &[
                "Find closest color",
                "Maintain chroma",
                "Maintain lightness",
            ]
        } else if self.p3 {
            &["OKLCH", "Display P3"]
        } else {
            &["OKLCH", "HSL", "RGB", "Hex"]
        }
    }
    /// The notation menu (opening upward from its button) or the picker
    /// settings menu (below its button): the system's, the current choice
    /// checked.
    fn open_menu(&mut self, settings: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_active(cx);
        self.blur_fields(cx);
        let Some(control) = self.menu_anchors.borrow()[usize::from(settings)] else {
            return;
        };
        self.menu = Some(settings);
        self.menu_index = if settings {
            self.hue_mode as usize
        } else {
            self.modes()
                .iter()
                .position(|mode| *mode == self.notation)
                .unwrap_or(0)
        };
        let options: Vec<serde_json::Value> = self
            .modes()
            .iter()
            .enumerate()
            .map(|(i, &name)| {
                let checked = if settings {
                    self.hue_mode == i as u8
                } else {
                    self.notation == name
                };
                serde_json::json!({"label": name, "checked": checked})
            })
            .collect();
        cx.notify();
        #[cfg(target_os = "macos")]
        {
            let place = if settings {
                crate::v4_native::Place::Below(control)
            } else {
                crate::v4_native::Place::Above(control)
            };
            let this = cx.entity();
            crate::v4_native::menu_at(window, &options, place, cx, move |index, cx| {
                this.update(cx, |p, cx| match index {
                    Some(index) => p.choose_menu(index, cx),
                    None => {
                        p.menu = None;
                        cx.notify();
                    }
                });
            });
        }
        #[cfg(target_os = "linux")]
        let _ = (window, control, options);
    }
    fn choose_menu(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.menu == Some(true) {
            self.hue_mode = index as u8;
        } else {
            self.notation = self.modes()[index];
            self.sync_fields(cx);
        }
        self.menu = None;
        PREFERENCES.set((self.p3, self.notation, self.hue_mode));
        cx.notify();
    }
    fn field_stop(i: usize) -> usize {
        if i == 9 {
            VALUE_STOP
        } else {
            9 + (i / 3) * 4 + i % 3
        }
    }
    fn blur_fields(&self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        for f in &self.fields {
            if f.read(cx).is_editing() {
                f.update(cx, |f, cx| f.blur(cx));
            }
        }
        #[cfg(target_os = "linux")]
        let _ = cx;
    }
    fn navigate(&mut self, d: isize, cx: &mut Context<Self>) {
        let index = (self.focus_index as isize + d).rem_euclid(STOP_COUNT as isize) as usize;
        self.focus_index = index;
        self.blur_fields(cx);
        let handle = self.stops[index].clone();
        let window = self.window;
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, w, cx| handle.focus(w, cx));
        });
    }
    fn channel_label(&self, i: usize) -> String {
        if i == 9 {
            return format!("{} value", self.notation);
        }
        let (mode, labels) = match i / 3 {
            0 => ("OKLCH", ["L", "C", "H"]),
            1 => {
                if self.p3 {
                    ("OKLab", ["L", "A", "B"])
                } else {
                    ("HSL", ["H", "S", "L"])
                }
            }
            _ => {
                if self.p3 {
                    ("P3", ["R", "G", "B"])
                } else {
                    ("RGB", ["R", "G", "B"])
                }
            }
        };
        format!("{mode} {}", labels[i % 3])
    }
    fn channel_text(&self, i: usize) -> String {
        if i == 9 {
            return self.color.draft(self.notation);
        }
        let row = self.row_values(i / 3);
        if i == 1 {
            format!("{:.3}", row[i % 3])
        } else if self.p3 && i >= 3 {
            format!("{:.3}", row[i % 3])
        } else if i >= 6 {
            format!("{:.0}", row[i % 3])
        } else {
            format!("{:.1}", row[i % 3])
        }
    }
    fn row_values(&self, row: usize) -> [f32; 3] {
        match row {
            0 => {
                let [l, c, h] = self.color.oklch();
                [l * 100., c, h]
            }
            1 => {
                if self.p3 {
                    let [l, a, b] = self.color.oklab();
                    [l * 100., a, b]
                } else {
                    let [h, s, l] = self.color.hsl();
                    [h, s * 100., l * 100.]
                }
            }
            _ => {
                let c = if self.p3 {
                    self.color.p3()
                } else {
                    self.color.clipped()
                };
                let k = if self.p3 { 1. } else { 255. };
                [c.0[0] * k, c.0[1] * k, c.0[2] * k]
            }
        }
    }
    fn sync_fields(&self, cx: &mut Context<Self>) {
        PREFERENCES.set((self.p3, self.notation, self.hue_mode));
        for (i, f) in self.fields.iter().enumerate() {
            let text = self.channel_text(i);
            f.update(cx, |f, cx| {
                f.set_label(&self.channel_label(i));
                f.set_value(&text, cx);
            });
        }
    }
    fn input(&mut self, i: usize, value: &str, cx: &mut Context<Self>) {
        let next = if i == 9 {
            Color::parse_draft(value, self.notation, self.color.0[3])
        } else if let Ok(n) = value.parse::<f32>() {
            if !n.is_finite() {
                return;
            }
            let mut row = self.row_values(i / 3);
            row[i % 3] = n;
            let [a, b, c] = row;
            let alpha = self.color.0[3];
            Some(match i / 3 {
                0 => Color::from_oklch((a / 100.).clamp(0., 1.), b.clamp(0., 0.4), c, alpha),
                1 => {
                    if self.p3 {
                        Color::from_oklab((a / 100.).clamp(0., 1.), b, c, alpha)
                    } else {
                        Color::from_hsl(
                            a,
                            (b / 100.).clamp(0., 1.),
                            (c / 100.).clamp(0., 1.),
                            alpha,
                        )
                    }
                }
                _ => {
                    if self.p3 {
                        Color::from_p3(Color([
                            a.clamp(0., 1.),
                            b.clamp(0., 1.),
                            c.clamp(0., 1.),
                            alpha,
                        ]))
                    } else {
                        Color([
                            (a / 255.).clamp(0., 1.),
                            (b / 255.).clamp(0., 1.),
                            (c / 255.).clamp(0., 1.),
                            alpha,
                        ])
                    }
                }
            })
        } else {
            None
        };
        if let Some(c) = next {
            self.draft = None;
            if i == 9 {
                let text = value.trim().to_lowercase();
                let inferred = if text.starts_with("color(display-p3") {
                    Some("Display P3")
                } else if text.starts_with("oklch(") {
                    Some("OKLCH")
                } else if text.starts_with("hsl(") || text.starts_with("hsla(") {
                    Some("HSL")
                } else if text.starts_with("rgb(") || text.starts_with("rgba(") {
                    Some("RGB")
                } else if text.starts_with('#') {
                    Some("Hex")
                } else {
                    None
                };
                if let Some(mode) = inferred {
                    self.notation = if self.p3 && !matches!(mode, "Display P3" | "OKLCH")
                        || !self.p3 && mode == "Display P3"
                    {
                        "OKLCH"
                    } else {
                        mode
                    };
                    PREFERENCES.set((self.p3, self.notation, self.hue_mode));
                }
            }
            self.status.clear();
            if c == self.color {
                self.sync_fields(cx);
                cx.notify();
            } else {
                self.set(c, cx);
            }
        } else {
            self.status = "Enter a valid color".into();
            cx.notify();
        }
    }
    fn hsv(&self) -> [f32; 3] {
        if self.p3 {
            self.color.p3().hsv()
        } else {
            self.color.clipped().hsv()
        }
    }
    fn plane(&self, h: f32, s: f32, v: f32, a: f32) -> Color {
        let c = Color::from_hsv(h, s, v, a);
        if self.p3 { Color::from_p3(c) } else { c }
    }
    fn change_hue(&mut self, h: f32, cx: &mut Context<Self>) {
        let [_, s, v] = self.hsv();
        let a = self.color.0[3];
        let next = if self.hue_mode == 0 || s == 0. {
            self.plane(h, s, v, a)
        } else {
            let [l, c, old] = self.color.oklch();
            let h = (old + h - self.hue).rem_euclid(360.);
            let mut next = Color::from_oklch(l, c, h, a);
            if self.hue_mode == 1 && next.outside() {
                for step in 0..=200 {
                    let distance = step as f32 * 0.005;
                    for l in [l - distance, l + distance] {
                        if !(0. ..=1.).contains(&l) {
                            continue;
                        }
                        let trial = Color::from_oklch(l, c, h, a);
                        if !trial.outside() {
                            next = trial;
                            break;
                        }
                    }
                    if !next.outside() {
                        break;
                    }
                }
            }
            if next.outside() {
                let (mut low, mut high) = (0., c);
                for _ in 0..24 {
                    let mid = (low + high) / 2.;
                    if Color::from_oklch(l, mid, h, a).outside() {
                        high = mid;
                    } else {
                        low = mid;
                    }
                }
                next = Color::from_oklch(l, low, h, a);
            }
            next
        };
        self.hue = h;
        self.set(next, cx);
        self.hue = h;
        cx.notify();
    }
    /// Precise normalized RGBA entry point for shared hosts and headless tests.
    /// Emits the same Begin/Value events as numeric entry; no byte quantization.
    pub fn edit_rgba(&mut self, rgba: [f32; 4], cx: &mut Context<Self>) {
        if rgba.iter().all(|v| v.is_finite()) {
            self.set(Color(rgba.map(|v| v.clamp(0., 1.))), cx);
        }
    }
    /// Numeric field pathway. sRGB fields: OKLCH 0..2, HSL 3..5,
    /// RGB 6..8 (0..255, fractional values accepted), value/opacity text 9.
    pub fn input_numeric(&mut self, index: usize, text: &str, cx: &mut Context<Self>) {
        if index <= 9 {
            self.input(index, text, cx);
        }
    }
    pub fn set(&mut self, c: Color, cx: &mut Context<Self>) {
        let typed = self.draft.take().is_some();
        if c == self.color {
            if typed {
                self.sync_fields(cx);
                cx.notify();
            }
            return;
        }
        if !self.active {
            self.active = true;
            cx.emit(Edit::Begin);
        }
        self.color = c;
        if self.hsv()[1] > 0.00001 {
            self.hue = self.hsv()[0];
        }
        for (i, field) in self.fields.iter().enumerate() {
            let text = self.channel_text(i);
            field.update(cx, |f, cx| {
                #[cfg(target_os = "macos")]
                if f.is_editing() && !f.has_keyboard() {
                    f.blur(cx);
                }
                f.set_value(&text, cx);
            });
        }
        cx.emit(Edit::Value(c.hex()));
        cx.notify();
    }
    #[cfg(test)]
    pub(crate) fn set_draft_for_test(&mut self, index: usize, text: &str) {
        self.draft = Some((index, text.into()));
    }
    #[cfg(test)]
    pub(crate) fn cancel_active_edit_for_test(&mut self, cx: &mut Context<Self>) {
        if self.drag.is_none() {
            self.drag = Some(Drag {
                track: Track::Alpha,
                bounds: Bounds::new(point(px(0.), px(0.)), size(px(1.), px(1.))),
                color: self.color,
                hue: self.hue,
                was_active: false,
            });
        }
        self.cancel_drag(cx);
    }

    /// Invalidate pending sampling before a host removes this view. The
    /// returned receiver completes after the platform sampler has been asked
    /// to close and that close has finished or timed out.
    pub fn cancel_pending(&mut self) -> Option<async_channel::Receiver<()>> {
        let cleanup = if self.sample_closing {
            self.sample_cleanup.clone()
        } else {
            self.screen_sampling = false;
        let cleanup = self.sample_cancel.take().and_then(|cancel| cancel());
            if let Some(receiver) = &cleanup {
                self.sample_cleanup = Some(receiver.clone());
                self.sample_closing = true;
            }
            cleanup
        };
        self.draft = None;
        self.drag = None;
        self.generation += 1;
        if cleanup.is_none() {
            self.sampling = false;
            self.sample_closing = false;
            self.sample_cleanup = None;
        }
        cleanup
    }
    /// Re-stage this picker's native text fields on frames where the enclosing
    /// cached panel view replayed without repainting the picker.
    pub fn keep_native_slots(&self, window: &Window, cx: &App) {
        #[cfg(target_os = "macos")]
        for field in &self.fields {
            field.read(cx).keep(window);
        }
        #[cfg(target_os = "linux")]
        let _ = (window, cx);
    }
    /// Close the transaction. True commits; false cancels all live preview.
    pub fn finish(&mut self, commit: bool, cx: &mut Context<Self>) {
        if self.finish_closing {
            return;
        }
        if commit {
            self.apply_active(cx);
        }
        let cleanup_already_running = self.sample_closing;
        let cleanup = self.cancel_pending();
        if cleanup_already_running {
            self.finish_closing = true;
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(10))
                        .await;
                    if this.update(cx, |p, _| !p.sample_closing).unwrap_or(true) {
                        let _ = this.update(cx, |p, cx| {
                            p.finish_closing = false;
                            cx.emit(Edit::Finish(commit));
                        });
                        break;
                    }
                }
            })
            .detach();
        } else if let Some(cleanup) = cleanup {
            self.finish_closing = true;
            cx.spawn(async move |this, cx| {
                let _ = cleanup.recv().await;
                let _ = this.update(cx, |p, cx| {
                    p.sampling = false;
                    p.sample_closing = false;
                    p.sample_cleanup = None;
                    p.finish_closing = false;
                    cx.emit(Edit::Finish(commit));
                });
            })
            .detach();
        } else {
            cx.emit(Edit::Finish(commit));
        }
    }
    /// Close because the host target changed: edits already emitted as previews
    /// settle normally, but an unsubmitted typed draft must not reach the old target.
    pub fn finish_invalidated(&mut self, commit: bool, cx: &mut Context<Self>) {
        self.draft = None;
        self.finish(commit, cx);
    }
    fn cancel_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        let changed = self.color != drag.color;
        self.color = drag.color;
        self.hue = drag.hue;
        if !drag.was_active && self.active {
            self.active = false;
            cx.emit(Edit::CancelDrag);
        } else if changed {
            cx.emit(Edit::Value(self.color.hex()));
        }
        self.sync_fields(cx);
        cx.notify();
    }

    fn pick(&mut self, at: Point<Pixels>, kind: Track, b: Bounds<Pixels>, cx: &mut Context<Self>) {
        let x = (f32::from(at.x - b.origin.x) / f32::from(b.size.width)).clamp(0., 1.);
        let y = (f32::from(at.y - b.origin.y) / f32::from(b.size.height)).clamp(0., 1.);
        let a = self.color.0[3];
        let next = match kind {
            Track::Plane => self.plane(self.hue, x, 1. - y, a),
            Track::Hue => {
                self.change_hue(y * 360., cx);
                return;
            }
            Track::Alpha => Color([self.color.0[0], self.color.0[1], self.color.0[2], 1. - y]),
        };
        self.set(next, cx);
    }
    fn nudge(&mut self, kind: Track, key: &str, shift: bool, cx: &mut Context<Self>) {
        let d = if matches!(key, "up" | "right") {
            1.
        } else {
            -1.
        } * if shift { 10. } else { 1. };
        let [_, mut s, mut v] = self.hsv();
        let mut a = self.color.0[3];
        match kind {
            Track::Hue => {
                self.change_hue((self.hue + d).rem_euclid(360.), cx);
                return;
            }
            Track::Alpha => a = (a + d / 100.).clamp(0., 1.),
            Track::Plane => {
                if matches!(key, "left" | "right") {
                    s = (s + d / 100.).clamp(0., 1.)
                } else {
                    v = (v + d / 100.).clamp(0., 1.)
                }
            }
        }
        self.set(self.plane(self.hue, s, v, a), cx);
    }
    #[cfg(target_os = "linux")]
    fn menu_element(&self, settings: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = &self.tokens;
        let inset = t.space.xs;
        let radius = t.radius.lg;
        let mut menu = div()
            .id(if settings {
                "color-settings-menu"
            } else {
                "color-notation-menu"
            })
            .role(Role::Menu)
            .absolute()
            .p(px(inset))
            .rounded(px(radius))
            .bg(rgb(t.colors.floating))
            .shadow(pm_shell::kit::shadows(t, pm_design::Elevation::Menu))
            .min_w(px(180.))
            .flex()
            .flex_col();
        menu = if settings {
            menu.top(px(t.metrics.control + t.space.md))
                .right(px(t.space.md))
        } else {
            menu.bottom(px(t.space.md)).left(px(t.space.md))
        };
        let selected = self.menu_index;
        menu.children(self.modes().iter().enumerate().map(|(index, name)| {
            let checked = if settings {
                self.hue_mode == index as u8
            } else {
                self.notation == *name
            };
            div()
                .id(index)
                .role(Role::MenuItem)
                .px(px(t.space.sm))
                .h(px(t.metrics.menu_row))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(t.space.sm))
                .rounded(px(t.radius.nested(radius, inset)))
                .when(index == selected, |row| row.bg(rgb(t.colors.selected_fill)))
                .cursor_pointer()
                .hover_style(|style| style.bg(rgb(t.colors.hover)))
                .child(*name)
                .when(checked, |row| row.child("✓"))
                .on_click(cx.listener(move |picker, _, _, cx| {
                    cx.stop_propagation();
                    picker.choose_menu(index, cx);
                }))
        }))
        .into_any_element()
    }

    fn track(&self, kind: Track, cx: &mut Context<Self>) -> AnyElement {
        let (width, label) = match kind {
            Track::Plane => (
                self.tokens.metrics.color_picker_plane_width,
                "Saturation and brightness",
            ),
            Track::Alpha => (self.tokens.metrics.color_picker_track, "Opacity"),
            Track::Hue => (self.tokens.metrics.color_picker_track, "Hue"),
        };
        let color = if self.p3 {
            self.color.p3()
        } else {
            self.color.clipped()
        };
        let hue = self.hue;
        let p3 = self.p3;
        let t = self.tokens.clone();
        let focus_color = t.colors.focus;
        let focus_width = t.metrics.border;
        let weak = cx.entity().downgrade();
        div()
            .id(label)
            .relative()
            .w(px(width))
            .h(px(self.tokens.metrics.color_picker_plane_height))
            .track_focus(
                &self.stops[match kind {
                    Track::Plane => 5,
                    Track::Alpha => 6,
                    Track::Hue => 7,
                }],
            )
            .focus_visible_style(move |s| s.border(px(focus_width)).border_color(rgb(focus_color)))
            .tab_index(0)
            .role(Role::Slider)
            .aria_label(label)
            .aria_value(match kind {
                Track::Plane => format!(
                    "{:.0}% saturation, {:.0}% brightness",
                    self.hsv()[1] * 100.,
                    self.hsv()[2] * 100.
                ),
                Track::Alpha => format!("{:.0}%", self.color.0[3] * 100.),
                Track::Hue => format!("{:.0} degrees", self.hue),
            })
            .on_key_down(cx.listener(move |p, e: &KeyDownEvent, _, cx| {
                let key = e.keystroke.key.as_str();
                if matches!(key, "up" | "down" | "left" | "right") {
                    cx.stop_propagation();
                    p.nudge(kind, key, e.keystroke.modifiers.shift, cx);
                }
            }))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let weak = weak.clone();
                        window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                            if phase == DispatchPhase::Bubble
                                && e.button == MouseButton::Left
                                && bounds.contains(&e.position)
                            {
                                let _ = weak.update(cx, |p, cx| {
                                    let i = match kind {
                                        Track::Plane => 5,
                                        Track::Alpha => 6,
                                        Track::Hue => 7,
                                    };
                                    p.apply_active(cx);
                                    p.blur_fields(cx);
                                    p.stops[i].focus(window, cx);
                                    p.focus_index = i;
                                    p.drag = Some(Drag {
                                        track: kind,
                                        bounds,
                                        color: p.color,
                                        hue: p.hue,
                                        was_active: p.active,
                                    });
                                    p.pick(e.position, kind, bounds, cx);
                                });
                            }
                        });
                        let opaque = |c: Color| {
                            let c = if p3 { Color::from_p3(c) } else { c };
                            Rgba::new(c.0[0], c.0[1], c.0[2], 1.)
                        };
                        let gradient = |angle, from: Rgba, to: Rgba| {
                            let bg = linear_gradient(
                                angle,
                                linear_color_stop(from, 0.),
                                linear_color_stop(to, 1.),
                            );
                            bg.color_space(ColorSpace::Srgb)
                        };
                        match kind {
                            Track::Plane => {
                                window.paint_quad(fill(
                                    bounds,
                                    gradient(
                                        90.,
                                        rgb(0xffffff),
                                        opaque(Color::from_hsv(hue, 1., 1., 1.)),
                                    ),
                                ));
                                window.paint_quad(fill(bounds, gradient(180., rgba(0), rgb(0))));
                            }
                            Track::Hue => {
                                for i in 0..6 {
                                    let b = Bounds::new(
                                        bounds.origin
                                            + point(px(0.), bounds.size.height * i as f32 / 6.),
                                        size(bounds.size.width, bounds.size.height / 6. + px(0.5)),
                                    );
                                    window.paint_quad(fill(
                                        b,
                                        gradient(
                                            180.,
                                            opaque(Color::from_hsv(i as f32 * 60., 1., 1., 1.)),
                                            opaque(Color::from_hsv(
                                                (i + 1) as f32 * 60.,
                                                1.,
                                                1.,
                                                1.,
                                            )),
                                        ),
                                    ));
                                }
                            }
                            Track::Alpha => {
                                let cell = t.space.xs.max(1.);
                                for y in 0..(f32::from(bounds.size.height) / cell).ceil() as u32 {
                                    for x in 0..(f32::from(bounds.size.width) / cell).ceil() as u32
                                    {
                                        let b = Bounds::new(
                                            bounds.origin
                                                + point(px(x as f32 * cell), px(y as f32 * cell)),
                                            size(
                                                px(cell.min(
                                                    f32::from(bounds.size.width) - x as f32 * cell,
                                                )),
                                                px(cell.min(
                                                    f32::from(bounds.size.height) - y as f32 * cell,
                                                )),
                                            ),
                                        );
                                        window.paint_quad(fill(
                                            b,
                                            rgb(if (x + y) % 2 == 0 {
                                                t.colors.field
                                            } else {
                                                t.colors.muted
                                            }),
                                        ));
                                    }
                                }
                                let c = opaque(color);
                                let mut transparent = c;
                                transparent.alpha = 0.;
                                window.paint_quad(fill(bounds, gradient(180., c, transparent)));
                            }
                        }
                        let [_, s, v] = color.hsv();
                        let knob = t.metrics.color_picker_track + 2. * t.metrics.border;
                        let mark = t.space.xs + t.metrics.border;
                        let (x, y, w, h) = match kind {
                            Track::Plane => (s, 1. - v, knob, knob),
                            Track::Hue => (0., hue / 360., t.metrics.color_picker_track, mark),
                            Track::Alpha => {
                                (0., 1. - color.0[3], t.metrics.color_picker_track, mark)
                            }
                        };
                        let b = Bounds::new(
                            bounds.origin
                                + point(
                                    bounds.size.width * x
                                        - px(if matches!(kind, Track::Plane) {
                                            w / 2.
                                        } else {
                                            0.
                                        }),
                                    bounds.size.height * y - px(h / 2.),
                                ),
                            size(px(w), px(h)),
                        );
                        window.paint_quad(
                            outline(b, rgb(t.graph_handle_selected()), BorderStyle::Solid)
                                .border_widths(px(t.metrics.border))
                                .corner_radii(Corners::all(px(if matches!(kind, Track::Plane) {
                                    w / 2.
                                } else {
                                    t.radius.xs
                                }))),
                        );
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }
}

#[cfg(target_os = "macos")]
fn native_backdrop() -> impl IntoElement {
    pm_shell::native_control::native_occlusion_backdrop()
}

#[cfg(target_os = "linux")]
fn native_backdrop() -> impl IntoElement {
    gpui::Empty
}

impl Drop for Picker {
    fn drop(&mut self) {
        if let Some(cancel) = self.sample_cancel.take() {
            cancel();
        }
    }
}

impl Render for Picker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        self.motion.frame(window);
        let t = self.tokens.clone();
        let focus_color = t.colors.focus;
        let focus_width = t.metrics.border;
        let kit = Kit::new(&t, &self.motion, |p| &mut p.motion, window, cx);
        let menu_anchor = |settings: bool| {
            let anchors = self.menu_anchors.clone();
            canvas(
                move |bounds, _, _| anchors.borrow_mut()[usize::from(settings)] = Some(bounds),
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
            .size_full()
        };
        let weak = cx.entity().downgrade();
        let picker_bounds = self.bounds.clone();
        let tracking = canvas(
            move |bounds, _, _| {
                *picker_bounds.borrow_mut() = bounds;
            },
            move |_, _, window, _| {
                let sample = weak.clone();
                window.on_mouse_event(move |e: &MouseDownEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let _ = sample.update(cx, |p, cx| match e.button {
                        MouseButton::Right if p.drag.is_some() || p.cancelled_press => {
                            p.cancel_drag(cx);
                            p.cancelled_press = true;
                            cx.stop_propagation();
                        }
                        MouseButton::Left => {
                            p.cancelled_press = false;
                            if !p.sampling && !p.bounds.borrow().contains(&e.position) {
                                p.finish(true, cx);
                                return;
                            }
                            #[cfg(target_os = "macos")]
                            if p.sampling && !p.screen_sampling {
                                cx.stop_propagation();
                                p.request_sample(e.position, cx);
                            }
                        }
                        _ => {}
                    });
                });
                let moved = weak.clone();
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = moved.update(cx, |p, cx| {
                            if p.cancelled_press && e.pressed_button.is_some() {
                                cx.stop_propagation();
                                return;
                            }
                            if e.pressed_button != Some(MouseButton::Left) {
                                p.drag = None;
                                return;
                            }
                            if let Some(drag) = p.drag {
                                p.pick(e.position, drag.track, drag.bounds, cx);
                            }
                        });
                    }
                });
                let up = weak.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let _ = up.update(cx, |p, cx| match event.button {
                        MouseButton::Right if p.cancelled_press => cx.stop_propagation(),
                        MouseButton::Left => {
                            if std::mem::take(&mut p.cancelled_press) {
                                cx.stop_propagation();
                            }
                            p.drag = None;
                        }
                        _ => {}
                    });
                });
            },
        )
        .absolute()
        .inset_0()
        .size_full();
        let mut details = div().flex().flex_col().gap(px(t.space.sm)).flex_1();
        let swatch = |c: Color| {
            let ink = Rgba::new(c.0[0], c.0[1], c.0[2], c.0[3]);
            let t = t.clone();
            div()
                .relative()
                .w_full()
                .h(px(t.metrics.control))
                .rounded(px(t.metrics.control_radius))
                .overflow_hidden()
                .child(
                    canvas(
                        |_, _, _| {},
                        move |b, _, w, _| {
                            let cell = t.space.xs.max(1.);
                            for y in 0..(f32::from(b.size.height) / cell).ceil() as u32 {
                                for x in 0..(f32::from(b.size.width) / cell).ceil() as u32 {
                                    let b2 = Bounds::new(
                                        b.origin + point(px(x as f32 * cell), px(y as f32 * cell)),
                                        size(
                                            px(cell.min(f32::from(b.size.width) - x as f32 * cell)),
                                            px(cell
                                                .min(f32::from(b.size.height) - y as f32 * cell)),
                                        ),
                                    );
                                    w.paint_quad(fill(
                                        b2,
                                        rgb(if (x + y) % 2 == 0 {
                                            t.colors.field
                                        } else {
                                            t.colors.muted
                                        }),
                                    ));
                                }
                            }
                            w.paint_quad(fill(b, ink));
                        },
                    )
                    .size_full(),
                )
        };
        details = details.child(
            div()
                .flex()
                .gap(px(t.space.xs))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(t.space.xs))
                        .track_focus(&self.stops[8])
                        .focus_visible_style(move |s| {
                            s.border(px(focus_width)).border_color(rgb(focus_color))
                        })
                        .id("previous")
                        .role(Role::Button)
                        .aria_label("Restore previous color")
                        .child(swatch(self.previous))
                        .child(div().text_center().child("Previous"))
                        .on_click(cx.listener(|p, _, _, cx| {
                            p.blur_fields(cx);
                            p.set(p.previous, cx);
                        })),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(t.space.xs))
                        .child(swatch(self.color))
                        .child(div().text_center().child("New")),
                ),
        );
        for row in 0..3 {
            let mut channels = div().flex().gap(px(t.space.xs));
            for i in row * 3..row * 3 + 3 {
                channels = channels.child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .track_focus(&self.stops[Self::field_stop(i)])
                        .focus_visible_style(move |s| {
                            s.border(px(focus_width)).border_color(rgb(focus_color))
                        })
                        .child(if let Some(f) = self.fields.get(i) {
                            f.clone().into_any_element()
                        } else {
                            div()
                                .h(px(t.metrics.field))
                                .px(px(t.space.sm))
                                .rounded(px(t.metrics.control_radius))
                                .bg(rgb(t.colors.field))
                                .child(self.channel_text(i))
                                .into_any_element()
                        }),
                );
            }
            let copy_mode = if self.p3 {
                ["OKLCH", "OKLab", "P3"][row]
            } else {
                ["OKLCH", "HSL", "RGB"][row]
            };
            channels = channels.child(
                kit.icon_button(
                    format!("color-copy-{row}"),
                    "doc.on.doc",
                    format!("Copy {copy_mode}"),
                    false,
                )
                .track_focus(&self.stops[12 + row * 4])
                .focus_visible_style(move |s| {
                    s.border(px(focus_width)).border_color(rgb(focus_color))
                })
                .on_click(cx.listener(move |p, _, _, cx| {
                    p.apply_active(cx);
                    p.copy_row(row, cx);
                })),
            );
            details = details.child(
                div()
                    .child(if self.p3 {
                        ["OKLCH", "OKLab", "P3"][row]
                    } else {
                        ["OKLCH", "HSL", "RGB"][row]
                    })
                    .child(channels),
            );
        }
        details = details.child(
            div()
                .flex()
                .flex_col()
                .child(
                    kit.button("color-notation", self.notation, Button::Quiet, None, None)
                        .justify_start()
                        .px(px(0.))
                        .text_size(px(t.typography.body))
                        .text_color(rgb(t.colors.text))
                        .track_focus(&self.stops[NOTATION_STOP])
                        .focus_visible_style(move |s| {
                            s.border(px(focus_width)).border_color(rgb(focus_color))
                        })
                        .relative()
                        .child(menu_anchor(false))
                        .on_click(cx.listener(|p, _, window, cx| p.open_menu(false, window, cx))),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(t.space.xs))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .track_focus(&self.stops[VALUE_STOP])
                                .focus_visible_style(move |s| {
                                    s.border(px(focus_width)).border_color(rgb(focus_color))
                                })
                                .child(if let Some(f) = self.fields.get(9) {
                                    f.clone().into_any_element()
                                } else {
                                    div()
                                        .h(px(t.metrics.field))
                                        .px(px(t.space.sm))
                                        .rounded(px(t.metrics.control_radius))
                                        .bg(rgb(t.colors.field))
                                        .child(self.color.draft(self.notation))
                                        .into_any_element()
                                }),
                        )
                        .child(
                            kit.icon_button(
                                "color-copy-value",
                                "doc.on.doc",
                                format!("Copy {}", self.notation),
                                false,
                            )
                            .track_focus(&self.stops[VALUE_COPY_STOP])
                            .focus_visible_style(move |s| {
                                s.border(px(focus_width)).border_color(rgb(focus_color))
                            })
                            .on_click(cx.listener(|p, _, _, cx| p.copy_value(cx))),
                        ),
                ),
        );
        if self.color.outside() {
            details = details.child("Clipped to sRGB when saved");
        }
        #[cfg(target_os = "linux")]
        let menu = self.menu.map(|settings| self.menu_element(settings, cx));
        #[cfg(target_os = "macos")]
        let menu: Option<AnyElement> = None;
        div()
            .id("colour-picker")
            .role(Role::Dialog)
            .aria_label("Color")
            .relative()
            .occlude()
            .track_focus(&self.focus)
            .key_context("ColorPicker")
            .w(px(t.metrics.color_picker_width))
            .p(px(t.space.md))
            .bg(rgb(t.colors.floating))
            .font_family(pm_design::TEXT_FONT)
            .text_color(rgb(t.colors.text))
            .text_size(px(t.typography.body))
            .corner(&t, t.metrics.popover_radius)
            .elevated(&t, pm_design::Elevation::Menu)
            .on_key_down(cx.listener(|p, e: &KeyDownEvent, window, cx| {
                let key = e.keystroke.key.as_str();
                #[cfg(target_os = "linux")]
                if p.menu.is_some() {
                    cx.stop_propagation();
                    let count = p.modes().len();
                    match key {
                        "escape" => {
                            p.menu = None;
                            cx.notify();
                        }
                        "up" | "left" => {
                            p.menu_index = (p.menu_index + count - 1) % count;
                            cx.notify();
                        }
                        "down" | "right" => {
                            p.menu_index = (p.menu_index + 1) % count;
                            cx.notify();
                        }
                        "enter" | "space" => {
                            let index = p.menu_index;
                            p.choose_menu(index, cx);
                        }
                        _ => {}
                    }
                    return;
                }
                if matches!(key, "enter" | "space")
                    && (p.stops[NOTATION_STOP].is_focused(window)
                        || p.stops[SETTINGS_STOP].is_focused(window))
                {
                    #[cfg(target_os = "linux")]
                    {
                        cx.stop_propagation();
                        p.open_menu(p.stops[SETTINGS_STOP].is_focused(window), window, cx);
                    }
                    return;
                }
                let handled = match key {
                    "tab" => {
                        p.navigate(if e.keystroke.modifiers.shift { -1 } else { 1 }, cx);
                        true
                    }
                    "escape" => {
                        if p.menu.is_some() {
                            p.menu = None;
                            cx.notify();
                        } else if p.sampling {
                            p.cancel_sample(cx);
                        } else {
                            p.finish(false, cx);
                        }
                        true
                    }
                    "enter" if p.focus_index == VALUE_COPY_STOP => {
                        p.copy_value(cx);
                        true
                    }
                    "enter" if matches!(p.focus_index, 12 | 16 | 20) => {
                        p.copy_row((p.focus_index - 12) / 4, cx);
                        true
                    }
                    "enter" if p.focus_index == 8 => {
                        p.set(p.previous, cx);
                        true
                    }
                    "enter" if p.focus_index == 0 || p.focus_index == 1 => {
                        p.p3 = p.focus_index == 1;
                        p.notation = "OKLCH";
                        p.hue = p.hsv()[0];
                        p.sync_fields(cx);
                        cx.notify();
                        true
                    }
                    "enter" if p.focus_index == 2 => {
                        p.begin_sample(cx);
                        true
                    }
                    "enter" => {
                        p.apply_active(cx);
                        if p.status.is_empty() {
                            p.finish(true, cx);
                        }
                        true
                    }
                    _ => false,
                };
                if handled {
                    cx.stop_propagation();
                }
            }))
            .child(native_backdrop())
            .child(
                div()
                    .flex()
                    .justify_between()
                    .mb(px(t.space.sm))
                    .child(
                        div()
                            .flex()
                            .child(
                                kit.button("color-srgb", "sRGB", Button::Quiet, None, None)
                                    .track_focus(&self.stops[0])
                                    .focus_visible_style(move |s| {
                                        s.border(px(focus_width)).border_color(rgb(focus_color))
                                    })
                                    .when(!self.p3, |d| d.bg(rgb(t.colors.selected_fill)))
                                    .on_click(cx.listener(|p, _, _, cx| {
                                        p.apply_active(cx);
                                        p.blur_fields(cx);
                                        p.p3 = false;
                                        p.notation = "OKLCH";
                                        p.hue = p.hsv()[0];
                                        p.sync_fields(cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                kit.button("color-p3", "Display P3", Button::Quiet, None, None)
                                    .track_focus(&self.stops[1])
                                    .focus_visible_style(move |s| {
                                        s.border(px(focus_width)).border_color(rgb(focus_color))
                                    })
                                    .when(self.p3, |d| d.bg(rgb(t.colors.selected_fill)))
                                    .on_click(cx.listener(|p, _, _, cx| {
                                        p.apply_active(cx);
                                        p.blur_fields(cx);
                                        p.p3 = true;
                                        p.notation = "OKLCH";
                                        p.hue = p.hsv()[0];
                                        p.sync_fields(cx);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        kit.icon_button(
                            "sample-comp",
                            "eyedropper",
                            "Sample composition color",
                            self.sampling,
                        )
                        .track_focus(&self.stops[2])
                        .focus_visible_style(move |s| {
                            s.border(px(focus_width)).border_color(rgb(focus_color))
                        })
                        .on_click(cx.listener(|p, _, _, cx| {
                            p.apply_active(cx);
                            p.blur_fields(cx);
                            p.begin_sample(cx);
                        })),
                    )
                    .child(
                        kit.icon_button(
                            "color-hue-settings",
                            "line.3.horizontal",
                            "Picker settings",
                            self.menu == Some(true),
                        )
                        .track_focus(&self.stops[SETTINGS_STOP])
                        .focus_visible_style(move |s| {
                            s.border(px(focus_width)).border_color(rgb(focus_color))
                        })
                        .relative()
                        .child(menu_anchor(true))
                        .on_click(cx.listener(|p, _, window, cx| p.open_menu(true, window, cx))),
                    )
                    .child(
                        kit.icon_button("close-color", "xmark", "Close", false)
                            .track_focus(&self.stops[4])
                            .focus_visible_style(move |s| {
                                s.border(px(focus_width)).border_color(rgb(focus_color))
                            })
                            .on_click(cx.listener(|p, _, _, cx| p.finish(true, cx))),
                    ),
            )
            .when(self.sampling, |d| {
                d.child(if self.screen_sampling {
                    "Click any pixel on screen · Esc to cancel"
                } else {
                    "Click a composition pixel · Esc to cancel"
                })
            })
            .child(
                div()
                    .flex()
                    .gap(px(t.space.md))
                    .child(self.track(Track::Plane, cx))
                    .child(self.track(Track::Alpha, cx))
                    .child(self.track(Track::Hue, cx))
                    .child(details),
            )
            .when(!self.status.is_empty(), |d| d.child(self.status.clone()))
            .when_some(menu, |d, menu| d.child(menu))
            .child(tracking)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn colour_drag_alpha_and_keyboard_are_one_gesture() {
        let cx = &mut TestAppContext::single();
        let (picker, vcx) = cx.add_window_view(|w, cx| {
            Picker::new(
                Color::parse("#FF0000").unwrap(),
                pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default()),
                w,
                None,
                cx,
            )
        });
        vcx.simulate_resize(size(px(600.), px(400.)));
        let events = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
        let saved = events.clone();
        let _sub = vcx.update(|_, cx| {
            cx.subscribe(&picker, move |_, e, _| saved.borrow_mut().push(e.clone()))
        });
        vcx.update(|_, cx| {
            picker.update(cx, |p, cx| {
                let b = Bounds::new(point(px(0.), px(0.)), size(px(100.), px(100.)));
                p.pick(point(px(50.), px(25.)), Track::Plane, b, cx);
                assert_eq!(p.color.hex(), "#BF6060");
                p.pick(point(px(75.), px(50.)), Track::Plane, b, cx);
                assert_eq!(p.color.hex(), "#802020");
                p.nudge(Track::Alpha, "down", true, cx);
                assert!((p.color.0[3] - 0.9).abs() < 0.0001);
                p.edit_rgba([0.5, 0.25, 0.75, 0.5], cx);
                assert_eq!(p.color.0, [0.5, 0.25, 0.75, 0.5]);
                p.input_numeric(6, "127.5", cx);
                assert_eq!(p.color.0[0], 0.5);
                p.finish(true, cx);
            })
        });
        vcx.run_until_parked();
        let renders = picker.read_with(vcx, |p, _| p.renders);
        assert!(renders > 0, "picker rendered before checking idle frames");
        vcx.run_until_parked();
        assert_eq!(
            picker.read_with(vcx, |p, _| p.renders),
            renders,
            "idle picker schedules no redraw"
        );
        assert_eq!(
            events
                .borrow()
                .iter()
                .filter(|e| matches!(e, Edit::Begin))
                .count(),
            1
        );
        assert_eq!(
            events
                .borrow()
                .iter()
                .filter(|e| matches!(e, Edit::Finish(true)))
                .count(),
            1
        );
    }
    #[::core::prelude::v1::test]
    fn colour_focus_and_pending_sample_are_scoped_to_picker() {
        let cx = &mut TestAppContext::single();
        let (picker, vcx) = cx.add_window_view(|w, cx| {
            Picker::new(
                Color::parse("#FF6B1A").unwrap(),
                pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default()),
                w,
                None,
                cx,
            )
        });
        vcx.run_until_parked();
        vcx.update(|w, _| w.activate());
        for result in [
            Ok([0.04, 0.52, 1., 1.]),
            Err("Native sampling failed".into()),
        ] {
            vcx.update(|_, cx| {
                picker.update(cx, |p, cx| {
                    p.edit_rgba([1., 0.4, 0.1, 0.5], cx);
                    p.sampling = true;
                    p.generation += 1;
                    let generation = p.generation;
                    p.resolve_sample(generation, Ok(result), cx);
                    assert!(!p.sampling);
                    assert_eq!(p.color.0[3], 0.5, "sampling retains picker opacity");
                })
            });
            vcx.run_until_parked();
            vcx.update(|w, cx| {
                picker.read_with(cx, |p, cx| {
                    assert_eq!(p.focus_index, VALUE_STOP);
                    assert!(p.stops[VALUE_STOP].is_focused(w));
                    assert!(p.focus.contains_focused(w, cx));
                })
            });
        }
        for source in [
            None,
            Some(std::rc::Rc::new(|_, _: &App| Err("No viewer pixel".into())) as SampleSource),
        ] {
            picker.update(vcx, |p, cx| {
                p.sample_source = source;
                p.sampling = true;
                p.request_sample(point(px(0.), px(0.)), cx);
                assert!(!p.sampling);
                assert!(!p.status.is_empty());
            });
            vcx.run_until_parked();
            assert_eq!(picker.read_with(vcx, |p, _| p.focus_index), VALUE_STOP);
        }
        picker.update(vcx, |p, cx| {
            p.sampling = true;
            p.cancel_sample(cx);
            assert!(!p.sampling);
            assert!(p.status.is_empty());
        });
        vcx.run_until_parked();
        assert_eq!(picker.read_with(vcx, |p, _| p.focus_index), VALUE_STOP);
        vcx.update(|_, cx| {
            picker.update(cx, |p, cx| {
                p.sampling = true;
                p.generation += 1;
                let old = p.generation;
                p.finish(false, cx);
                p.cancel_pending();
                let kept = p.color;
                p.resolve_sample(old, Ok(Ok([0., 1., 0., 1.])), cx);
                assert_eq!(p.color, kept);
                p.sampling = true;
                p.generation += 1;
                p.resolve_sample(old, Ok(Ok([0., 1., 0., 1.])), cx);
                assert_eq!(p.color, kept);
                assert!(p.sampling);
                p.focus_index = VALUE_COPY_STOP;
                p.navigate(1, cx);
                assert_eq!(p.focus_index, 0);
                p.navigate(-1, cx);
                assert_eq!(p.focus_index, VALUE_COPY_STOP);
            })
        });
    }
    #[::core::prelude::v1::test]
    fn sample_cancel_holds_the_slot_until_cleanup_completes() {
        let cx = &mut TestAppContext::single();
        let (picker, vcx) = cx.add_window_view(|w, cx| {
            Picker::new(
                Color::parse("#FF6B1A").unwrap(),
                pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default()),
                w,
                None,
                cx,
            )
        });
        let (done, cleanup) = async_channel::bounded(1);
        picker.update(vcx, |p, cx| {
            p.sampling = true;
            p.sample_cancel = Some(Box::new(move || Some(cleanup)));
            p.cancel_sample(cx);
            assert!(p.sampling, "cleanup keeps the sampling slot occupied");
            assert_eq!(p.status, "Closing the colour sampler");
        });
        vcx.run_until_parked();
        assert!(picker.read_with(vcx, |p, _| p.sampling));
        done.try_send(()).unwrap();
        vcx.run_until_parked();
        assert!(!picker.read_with(vcx, |p, _| p.sampling));
        assert!(picker.read_with(vcx, |p, _| p.status.is_empty()));
    }

    #[::core::prelude::v1::test]
    fn finish_waits_for_sample_cleanup_before_closing() {
        let cx = &mut TestAppContext::single();
        let (picker, vcx) = cx.add_window_view(|w, cx| {
            Picker::new(
                Color::parse("#FF6B1A").unwrap(),
                pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default()),
                w,
                None,
                cx,
            )
        });
        let finishes = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = finishes.clone();
        let _subscription = vcx.update(|_, cx| {
            cx.subscribe(&picker, move |_, event, _| {
                if matches!(event, Edit::Finish(true)) {
                    counted.set(counted.get() + 1);
                }
            })
        });
        let (done, cleanup) = async_channel::bounded(1);
        picker.update(vcx, |p, cx| {
            p.sampling = true;
            p.sample_cancel = Some(Box::new(move || Some(cleanup)));
            p.finish(true, cx);
            p.finish(true, cx);
            assert!(p.sampling, "finish holds the sampler slot through cleanup");
        });
        vcx.run_until_parked();
        assert_eq!(finishes.get(), 0, "Finish must wait for portal cleanup");
        done.try_send(()).unwrap();
        vcx.run_until_parked();
        assert_eq!(finishes.get(), 1, "duplicate dismissal must not emit twice");
        assert!(!picker.read_with(vcx, |p, _| p.sampling));
    }

    #[::core::prelude::v1::test]
    fn finish_after_sample_cancel_waits_for_the_same_cleanup() {
        let cx = &mut TestAppContext::single();
        let (picker, vcx) = cx.add_window_view(|w, cx| {
            Picker::new(
                Color::parse("#FF6B1A").unwrap(),
                pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default()),
                w,
                None,
                cx,
            )
        });
        let finishes = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = finishes.clone();
        let _subscription = vcx.update(|_, cx| {
            cx.subscribe(&picker, move |_, event, _| {
                if matches!(event, Edit::Finish(true)) {
                    counted.set(counted.get() + 1);
                }
            })
        });
        let (done, cleanup) = async_channel::bounded(1);
        picker.update(vcx, |p, cx| {
            p.sampling = true;
            p.sample_cancel = Some(Box::new(move || Some(cleanup)));
            p.cancel_sample(cx);
            p.cancel_sample(cx);
            p.finish(true, cx);
            assert!(
                p.sample_closing,
                "a repeated Escape leaves cleanup in progress"
            );
        });
        vcx.run_until_parked();
        assert_eq!(finishes.get(), 0);
        done.try_send(()).unwrap();
        vcx.run_until_parked();
        vcx.executor()
            .advance_clock(std::time::Duration::from_millis(20));
        vcx.run_until_parked();
        assert_eq!(finishes.get(), 1);
        assert!(!picker.read_with(vcx, |p, _| p.sampling || p.sample_closing));
    }

    #[::core::prelude::v1::test]
    fn invalid_hex_enter_keeps_the_draft_and_picker_open() {
        let cx = &mut TestAppContext::single();
        let (picker, vcx) = cx.add_window_view(|w, cx| {
            Picker::new(
                Color::parse("#FF0000").unwrap(),
                pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default()),
                w,
                None,
                cx,
            )
        });
        let finishes = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = finishes.clone();
        let _subscription = vcx.update(|_, cx| {
            cx.subscribe(&picker, move |_, event, _| {
                if matches!(event, Edit::Finish(_)) {
                    counted.set(counted.get() + 1);
                }
            })
        });
        let field = picker.update(vcx, |p, _| p.fields[9].clone());
        field.update(vcx, |field, cx| {
            field.set_value("#not-a-colour", cx);
            cx.emit(FieldEdit::Input("#not-a-colour".into()));
        });
        field.update(vcx, |_, cx| {
            cx.emit(FieldEdit::Commit("#not-a-colour".into()));
            cx.emit(FieldEdit::Enter);
        });
        vcx.run_until_parked();
        assert_eq!(finishes.get(), 0, "invalid Enter must not close the picker");
        picker.update(vcx, |p, _| {
            assert_eq!(p.status, "Enter a valid color");
            assert_eq!(p.draft, Some((9, "#not-a-colour".into())));
        });
    }

    #[::core::prelude::v1::test]
    fn invalidated_finish_discards_an_unsubmitted_typed_draft() {
        let cx = &mut TestAppContext::single();
        let (picker, vcx) = cx.add_window_view(|w, cx| {
            Picker::new(
                Color::parse("#FF0000").unwrap(),
                pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default()),
                w,
                None,
                cx,
            )
        });
        picker.update(vcx, |p, cx| {
            p.draft = Some((9, "#34C759 / 50%".into()));
            p.finish_invalidated(true, cx);
            assert_eq!(p.color.hex(), "#FF0000");
            assert!(p.draft.is_none());
        });
    }

    struct PickerHost {
        picker: Entity<Picker>,
    }

    impl PickerHost {
        fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
            let picker = cx.new(|cx| {
                Picker::new(
                    Color::parse("#FF0000").unwrap(),
                    pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default()),
                    window,
                    None,
                    cx,
                )
            });
            Self { picker }
        }
    }

    impl Render for PickerHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                div()
                    .size(px(100.))
                    .flex()
                    .flex_col()
                    .child(self.picker.clone()),
            )
        }
    }

    #[::core::prelude::v1::test]
    fn window_level_outside_click_commits_and_closes() {
        let cx = &mut TestAppContext::single();
        let (host, vcx) = cx.add_window_view(|w, cx| PickerHost::new(w, cx));
        let picker = host.update(vcx, |host, _| host.picker.clone());
        vcx.simulate_resize(size(px(600.), px(400.)));
        let events = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
        let saved = events.clone();
        let _subscription = vcx.update(|_, cx| {
            cx.subscribe(&picker, move |_, event, _| {
                saved.borrow_mut().push(event.clone())
            })
        });
        vcx.run_until_parked();
        let tracked = picker.update(vcx, |p, _| *p.bounds.borrow());
        let inside = point(tracked.origin.x + px(10.), tracked.origin.y + px(10.));
        let outside = point(
            tracked.origin.x + tracked.size.width + px(10.),
            tracked.origin.y + tracked.size.height + px(10.),
        );
        vcx.simulate_click(inside, Modifiers::none());
        assert!(
            !events
                .borrow()
                .iter()
                .any(|event| matches!(event, Edit::Finish(_))),
            "a click inside the picker bounds must not dismiss it"
        );
        picker.update(vcx, |p, _| {
            p.set_draft_for_test(9, "#00FF00");
        });
        vcx.simulate_click(outside, Modifiers::none());
        let events = events.borrow();
        let value = events
            .iter()
            .position(|event| matches!(event, Edit::Value(hex) if hex == "#00FF00"));
        let finish = events
            .iter()
            .position(|event| matches!(event, Edit::Finish(true)));
        assert!(
            value.is_some_and(|value| finish.is_some_and(|finish| value < finish)),
            "a window-level click outside the picker bounds commits its typed draft before closing: {events:?}"
        );
    }

    #[::core::prelude::v1::test]
    fn colour_close_applies_typed_draft_after_focus_moves() {
        let cx = &mut TestAppContext::single();
        let (picker, vcx) = cx.add_window_view(|w, cx| {
            Picker::new(
                Color::parse("#FF0000").unwrap(),
                pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default()),
                w,
                None,
                cx,
            )
        });
        picker.update(vcx, |p, cx| {
            p.draft = Some((9, "#34C759 / 50%".into()));
            p.focus_index = 4;
            p.finish(true, cx);
            assert_eq!(p.color.hex(), "#34C75980");
        });
    }
    #[::core::prelude::v1::test]
    fn untouched_fractional_opacity_is_not_rounded_on_commit() {
        let cx = &mut TestAppContext::single();
        let (picker, vcx) = cx.add_window_view(|w, cx| {
            Picker::new(
                Color([1., 0., 0., 0.5004]),
                pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default()),
                w,
                None,
                cx,
            )
        });
        picker.update(vcx, |p, cx| {
            p.focus_index = VALUE_STOP;
            assert!(p.draft.is_none());
            p.finish(true, cx);
            assert_eq!(p.color.0[3], 0.5004);
        });
    }

    #[::core::prelude::v1::test]
    fn colour_keyboard_nudges_and_wraps_focus() {
        let cx = &mut TestAppContext::single();
        let (picker, vcx) = cx.add_window_view(|w, cx| {
            Picker::new(
                Color::parse("#FF0000").unwrap(),
                pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default()),
                w,
                None,
                cx,
            )
        });
        vcx.simulate_resize(size(px(600.), px(400.)));
        vcx.update(|w, cx| {
            w.activate();
            picker.update(cx, |p, cx| p.stops[5].focus(w, cx));
        });
        vcx.simulate_keystrokes("left shift-left");
        assert!((picker.read_with(vcx, |p, _| p.hsv()[1]) - 0.89).abs() < 0.0001);
        vcx.update(|w, cx| picker.update(cx, |p, cx| p.stops[6].focus(w, cx)));
        vcx.simulate_keystrokes("shift-down");
        assert!((picker.read_with(vcx, |p, _| p.color.0[3]) - 0.9).abs() < 0.0001);
        vcx.update(|w, cx| picker.update(cx, |p, cx| p.stops[7].focus(w, cx)));
        vcx.simulate_keystrokes("right");
        assert!((picker.read_with(vcx, |p, _| p.hue) - 1.).abs() < 0.0001);
        picker.update(vcx, |p, cx| p.edit_rgba([1., 1., 1., 1.], cx));
        vcx.simulate_keystrokes("right");
        assert!((picker.read_with(vcx, |p, _| p.hue) - 2.).abs() < 0.0001);
        assert_eq!(picker.read_with(vcx, |p, _| p.color.hex()), "#FFFFFF");
        vcx.update(|w, cx| picker.update(cx, |p, cx| p.stops[VALUE_COPY_STOP].focus(w, cx)));
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        assert_eq!(picker.read_with(vcx, |p, _| p.focus_index), 0);
        vcx.simulate_keystrokes("shift-tab");
        vcx.run_until_parked();
        assert_eq!(picker.read_with(vcx, |p, _| p.focus_index), VALUE_COPY_STOP);
    }
    #[cfg(target_os = "linux")]
    #[::core::prelude::v1::test]
    fn colour_linux_hex_field_commits_and_closes() {
        let cx = &mut TestAppContext::single();
        let (picker, vcx) = cx.add_window_view(|w, cx| {
            Picker::new(
                Color::parse("#FF0000").unwrap(),
                pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default()),
                w,
                None,
                cx,
            )
        });
        let events = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
        let saved = events.clone();
        let _sub = vcx.update(|_, cx| {
            cx.subscribe(&picker, move |_, e, _| saved.borrow_mut().push(e.clone()))
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        vcx.simulate_input("#00FF80");
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert_eq!(picker.read_with(vcx, |p, _| p.color.hex()), "#00FF80");
        assert!(
            events
                .borrow()
                .iter()
                .any(|e| matches!(e, Edit::Finish(true)))
        );
    }

    #[cfg(target_os = "macos")]
    struct CaptureRoot {
        picker: Entity<Picker>,
        tokens: pm_design::Tokens,
    }
    #[cfg(target_os = "macos")]
    impl Render for CaptureRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .p(px(self.tokens.space.xl))
                .bg(rgb(self.tokens.colors.window))
                .child(self.picker.clone())
        }
    }
    #[cfg(target_os = "macos")]
    #[::core::prelude::v1::test]
    fn colour_picker_headless_captures() {
        let Ok(dir) = std::env::var("PM_COLOR_PICKER_CAPTURE") else {
            return;
        };
        std::fs::create_dir_all(&dir).unwrap();
        for scheme in [pm_design::Scheme::Dark, pm_design::Scheme::Light] {
            for sampling in [false, true] {
                let mut cx = HeadlessAppContext::with_platform(
                    std::sync::Arc::new(
                        gpui_parley::ParleyTextSystem::new(gpui_parley::SystemFonts::Load)
                            .with_automatic_optical_sizing(),
                    ),
                    std::sync::Arc::new(()),
                    || {
                        Some(Box::new(
                            gpui_apple::metal_renderer::MetalHeadlessRenderer::new(),
                        ))
                    },
                );
                let tokens = pm_design::Tokens::new(scheme, Default::default());
                let dimensions = size(
                    px(tokens.metrics.color_picker_width + tokens.space.xl * 2.),
                    px(tokens.metrics.color_picker_plane_height
                        + tokens.metrics.control * 4.
                        + tokens.space.xl * 2.),
                );
                let window = cx
                    .open_window(dimensions, |w, cx| {
                        let picker = cx.new(|cx| {
                            let mut p = Picker::new(
                                Color::parse("#FF6B1ACC").unwrap(),
                                tokens.clone(),
                                w,
                                None,
                                cx,
                            );
                            p.previous = Color::parse("#0A84FFCC").unwrap();
                            p.sampling = sampling;
                            p
                        });
                        cx.new(|_| CaptureRoot { picker, tokens })
                    })
                    .unwrap();
                cx.run_until_parked();
                cx.capture_screenshot(window.into())
                    .unwrap()
                    .save(format!(
                        "{dir}/picker-{}-{}.png",
                        if scheme == pm_design::Scheme::Dark {
                            "dark"
                        } else {
                            "light"
                        },
                        if sampling { "eyedropper" } else { "open" }
                    ))
                    .unwrap();
            }
        }
    }
}
