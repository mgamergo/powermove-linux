//! Linux desktop entry points and profile bootstrap.
use super::project;
use anyhow::{Context as _, Result, bail, ensure};
#[cfg(test)]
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

pub(crate) fn start_backup_maintenance(profile: &std::path::Path) {
    let profile = profile.to_owned();
    if let Err(error) = std::thread::Builder::new()
        .name("powermove-backup-maintenance".into())
        .spawn(move || backup_maintenance(&profile))
    {
        eprintln!("Storage cleanup: the backup maintenance worker did not start: {error}");
    }
}

pub(crate) fn launch_path(arg: &OsStr) -> Result<PathBuf> {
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

pub(crate) fn mcp_server_worker(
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

pub(crate) fn parse_project_argument(path: &std::path::Path) -> Result<PathBuf> {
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
