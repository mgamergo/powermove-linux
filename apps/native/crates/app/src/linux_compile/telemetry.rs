//! Linux telemetry starts only in a release window with the product profile.
//! The kernel publishes consent from Settings after the profile has loaded.
use std::{path::Path, time::Duration};

pub fn install(profile: &Path, development: bool, window: &mut gpui::Window, cx: &mut gpui::App) {
    if cfg!(test) || cfg!(debug_assertions) || !cfg!(feature = "telemetry") {
        return;
    }
    let commit = env!("PM_BUILD_COMMIT");
    let build = if (7..=40).contains(&commit.len()) && commit.bytes().all(|b| b.is_ascii_hexdigit())
    {
        &commit[..commit.len().min(12)]
    } else {
        "unknown"
    };
    let mode = pm_telemetry::init(pm_telemetry::Config {
        profile: profile.to_owned(),
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
        build: build.to_owned(),
        bundle_id: Some(pm_shell::linux::APP_ID.into()),
        headless: false,
        development: development || crate::platform::lane_launch(),
        debug_build: cfg!(debug_assertions),
        displays: (cx.displays().len() as u32, window.scale_factor()),
        metal_bytes: None,
    });
    if matches!(mode, pm_telemetry::Mode::Off(_)) {
        return;
    }
    pm_telemetry::main_thread::install();
    let timer = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        loop {
            pm_telemetry::main_thread::beat();
            cx.update(|app| pm_telemetry::set_active(app.active_window().is_some()));
            timer.timer(Duration::from_millis(250)).await;
        }
    })
    .detach();
    let first = pm_telemetry::since_process_start_ms();
    window.on_next_frame(move |window, _| {
        window.on_next_frame(move |_, _| {
            pm_telemetry::launched(first, pm_telemetry::since_process_start_ms());
        });
        window.refresh();
    });
}
