//! GPUI window host for the shared dock editor.
pub(crate) use crate::host_contract::NativePanelGeometry;
pub use crate::host_contract::{Command, MenuState};
pub use crate::menu::MenuEntry;
use crate::{
    integration::Integration,
    keyboard::{self, Class, Effect, Key, Resolver},
    layout::Rect,
    view::Editor,
};
use gpui::{prelude::*, *};
use pm_design::{Accessibility, Scheme, Tokens};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    path::Path,
    rc::Rc,
};

/// The export activity shown in the toolbar. Linux compile-shell hosts keep
/// the state even though their minimal chrome has no export toolbar item yet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExportActivity {
    pub percent: Option<u8>,
    pub count: usize,
}

/// Composition-flowchart rows shared with the controller. Linux compile-shell
/// chrome does not present the AppKit popover, but the row model is platform
/// neutral.
#[derive(Clone, Debug)]
pub enum FlowchartRow {
    Heading(String),
    Empty(String),
    Composition {
        id: String,
        name: String,
        current: bool,
    },
}

pub const SHAPES: [(&str, &str, &str); 5] = [
    ("rect", "Rectangle", "rectangle"),
    ("rounded", "Rounded Rectangle", "rounded-rectangle"),
    ("ellipse", "Ellipse", "ellipse"),
    ("polygon", "Polygon", "hexagon"),
    ("star", "Star", "star"),
];

fn window_registry() -> &'static std::sync::Mutex<BTreeMap<u64, async_channel::Sender<Command>>> {
    static REGISTRY: std::sync::OnceLock<
        std::sync::Mutex<BTreeMap<u64, async_channel::Sender<Command>>>,
    > = std::sync::OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

pub struct Host {
    menu: Entity<crate::linux::MenuBar>,
    menu_state: Rc<RefCell<MenuState>>,
    popup: RefCell<Option<Popup>>,
    commands: async_channel::Sender<Command>,
    title: RefCell<Option<String>>,
    frame: [f64; 4],
    restore_frame: [f64; 4],
    maximized: bool,
    window: Option<AnyWindowHandle>,
    scale_factor: f32,
    mouse: Cell<(f32, f32)>,
    fullscreen: bool,
    active: bool,
    pub tokens: Tokens,
    resolver: Resolver,
    keymap_revision: u64,
    next_key: u64,
    resolved: Option<bool>,
    pub viewer_rect: Rc<Cell<Option<Rect>>>,
    pub viewer_tiles: Rc<RefCell<Vec<Rect>>>,
    pub viewer_split: Cell<u8>,
    pub viewer_corners: Cell<[bool; 2]>,
    /// Restored-window state owned by the shell on macOS. The Linux compile
    /// shell keeps the same fields so restore policy compiles; launch restore
    /// itself remains outside that non-shipping closure.
    pub restored_project: Option<(String, bool)>,
    pub restored_front: bool,
    pub restored_pages: Vec<String>,
    pub restored_name: Option<String>,
    export_activity: Option<ExportActivity>,
    attention: Cell<bool>,
    pub studio_flying: Rc<Cell<bool>>,
    pub canvas_focus: Cell<bool>,
    pub keyboard_control_focus: Cell<bool>,
    pub splitter_focus: bool,
    pages: RefCell<(Vec<(String, String)>, Option<usize>)>,
    home_title: RefCell<Option<String>>,
}

fn linux_keymap_bindings() -> Vec<crate::keyboard::Binding> {
    let mut bindings = crate::keymap::current();
    for binding in &mut bindings {
        binding.chord = crate::keymap::platform_chord(&binding.chord);
    }
    let mut seen = std::collections::HashSet::new();
    bindings.retain(|binding| {
        seen.insert((
            binding.chord.clone(),
            binding.command.clone(),
            binding.args.clone(),
            binding.priority,
            binding.in_fields,
            binding.repeat,
            binding.loose,
        ))
    });
    bindings
}

struct Popup {
    entries: Vec<MenuEntry>,
    at: Point<Pixels>,
    on_cancel: Option<Rc<dyn Fn()>>,
}

impl Host {
    fn new(tokens: Tokens, commands: async_channel::Sender<Command>, cx: &mut App) -> Self {
        let menu_state = Rc::new(RefCell::new(MenuState::default()));
        let menu = cx.new({
            let state = menu_state.clone();
            let sender = commands.clone();
            move |_| {
                let mut bar = crate::linux::MenuBar::with_recent(
                    {
                        let state = state.clone();
                        move |item, _| {
                            let state = state.borrow();
                            match item.command.as_str() {
                                "checkForUpdates" | "newExtension" => false,
                                "contextUndo" if state.workspace_history[0] => true,
                                "contextRedo" if state.workspace_history[1] => true,
                                _ => !state.disabled.contains(&item.command),
                            }
                        }
                    },
                    move |item, _, _| {
                        let _ = sender.try_send(Command {
                            name: item.command.clone(),
                            args: item.args.clone(),
                            token: None,
                        });
                    },
                    {
                        let state = state.clone();
                        move |_| state.borrow().recent.clone()
                    },
                );
                bar.set_state(state.clone());
                bar.set_checked({
                    let state = state.clone();
                    move |item, _| {
                        let state = state.borrow();
                        if let Some(id) = item.command.strip_prefix("panel:toggle:") {
                            return state.open.iter().any(|open| open == id);
                        }
                        if let Some(id) = item.command.strip_prefix("workspace:") {
                            return state.workspace == id;
                        }
                        if item.command == state.tool {
                            return true;
                        }
                        if item.command == "studio.view"
                            && let [group, value] = item.args.as_slice()
                            && let (Some(group), Some(value)) = (group.as_str(), value.as_str())
                        {
                            return state
                                .checked
                                .contains(&format!("studio.view/{group}/{value}"));
                        }
                        state.checked.contains(&item.command)
                    }
                });
                bar
            }
        });
        let bindings = linux_keymap_bindings();
        Self {
            menu,
            menu_state,
            commands,
            popup: RefCell::new(None),
            title: RefCell::new(None),
            frame: [0.; 4],
            restore_frame: [0.; 4],
            maximized: false,
            window: None,
            scale_factor: 1.,
            mouse: Cell::new((0., 0.)),
            fullscreen: false,
            active: false,
            tokens,
            resolver: Resolver::with(bindings),
            keymap_revision: crate::keymap::revision(),
            next_key: 0,
            resolved: None,
            viewer_rect: Rc::default(),
            viewer_tiles: Rc::default(),
            viewer_split: Cell::new(1),
            viewer_corners: Cell::new([true, true]),
            restored_project: None,
            restored_front: false,
            restored_pages: Vec::new(),
            restored_name: None,
            export_activity: None,
            attention: Cell::new(false),
            studio_flying: Rc::default(),
            canvas_focus: Cell::new(false),
            keyboard_control_focus: Cell::new(false),
            splitter_focus: false,
            pages: RefCell::new((Vec::new(), None)),
            home_title: RefCell::new(None),
        }
    }

    pub(crate) fn attach_window(&mut self, window: &mut Window) {
        let handle = window.window_handle();
        window_registry()
            .lock()
            .unwrap()
            .insert(handle.window_id().as_u64(), self.commands.clone());
        self.window = Some(handle);
        self.sync_window(window);
    }

    /// The GPUI handle this host owns, cloned for platform seams. Product code
    /// must use this rather than reaching into shell storage.
    pub fn window_handle(&self) -> Option<AnyWindowHandle> {
        self.window.clone()
    }

    pub(crate) fn sync_window(&mut self, window: &mut Window) {
        self.scale_factor = window.scale_factor();
        let b = window.bounds();
        self.frame = [
            b.origin.x.into(),
            b.origin.y.into(),
            b.size.width.into(),
            b.size.height.into(),
        ];
        let mouse = window.mouse_position();
        self.mouse.set((mouse.x.into(), mouse.y.into()));
        self.fullscreen = window.is_fullscreen();
        self.maximized = window.is_maximized();
        if !self.fullscreen && !self.maximized {
            self.restore_frame = self.frame;
        }
        self.active = window.is_window_active();
        if let Some(title) = self.title.borrow().as_deref()
            && title != window.window_title()
        {
            window.set_window_title(title);
        }
    }

    pub fn frame(&self) -> [f64; 4] {
        self.frame
    }
    /// Wayland does not expose or honor client-controlled window positions.
    /// Only X11/headless GPUI bounds carry a meaningful origin.
    pub fn position(&self) -> Option<(f64, f64)> {
        (gpui::guess_compositor() != "Wayland").then_some((self.frame[0], self.frame[1]))
    }
    pub fn restore_frame(&self) -> [f64; 4] {
        self.restore_frame
    }
    /// The windowed frame GPUI was asked to use when opening fullscreen.
    pub fn set_restore_frame(&mut self, frame: [f64; 4]) {
        self.restore_frame = frame;
    }
    pub fn window_id(&self) -> Option<u64> {
        self.window
            .as_ref()
            .map(|window| window.window_id().as_u64())
    }
    pub fn scale_factor(&self) -> f32 {
        self.scale_factor
    }
    pub fn activate_window(&self, cx: &mut App) {
        if let Some(window) = &self.window {
            let _ = window.update(cx, |_, window, _| window.activate());
        }
    }
    pub fn request_close(&self) {
        let _ = self.commands.try_send(Command {
            name: "closeWindow".into(),
            args: vec![],
            token: None,
        });
    }
    pub fn mouse_position(&self) -> (f32, f32) {
        self.mouse.get()
    }
    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen
    }
    pub fn is_maximized(&self) -> bool {
        self.maximized
    }
    pub fn is_key(&self) -> bool {
        self.active
    }
    pub fn page_ids(&self) -> Vec<String> {
        self.pages
            .borrow()
            .0
            .iter()
            .map(|(id, _)| id.clone())
            .collect()
    }
    pub fn set_pages(&self, pages: Vec<(String, String)>, shown: Option<usize>) {
        self.pages.replace((pages, shown));
    }
    pub fn set_home_title(&self) {
        self.home_title.replace(Some("Projects".into()));
    }
    pub fn set_home(&self, _home: bool) {}
    pub fn tab_index(&self) -> usize {
        0
    }
    pub fn tab_leader(&self) -> Option<u64> {
        None
    }
    pub fn shown_project_name(&self) -> Option<String> {
        self.title.borrow().clone()
    }
    pub fn toolbar_inset(&self) -> f32 {
        self.tokens.metrics.menu_row
    }
    pub fn tokens(&self) -> &Tokens {
        &self.tokens
    }
    pub fn update_tokens(&mut self, tokens: Tokens) {
        self.tokens = tokens;
    }

    pub fn set_document_metadata(
        &self,
        title: &str,
        _subtitle: &str,
        _edited: bool,
        _path: Option<&Path>,
    ) {
        self.title.replace(Some(title.to_owned()));
    }

    pub fn publish_menu_state(&self, state: &MenuState) {
        if *self.menu_state.borrow() != *state {
            self.menu_state.replace(state.clone());
        }
    }

    pub fn focus_canvas(&mut self) {
        self.splitter_focus = false;
        self.keyboard_control_focus.set(false);
        self.canvas_focus.set(true);
    }

    pub(crate) fn shell_owns_history(&self) -> bool {
        !self.keyboard_control_focus.get()
    }

    pub fn context_menu(&self, entries: &[MenuEntry], x: f32, y: f32) {
        self.context_menu_with_cancel(entries, x, y, None);
    }

    /// A menu whose dismissal without a choice is reported once. Choosing a
    /// row consumes the menu without calling the cancellation hook.
    pub fn context_menu_with_cancel(
        &self,
        entries: &[MenuEntry],
        x: f32,
        y: f32,
        on_cancel: Option<Rc<dyn Fn()>>,
    ) {
        let old = self.popup.replace(Some(Popup {
            entries: entries.to_owned(),
            at: point(px(x), px(y)),
            on_cancel,
        }));
        if let Some(popup) = old
            && let Some(cancel) = popup.on_cancel
        {
            cancel();
        }
    }

    /// A submenu replaces its parent in place but remains the same logical
    /// menu interaction, so its cancellation hook carries across.
    fn submenu_context_menu(&self, entries: &[MenuEntry], x: f32, y: f32) {
        let on_cancel = self
            .popup
            .borrow_mut()
            .as_mut()
            .and_then(|popup| popup.on_cancel.take());
        self.popup.replace(Some(Popup {
            entries: entries.to_owned(),
            at: point(px(x), px(y)),
            on_cancel,
        }));
    }

    /// A row consumed the menu: no cancellation is reported.
    pub fn complete_context_menu(&self) {
        self.popup.take();
    }

    pub fn dismiss_transients(&self) {
        let popup = self.popup.take();
        if let Some(popup) = popup
            && let Some(cancel) = popup.on_cancel
        {
            cancel();
        }
    }

    pub fn open_palette(&mut self, _state: &MenuState) {
        let mut entries: Vec<_> = crate::menu::menus()
            .into_iter()
            .flat_map(|(_, items)| items)
            .filter(|item| {
                !item.command.is_empty() && item.args.is_empty() && item.command != "palette"
            })
            .filter(|item| !self.menu_state.borrow().disabled.contains(&item.command))
            .map(|item| MenuEntry::item(item.label, item.command))
            .collect();
        entries.sort_by(|a, b| a.label.cmp(&b.label));
        entries.dedup_by(|a, b| a.command == b.command);
        self.context_menu(&entries, (self.frame[2] / 3.) as f32, self.toolbar_inset());
    }

    pub fn set_export_progress(&mut self, activity: Option<ExportActivity>) {
        self.export_activity = activity;
    }

    pub fn export_progress(&self) -> Option<ExportActivity> {
        self.export_activity
    }

    /// Marks attention-needed state. The minimal Linux chrome has no tab-strip
    /// badge yet; the state is kept rather than reported as presented.
    pub fn set_attention(&self, on: bool) {
        self.attention.set(on);
    }

    pub fn attention(&self) -> bool {
        self.attention.get()
    }

    /// No composition-flowchart popover exists in the Linux compile shell, so
    /// there is never one to close.
    pub fn close_flowchart(&mut self) {}

    /// GPUI modal ownership is still outside the compile closure.
    pub fn has_sheet(&self) -> bool {
        false
    }

    pub fn send_command(&self, name: &str, args: Vec<serde_json::Value>) {
        let _ = self.commands.try_send(Command {
            name: name.into(),
            args,
            token: None,
        });
    }

    pub(crate) fn menu_key(&self, event: &KeyDownEvent, cx: &mut Context<Editor>) -> bool {
        if event.keystroke.key != "escape" {
            return false;
        }
        let open = self.popup.borrow().is_some();
        if open {
            self.dismiss_transients();
            cx.notify();
        }
        self.menu.update(cx, |menu, cx| menu.dismiss(cx)) || open
    }

    pub(crate) fn window_menu_shortcut(
        &self,
        event: &KeyDownEvent,
        cx: &mut App,
    ) -> Option<crate::menu::Item> {
        self.menu.update(cx, |menu, _| menu.refresh_keymap());
        self.menu.read(cx).shortcut(event, |item| {
            matches!(
                item.command.as_str(),
                "quit" | crate::menu::QUIT_ACTION | "newWindow" | "closeWindow" | "closeTab"
            ) && !self.menu_state.borrow().disabled.contains(&item.command)
        })
    }

    pub(crate) fn submit_key(
        &mut self,
        event: &KeyDownEvent,
        field: bool,
    ) -> Option<(u64, VecDeque<Effect>)> {
        let revision = crate::keymap::revision();
        if revision != self.keymap_revision {
            self.keymap_revision = revision;
            self.resolver = Resolver::with(linux_keymap_bindings());
        }
        let stroke = &event.keystroke;
        if stroke.modifiers.platform || event.prefer_character_input {
            return None;
        }
        let mut chord = String::new();
        for (on, modifier) in [
            (stroke.modifiers.secondary(), "cmd+"),
            (stroke.modifiers.alt, "alt+"),
            (stroke.modifiers.shift, "shift+"),
        ] {
            if on {
                chord.push_str(modifier);
            }
        }
        chord.push_str(&stroke.key);
        self.next_key = self.next_key.wrapping_add(1);
        let token = self.next_key;
        let effects = self.resolver.submit(Key {
            token,
            chord,
            field,
            repeat: event.is_held,
            up: false,
            compat: false,
        });
        Some((token, effects.into()))
    }

    pub(crate) fn resolve(&mut self, _token: u64, handled: bool) {
        self.resolved = Some(handled);
    }

    pub(crate) fn advance_key(&mut self, token: u64, class: Class) -> Vec<Effect> {
        let handled = self.resolved.take().unwrap_or(false);
        if class == Class::MayDecline {
            self.resolver.resolve(token, handled)
        } else {
            Vec::new()
        }
    }

    pub(crate) fn finish_replay(&mut self, token: u64) -> Vec<Effect> {
        self.resolver.replayed(token)
    }

    pub(crate) fn chrome(&self, window: &Window, cx: &mut Context<Editor>) -> Div {
        let t = &self.tokens;
        let viewport = window.viewport_size();
        let controls = window.window_controls();
        let client = matches!(window.window_decorations(), Decorations::Client { .. });
        let chrome =
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(self.toolbar_inset()))
                .flex()
                .items_center()
                .text_color(rgb(t.colors.text))
                .bg(rgb(t.colors.window))
                .child(self.menu.clone())
                .child(div().h_full().flex_1().on_mouse_down(
                    MouseButton::Left,
                    |event, window, _| {
                        if event.click_count == 2 {
                            window.zoom_window();
                        } else if !event.modifiers.modified() {
                            window.start_window_move();
                        }
                    },
                ))
                .when(client && !window.is_fullscreen(), |bar| {
                    bar.children(
                        [
                            (
                                controls.minimize,
                                "Minimize",
                                "−",
                                Window::minimize_window as fn(&Window),
                            ),
                            (controls.maximize, "Maximize", "□", Window::zoom_window),
                        ]
                        .into_iter()
                        .filter(|(shown, ..)| *shown)
                        .map(|(_, name, glyph, action)| {
                            control(t, name, glyph).on_click(move |_, window, _| action(window))
                        }),
                    )
                    .child(control(t, "Close", "×").on_click({
                        let commands = self.commands.clone();
                        move |_, _, _| {
                            let _ = commands.try_send(Command {
                                name: "closeWindow".into(),
                                args: Vec::new(),
                                token: None,
                            });
                        }
                    }))
                });
        let overlay = self.popup.borrow();
        let Some(popup) = overlay.as_ref() else {
            return chrome;
        };
        let radius = t.radius.lg;
        let inset = t.space.xs;
        let menu = div()
            .id("shell-context-menu")
            .role(Role::Menu)
            .overflow_y_scroll()
            .max_h((viewport.height - px(self.toolbar_inset())).max(px(t.metrics.menu_row)))
            .p(px(inset))
            .rounded(px(radius))
            .bg(rgb(t.colors.floating))
            .shadow(crate::kit::shadows(t, pm_design::Elevation::Menu))
            .on_mouse_down_out(cx.listener(|editor, _, _, cx| {
                if let Some(host) = &editor.host {
                    host.borrow().dismiss_transients();
                }
                cx.notify();
            }))
            .children(popup.entries.iter().enumerate().map(|(index, entry)| {
                if entry.label.is_empty() {
                    return div()
                        .h(px(1.))
                        .my(px(inset))
                        .bg(rgb(t.colors.separator))
                        .into_any_element();
                }
                let command = entry.command.clone();
                let submenu = entry.children.clone();
                let active = entry.enabled && (!command.is_empty() || !submenu.is_empty());
                div()
                    .id(index)
                    .role(Role::MenuItem)
                    .flex()
                    .items_center()
                    .h(px(t.metrics.menu_row))
                    .px(px(t.space.sm))
                    .rounded(px(t.radius.nested(radius, inset)))
                    .text_color(rgb(if active {
                        t.colors.text
                    } else {
                        t.colors.muted
                    }))
                    .child(format!(
                        "{}{}",
                        if entry.checked { "✓  " } else { "" },
                        entry.label
                    ))
                    .when(!submenu.is_empty(), |row| row.child("  ›"))
                    .when(active, |row| {
                        row.cursor_pointer()
                            .hover_style(|s| s.bg(rgb(t.colors.hover)))
                            .on_click(cx.listener(move |editor, event: &ClickEvent, window, cx| {
                                if let Some(host) = &editor.host {
                                    if submenu.is_empty() {
                                        host.borrow().complete_context_menu();
                                    } else {
                                        let at = event.position();
                                        host.borrow().submenu_context_menu(
                                            &submenu,
                                            at.x.into(),
                                            at.y.into(),
                                        );
                                    }
                                }
                                if submenu.is_empty() {
                                    editor.command(
                                        Command {
                                            name: command.clone(),
                                            args: vec![],
                                            token: None,
                                        },
                                        window,
                                        cx,
                                    );
                                }
                                cx.notify();
                            }))
                    })
                    .into_any_element()
            }));
        chrome.child(
            div()
                .absolute()
                .left(popup.at.x)
                .top(popup.at.y)
                .child(deferred(anchored().snap_to_window().child(menu)).priority(2)),
        )
    }
}

fn control(t: &Tokens, label: &'static str, glyph: &'static str) -> Stateful<Div> {
    div()
        .id(label)
        .role(Role::Button)
        .aria_label(label)
        .flex()
        .items_center()
        .justify_center()
        .w(px(t.metrics.menu_row))
        .h_full()
        .hover_style(|d| d.bg(rgb(t.colors.hover)))
        .child(glyph)
}

pub(crate) fn settings() -> Accessibility {
    Accessibility::default()
}

pub(crate) fn system(name: &str, window: &mut Window, cx: &mut App) -> bool {
    match name {
        "quit" | crate::menu::QUIT_ACTION => cx.quit(),
        "closeWindow" | "closeTab" => window.remove_window(),
        "performMiniaturize:" => window.minimize_window(),
        "performZoom:" => window.zoom_window(),
        "toggleFullScreen:" => window.toggle_fullscreen(),
        _ => return false,
    }
    true
}

/// Opens an editor with the shared workspace view and the app's panel factory.
pub fn open_integrated(
    mut options: WindowOptions,
    factory: impl FnOnce(Rc<RefCell<Host>>, &mut Window, &mut App) -> Rc<dyn Integration>,
    cx: &mut App,
) -> anyhow::Result<WindowHandle<Editor>> {
    options.window_decorations = Some(WindowDecorations::Client);
    options
        .app_id
        .get_or_insert_with(|| crate::linux::APP_ID.into());
    cx.open_window(options, move |window, cx| {
        window.set_window_title("Powermove");
        let scheme = match std::env::var("PM_NATIVE_APPEARANCE").as_deref() {
            Ok("dark") => Scheme::Dark,
            Ok("light") => Scheme::Light,
            _ => match window.appearance() {
                WindowAppearance::Dark | WindowAppearance::VibrantDark => Scheme::Dark,
                _ => Scheme::Light,
            },
        };
        let tokens = crate::theme::tokens(scheme, settings());
        let (tx, rx) = async_channel::unbounded();
        let host = Rc::new(RefCell::new(Host::new(tokens.clone(), tx, cx)));
        host.borrow_mut().attach_window(window);
        let integration = factory(host.clone(), window, cx);
        let editor = cx.new(|cx| {
            let mut editor = Editor::new(tokens, Some(host), cx);
            integration.observe(cx);
            editor.integration = Some(integration);
            editor
        });
        editor.update(cx, |editor, cx| {
            editor.focus_canvas(window, cx);
            cx.observe_window_appearance(window, |editor, window, cx| {
                editor.follow_appearance(window, cx)
            })
            .detach();
            cx.observe_window_bounds(window, |editor, window, _cx| {
                if let Some(host) = &editor.host {
                    host.borrow_mut().sync_window(window);
                }
            })
            .detach();
            cx.observe_window_activation(window, |editor, window, cx| {
                if !window.is_window_active()
                    && let Some(integration) = editor.integration.clone()
                {
                    integration.window_inactive(cx);
                }
            })
            .detach();
        });
        let handle = window.window_handle();
        let weak = editor.downgrade();
        cx.spawn(async move |cx| {
            while let Ok(command) = rx.recv().await {
                if handle
                    .update(cx, |_, window, cx| {
                        weak.update(cx, |editor, cx| editor.command(command, window, cx))
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        editor
    })
}

#[cfg(test)]
mod tests {
    use super::{Command, Editor, Integration, Rect, open_integrated};
    use gpui::{AnyElement, App, Context, TestAppContext, Window, WindowOptions};
    use std::{cell::RefCell, rc::Rc};

    struct KeyboardLog(Rc<RefCell<Vec<String>>>);

    impl Integration for KeyboardLog {
        fn observe(&self, _: &mut Context<Editor>) {}

        fn command(&self, command: &Command, _: &mut Window, _: &mut App) -> bool {
            self.0.borrow_mut().push(command.name.clone());
            command.name != "open"
        }

        fn panel(&self, _: &str, _: Rect, _: &mut Window, _: &mut App) -> Option<AnyElement> {
            None
        }

        fn project_id(&self, _: &App) -> Option<String> {
            None
        }
        fn status(&self, _: &App) -> String {
            String::new()
        }
        fn drop_paths(&self, _: Vec<std::path::PathBuf>, _: &mut App) {}
    }

    #[gpui::test]
    fn linux_window_dispatches_control_and_replays_declined_keys(cx: &mut TestAppContext) {
        let commands = Rc::new(RefCell::new(Vec::new()));
        let handle = cx.update(|cx| {
            open_integrated(
                WindowOptions::default(),
                |_, _, _| Rc::new(KeyboardLog(commands.clone())),
                cx,
            )
            .unwrap()
        });
        cx.run_until_parked();
        cx.simulate_keystrokes(handle.into(), "ctrl-o ctrl-e super-e space");
        assert_eq!(commands.borrow().as_slice(), &["open", "export", "play"]);
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if let Some(window) = &self.window {
            window_registry()
                .lock()
                .unwrap()
                .remove(&window.window_id().as_u64());
        }
    }
}

/// Whether the Linux shell window is present. Linux compile-shell windows have
/// no OS tab groups, and GPUI does not expose minimization through this
/// handle; presence is the truthful visibility information available here.
pub fn window_shown(window: &Option<AnyWindowHandle>) -> bool {
    window.as_ref().is_some_and(|window| {
        window_registry()
            .lock()
            .unwrap()
            .contains_key(&window.window_id().as_u64())
    })
}

/// Live compile-shell editor window ids. They are window identities, not
/// project session ids; restore sequencing uses only their count on Linux.
pub fn live_window_ids() -> Vec<u64> {
    window_registry().lock().unwrap().keys().copied().collect()
}

pub fn request_close(window: &Option<AnyWindowHandle>) {
    let Some(window) = window else { return };
    let sender = window_registry()
        .lock()
        .unwrap()
        .get(&window.window_id().as_u64())
        .cloned();
    if let Some(sender) = sender {
        let _ = sender.try_send(Command {
            name: "closeWindow".into(),
            args: vec![],
            token: None,
        });
    }
}

static RESTORE_ARRANGING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn set_restore_arranging(arranging: bool) {
    RESTORE_ARRANGING.store(arranging, std::sync::atomic::Ordering::Release);
}
pub fn restore_arranging() -> bool {
    RESTORE_ARRANGING.load(std::sync::atomic::Ordering::Acquire)
}

static FRONT_RESTORING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub fn set_front_restoring(id: Option<u64>) {
    FRONT_RESTORING.store(id.unwrap_or(0), std::sync::atomic::Ordering::Release);
}
pub fn front_restoring() -> Option<u64> {
    Some(FRONT_RESTORING.load(std::sync::atomic::Ordering::Acquire)).filter(|id| *id != 0)
}

/// Toolbar subtitle for a document: `Saving…` while a save runs, else
/// `Edited` when there are unsaved changes, else nothing.
pub fn document_subtitle(edited: bool, saving: bool) -> &'static str {
    if saving {
        "Saving…"
    } else if edited {
        "Edited"
    } else {
        ""
    }
}
