//! GPUI window host for the shared dock editor.
pub(crate) use crate::host_contract::NativePanelGeometry;
pub use crate::host_contract::{Command, MenuState};
pub use crate::menu::MenuEntry;
use crate::linux::palette::{Palette, PaletteKey};
use crate::{
    integration::Integration,
    keyboard::{self, Class, Effect, Key, Resolver},
    kit::{Recipes, ink},
    layout::Rect,
    symbol::{Weight, symbol},
    view::Editor,
};
use gpui::{prelude::*, *};
use pm_design::{Accessibility, Elevation, Scheme, Tokens};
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

struct ToolbarAction {
    name: String,
    disabled: bool,
    bounds: Bounds<Pixels>,
}

pub struct Host {
    menu: Entity<crate::linux::MenuBar>,
    menu_collapsed: Rc<Cell<bool>>,
    home: Cell<bool>,
    toolbar: crate::control_plane::ToolbarOverride,
    toolbar_actions: Rc<RefCell<BTreeMap<String, ToolbarAction>>>,
    toolbar_ink: Cell<f32>,
    shape_variant: RefCell<String>,
    controls: pm_design::ControlStyleRegistry,
    menu_state: Rc<RefCell<MenuState>>,
    popup: RefCell<Option<Popup>>,
    palette: Option<Palette>,
    /// The title bar's empty space is held: moving the pointer moves the window.
    title_pressed: Rc<Cell<bool>>,
    commands: async_channel::Sender<Command>,
    title: RefCell<Option<String>>,
    subtitle: RefCell<String>,
    document_path: RefCell<Option<std::path::PathBuf>>,
    frame: [f64; 4],
    restore_frame: [f64; 4],
    maximized: bool,
    pub window: Option<AnyWindowHandle>,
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
        crate::show_tokens(&tokens);
        let menu_state = Rc::new(RefCell::new(MenuState::default()));
        let menu_collapsed = Rc::new(Cell::new(false));
        let menu = cx.new({
            let state = menu_state.clone();
            let collapsed = menu_collapsed.clone();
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
                bar.set_collapsed_flag(collapsed);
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
            menu_collapsed,
            home: Cell::new(false),
            toolbar: Default::default(),
            toolbar_actions: Rc::default(),
            toolbar_ink: Cell::new(1.),
            shape_variant: RefCell::new("rect".into()),
            controls: Default::default(),
            menu_state,
            commands,
            popup: RefCell::new(None),
            palette: None,
            title_pressed: Rc::default(),
            title: RefCell::new(None),
            subtitle: RefCell::default(),
            document_path: RefCell::default(),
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
    pub fn set_home(&self, home: bool) {
        self.home.set(home);
    }
    pub fn set_keymap(&mut self, table: Vec<keyboard::Binding>) {
        // submit_key and the menu refresh at the same revision, including other windows.
        crate::keymap::set_current(table);
    }
    pub fn apply_control_styles(&mut self, registry: &pm_design::ControlStyleRegistry) {
        self.controls.clone_from(registry);
    }
    pub fn apply_toolbar_override(&mut self, toolbar: &crate::control_plane::ToolbarOverride) {
        self.toolbar.clone_from(toolbar);
    }
    pub fn set_toolbar_ink(&self, alpha: f64) {
        self.toolbar_ink.set(alpha as f32);
    }
    pub fn select_tool(&self, command: &str) {
        self.menu_state.borrow_mut().tool = command.to_owned();
    }
    pub fn select_shape(&self, variant: &str) {
        self.set_shape_variant(variant);
    }

    pub fn interface_toolbar_visibility(&self) -> BTreeMap<String, bool> {
        self.toolbar_actions
            .borrow()
            .keys()
            .map(|id| (id.clone(), true))
            .collect()
    }

    pub fn interface_toolbar_bounds(&self) -> BTreeMap<String, serde_json::Value> {
        self.toolbar_actions
            .borrow()
            .iter()
            .map(|(id, action)| {
                let b = action.bounds;
                (
                    id.clone(),
                    serde_json::json!({
                        "x": f32::from(b.origin.x), "y": f32::from(b.origin.y),
                        "w": f32::from(b.size.width), "h": f32::from(b.size.height),
                    }),
                )
            })
            .collect()
    }

    pub(crate) fn toolbar_hit(
        &self,
        point: Point<Pixels>,
    ) -> Option<crate::synthetic_click::Clicked> {
        if self.popup.borrow().is_some() {
            return None;
        }
        self.toolbar_actions
            .borrow()
            .iter()
            .find(|(_, a)| !a.disabled && a.bounds.contains(&point))
            .map(|(id, a)| {
                use crate::synthetic_click::Clicked;
                if id == "projectTitle" {
                    Clicked::Menu(a.name.clone())
                } else {
                    Clicked::Control {
                        kind: "button",
                        name: a.name.clone(),
                        segment: None,
                    }
                }
            })
    }

    pub fn set_shape_variant(&self, variant: &str) {
        self.shape_variant.replace(variant.to_owned());
    }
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
        self.tokens.metrics.control + self.tokens.space.xl
    }
    pub fn tokens(&self) -> &Tokens {
        &self.tokens
    }
    pub fn update_tokens(&mut self, tokens: Tokens) {
        crate::show_tokens(&tokens);
        self.tokens = tokens;
    }

    pub fn set_document_metadata(
        &self,
        title: &str,
        subtitle: &str,
        _edited: bool,
        path: Option<&Path>,
    ) {
        self.title.replace(Some(title.to_owned()));
        self.subtitle.replace(subtitle.to_owned());
        self.document_path.replace(path.map(Path::to_owned));
    }

    pub fn publish_menu_state(&self, state: &MenuState) {
        if *self.menu_state.borrow() != *state {
            self.menu_state.replace(state.clone());
        }
    }

    pub(crate) fn shortcut_chord(&self, _token: u64) -> Option<String> {
        None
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

    /// Opens the command palette with the keyboard in its search field.
    pub(crate) fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Editor>) {
        self.dismiss_transients();
        let rows = {
            let state = self.menu_state.borrow();
            crate::linux::palette::rows(&state)
        };
        self.palette = Some(Palette::open(rows, window, cx));
        cx.notify();
    }

    pub(crate) fn palette_open(&self) -> bool {
        self.palette.is_some()
    }

    pub(crate) fn set_palette_selected(&self, index: usize) {
        if let Some(palette) = self.palette.as_ref() {
            palette.set_selected(index);
        }
    }

    /// Closes the palette and gives the keyboard back.
    pub(crate) fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Editor>) {
        if let Some(palette) = self.palette.take() {
            palette.restore_focus(window, cx);
            cx.notify();
        }
    }

    /// The palette has the keyboard while it is open: true when the key was
    /// its own, and the rest go to its search field, never to the editor.
    pub(crate) fn palette_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> (bool, Option<Command>) {
        let Some(palette) = self.palette.as_ref() else {
            return (false, None);
        };
        match palette.key(event, cx) {
            PaletteKey::Field => (false, None),
            PaletteKey::Used => {
                cx.notify();
                (true, None)
            }
            PaletteKey::Close => {
                self.close_palette(window, cx);
                (true, None)
            }
            PaletteKey::Run(command) => {
                self.close_palette(window, cx);
                (true, Some(command))
            }
        }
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
            self.resolver.set_bindings(linux_keymap_bindings());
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

    fn project_menu(&self, x: f32) {
        let state = self.menu_state.borrow();
        let raw = crate::menu::project_menu_entries_with(
            self.title.borrow().as_deref().unwrap_or_default(),
            &state.recent,
            self.toolbar.project_menu.as_deref(),
        );
        let mut entries: Vec<crate::menu::MenuEntry> = Vec::with_capacity(raw.len());
        for mut entry in raw {
            if entry.label.is_empty() {
                if entries.last().is_some_and(|prev| !prev.label.is_empty()) {
                    entries.push(entry);
                }
                continue;
            }
            if !entry.command.is_empty() && !crate::menu::linux_supported(&entry.command) {
                continue;
            }
            entry.enabled &= !state.disabled.contains(&entry.command);
            if entry.command == "revealProject" {
                entry.enabled &= self.document_path.borrow().is_some();
                if entry.label == "Show in Finder" {
                    entry.label = "Show in Files".into();
                }
            }
            entries.push(entry);
        }
        while entries.last().is_some_and(|e| e.label.is_empty()) {
            entries.pop();
        }
        drop(state);
        self.context_menu(&entries, x, self.toolbar_inset());
    }

    fn toolbar_hidden(&self, id: &str) -> bool {
        self.toolbar.hidden.iter().any(|s| s == id)
            || self
                .toolbar
                .item_overrides
                .get(id)
                .is_some_and(|p| p.hidden == Some(true))
    }

    fn toolbar_order_key(&self, id: &str) -> usize {
        let Some(order) = &self.toolbar.order else {
            return usize::MAX;
        };
        order
            .iter()
            .position(|s| s == id || (s == "tools" && id.starts_with("tool")))
            .unwrap_or(usize::MAX)
    }

    fn measure_action(&self, id: &str, name: String, disabled: bool) -> AnyElement {
        let actions = self.toolbar_actions.clone();
        let key = id.to_owned();
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let bounds = window.content_mask().bounds.intersect(&bounds);
                if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                    actions.borrow_mut().insert(
                        key,
                        ToolbarAction {
                            name,
                            disabled,
                            bounds,
                        },
                    );
                }
            },
        )
        .absolute()
        .inset_0()
        .into_any_element()
    }

    fn drag_filler(&self) -> Div {
        // The window moves with the pointer, not on the press: a move takes
        // the pointer, and with it the second click.
        let [press, drag, release] = [(); 3].map(|_| self.title_pressed.clone());
        div()
            .h_full()
            .flex_1()
            .min_w(px(0.))
            .on_mouse_down(MouseButton::Left, move |event, window, _| {
                press.set(event.click_count == 1 && !event.modifiers.modified());
                if event.click_count == 2 {
                    window.zoom_window();
                }
            })
            .on_mouse_move(move |event, window, _| {
                if drag.take() && event.pressed_button == Some(MouseButton::Left) {
                    window.start_window_move();
                }
            })
            .on_mouse_up(MouseButton::Left, move |_, _, _| release.set(false))
    }

    fn left_project_chrome(&self, window: &Window, cx: &mut Context<Editor>) -> Option<Div> {
        let title = self.shown_project_name().unwrap_or_default();
        if title.is_empty() {
            return None;
        }
        let t = &self.tokens;
        let (c, m) = (&t.colors, &t.metrics);
        let toolbar = &self.toolbar;
        let state = self.menu_state.borrow();
        let mut group = div()
            .flex()
            .items_center()
            .min_w(px(0.))
            .gap(px(t.space.xs))
            .opacity(self.toolbar_ink.get());

        let mut items: Vec<(&str, AnyElement)> = Vec::new();

        let home_cfg = toolbar.home.as_deref();
        let home_style = self
            .controls
            .resolve(t, "button", "toolbar", "toolbar.home");
        if home_cfg.and_then(|h| h.visible) != Some(false)
            && !self.toolbar_hidden("home")
            && !home_style.hidden
        {
            let patch = toolbar.item_overrides.get("home");
            let command = home_cfg
                .and_then(|h| h.command.as_deref())
                .unwrap_or("projects");
            let label = patch
                .and_then(|p| p.label.as_deref())
                .or_else(|| home_cfg.and_then(|h| h.tooltip.as_deref()))
                .unwrap_or("Projects");
            let icon = patch
                .and_then(|p| p.icon.as_deref())
                .or_else(|| home_cfg.and_then(|h| h.icon.as_deref()))
                .unwrap_or("house");
            let disabled = home_style.disabled || state.disabled.contains(command);
            let sender = self.commands.clone();
            let cmd = command.to_owned();
            let home_group: SharedString = "toolbar-home".into();
            let hover_fill = home_style.hover_fill.unwrap_or(c.hover);
            let rest_ink = home_style.text_color.unwrap_or(c.secondary);
            items.push((
                "home",
                div()
                    .id("toolbar-home")
                    .group(home_group.clone())
                    .relative()
                    .child(self.measure_action("home", label.to_owned(), disabled))
                    .role(Role::Button)
                    .aria_label(label.to_owned())
                    .tooltip(crate::kit::tooltip(t, label.to_owned()))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(m.control))
                    .rounded(px(t.radius.sm))
                    .cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .hover_style(move |s| s.bg(rgb(hover_fill)))
                    .active_style(|s| s.bg(ink(c.text, t.translucency.pressed)))
                    .focus_visible_style(|s| s.border_1().border_color(rgb(c.focus)))
                    .child(symbol(
                        icon,
                        m.symbol_toolbar,
                        Weight::Medium,
                        rest_ink,
                        window,
                    ))
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(0.)
                            .group_hover_style(home_group, |s| s.opacity(1.))
                            .child(symbol(
                                icon,
                                m.symbol_toolbar,
                                Weight::Medium,
                                c.text,
                                window,
                            )),
                    )
                    .when(disabled, |b| b.opacity(0.4))
                    .when(!disabled, |b| {
                        b.on_click(move |_, _, _| {
                            let _ = sender.try_send(Command {
                                name: cmd.clone(),
                                args: vec![],
                                token: None,
                            });
                        })
                    })
                    .into_any_element(),
            ));
        }

        let project_cfg = toolbar.project_title.as_deref();
        let title_style = self
            .controls
            .resolve(t, "button", "toolbar", "toolbar.projectTitle");
        if project_cfg.and_then(|p| p.visible) != Some(false)
            && !self.toolbar_hidden("projectTitle")
            && !title_style.hidden
        {
            let sub = self.subtitle.borrow();
            let show_sub =
                project_cfg.and_then(|p| p.show_subtitle) != Some(false) && !sub.is_empty();
            let show_chevron = project_cfg.and_then(|p| p.show_chevron) != Some(false);
            let mut accessible = title.clone();
            if show_sub {
                accessible.push_str(" · ");
                accessible.push_str(&sub);
            }
            let hover_fill = title_style.hover_fill.unwrap_or(c.hover);
            let text_ink = title_style.text_color.unwrap_or(c.text);
            items.push((
                "projectTitle",
                div()
                    .id("toolbar-project-title")
                    .relative()
                    .child(self.measure_action("projectTitle", accessible.clone(), false))
                    .role(Role::Button)
                    .aria_label(accessible)
                    .flex()
                    .items_center()
                    .gap(px(t.space.xs))
                    .h(px(m.control))
                    .max_w(px(m.column_least))
                    .min_w(px(0.))
                    .px(px(t.space.md))
                    .rounded(px(t.radius.sm))
                    .cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .hover_style(move |s| s.bg(rgb(hover_fill)))
                    .active_style(|s| s.bg(ink(c.text, t.translucency.pressed)))
                    .focus_visible_style(|s| s.border_1().border_color(rgb(c.focus)))
                    .child(
                        div()
                            .min_w(px(0.))
                            .truncate()
                            .font_family(pm_design::TEXT_FONT)
                            .text_size(px(t.typography.title))
                            .font_weight(FontWeight(t.typography.medium_weight))
                            .text_color(rgb(text_ink))
                            .child(title),
                    )
                    .when(show_sub, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .font_family(pm_design::TEXT_FONT)
                                .text_size(px(t.typography.body))
                                .text_color(rgb(c.muted))
                                .child(format!("· {}", sub.as_str())),
                        )
                    })
                    .when(show_chevron, |d| {
                        d.child(symbol(
                            "chevron.down",
                            m.status_workspace_symbol,
                            Weight::Medium,
                            c.muted,
                            window,
                        ))
                    })
                    .on_click(cx.listener(|editor, event: &ClickEvent, _, cx| {
                        if let Some(host) = &editor.host {
                            host.borrow().project_menu(event.position().x.into());
                            cx.notify();
                        }
                    }))
                    .into_any_element(),
            ));
        }

        if toolbar.order.is_some() {
            items.sort_by_key(|(id, _)| self.toolbar_order_key(id));
        }
        group = group.children(items.into_iter().map(|(_, el)| el));
        Some(group)
    }

    fn center_tools_capsule(&self, window: &Window) -> Option<Stateful<Div>> {
        use crate::host_contract::TOOLS;
        if self.toolbar_hidden("tools") {
            return None;
        }
        let t = &self.tokens;
        let (c, m) = (&t.colors, &t.metrics);
        let toolbar = &self.toolbar;
        let state = self.menu_state.borrow();
        let mut segments: Vec<&'static (&str, &str, &str)> =
            if let Some(custom_tools) = toolbar.effective_tool_segments() {
                custom_tools
                    .iter()
                    .filter_map(|name| TOOLS.iter().find(|tool| tool.0 == name))
                    .collect()
            } else {
                TOOLS[..5].iter().collect()
            };
        if segments.is_empty() {
            return None;
        }
        if toolbar.order.is_some() {
            segments.sort_by_key(|(command, ..)| self.toolbar_order_key(command));
        }
        let variant = self.shape_variant.borrow();
        let mut capsule = div()
            .id("toolbar-tools-capsule")
            .role(Role::Group)
            .aria_label("Tools")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(t.space.hair))
            .p(px(t.space.hair))
            .rounded_full()
            .bg(rgb(c.fill))
            .border_1()
            .border_color(rgb(c.hairline))
            .opacity(self.toolbar_ink.get());

        for (i, &(command, default_icon, default_label)) in segments.into_iter().enumerate() {
            let style = self
                .controls
                .resolve(t, "button", "toolbar", &format!("toolbar.{command}"));
            if self.toolbar_hidden(command) || style.hidden {
                continue;
            }
            let patch = toolbar.item_overrides.get(command);
            let label = patch
                .and_then(|p| p.label.as_deref())
                .unwrap_or(default_label)
                .replace('⌘', "Ctrl+");
            let shape = SHAPES.iter().find(|(key, ..)| {
                command == "toolShape" && *key == variant.as_str() && *key != "rect"
            });
            let icon = patch
                .and_then(|p| p.icon.as_deref())
                .or_else(|| shape.map(|s| s.2))
                .unwrap_or(default_icon);
            let active = state.tool == command;
            let disabled = style.disabled || state.disabled.contains(command);
            let rest_color = if active {
                style.active_text_color.unwrap_or(c.accent)
            } else {
                style.text_color.unwrap_or(c.secondary)
            };
            let cell_group: SharedString = format!("toolbar-tool-{i}").into();
            let sender = self.commands.clone();
            let cmd = command.to_owned();
            let hover_fill = style.hover_fill.unwrap_or(c.hover);
            let selected_fill = style.selected_fill.unwrap_or(c.raised);
            let cell = div()
                .id(("toolbar-tool", i))
                .group(cell_group.clone())
                .relative()
                .child(self.measure_action(command, label.clone(), disabled))
                .role(Role::Button)
                .aria_label(label.clone())
                .aria_selected(active)
                .tooltip(crate::kit::tooltip(t, label.clone()))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(m.control))
                .rounded_full()
                .cursor_pointer()
                .focusable()
                .tab_stop(true)
                .focus_visible_style(|s| s.border_1().border_color(rgb(c.focus)))
                .when(active, |b| {
                    b.bg(rgb(selected_fill)).elevated(t, Elevation::Raised)
                })
                .when(!active, |b| {
                    b.hover_style(move |s| s.bg(rgb(hover_fill)))
                        .active_style(|s| s.bg(ink(c.text, t.translucency.pressed)))
                })
                .child(symbol(
                    icon,
                    m.symbol_toolbar,
                    Weight::Medium,
                    rest_color,
                    window,
                ))
                .when(!active, |b| {
                    b.child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(0.)
                            .group_hover_style(cell_group, |s| s.opacity(1.))
                            .child(symbol(
                                icon,
                                m.symbol_toolbar,
                                Weight::Medium,
                                c.text,
                                window,
                            )),
                    )
                })
                .when(disabled, |b| b.opacity(0.4))
                .when(!disabled, |b| {
                    b.on_click(move |_, _, _| {
                        let _ = sender.try_send(Command {
                            name: cmd.clone(),
                            args: vec![],
                            token: None,
                        });
                    })
                });
            capsule = capsule.child(cell);
        }
        Some(capsule)
    }

    fn right_toolbar_actions(&self, window: &Window) -> Div {
        let t = &self.tokens;
        let (c, m) = (&t.colors, &t.metrics);
        let toolbar = &self.toolbar;
        let state = self.menu_state.borrow();
        let on_project = !self.home.get() && toolbar.visible != Some(false);
        let mut right = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(t.space.md))
            .opacity(self.toolbar_ink.get());
        let mut right_items: Vec<(String, AnyElement)> = Vec::new();

        if on_project {
            for (i, item) in toolbar.custom_items.iter().enumerate() {
                let Some(id) = item["id"].as_str() else {
                    continue;
                };
                let command = item["command"].as_str().unwrap_or(id);
                if pm_design::is_protected_command(command).is_some() || self.toolbar_hidden(id) {
                    continue;
                }
                let style = self
                    .controls
                    .resolve(t, "button", "toolbar", &format!("toolbar.{id}"));
                if style.hidden {
                    continue;
                }
                let active = item["stateKey"]
                    .as_str()
                    .and_then(|s| s.strip_prefix("panels."))
                    .map_or_else(
                        || item["active"].as_bool().unwrap_or(false),
                        |panel| state.open.iter().any(|p| p == panel),
                    );
                let label = item["label"].as_str().unwrap_or(id);
                let icon = item["icon"].as_str();
                let disabled = item["disabled"].as_bool().unwrap_or(false)
                    || style.disabled
                    || state.disabled.contains(command);
                let color = if active {
                    style.active_text_color.unwrap_or(c.accent)
                } else {
                    style.text_color.unwrap_or(c.secondary)
                };
                let sender = self.commands.clone();
                let cmd = command.to_owned();
                let mut button = div()
                    .id(("toolbar-custom", i))
                    .relative()
                    .child(self.measure_action(id, label.to_owned(), disabled))
                    .role(Role::Button)
                    .aria_label(label.to_owned())
                    .tooltip(crate::kit::tooltip(t, label.to_owned()))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .h(px(m.control))
                    .min_w(px(m.control))
                    .px(px(t.space.md))
                    .rounded(px(t.radius.sm))
                    .font_family(pm_design::TEXT_FONT)
                    .text_size(px(t.typography.label))
                    .text_color(rgb(color))
                    .cursor_pointer()
                    .when(active, |b| b.bg(rgb(c.raised)))
                    .hover_style(|s| s.bg(rgb(c.hover)).text_color(rgb(c.text)));
                button = match icon.filter(|name| crate::icons::glyph(name).is_some()) {
                    Some(icon) => {
                        button.child(symbol(icon, m.symbol_toolbar, Weight::Medium, color, window))
                    }
                    None => button.child(label.to_owned()),
                };
                right_items.push((
                    id.to_owned(),
                    button
                        .when(disabled, |b| b.opacity(0.4))
                        .when(!disabled, |b| {
                            b.on_click(move |_, _, _| {
                                let _ = sender.try_send(Command {
                                    name: cmd.clone(),
                                    args: vec![],
                                    token: None,
                                });
                            })
                        })
                        .into_any_element(),
                ));
            }

            let export_style = self
                .controls
                .resolve(t, "button", "toolbar", "toolbar.export");
            if !self.toolbar_hidden("export") && !export_style.hidden {
                let disabled = export_style.disabled || state.disabled.contains("export");
                let label = match self.export_activity.and_then(|a| a.percent) {
                    Some(percent) => format!("Export {percent}%"),
                    None => "Export".to_owned(),
                };
                let sender = self.commands.clone();
                let fill = export_style.fill.unwrap_or(c.accent);
                let text = export_style.text_color.unwrap_or(c.selected_text);
                right_items.push((
                    "export".to_owned(),
                    div()
                        .id("toolbar-export")
                        .relative()
                        .child(self.measure_action("export", label.clone(), disabled))
                        .role(Role::Button)
                        .aria_label(label.clone())
                        .tooltip(crate::kit::tooltip(t, "Export (Ctrl+E)"))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .h(px(m.control))
                        .px(px(t.space.lg))
                        .rounded_full()
                        .bg(rgb(fill))
                        .elevated(t, Elevation::Raised)
                        .font_family(pm_design::TEXT_FONT)
                        .text_size(px(t.typography.label))
                        .font_weight(FontWeight(t.typography.medium_weight))
                        .text_color(rgb(text))
                        .cursor_pointer()
                        .focusable()
                        .tab_stop(true)
                        .hover_style(|s| s.opacity(0.9))
                        .active_style(|s| s.opacity(0.82))
                        .focus_visible_style(|s| s.border_1().border_color(rgb(c.focus)))
                        .child(label)
                        .when(disabled, |b| b.opacity(0.4))
                        .when(!disabled, |b| {
                            b.on_click(move |_, _, _| {
                                let _ = sender.try_send(Command {
                                    name: "export".into(),
                                    args: vec![],
                                    token: None,
                                });
                            })
                        })
                        .into_any_element(),
                ));
            }
        }

        let mut utility_items: Vec<(&str, AnyElement)> = Vec::new();
        if on_project && !self.toolbar_hidden("panelLibrary") {
            let panels_style =
                self.controls
                    .resolve(t, "button", "toolbar", "toolbar.panelLibrary");
            if !panels_style.hidden {
                let active = state.open.iter().any(|p| p == "panel-library");
                let disabled = panels_style.disabled || state.disabled.contains("panelLibrary");
                let sender = self.commands.clone();
                let hover_fill = panels_style.hover_fill.unwrap_or(c.hover);
                let rest_ink = if active { c.text } else { c.secondary };
                let group_name: SharedString = "toolbar-panels".into();
                utility_items.push((
                    "panelLibrary",
                    div()
                        .id("toolbar-panels")
                        .group(group_name.clone())
                        .relative()
                        .child(self.measure_action("panelLibrary", "Panels".into(), disabled))
                        .role(Role::Button)
                        .aria_label("Panels")
                        .aria_selected(active)
                        .tooltip(crate::kit::tooltip(t, "Panels"))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(m.control))
                        .rounded_full()
                        .cursor_pointer()
                        .focusable()
                        .tab_stop(true)
                        .focus_visible_style(|s| s.border_1().border_color(rgb(c.focus)))
                        .when(active, |b| b.bg(rgb(c.raised)).elevated(t, Elevation::Raised))
                        .when(!active, |b| {
                            b.hover_style(move |s| s.bg(rgb(hover_fill)))
                                .active_style(|s| s.bg(ink(c.text, t.translucency.pressed)))
                        })
                        .child(symbol(
                            "square.grid.2x2",
                            m.symbol_toolbar,
                            Weight::Medium,
                            rest_ink,
                            window,
                        ))
                        .when(!active, |b| {
                            b.child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .opacity(0.)
                                    .group_hover_style(group_name, |s| s.opacity(1.))
                                    .child(symbol(
                                        "square.grid.2x2",
                                        m.symbol_toolbar,
                                        Weight::Medium,
                                        c.text,
                                        window,
                                    )),
                            )
                        })
                        .when(disabled, |b| b.opacity(0.4))
                        .when(!disabled, |b| {
                            b.on_click(move |_, _, _| {
                                let _ = sender.try_send(Command {
                                    name: "panelLibrary".into(),
                                    args: vec![],
                                    token: None,
                                });
                            })
                        })
                        .into_any_element(),
                ));
            }
        }

        // Settings is protected and always reachable from the top bar.
        let settings_sender = self.commands.clone();
        let settings_group: SharedString = "toolbar-settings".into();
        utility_items.push((
            "settings",
            div()
                .id("toolbar-settings")
                .group(settings_group.clone())
                .relative()
                .child(self.measure_action("settings", "Settings".into(), false))
                .role(Role::Button)
                .aria_label("Settings")
                .tooltip(crate::kit::tooltip(t, "Settings (Ctrl+,)"))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(m.control))
                .rounded_full()
                .cursor_pointer()
                .focusable()
                .tab_stop(true)
                .hover_style(|s| s.bg(rgb(c.hover)))
                .active_style(|s| s.bg(ink(c.text, t.translucency.pressed)))
                .focus_visible_style(|s| s.border_1().border_color(rgb(c.focus)))
                .child(symbol(
                    "gearshape",
                    m.symbol_toolbar,
                    Weight::Medium,
                    c.secondary,
                    window,
                ))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(0.)
                        .group_hover_style(settings_group, |s| s.opacity(1.))
                        .child(symbol(
                            "gearshape",
                            m.symbol_toolbar,
                            Weight::Medium,
                            c.text,
                            window,
                        )),
                )
                .on_click(move |_, _, _| {
                    let _ = settings_sender.try_send(Command {
                        name: "settings".into(),
                        args: vec![],
                        token: None,
                    });
                })
                .into_any_element(),
        ));

        if toolbar.order.is_some() {
            for (id, btn) in utility_items {
                right_items.push((
                    id.to_owned(),
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .p(px(t.space.hair))
                        .rounded_full()
                        .bg(rgb(c.fill))
                        .border_1()
                        .border_color(rgb(c.hairline))
                        .child(btn)
                        .into_any_element(),
                ));
            }
            right_items.sort_by_key(|(id, _)| self.toolbar_order_key(id));
            right = right.children(right_items.into_iter().map(|(_, el)| el));
            right
        } else {
            let utility = div()
                .id("toolbar-utility-capsule")
                .flex()
                .flex_none()
                .items_center()
                .gap(px(t.space.hair))
                .p(px(t.space.hair))
                .rounded_full()
                .bg(rgb(c.fill))
                .border_1()
                .border_color(rgb(c.hairline))
                .children(utility_items.into_iter().map(|(_, el)| el));
            right
                .children(right_items.into_iter().map(|(_, el)| el))
                .child(utility)
        }
    }

    pub(crate) fn chrome(&self, window: &Window, cx: &mut Context<Editor>) -> Div {
        let t = &self.tokens;
        let (c, m) = (&t.colors, &t.metrics);
        let viewport = window.viewport_size();
        let vw = f32::from(viewport.width);
        self.toolbar_actions.borrow_mut().clear();

        // Collapse the menu bar into a compact Menu button on narrow windows so
        // the centre tool capsule never overlaps left or right controls.
        let compact_menus = vw < m.window_width - t.space.section * 2.;
        self.menu_collapsed.set(compact_menus);

        let controls = window.window_controls();
        let client = matches!(window.window_decorations(), Decorations::Client { .. });
        let on_project = !self.home.get() && self.toolbar.visible != Some(false);
        let center_tools = on_project.then(|| self.center_tools_capsule(window)).flatten();

        let left_project = on_project.then(|| self.left_project_chrome(window, cx)).flatten();
        let left_inner = div()
            .flex()
            .items_center()
            .min_w(px(0.))
            .h_full()
            .child(self.menu.clone())
            .when_some(left_project, |d, project| {
                d.child(div().w(px(t.space.lg)).flex_none()).child(project)
            })
            .child(self.drag_filler());

        let right_inner = div()
            .flex()
            .items_center()
            .min_w(px(0.))
            .h_full()
            .child(self.drag_filler())
            .child(self.right_toolbar_actions(window))
            .when(client && !window.is_fullscreen(), |bar| {
                bar.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(t.space.hair))
                        .ml(px(t.space.md))
                        .children(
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
                        })),
                )
            });

        let bar = div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(self.toolbar_inset()))
            .px(px(m.dock_gap))
            .flex()
            .items_center()
            .gap(px(t.space.lg))
            .font_family(pm_design::TEXT_FONT)
            .text_color(rgb(c.text))
            .bg(rgb(c.window));

        let chrome = if let Some(tools) = center_tools {
            let inner = (vw - 2. * m.dock_gap).max(0.);
            let centre_est = 5. * m.control + 4. * t.space.hair + 2. * t.space.sm;
            let half = ((inner - centre_est - 2. * t.space.lg) / 2.).max(0.);
            let right_reserve = m.sidebar
                + if client && !window.is_fullscreen() {
                    m.control * 3.
                } else {
                    0.
                };
            let max_left = (inner - centre_est - 2. * t.space.lg - right_reserve).max(half);
            bar.child(
                left_inner
                    .min_w(px(half))
                    .max_w(px(max_left))
                    .flex_shrink(1.),
            )
            .child(tools)
            .child(right_inner.flex_1())
        } else {
            bar.child(left_inner.flex_1()).child(right_inner)
        };

        let chrome = chrome.children(self.palette.as_ref().map(|palette| {
            div()
                .absolute()
                .top(px(self.toolbar_inset()))
                .left_0()
                .child(deferred(palette.element(t, viewport, window, cx)).priority(2))
        }));
        let overlay = self.popup.borrow();
        let Some(popup) = overlay.as_ref() else {
            return chrome;
        };
        let radius = t.radius.lg;
        let inset = t.space.xs;
        let max_height = (viewport.height - px(t.space.md * 2.)).max(px(m.row * 4.));
        let max_inner_h = (max_height - px(inset * 2. + m.border * 2.)).max(px(m.row));
        let row_inset = t.space.md + t.space.hair;
        let row_radius = t.radius.nested(radius, inset);
        let has_checks = popup
            .entries
            .iter()
            .any(|entry| !entry.label.is_empty() && entry.checked);
        let menu_rows = div()
            .id("shell-context-menu-scroll")
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .max_h(max_inner_h)
            .children(popup.entries.iter().enumerate().map(|(index, entry)| {
                if entry.label.is_empty() {
                    return div()
                        .flex_shrink_0()
                        .h(px(m.border))
                        .my(px(inset))
                        .mx(px(row_inset))
                        .bg(rgb(c.separator))
                        .into_any_element();
                }
                if entry.header {
                    return div()
                        .id(("ctx-header", index))
                        .flex_shrink_0()
                        .h(px(m.row - t.space.xs))
                        .px(px(row_inset))
                        .flex()
                        .items_center()
                        .text_size(px(t.typography.minimum))
                        .font_weight(FontWeight(t.typography.medium_weight))
                        .text_color(rgb(c.muted))
                        .child(entry.label.clone())
                        .into_any_element();
                }
                let command = entry.command.clone();
                let submenu = entry.children.clone();
                let active = entry.enabled && (!command.is_empty() || !submenu.is_empty());
                let destructive = matches!(command.as_str(), "delete" | "rippleDelete")
                    || entry.label == "Delete"
                    || entry.label.starts_with("Delete ");
                let shortcut = if !submenu.is_empty() {
                    String::new()
                } else if !command.is_empty() {
                    crate::menu::chord_for(&command)
                        .map(|chord| crate::menu::linux_shortcut(&chord))
                        .or_else(|| {
                            entry
                                .shortcut
                                .as_deref()
                                .map(crate::menu::linux_display_shortcut)
                        })
                        .unwrap_or_default()
                } else {
                    entry
                        .shortcut
                        .as_deref()
                        .map(crate::menu::linux_display_shortcut)
                        .unwrap_or_default()
                };
                let label_color = if !active {
                    c.faint
                } else if destructive {
                    c.danger
                } else {
                    c.text
                };
                div()
                    .id(index)
                    .role(Role::MenuItem)
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(t.space.lg))
                    .h(px(m.row))
                    .px(px(row_inset))
                    .rounded(px(row_radius))
                    .text_color(rgb(label_color))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(t.space.sm))
                            .min_w(px(0.))
                            .when(has_checks, |d| {
                                d.child(
                                    div()
                                        .w(px(m.symbol_inline))
                                        .flex_none()
                                        .text_color(rgb(label_color))
                                        .when(entry.checked, |mark| mark.child("\u{2713}")),
                                )
                            })
                            .child(div().truncate().child(entry.label.clone())),
                    )
                    .when(!submenu.is_empty(), |row| {
                        row.child(symbol(
                            "chevron.right",
                            m.symbol_inline,
                            Weight::Medium,
                            if active { c.muted } else { c.faint },
                            window,
                        ))
                    })
                    .when(submenu.is_empty() && !shortcut.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_none()
                                .text_size(px(t.typography.minimum))
                                .text_color(rgb(c.faint))
                                .child(shortcut),
                        )
                    })
                    .when(active, |row| {
                        row.cursor_pointer()
                            .hover_style(|s| s.bg(rgb(c.selected_fill)))
                            .on_click(cx.listener(move |editor, event: &ClickEvent, window, cx| {
                                if let Some(host) = &editor.host {
                                    if submenu.is_empty() {
                                        host.borrow().complete_context_menu();
                                        if command == "revealProject" {
                                            if let Some(path) =
                                                host.borrow().document_path.borrow().as_deref()
                                            {
                                                cx.reveal_path(path);
                                            }
                                            cx.notify();
                                            return;
                                        }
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
        let menu = div()
            .id("shell-context-menu")
            .role(Role::Menu)
            .relative()
            .occlude()
            .flex()
            .flex_col()
            .max_h(max_height)
            .min_w(px(m.column_least))
            .p(px(inset))
            .corner(t, radius)
            .border_1()
            .border_color(rgb(c.hairline))
            .bg(rgb(c.floating))
            .elevated(t, Elevation::Menu)
            .font_family(pm_design::TEXT_FONT)
            .text_size(px(t.typography.body))
            .on_mouse_down_out(cx.listener(|editor, _, _, cx| {
                if let Some(host) = &editor.host {
                    host.borrow().dismiss_transients();
                }
                cx.notify();
            }))
            .child(menu_rows);
        chrome.child(
            div()
                .absolute()
                .left(popup.at.x)
                .top(popup.at.y)
                .child(
                    deferred(
                        anchored()
                            .snap_to_window_with_margin(Edges::all(px(t.space.md)))
                            .child(menu),
                    )
                    .priority(2),
                ),
        )
    }
}

fn control(t: &Tokens, label: &'static str, glyph: &'static str) -> Stateful<Div> {
    div()
        .id(label)
        .role(Role::Button)
        .aria_label(label)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(t.metrics.control))
        .rounded(px(t.radius.sm))
        .text_color(rgb(t.colors.secondary))
        .cursor_pointer()
        .hover_style(|d| d.bg(rgb(t.colors.hover)).text_color(rgb(t.colors.text)))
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
            window.focus(&editor.root_focus, cx);
            cx.on_focus_lost(window, |editor, window, cx| {
                window.focus(&editor.root_focus, cx)
            })
            .detach();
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

    /// `KeyboardLog` that leaves the palette to the shell.
    struct PaletteLog(KeyboardLog);

    impl Integration for PaletteLog {
        fn observe(&self, cx: &mut Context<Editor>) {
            self.0.observe(cx);
        }
        fn command(&self, command: &Command, window: &mut Window, cx: &mut App) -> bool {
            command.name != "palette" && self.0.command(command, window, cx)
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
        commands.borrow_mut().clear();
        cx.simulate_keystrokes(handle.into(), "ctrl-o ctrl-e super-e space");
        assert_eq!(commands.borrow().as_slice(), &["open", "export", "play"]);
    }

    #[gpui::test]
    fn the_palette_keeps_the_keyboard_and_runs_the_chosen_command(cx: &mut TestAppContext) {
        let commands = Rc::new(RefCell::new(Vec::new()));
        let handle = cx.update(|cx| {
            open_integrated(
                WindowOptions::default(),
                |_, _, _| Rc::new(PaletteLog(KeyboardLog(commands.clone()))),
                cx,
            )
            .unwrap()
        });
        cx.run_until_parked();
        let open = |cx: &mut TestAppContext| {
            handle
                .update(cx, |editor, _, _| {
                    editor.host.as_ref().unwrap().borrow().palette_open()
                })
                .unwrap()
        };
        cx.simulate_keystrokes(handle.into(), "ctrl-k");
        cx.run_until_parked();
        assert!(open(cx));
        commands.borrow_mut().clear();
        cx.simulate_input(handle.into(), "import folder");
        cx.run_until_parked();
        assert!(commands.borrow().is_empty(), "typing reached the editor");
        cx.simulate_keystrokes(handle.into(), "enter");
        cx.run_until_parked();
        assert_eq!(commands.borrow().as_slice(), &["importFolder"]);
        assert!(!open(cx));

        cx.simulate_keystrokes(handle.into(), "ctrl-k");
        cx.run_until_parked();
        assert!(open(cx));
        cx.simulate_keystrokes(handle.into(), "escape");
        cx.run_until_parked();
        assert!(!open(cx));
        commands.borrow_mut().clear();
        cx.simulate_keystrokes(handle.into(), "space");
        assert_eq!(commands.borrow().as_slice(), &["play"], "the editor has its keys back");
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
