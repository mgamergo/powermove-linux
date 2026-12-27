use crate::session::Controller;
use anyhow::{Context as _, Result, bail, ensure};
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, Entity, Global, WeakEntity, Window, WindowBounds,
    WindowOptions, px, size,
};
use pm_engine_service::runtime::{EngineHost, LinuxEngineHost};
use pm_kernel::{KernelHandle, session::SessionDestination};
use std::{cell::RefCell, ffi::OsString, path::PathBuf, rc::Rc, sync::Arc};

#[cfg(debug_assertions)]
#[path = "../linux/acceptance.rs"]
pub(crate) mod acceptance;

pub enum Pending {
    File(std::path::PathBuf),
    ReceivedFile(
        std::path::PathBuf,
        std::sync::Arc<dyn crate::seams::file_drop::DropLease>,
    ),
    Library(String),
    Session(pm_kernel::session::SessionHandle),
    /// A project the Project Library's worker already opened.
    Adopt {
        reply: Box<pm_kernel::session::ShellReply>,
        name: String,
        file: Option<std::path::PathBuf>,
        created: bool,
    },
}

#[derive(Default)]
struct Entries {
    bridge_windows: crate::panel_bridge::Shared,
    editors: Vec<(WeakEntity<Controller>, AnyWindowHandle)>,
    engine: Option<Arc<LinuxEngineHost>>,
    windows: Vec<crate::linux::session_store::StoredWindow>,
}
impl Global for Entries {}

/// Called for every controller-backed editor window the shell creates.
pub fn register(controller: &Entity<Controller>, window: AnyWindowHandle, cx: &mut App) {
    let entries = cx.default_global::<Entries>();
    entries
        .editors
        .retain(|(editor, _)| editor.upgrade().is_some());
    entries.editors.push((controller.downgrade(), window));
    let windows = entries.bridge_windows.clone();
    crate::panel_bridge::register(&windows, controller, window);
    controller.update(cx, |v, _| v.bridge_windows = Some(windows));
}

/// The editor in the window with this id, if it is still open.
pub fn editor(window: u64, cx: &App) -> Option<Entity<Controller>> {
    cx.try_global::<Entries>()?
        .editors
        .iter()
        .find(|(_, w)| w.window_id().as_u64() == window)
        .and_then(|(editor, _)| editor.upgrade())
}

/// Every editor window's controller that is still open.
pub fn editors(cx: &App) -> Vec<Entity<Controller>> {
    cx.try_global::<Entries>()
        .map(|entries| {
            entries
                .editors
                .iter()
                .filter_map(|(editor, _)| editor.upgrade())
                .collect()
        })
        .unwrap_or_default()
}

/// Every open editor's controller with its window.
pub fn editor_windows(cx: &App) -> Vec<(Entity<Controller>, AnyWindowHandle)> {
    cx.try_global::<Entries>()
        .map(|entries| {
            entries
                .editors
                .iter()
                .filter_map(|(editor, window)| Some((editor.upgrade()?, *window)))
                .collect()
        })
        .unwrap_or_default()
}

/// Routes a window-manager close through the controller's command surface so
/// unsaved-work and kernel session close handling cannot be bypassed.
pub fn install_close_guard(
    host: Rc<RefCell<pm_shell::Host>>,
    window: &mut Window,
    cx: &App,
) {
    // The platform may retain its close callback past GPUI window teardown.
    let host = Rc::downgrade(&host);
    window.on_window_should_close(cx, move |_, _| {
        let Some(host) = host.upgrade() else { return true };
        host.borrow().request_close();
        false
    });
}

#[derive(Clone)]
struct WindowParts {
    kernel: KernelHandle,
    engine: Arc<dyn EngineHost>,
    gpu: Option<Arc<LinuxEngineHost>>,
    profile: PathBuf,
    electron: Option<PathBuf>,
    mcp: Arc<crate::mcp::Host>,
    audio: Option<pm_engine_service::linux_audio::Audio>,
}

fn current_parts(cx: &App) -> Option<WindowParts> {
    let source = editors(cx).into_iter().next()?;
    let (kernel, engine, profile, electron, mcp, audio) = {
        let source = source.read(cx);
        (
            source.kernel.clone(),
            source.engine.clone(),
            source.profile.clone(),
            source.electron.clone(),
            source.mcp.clone(),
            source.linux_audio.clone(),
        )
    };
    let gpu = cx
        .try_global::<Entries>()
        .and_then(|entries| entries.engine.clone());
    Some(WindowParts {
        kernel,
        engine,
        gpu,
        profile,
        electron,
        mcp,
        audio,
    })
}

fn attach_window_gpu(engine: &Option<Arc<LinuxEngineHost>>, window: &Window) {
    let Some(engine) = engine else {
        return;
    };
    if let Some(gpu) = gpui_wgpu::WgpuContextHandle::from_window(window)
        && !gpu.device_lost()
    {
        engine.attach_gpu(gpu.device().clone(), gpu.queue().clone());
    }
}

fn wire_mcp_window(
    entity: &Entity<Controller>,
    window: AnyWindowHandle,
    cx: &mut App,
) {
    let key = window.window_id().as_u64();
    let rx = entity.read(cx).mcp.attach_window(key);
    entity.update(cx, |controller, cx| {
        controller.window_key = key;
        let host = controller.mcp.clone();
        cx.on_release(move |_, _| {
            host.detach_window(key);
            crate::alert::unregister_host(key);
        })
        .detach();
    });
    let weak = entity.downgrade();
    cx.spawn(async move |cx| {
        while rx.recv().await.is_ok() {
            if weak
                .update(cx, |controller, cx| controller.follow_mcp(cx))
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
}

fn restored_window_bounds(
    geometry: Option<crate::linux::session_store::StoredWindowGeometry>,
    fallback: Bounds<gpui::Pixels>,
    displays: &[crate::linux::session_store::DisplayFrame],
) -> WindowBounds {
    let geometry = geometry.and_then(|geometry| {
        crate::linux::session_store::clamp_geometry(geometry, displays)
    });
    let frame = geometry
        .map(|geometry| {
            let origin = match (geometry.x, geometry.y) {
                (Some(x), Some(y)) => gpui::point(px(x as f32), px(y as f32)),
                _ => fallback.origin,
            };
            Bounds {
                origin,
                size: size(px(geometry.width as f32), px(geometry.height as f32)),
            }
        })
        .unwrap_or(fallback);
    if geometry.is_some_and(|geometry| geometry.fullscreen) {
        WindowBounds::Fullscreen(frame)
    } else if geometry.is_some_and(|geometry| geometry.maximized) {
        WindowBounds::Maximized(frame)
    } else {
        WindowBounds::Windowed(frame)
    }
}

fn display_frames(cx: &App) -> Vec<crate::linux::session_store::DisplayFrame> {
    cx
        .displays()
        .iter()
        .map(|display| {
            let bounds = display.visible_bounds();
            crate::linux::session_store::DisplayFrame {
                x: bounds.origin.x.into(),
                y: bounds.origin.y.into(),
                width: bounds.size.width.into(),
                height: bounds.size.height.into(),
            }
        })
        .collect()
}

pub(crate) fn popout_bounds(controller: &Controller, cx: &App) -> WindowBounds {
    let fallback = Bounds::centered(None, size(px(640.), px(360.)), cx);
    let geometry = stored_window(controller, cx).and_then(|record| record.popout_geometry);
    restored_window_bounds(geometry, fallback, &display_frames(cx))
}

fn open_controller_window(
    parts: WindowParts,
    opening: Option<Pending>,
    geometry: Option<crate::linux::session_store::StoredWindowGeometry>,
    cx: &mut App,
) -> Result<AnyWindowHandle> {
    let fallback = Bounds::centered(None, size(px(1190.), px(770.)), cx);
    let displays = display_frames(cx);
    let bounds = restored_window_bounds(geometry, fallback, &displays);
    let options = WindowOptions {
        window_bounds: Some(bounds),
        app_id: Some(pm_shell::linux::APP_ID.into()),
        ..Default::default()
    };
    let entity_slot = Rc::new(RefCell::new(None));
    let opened = {
        let entity_slot = entity_slot.clone();
        let parts = parts.clone();
        pm_shell::linux::open_integrated(
            options,
            move |host, window, cx| {
                install_close_guard(host.clone(), window, cx);
                attach_window_gpu(&parts.gpu, window);
                let entity = cx.new(|cx| {
                    Controller::new(
                        parts.kernel.clone(),
                        parts.engine.clone(),
                        parts.profile.clone(),
                        parts.electron.clone(),
                        parts.mcp.clone(),
                        parts.audio.clone(),
                        host,
                        cx,
                    )
                });
                *entity_slot.borrow_mut() = Some(entity.clone());
                Rc::new(crate::session::Bridge(entity)) as Rc<dyn pm_shell::integration::Integration>
            },
            cx,
        )
    };
    let window = opened?;
    let window: AnyWindowHandle = window.into();
    let entity = entity_slot
        .borrow()
        .clone()
        .context("The editor window did not create its controller")?;
    register(&entity, window, cx);
    {
        let host = entity.read(cx).compile_alert_host.clone();
        crate::alert::register_host(
            window.window_id().as_u64(),
            entity.entity_id().as_u64(),
            host,
        );
    }
    wire_mcp_window(&entity, window, cx);
    entity.update(cx, |controller, cx| controller.initialize(opening, cx));
    Ok(window)
}

fn push_open_error(message: &str, cx: &mut App) {
    crate::error_log::shared(cx)
        .borrow_mut()
        .push("Open", message);
}

/// Opens another compile-shell editor window owned by the same kernel,
/// engine, profile and MCP host as the current one. This is the Linux form of
/// the product controller's multi-window handoff: every window has its own
/// controller and shell host, while document state remains kernel-owned.
pub fn open_in_new_window(pending: Pending, cx: &mut App) {
    // Project Library calls here while its controller is already updating.
    // The factory reads that controller for the shared kernel/profile, so it
    // must wait until the caller's update ends.
    cx.defer(move |cx| open_in_new_window_now(pending, cx));
}

fn open_in_new_window_now(pending: Pending, cx: &mut App) {
    let Some(parts) = current_parts(cx) else {
        push_open_error("No editor window is open to receive this project.", cx);
        return;
    };
    if let Err(error) = open_controller_window(parts, Some(pending), None, cx) {
        push_open_error(
            &format!("Could not open another editor window: {error:#}"),
            cx,
        );
    }
}

/// Linux has no OS tab groups in this shell; a tab handoff opens its own
/// compile-shell window instead.
pub fn open_in_new_tab(pending: Pending, _leader: u64, cx: &mut App) {
    open_in_new_window(pending, cx);
}

/// Receives `file://` URLs (for example a `.pmv` link clicked in an Agent reply)
/// and opens each project through the standard Linux open-path router.
pub fn receive(urls: Vec<String>, cx: &mut App) {
    for raw in urls {
        let path = url::Url::parse(&raw)
            .ok()
            .and_then(|url| url.to_file_path().ok())
            .unwrap_or_else(|| PathBuf::from(&raw));
        if let Err(error) = route_open_path(path, None, cx) {
            push_open_error(&error, cx);
        }
    }
}

fn activate_handle(handle: &AnyWindowHandle, token: Option<&str>, cx: &mut App) {
    let _ = handle.update(cx, |_, window, _| {
        if token.is_some_and(|token| window.activate_with_token(token)) {
            return;
        }
        window.activate();
    });
}

fn controller_matches_file(controller: &Controller, wanted: &str) -> bool {
    controller
        .path
        .as_deref()
        .is_some_and(|path| crate::linux::project::stable_file_id(path) == wanted)
        || controller.published.as_ref().is_some_and(|published| {
            published.session.as_ref().is_some_and(|session| {
                matches!(
                    &session.destination,
                    SessionDestination::File(path)
                        if crate::linux::project::stable_file_id(path) == wanted
                )
            })
        })
}

fn route_open_path(path: PathBuf, activation_token: Option<&str>, cx: &mut App) -> Result<(), String> {
    let path = crate::linux::project::absolute_file_path(&path);
    let wanted = crate::linux::project::stable_file_id(&path);
    for (controller, window) in editor_windows(cx) {
        if controller_matches_file(controller.read(cx), &wanted) {
            activate_handle(&window, activation_token, cx);
            return Ok(());
        }
    }
    for (controller, window) in editor_windows(cx) {
        let idle = {
            let controller = controller.read(cx);
            controller.session.is_none()
                && !controller.opening
                && !controller.recovery_pending
                && !controller.close_pending
        };
        if idle {
            let pending = Pending::File(path.clone());
            controller.update(cx, |controller, cx| controller.apply_pending(pending, cx));
            activate_handle(&window, activation_token, cx);
            return Ok(());
        }
    }
    let Some(parts) = current_parts(cx) else {
        return Err("No editor window is open to receive this project.".into());
    };
    let window = open_controller_window(parts, Some(Pending::File(path)), None, cx)
        .map_err(|error| format!("Could not open the project window: {error:#}"))?;
    activate_handle(&window, activation_token, cx);
    Ok(())
}

pub(crate) fn route_forwarded_now(
    request: crate::linux::instance::Request,
    cx: &mut App,
) -> std::result::Result<(), String> {
    if crate::lifecycle::quitting(cx) {
        return Err("Powermove is quitting".into());
    }
    match request.path {
        Some(path) => route_open_path(path, request.activation_token.as_deref(), cx),
        None => {
            if let Some((_, window)) = editor_windows(cx).into_iter().next() {
                activate_handle(&window, request.activation_token.as_deref(), cx);
            }
            Ok(())
        }
    }
}

fn ensure_forwarded_live(
    request: &crate::linux::instance::Request,
    phase: &str,
) -> std::result::Result<(), String> {
    if request.expired() {
        return Err(format!("The launch request expired {phase}"));
    }
    Ok(())
}

async fn route_forwarded_request(
    request: crate::linux::instance::Request,
    kernel: &KernelHandle,
    profile: &std::path::Path,
    cx: &mut gpui::AsyncApp,
) -> std::result::Result<(), String> {
    ensure_forwarded_live(&request, "before routing")?;
    if request.path.is_some() && crate::linux::project::attachment_unready(profile) {
        let retry = crate::linux::project::attachment(kernel, profile);
        let waiting = cx.background_spawn(async move { retry.wait() });
        if let Err(error) = waiting.await {
            return Err(error.to_string());
        }
        ensure_forwarded_live(&request, "while waiting for the project library")?;
    }
    cx.update(|cx| route_forwarded_now(request, cx))
}

fn stored_window(controller: &Controller, cx: &App) -> Option<crate::linux::session_store::StoredWindow> {
    let published = controller.published.as_ref()?;
    let project = match &published.session.as_ref()?.destination {
        pm_kernel::session::SessionDestination::File(path) => {
            crate::linux::session_store::StoredProject::File {
                path: crate::linux::project::absolute_file_path(path),
            }
        }
        pm_kernel::session::SessionDestination::Library(id) => {
            crate::linux::session_store::StoredProject::Library { id: id.clone() }
        }
    };
    let geometry = {
        let host = controller.host.borrow();
        let frame = if host.is_fullscreen() || host.is_maximized() {
            host.restore_frame()
        } else {
            host.frame()
        };
        let (x, y) = host
            .position()
            .map_or((None, None), |(x, y)| (Some(x), Some(y)));
        Some(crate::linux::session_store::StoredWindowGeometry {
            x,
            y,
            width: frame[2],
            height: frame[3],
            fullscreen: host.is_fullscreen(),
            maximized: host.is_maximized(),
        })
    };
    let popout_geometry = cx.try_global::<Entries>()
        .and_then(|entries| entries.windows.iter().find(|record| record.project == project))
        .and_then(|record| record.popout_geometry);
    Some(crate::linux::session_store::StoredWindow {
        project,
        geometry,
        popout_geometry,
    })
}

fn open_window_records(cx: &mut App) -> Option<Vec<crate::linux::session_store::StoredWindow>> {
    let controllers: Vec<_> = editor_windows(cx)
        .into_iter()
        .map(|(controller, _)| controller)
        .collect();
    // A restored project can take longer than the persistence timer. Saving
    // then would erase its record merely because it has not finished opening.
    if controllers.iter().any(|controller| {
        let controller = controller.read(cx);
        controller.opening
            || controller.reopening
            || controller.recovery_pending
            || controller.opening_name.is_some()
    }) {
        return None;
    }
    let mut records = Vec::new();
    for controller in controllers {
        let Some(mut record) = stored_window(controller.read(cx), cx) else { continue };
        let popout = controller.read(cx).popout.as_ref().map(|p| p.window);
        if let Some(handle) = popout
            && let Ok(geometry) = handle.update(cx, |_, window, _| {
                let bounds = window.window_bounds();
                let frame = match bounds {
                    WindowBounds::Windowed(frame) | WindowBounds::Maximized(frame) | WindowBounds::Fullscreen(frame) => frame,
                };
                let positioned = std::env::var_os("WAYLAND_DISPLAY").is_none();
                crate::linux::session_store::StoredWindowGeometry {
                    x: positioned.then(|| f32::from(frame.origin.x) as f64),
                    y: positioned.then(|| f32::from(frame.origin.y) as f64),
                    width: f32::from(frame.size.width) as f64,
                    height: f32::from(frame.size.height) as f64,
                    fullscreen: matches!(bounds, WindowBounds::Fullscreen(_)),
                    maximized: matches!(bounds, WindowBounds::Maximized(_)),
                }
            })
        {
            record.popout_geometry = Some(geometry);
        }
        records.push(record);
    }
    Some(records)
}

fn launch_openings(
    launch: Option<PathBuf>,
    records: Vec<crate::linux::session_store::StoredWindow>,
) -> Vec<(Pending, Option<crate::linux::session_store::StoredWindowGeometry>)> {
    let launch_id = launch.as_deref().map(crate::linux::project::stable_file_id);
    let mut openings = Vec::new();
    if let Some(path) = launch {
        let geometry = records.iter().find_map(|record| match &record.project {
            crate::linux::session_store::StoredProject::File { path: stored }
                if launch_id.as_deref()
                    == Some(crate::linux::project::stable_file_id(stored).as_str()) =>
            {
                record.geometry
            }
            _ => None,
        });
        openings.push((Pending::File(path), geometry));
    }
    for record in records {
        let geometry = record.geometry;
        let pending = match record.project {
            crate::linux::session_store::StoredProject::File { path } => {
                if launch_id.as_deref()
                    == Some(crate::linux::project::stable_file_id(&path).as_str())
                {
                    continue;
                }
                Pending::File(path)
            }
            crate::linux::session_store::StoredProject::Library { id } => Pending::Library(id),
        };
        openings.push((pending, geometry));
    }
    openings
}

fn parse_args(args: &[OsString]) -> Result<(Option<PathBuf>, Option<PathBuf>)> {
    let mut args = args.iter();
    let mut profile = None;
    let mut path = None;
    while let Some(arg) = args.next() {
        if arg == "--profile" {
            profile = Some(PathBuf::from(
                args.next().context("--profile needs a directory")?,
            ));
        } else if arg.as_encoded_bytes().starts_with(b"--") || path.is_some() {
            bail!("Use powermove-native --help for supported arguments");
        } else {
            path = Some(crate::linux::entry::launch_path(arg)?);
        }
    }
    Ok((profile, path))
}

fn should_onboard(
    profile: &std::path::Path,
    custom_profile: bool,
    opening: Option<&Pending>,
) -> bool {
    !custom_profile && opening.is_none() && !pm_first_launch::onboarding_completed(profile)
}

/// Starts the shipping Linux application on the real session controller.
/// Argument handling, profile isolation, kernel/MCP startup and the instance
/// socket remain the Linux platform seam; project windows themselves are the
/// same controller/shell integration the compile closure proved.
pub fn run() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    #[cfg(debug_assertions)]
    if args.len() == 1 && args[0] == "--acceptance-keyboard" {
        return acceptance::run();
    }
    if args.first().is_some_and(|arg| arg == "--engine-job") {
        return pm_engine_service::jobs::run_child();
    }
    if let Some(launch) = crate::linux::mcp_host::parse(&args)? {
        return crate::linux::mcp_host::run(launch);
    }
    if args.first().is_some_and(|arg| arg == "--help") {
        println!(
            "Usage: powermove-native [--profile DIRECTORY] [PROJECT.pmv]\n       powermove-native --export PROJECT.pmv OUTPUT.mp4|OUTPUT.png\n       powermove-native --powermove-mcp [--profile ABSOLUTE_DIRECTORY]"
        );
        return Ok(());
    }
    if args.first().is_some_and(|arg| arg == "--export") {
        ensure!(
            args.len() == 3,
            "Usage: powermove-native --export PROJECT.pmv OUTPUT.mp4|OUTPUT.png"
        );
        let out = crate::linux::engine::export_file(args[1].as_ref(), PathBuf::from(&args[2]))?;
        println!("{}", out.display());
        return Ok(());
    }

    let (profile, path) = parse_args(&args)?;
    let custom_profile = profile.is_some();
    let profile = crate::linux::project::resolve(profile)?;
    std::fs::create_dir_all(&profile)?;
    let activation_token = std::env::var("XDG_ACTIVATION_TOKEN")
        .ok()
        .filter(|token| !token.is_empty());
    let primary = match crate::linux::instance::claim_or_forward(
        &profile,
        path.as_deref(),
        activation_token.as_deref(),
    )? {
        crate::linux::instance::Claim::Primary(primary) => primary,
        crate::linux::instance::Claim::Secondary => return Ok(()),
    };
    crate::transcription::install(&profile);
    pm_builtins::speech::migrate(false);
    crate::linux::entry::start_backup_maintenance(&profile);
    let window_records = crate::linux::session_store::load(&profile);

    let fonts = crate::linux::engine::Fonts::start()?;
    let kernel_startup = crate::bootstrap::start_kernel(&profile, Some(fonts.kernel()), |_| {});
    let audio = pm_engine_service::linux_audio::Audio::new()?;
    let controller_audio = audio.clone();
    let mut host = LinuxEngineHost::transport_with_audio(fonts.render(), audio)?;
    host.share_activity(Default::default());
    let gpu_engine = Arc::new(host);
    let engine: Arc<dyn EngineHost> = gpu_engine.clone();
    let (bridge, bridge_calls) = crate::panel_bridge::channel();
    let bootstrap = crate::bootstrap::finish(
        kernel_startup,
        profile.join("exports"),
        engine,
        |engine, tools| {
            tools.connect_engine(engine.clone());
            tools.automation.lock().unwrap().surfaces = Some(Arc::new(bridge.clone()));
            Ok(())
        },
        |_| {},
    )?;
    let activity = bootstrap.engine.export_activity();
    crate::transcripts::install(
        &profile,
        Box::new(move || activity.busy() || crate::export_coordinator::exporting()),
    );
    bootstrap.tools.automation.lock().unwrap().speech =
        Some(crate::agent_speech::AgentSpeech::new(
            bootstrap.mcp_host.kernel.clone(),
            bootstrap.mcp_host.profile.clone(),
        ));
    let actor = bootstrap.actor;
    let kernel = actor.handle();
    let keymap = crate::shortcuts::stored(&kernel.state());
    pm_shell::keymap::set_user(&keymap.bindings);
    pm_shell::keymap::set_current(pm_shell::keymap::effective(&keymap));
    let mcp_host = bootstrap.mcp_host;
    let mcp_tools = bootstrap.tools;
    let engine = bootstrap.engine;
    let electron = None;

    let mcp_server = Arc::new(std::sync::Mutex::new(None));
    {
        let attachment = crate::linux::project::attachment(&kernel, &profile);
        let server_out = mcp_server.clone();
        let tools = mcp_tools.clone();
        let server_profile = profile.clone();
        std::thread::Builder::new()
            .name("powermove-mcp-server".into())
            .spawn(move || {
                crate::linux::entry::mcp_server_worker(
                    attachment,
                    server_profile,
                    tools,
                    server_out,
                )
            })
            .context("Could not start the MCP server worker")?;
    }
    pm_shell::input::on_input(pm_engine_service::jobs::note_input);
    let instance_receive = crate::linux::instance::route_listener(primary.receiver())?;
    let window_error = Rc::new(RefCell::new(None));
    let launch = pm_shell::linux::run({
        let kernel = kernel.clone();
        let profile = profile.clone();
        let mcp_host = mcp_host.clone();
        let error_out = window_error.clone();
        let window_records = window_records.clone();
        move |cx: &mut App| {
            static UI_FONT_INTER: &[u8] =
                include_bytes!("../../assets/fonts/InterVariable.ttf");
            if let Err(error) = cx
                .text_system()
                .add_fonts(vec![std::borrow::Cow::Borrowed(UI_FONT_INTER)])
            {
                eprintln!("powermove: could not register bundled Inter font: {error:#}");
            }
            cx.observe_keystrokes(|_, _, _| pm_engine_service::jobs::note_input())
                .detach();
            cx.set_gpu_requirements(Box::new(
                crate::linux::engine::preview_device_requirements(),
            ));
            crate::error_log::persist(&profile, cx);
            crate::notifications::install(cx);
            crate::cloud::init(&profile, cx);
            crate::storage::install_cleanup(profile.clone(), cx);
            {
                cx.default_global::<Entries>().windows = window_records.clone();
                let session_profile = profile.clone();
                let mut last = window_records.clone();
                cx.spawn(async move |cx| {
                    loop {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(500))
                            .await;
                        if let Some(records) = cx.update(|cx| open_window_records(cx))
                            && records != last
                        {
                            let profile = session_profile.clone();
                            let pending = records.clone();
                            let saved = cx.background_spawn(async move {
                                crate::linux::session_store::save(&profile, &pending)
                            }).await;
                            if let Err(error) = saved {
                                eprintln!("powermove: could not persist window session: {error:#}");
                                continue;
                            }
                            cx.update(|cx| cx.default_global::<Entries>().windows = records.clone());
                            last = records;
                        }
                    }
                })
                .detach();
            }
            cx.default_global::<Entries>().engine = Some(gpu_engine.clone());
            let windows = cx.default_global::<Entries>().bridge_windows.clone();
            crate::panel_bridge::serve(bridge_calls.clone(), windows, cx);
            {
                let instance_kernel = kernel.clone();
                let instance_profile = profile.clone();
                cx.spawn(async move |cx| {
                    while let Ok((request, ack)) = instance_receive.recv().await {
                        let kernel = instance_kernel.clone();
                        let profile = instance_profile.clone();
                        cx.spawn(async move |cx| {
                            let result =
                                route_forwarded_request(request, &kernel, &profile, cx).await;
                            let _ = ack.send(result);
                        })
                        .detach();
                    }
                })
                .detach();
            }
            let parts = WindowParts {
                kernel: kernel.clone(),
                engine: engine.clone(),
                gpu: Some(gpu_engine.clone()),
                profile: profile.clone(),
                electron: electron.clone(),
                mcp: mcp_host.clone(),
                audio: Some(controller_audio.clone()),
            };
            let mut openings = launch_openings(path.clone(), window_records.clone()).into_iter();
            let (opening, geometry) = match openings.next() {
                Some((opening, geometry)) => (Some(opening), geometry),
                None => (None, None),
            };
            let onboard = should_onboard(&profile, custom_profile, opening.as_ref());
            match open_controller_window(parts.clone(), opening, geometry, cx) {
                Ok(handle) => {
                    let _ = handle.update(cx, |_, window, cx| {
                        crate::telemetry::install(&profile, custom_profile, window, cx);
                    });
                    if onboard {
                        let flow = crate::first_run::Flow::new(profile.clone(), true);
                        if let Err(error) = crate::first_run::open(
                            Rc::new(RefCell::new(flow)),
                            pm_shell::scale().clone(),
                            kernel.clone(),
                            cx,
                        ) {
                            push_open_error(&format!("Could not open Welcome: {error:#}"), cx);
                        }
                    }
                }
                Err(problem) => {
                    *error_out.borrow_mut() = Some(problem);
                    cx.quit();
                    return;
                }
            }
            for (opening, geometry) in openings {
                if let Err(error) =
                    open_controller_window(parts.clone(), Some(opening), geometry, cx)
                {
                    push_open_error(
                        &format!("Could not restore an editor window: {error:#}"),
                        cx,
                    );
                }
            }
        }
    });
    drop(primary);
    pollster::block_on(crate::error_log::session_ended(false));
    actor.shutdown();
    pm_telemetry::quit(launch.is_ok() && window_error.borrow().is_none());
    launch?;
    if let Some(error) = window_error.borrow_mut().take() {
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn welcome_only_on_normal_launch_before_completion() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path();
        assert!(super::should_onboard(profile, false, None));
        assert!(!super::should_onboard(profile, true, None));
        for opening in [
            super::Pending::File(profile.join("source.pmv")),
            super::Pending::Library("restored".into()),
        ] {
            assert!(!super::should_onboard(profile, false, Some(&opening)));
        }
        crate::first_run_plan::write_marker(profile, &serde_json::json!({})).unwrap();
        assert!(!super::should_onboard(profile, false, None));
    }

    #[test]
    fn launch_restore_deduplicates_the_launched_file_and_keeps_its_geometry() {
        let launched = PathBuf::from("/tmp/pm-c27d-launched.pmv");
        let other = PathBuf::from("/tmp/pm-c27d-other.pmv");
        let geometry = crate::linux::session_store::StoredWindowGeometry {
            x: None,
            y: None,
            width: 1200.,
            height: 800.,
            fullscreen: false,
            maximized: true,
        };
        let openings = launch_openings(
            Some(launched.clone()),
            vec![
                crate::linux::session_store::StoredWindow {
                    project: crate::linux::session_store::StoredProject::File {
                        path: launched,
                    },
                    geometry: Some(geometry),
                    popout_geometry: None,
                },
                crate::linux::session_store::StoredWindow {
                    project: crate::linux::session_store::StoredProject::File { path: other },
                    geometry: None,
                    popout_geometry: None,
                },
            ],
        );
        assert_eq!(openings.len(), 2);
        assert!(matches!(openings[0].0, Pending::File(_)));
        assert_eq!(openings[0].1, Some(geometry));
        assert!(matches!(openings[1].0, Pending::File(_)));
        assert_eq!(openings[1].1, None);
    }
}
