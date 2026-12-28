//! Settings › General › Interface › Reduce Interface Motion: turns off the
//! interface's animations in every window, whatever the system's Reduce
//! Motion says. The composition and its playback are never touched.
use gpui::App;

#[cfg(target_os = "linux")]
fn prefs_path(profile: &std::path::Path) -> std::path::PathBuf {
    profile.join("Viewer").join("interface_motion.json")
}

#[cfg(target_os = "linux")]
pub(crate) fn load_linux(profile: &std::path::Path) -> Option<bool> {
    let v: serde_json::Value =
        serde_json::from_slice(&std::fs::read(prefs_path(profile)).ok()?).ok()?;
    v["reduceInterfaceMotion"].as_bool()
}

#[cfg(target_os = "linux")]
pub(crate) fn save_linux(profile: &std::path::Path, on: bool) {
    let path = prefs_path(profile);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(
        path,
        serde_json::json!({ "reduceInterfaceMotion": on }).to_string(),
    );
}

/// Saves the choice and shows it in every open window.
pub(crate) fn set(on: bool, cx: &mut App) {
    pm_shell::set_reduce_interface_motion(on);
    // After the update that asked: it holds its own window's controller.
    cx.defer(|cx| {
        follow(cx);
        for window in cx.windows() {
            if let Some(editor) = window.downcast::<pm_shell::view::Editor>() {
                let _ = editor.update(cx, |editor, _, cx| {
                    editor.rebuild_tokens();
                    cx.notify();
                });
            }
        }
        for controller in crate::entry::editors(cx) {
            controller.update(cx, |v, cx| {
                v.update_builtins(cx);
                #[cfg(target_os = "linux")]
                v.update_application_builtins(cx);
            });
        }
    });
}

/// GPUI's own animations (loading pulses, spinners) follow the same setting.
pub(crate) fn follow(cx: &mut App) {
    cx.set_reduce_motion(pm_shell::motion_reduced());
}
