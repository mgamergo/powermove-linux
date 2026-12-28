//! Shell contracts and desktop platform integration.
pub mod agent_launcher;
pub mod strings;
#[cfg(target_os = "macos")]
pub mod synthetic_click;
#[cfg(target_os = "linux")]
#[path = "linux/synthetic_click.rs"]
pub mod synthetic_click;
#[cfg(target_os = "macos")]
pub mod synthetic_key;
#[cfg(target_os = "linux")]
#[path = "linux/synthetic_key.rs"]
pub mod synthetic_key;
/// Settings › General › "Open projects in": Separate windows (the default,
/// owner 2026-11-25) or Tabs. The app sets it from the setting at launch and
/// whenever it changes; the next project opened follows it.
static TABS_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Projects open as tabs of the window in use (else each in a window of its own).
pub fn tabs_mode() -> bool {
    TABS_MODE.load(std::sync::atomic::Ordering::Relaxed)
}
/// Sets the mode for the projects opened from now on.
pub fn set_tabs_mode(tabs: bool) {
    TABS_MODE.store(tabs, std::sync::atomic::Ordering::Relaxed);
}
pub mod agent_menu;
#[cfg(target_os = "macos")]
pub mod appkit;
pub mod area;
pub mod brand;
pub mod control;
#[cfg(target_os = "linux")]
pub mod control_gpui;
pub mod drag;
pub mod control_plane;
pub use control_plane::{
    EditorChromeState, EditorControlPlane, FloatingPanelRect, PanelHeaderOverride,
    StatusBarOverride, ToolbarOverride, UiSnapshot, WorkspaceSummary,
};
pub mod interface_mod;
pub use interface_mod::{ChromeOverrides, INTERFACE_MOD_VERSION, PersistedInterfaceMod};
pub mod ease;
pub mod grade;
pub mod input;
pub mod integration;
pub mod keyboard;
pub mod keymap;
pub mod kit;
pub mod layout;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
mod macos;
/// The tokens that do not change with the appearance (sizes, text steps,
/// ink steps, fixed art colours): readable on any thread, without AppKit.
#[cfg(not(target_os = "linux"))]
pub fn scale() -> &'static pm_design::Tokens {
    static SCALE: std::sync::OnceLock<pm_design::Tokens> = std::sync::OnceLock::new();
    SCALE.get_or_init(|| pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default()))
}
/// The tokens the editor shows now, appearance included: on Linux the menus,
/// Home, sheets and alerts are drawn from them beside the editor's own chrome.
#[cfg(target_os = "linux")]
pub fn scale() -> &'static pm_design::Tokens {
    let current = *SHOWN.read().unwrap_or_else(|e| e.into_inner());
    current.unwrap_or_else(|| {
        static DARK: std::sync::OnceLock<pm_design::Tokens> = std::sync::OnceLock::new();
        DARK.get_or_init(|| pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default()))
    })
}
#[cfg(target_os = "linux")]
static SHOWN: std::sync::RwLock<Option<&'static pm_design::Tokens>> = std::sync::RwLock::new(None);
/// Each different look is kept for the life of the process, so a reference
/// from [`scale`] never dangles; a look already shown is found again.
#[cfg(target_os = "linux")]
pub(crate) fn show_tokens(tokens: &pm_design::Tokens) {
    static KEPT: std::sync::Mutex<Vec<&'static pm_design::Tokens>> =
        std::sync::Mutex::new(Vec::new());
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let shown = kept.iter().copied().find(|k| *k == tokens).unwrap_or_else(|| {
        let new: &'static _ = Box::leak(Box::new(tokens.clone()));
        kept.push(new);
        new
    });
    *SHOWN.write().unwrap_or_else(|e| e.into_inner()) = Some(shown);
}
pub mod menu;
pub use menu::{MenuEntry, opens_in_place, project_menu_entries};
mod host_contract;
pub mod icons;
#[cfg(target_os = "linux")]
mod icons_linux;
pub mod menu_input;

/// Resize a sheet/popup window to newly measured content. Wayland and X11
/// window origins are top-left, so resizing the content height keeps the top
/// edge where the sheet opened; `tallest` is the cap supplied by the caller's
/// fitted content.
#[cfg(target_os = "linux")]
pub fn resize_from_top(window: &gpui::Window, height: f32, tallest: f32, cx: &mut gpui::App) {
    let handle = window.window_handle();
    let width = window.viewport_size().width;
    let height = height.min(tallest.max(height));
    cx.defer(move |cx| {
        use gpui::AppContext as _;
        let _ = cx.update_window(handle, |_, window, _| {
            window.resize(gpui::size(width, gpui::px(height)));
        });
    });
}

pub mod motion;
#[cfg(target_os = "macos")]
mod native;
#[cfg(target_os = "linux")]
#[path = "linux/host.rs"]
mod native;
#[cfg(target_os = "linux")]
pub use native::{
    Command, ExportActivity, FlowchartRow, Host, SHAPES, document_subtitle, front_restoring,
    live_window_ids, request_close, restore_arranging, set_front_restoring, set_restore_arranging,
    window_shown,
};
#[cfg(target_os = "macos")]
pub mod native_control;
#[cfg(target_os = "linux")]
#[path = "native_control_linux.rs"]
pub mod native_control;
pub mod pill;
#[cfg(target_os = "macos")]
pub mod glass_bar;
#[cfg(target_os = "linux")]
#[path = "linux/glass_bar.rs"]
pub mod glass_bar;
pub mod scopes;
pub mod session;
#[cfg(target_os = "macos")]
mod panel_stage;
#[cfg(target_os = "linux")]
#[path = "linux/panel_stage.rs"]
mod panel_stage;
#[cfg(target_os = "macos")]
pub mod window_capture;
#[cfg(target_os = "linux")]
#[path = "linux/window_capture.rs"]
pub mod window_capture;
#[cfg(target_os = "macos")]
pub mod settings_window;
#[cfg(target_os = "macos")]
pub mod slot_stage;
pub mod symbol;
pub mod telemetry;
#[cfg(target_os = "macos")]
pub mod text;
#[cfg(target_os = "linux")]
#[path = "text_linux.rs"]
pub mod text;
pub mod text_input;
pub mod theme;
pub mod transient;
pub mod ui_ink;
pub mod typing;
pub mod view;
pub mod welcome;
pub mod welcome_view;
pub mod workspace;
#[cfg(target_os = "linux")]
static REDUCE_INTERFACE_MOTION: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
#[cfg(target_os = "linux")]
pub fn reduce_interface_motion() -> bool {
    REDUCE_INTERFACE_MOTION.load(std::sync::atomic::Ordering::Relaxed)
}
#[cfg(target_os = "linux")]
pub fn set_reduce_interface_motion(on: bool) {
    REDUCE_INTERFACE_MOTION.store(on, std::sync::atomic::Ordering::Relaxed);
}
#[cfg(target_os = "linux")]
pub fn motion_reduced() -> bool {
    reduce_interface_motion() || native::settings().reduce_motion
}
#[cfg(target_os = "linux")]
pub fn settings_family_chrome(_w: &gpui::Window, _t: &pm_design::Tokens, _sidebar: f32) {}
#[cfg(target_os = "linux")]
pub fn popover_frame(_w: &gpui::Window, _t: &pm_design::Tokens) {}
#[cfg(target_os = "linux")]
static VIEWER_PREFS: std::sync::LazyLock<
    std::sync::RwLock<std::collections::HashMap<String, bool>>,
> = std::sync::LazyLock::new(Default::default);
#[cfg(target_os = "linux")]
pub fn viewer_preference(key: &str, default: bool) -> bool {
    VIEWER_PREFS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)
        .copied()
        .unwrap_or(default)
}
#[cfg(target_os = "linux")]
pub fn set_viewer_preference(key: &str, value: bool) {
    VIEWER_PREFS
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key.to_owned(), value);
}

#[cfg(all(debug_assertions, target_os = "macos"))]
pub use macos::{capture_app, smoke};
#[cfg(target_os = "macos")]
pub use macos::open_editor_tab;
#[cfg(target_os = "macos")]
pub use native::agent_chooser::Spec as ChooserSpec;
#[cfg(target_os = "macos")]
pub use native::{
    ExtensionAddMenuItem, ExtensionMenuItem, ExtensionMenuSection, ExtensionToolbarItem,
    ExtensionToolbarMod, bring_forward, install_menus, on_menus_installed,
    quit_blocker_window, set_extension_menus, set_quit_hook, show_in_tab_group,
};
#[cfg(target_os = "macos")]
pub use macos::{
    Finish, Gate, OpenUrls, left_button_held, open_editor, run_gated, run_integrated,
    set_synthetic_button_held, tokens,
};
#[cfg(all(target_os = "macos", any(debug_assertions, feature = "test-support")))]
#[doc(hidden)]
pub use native::{
    ToolbarControlProbe, ToolsGeometry, capture_agent_picker, check_palette_typing,
    glass_bar_centring, probe_toolbar_source, probe_toolbar_with_controls, tools_geometry,
};
#[cfg(target_os = "macos")]
pub use native::{
    ADD, AgentStatus, Command, ExportActivity, FlowchartRow, Host, SHAPES, TaskStatus,
    accent_color, agent_menu_windows, apply_tabs_mode, check_view3d, composer_passes,
    document_subtitle, editor_window_tabbing, flush_typing, front_restoring, front_window_id,
    history_titles, live_window_ids, motion_reduced, popover_frame, reduce_interface_motion,
    request_close, resize_from_top, restore_arranging, send_menu_command, set_front_restoring,
    set_reduce_interface_motion, set_viewer_preference, settings_family_chrome, system_accent,
    viewer_preference, viewer_slot, viewer_window, window_backdrop, window_shown, zoom_limit,
};

#[cfg(all(test, target_os = "macos"))]
mod utility_capture_tests;

// Keep pure model and headless dock regressions available under `cargo test --lib`.
// The standalone native-window harnesses are intentionally separate.
#[cfg(test)]
extern crate self as pm_shell;
#[cfg(test)]
#[path = "../tests/dock_scroll.rs"]
mod regression_dock_scroll;
#[cfg(test)]
#[path = "../tests/docking_electron.rs"]
mod regression_docking_electron;
#[cfg(test)]
#[path = "../tests/docking_feel.rs"]
mod regression_docking_feel;
#[cfg(test)]
#[path = "../tests/docking_main.rs"]
mod regression_docking_main;
#[cfg(test)]
#[path = "../tests/models.rs"]
mod regression_models;
#[cfg(test)]
#[path = "../tests/shell2.rs"]
mod regression_shell2;
#[cfg(test)]
#[path = "../tests/shell3.rs"]
mod regression_shell3;
#[cfg(target_os = "macos")]
pub mod stage;
#[cfg(target_os = "macos")]
pub mod wave;
