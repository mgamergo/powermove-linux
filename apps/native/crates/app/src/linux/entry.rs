//! Linux desktop entry points and profile bootstrap.
use super::{Editor, audio, engine, instance, project, routing};
use anyhow::{Context as _, Result, bail, ensure};
use gpui::{App, AppContext, Bounds, WindowBounds, WindowOptions, px, size};
use pm_kernel::{KernelActor, KernelConfig};
use std::{ffi::OsStr, path::PathBuf};

fn backup_maintenance(profile: &std::path::Path) {
    match pm_kernel::project_io::confirm_backup_moves(&profile.join("backups")) {
        Ok(paths) if !paths.is_empty() => {
            let paths: Vec<String> = paths
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            eprintln!(
                "Storage cleanup: {} backup(s) still await durable confirmation: {}",
                paths.len(),
                paths.join(", ")
            );
            crate::diag::line(serde_json::json!({
                "backupConfirmationPending": paths,
            }));
        }
        Ok(_) => {}
        Err(error) => eprintln!("Storage cleanup: backups could not be checked: {error}"),
    }
}

fn start_backup_maintenance(profile: &std::path::Path) {
    let profile = profile.to_owned();
    if let Err(error) = std::thread::Builder::new()
        .name("powermove-backup-maintenance".into())
        .spawn(move || backup_maintenance(&profile))
    {
        eprintln!("Storage cleanup: the backup maintenance worker did not start: {error}");
    }
}

fn launch_path(arg: &OsStr) -> Result<PathBuf> {
    let Some(text) = arg.to_str() else {
        return Ok(PathBuf::from(arg));
    };
    if text.contains("://") {
        let url = url::Url::parse(text).context("Invalid project URI")?;
        ensure!(
            url.scheme() == "file",
            "Open a local file path or file:// URI"
        );
        return url
            .to_file_path()
            .map_err(|_| anyhow::anyhow!("Invalid file:// URI"));
    }
    Ok(PathBuf::from(arg))
}

fn permanent_mcp_directory_error(error: &pm_mcp::Error) -> bool {
    if error.code == "invalid_arguments" && error.message.starts_with("Untrusted MCP directory") {
        return true;
    }
    error.code == "io_error"
        && [libc::EPERM, libc::EACCES, libc::ENOTDIR, libc::ELOOP]
            .iter()
            .any(|errno| error.message.ends_with(&format!("(os error {errno})")))
}

fn mcp_server_worker(
    attachment: project::Attachment,
    profile: std::path::PathBuf,
    tools: crate::mcp::Tools,
    server_out: std::sync::Arc<std::sync::Mutex<Option<pm_mcp::transport::LoopbackServer>>>,
) {
    let mut logged = false;
    loop {
        if attachment.wait().is_ok() {
            if server_out.lock().unwrap().is_some() {
                return;
            }
            match pm_mcp::transport::LoopbackServer::start_with(&profile, {
                let tools = tools.clone();
                move || tools.connect()
            }) {
                Ok(server) => {
                    let mut slot = server_out.lock().unwrap();
                    if slot.is_none() {
                        *slot = Some(server);
                    }
                    return;
                }
                Err(error) => {
                    if !logged {
                        eprintln!("MCP server did not start: {error}");
                        logged = true;
                    }
                    if permanent_mcp_directory_error(&error) {
                        return;
                    }
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

pub fn run() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--engine-job") {
        return pm_engine_service::jobs::run_child();
    }
    #[cfg(debug_assertions)]
    if args.len() == 1 && args[0] == "--acceptance-keyboard" {
        return super::acceptance::run();
    }
    if let Some(launch) = super::mcp_host::parse(&args)? {
        return super::mcp_host::run(launch);
    }
    if args.first().is_some_and(|arg| arg == "--help") {
        println!(
            "Usage: powermove-native [--profile DIRECTORY] [PROJECT.pmv]\n       powermove-native --export PROJECT.pmv OUTPUT.mp4|OUTPUT.png\nSet POWERMOVE_LINUX_SIMPLE_EDITOR=1 to start the simple editor."
        );
        return Ok(());
    }
    if args.first().is_some_and(|arg| arg == "--export") {
        ensure!(
            args.len() == 3,
            "Usage: powermove-native --export PROJECT.pmv OUTPUT.mp4|OUTPUT.png"
        );
        let out = engine::export_file(args[1].as_ref(), PathBuf::from(&args[2]))?;
        println!("{}", out.display());
        return Ok(());
    }

    let mut args = args.into_iter();
    let mut shared_workspace =
        std::env::var_os("POWERMOVE_LINUX_SIMPLE_EDITOR").is_none_or(|value| value != "1");
    let mut profile = None;
    let mut path = None;
    while let Some(arg) = args.next() {
        if arg == "--workspace-preview" {
            shared_workspace = true;
        } else if arg == "--profile" {
            profile = Some(PathBuf::from(
                args.next().context("--profile needs a directory")?,
            ));
        } else if arg.as_encoded_bytes().starts_with(b"--") || path.is_some() {
            bail!("Use powermove-native --help for supported arguments");
        } else {
            path = Some(launch_path(&arg)?);
        }
    }
    let profile = project::resolve(profile)?;
    crate::transcription::install(&profile);
    let path = path.as_deref().map(parse_project_argument).transpose()?;
    let activation_token = std::env::var("XDG_ACTIVATION_TOKEN")
        .ok()
        .filter(|token| !token.is_empty());
    let primary = if shared_workspace {
        match instance::claim_or_forward(&profile, path.as_deref(), activation_token.as_deref())? {
            instance::Claim::Primary(primary) => Some(primary),
            instance::Claim::Secondary => return Ok(()),
        }
    } else {
        None
    };
    start_backup_maintenance(&profile);
    let fonts = engine::Fonts::start()?;
    let kernel_startup = crate::bootstrap::start_kernel(&profile, Some(fonts.kernel()), |_| {});
    let bootstrap = crate::bootstrap::finish(
        kernel_startup,
        profile.join("exports"),
        (),
        |_, _| Ok(()),
        |_| {},
    )?;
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
    // The descriptor appears only after the library is attached, as on macOS;
    // provider stdio processes proxy to this loopback host once it exists.
    let mcp_server = std::sync::Arc::new(std::sync::Mutex::new(None));
    {
        let attachment = project::attachment(&kernel, &profile);
        let server_out = mcp_server.clone();
        let tools = mcp_tools.clone();
        let server_profile = profile.clone();
        std::thread::Builder::new()
            .name("powermove-mcp-server".into())
            .spawn(move || mcp_server_worker(attachment, server_profile, tools, server_out))
            .context("Could not start the MCP server worker")?;
    }
    pm_shell::input::on_input(pm_engine_service::jobs::note_input);
    let audio = audio::Audio::new()?;
    let mut instance_receive = None;
    if shared_workspace {
        let (instance_send, receive) = async_channel::unbounded();
        let listener = primary
            .as_ref()
            .expect("shared workspace has a primary instance")
            .receiver();
        std::thread::Builder::new()
            .name("powermove-instance".into())
            .spawn(move || {
                while let Ok((mut stream, _)) = listener.accept() {
                    match instance::receive(&mut stream) {
                        Ok(request) => {
                            let (ack, wait) = std::sync::mpsc::channel();
                            if instance_send.send_blocking((request, ack)).is_err() {
                                break;
                            }
                            let accepted = wait
                                .recv_timeout(std::time::Duration::from_secs(4))
                                .unwrap_or_else(|_| {
                                    Err("The running Powermove instance timed out".into())
                                });
                            let _ = instance::write_ack(&mut stream, accepted);
                        }
                        Err(_) => {
                            let _ = instance::write_ack(
                                &mut stream,
                                Err("The launch request was not valid".into()),
                            );
                        }
                    }
                }
            })
            .context("Could not start the instance listener")?;
        instance_receive = Some(receive);
    }
    let window_error = std::rc::Rc::new(std::cell::RefCell::new(None));
    let launch = pm_shell::linux::run({
        let fonts = fonts.render();
        let error_out = window_error.clone();
        move |cx: &mut App| {
            cx.observe_keystrokes(|_, _, _| pm_engine_service::jobs::note_input())
                .detach();
            cx.set_gpu_requirements(Box::new(engine::preview_device_requirements()));
            super::agent_clients::init(profile.clone(), cx);
            crate::error_log::persist(&profile, cx);
            crate::notifications::install(cx);
            if shared_workspace {
                cx.set_global(routing::Router::new(
                    kernel.clone(),
                    profile.clone(),
                    fonts.clone(),
                    audio.clone(),
                    mcp_host.clone(),
                ));
                cx.on_window_closed(|cx, id| routing::window_closed(id, cx))
                    .detach();
                let instance_receive = instance_receive
                    .clone()
                    .expect("shared workspace has an instance receiver");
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
            let bounds = Bounds::centered(None, size(px(1190.), px(770.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                app_id: Some(pm_shell::linux::APP_ID.into()),
                ..Default::default()
            };
            let opened = if shared_workspace {
                routing::open_initial(path, cx)
            } else {
                cx.open_window(options, |window, cx| {
                    window.set_window_title("Powermove");
                    let key = window.window_handle().window_id().as_u64();
                    let editor = cx.new(|cx| {
                        let mut editor = Editor::new(kernel, profile, fonts, audio, cx);
                        editor.set_window_key(key);
                        window.focus(&editor.focus, cx);
                        routing::install_close_interceptor(
                            window,
                            Box::new(routing::EditorProjectWindow::new(cx.entity().downgrade())),
                            cx,
                        );
                        let changes = mcp_host.attach_window(key);
                        editor.install_mcp(mcp_host.clone(), key, changes, window, cx);
                        editor.attach(path.map(pm_kernel::session::SessionSource::File), cx);
                        editor
                    });
                    editor
                })
                .map(|_| ())
            };
            if let Err(problem) = opened {
                *error_out.borrow_mut() = Some(problem);
                cx.quit();
            }
        }
    });
    pollster::block_on(crate::error_log::session_ended(false));
    actor.shutdown();
    launch?;
    if let Some(error) = window_error.borrow_mut().take() {
        return Err(error);
    }
    Ok(())
}

async fn route_forwarded_request(
    request: instance::Request,
    kernel: &pm_kernel::KernelHandle,
    profile: &std::path::Path,
    cx: &mut gpui::AsyncApp,
) -> std::result::Result<(), String> {
    ensure_forwarded_live(&request, "before routing")?;
    if request.path.is_some() && project::attachment_unready(profile) {
        let retry = project::attachment(kernel, profile);
        let waiting = cx.background_spawn(async move { retry.wait() });
        if let Err(error) = waiting.await {
            return Err(error.to_string());
        }
        ensure_forwarded_live(&request, "while waiting for the project library")?;
    }
    cx.update(|cx| {
        routing::attachment_ready(cx);
        route_forwarded_after_retry(request, |request| match request.path {
            Some(path) => routing::open_external(path, request.activation_token.as_deref(), cx),
            None => routing::activate_any(request.activation_token.as_deref(), cx),
        })
    })
}

fn ensure_forwarded_live(
    request: &instance::Request,
    phase: &str,
) -> std::result::Result<(), String> {
    if request.expired() {
        return Err(format!("The launch request expired {phase}"));
    }
    Ok(())
}

fn route_forwarded_after_retry(
    request: instance::Request,
    route: impl FnOnce(instance::Request) -> std::result::Result<(), String>,
) -> std::result::Result<(), String> {
    ensure_forwarded_live(&request, "while waiting for the project library")?;
    route(request)
}

fn route_forwarded(
    request: instance::Request,
    route: impl FnOnce(instance::Request) -> std::result::Result<(), String>,
) -> std::result::Result<(), String> {
    ensure_forwarded_live(&request, "before routing")?;
    route(request)
}

fn parse_project_argument(path: &std::path::Path) -> Result<PathBuf> {
    let text = path.to_string_lossy();
    let path = if text.starts_with("file://") {
        let url = url::Url::parse(&text).context("The file URI is not valid")?;
        url.to_file_path()
            .map_err(|_| anyhow::anyhow!("The file URI is not a local path"))?
    } else {
        PathBuf::from(path)
    };
    Ok(project::absolute_file_path(&path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_forwarded_requests_are_dropped_before_routing() {
        let expired = instance::Request {
            path: None,
            activation_token: None,
            deadline_ms: 0,
        };
        let mut routed = false;
        let result = route_forwarded(expired, |_| {
            routed = true;
            Ok(())
        });
        assert!(result.is_err());
        assert!(!routed);

        let live = instance::Request {
            path: None,
            activation_token: None,
            deadline_ms: u64::MAX,
        };
        let result = route_forwarded(live, |_| {
            routed = true;
            Ok(())
        });
        assert_eq!(result, Ok(()));
        assert!(routed);
    }

    #[test]
    fn expired_forwarded_requests_are_dropped_after_the_attachment_retry() {
        let expired = instance::Request {
            path: Some(std::path::PathBuf::from("/tmp/project.pmv")),
            activation_token: None,
            deadline_ms: 0,
        };
        let mut routed = false;
        let result = route_forwarded_after_retry(expired, |_| {
            routed = true;
            Ok(())
        });
        assert_eq!(
            result,
            Err("The launch request expired while waiting for the project library".into())
        );
        assert!(!routed);
    }

    #[test]
    fn startup_backup_maintenance_never_deletes_backups() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("backups").join("project");
        std::fs::create_dir_all(&project).unwrap();
        let backups: Vec<PathBuf> = (0..12)
            .map(|index| {
                let backup = project.join(format!("2026-10-31T23-38-05-{index:03}Z.pmv"));
                std::fs::write(&backup, b"backup").unwrap();
                backup
            })
            .collect();
        backup_maintenance(dir.path());
        assert!(backups.iter().all(|backup| backup.is_file()));
    }

    #[test]
    fn relative_project_arguments_are_absolutized_before_use() {
        let absolute = parse_project_argument(std::path::Path::new("relative.pmv")).unwrap();
        assert!(absolute.is_absolute());
        assert_eq!(
            absolute,
            project::absolute_file_path(&std::env::current_dir().unwrap().join("relative.pmv"))
        );
    }

    #[test]
    fn file_uri_project_arguments_are_absolutized_before_use() {
        let target = std::env::current_dir().unwrap().join("uri project.pmv");
        let uri = url::Url::from_file_path(&target).unwrap();
        let absolute = parse_project_argument(std::path::Path::new(uri.as_str())).unwrap();
        assert_eq!(absolute, project::absolute_file_path(&target));
    }

    #[test]
    fn permanent_mcp_directory_io_errors_are_not_retried() {
        for errno in [libc::EPERM, libc::EACCES, libc::ENOTDIR, libc::ELOOP] {
            let error = pm_mcp::Error::from(std::io::Error::from_raw_os_error(errno));
            assert!(
                permanent_mcp_directory_error(&error),
                "os error {errno} should be permanent: {error}"
            );
        }
        let retryable = pm_mcp::Error::from(std::io::Error::from_raw_os_error(libc::EAGAIN));
        assert!(!permanent_mcp_directory_error(&retryable));
    }
}

#[cfg(test)]
mod launch_path_tests {
    use super::launch_path;
    use std::{ffi::OsStr, path::PathBuf};

    #[test]
    fn launch_paths_accept_paths_and_file_uris() {
        assert_eq!(
            launch_path(OsStr::new("/tmp/example.pmv")).unwrap(),
            PathBuf::from("/tmp/example.pmv")
        );
        assert_eq!(
            launch_path(OsStr::new("file:///tmp/example%20project.pmv")).unwrap(),
            PathBuf::from("/tmp/example project.pmv")
        );
    }

    #[test]
    fn launch_paths_refuse_non_file_uris() {
        assert!(launch_path(OsStr::new("https://example.com/example.pmv")).is_err());
    }
}

#[cfg(test)]
mod mcp_tests {
    use super::*;

    #[test]
    fn mcp_listener_starts_after_a_retried_library_attachment() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        let blocker = pm_kernel::persistence::LibraryWriter::open(
            &profile,
            pm_kernel::persistence::DiskFormat::V1_3,
            None,
        )
        .unwrap_or_else(|decision| panic!("profile lock fixture opens: {decision:?}"));
        let actor = KernelActor::spawn(KernelConfig::default());
        let kernel = actor.handle();
        let attachment = project::attachment(&kernel, &profile);
        assert!(attachment.wait().is_err());

        let host = crate::mcp::Host::new(kernel.clone(), profile.clone());
        let tools = crate::mcp::Tools::new(host, profile.join("exports"));
        let server_out = std::sync::Arc::new(std::sync::Mutex::new(None));
        let worker_out = server_out.clone();
        let worker_profile = profile.clone();
        let worker = std::thread::spawn(move || {
            mcp_server_worker(attachment, worker_profile, tools, worker_out)
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(server_out.lock().unwrap().is_none());

        drop(blocker);
        let retry = project::attachment(&kernel, &profile);
        retry.wait().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while server_out.lock().unwrap().is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "MCP listener did not start after attachment retry"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if let Some(mut server) = server_out.lock().unwrap().take() {
            server.shutdown();
        }
        worker.join().unwrap();
        actor.shutdown();
    }
}
