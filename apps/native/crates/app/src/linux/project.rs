use anyhow::{Context, Result};
use pm_kernel::{
    KernelHandle,
    locks::OpenDecision,
    persistence::DiskFormat,
    session::{ShellCall, ShellReply},
};
use pm_model::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, OnceLock},
};

pub fn resolve(override_profile: Option<PathBuf>) -> Result<PathBuf> {
    match override_profile {
        Some(profile) => Ok(profile),
        None => Ok(pm_paths::data_dir("powermove")
            .context("Set XDG_DATA_HOME or HOME to use the editor")?
            .join("native")),
    }
}

fn attach_once(kernel: &KernelHandle, profile: &Path) -> Result<(), String> {
    match kernel
        .shell(ShellCall::AttachLibrary {
            profile: profile.to_owned(),
            format: DiskFormat::V1_3,
            electron_profile: None,
        })
        .wait()
    {
        Some(Ok(ShellReply::Library(OpenDecision::Writable))) => Ok(()),
        Some(Ok(_)) => Err("The profile is in use or read-only".to_owned()),
        Some(Err(error)) => Err(error.to_string()),
        None => Err("The project service stopped".to_owned()),
    }
}

/// A headless `--powermove-mcp` process can hold the library before the GUI
/// starts. Ask it to hand off through the authenticated MCP descriptor, then
/// retry briefly; a lock held by anything else still refuses to attach.
fn attach_with_handoff(kernel: &KernelHandle, profile: &Path) -> Result<(), String> {
    let first = match attach_once(kernel, profile) {
        Ok(()) => return Ok(()),
        Err(error) => error,
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
    loop {
        match pm_mcp::transport::request_headless_handoff(
            profile,
            std::time::Duration::from_secs(5),
        ) {
            Ok(pm_mcp::transport::HandoffOutcome::HandedOff) => {
                let retry_deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                loop {
                    match attach_once(kernel, profile) {
                        Ok(()) => return Ok(()),
                        Err(_) if std::time::Instant::now() < retry_deadline => {
                            std::thread::sleep(std::time::Duration::from_millis(25));
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
            Ok(pm_mcp::transport::HandoffOutcome::NoHeadlessHost) => {
                if attach_once(kernel, profile).is_ok() {
                    return Ok(());
                }
                if std::time::Instant::now() >= deadline {
                    return Err(first);
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(_) => return Err(first),
        }
    }
}

#[derive(Clone)]
pub struct Attachment {
    state: Arc<(Mutex<AttachmentState>, Condvar)>,
}

enum AttachmentState {
    Pending,
    Ready,
    Failed(String),
}

static ATTACHMENTS: OnceLock<Mutex<HashMap<PathBuf, Attachment>>> = OnceLock::new();

impl Attachment {
    fn attempt(
        kernel: KernelHandle,
        profile: PathBuf,
        state: Arc<(Mutex<AttachmentState>, Condvar)>,
    ) {
        std::thread::Builder::new()
            .name("powermove-library-attach".into())
            .spawn(move || {
                let result = attach_with_handoff(&kernel, &profile);
                let (lock, ready) = &*state;
                *lock.lock().expect("attachment") = match result {
                    Ok(()) => AttachmentState::Ready,
                    Err(error) => AttachmentState::Failed(error),
                };
                ready.notify_all();
            })
            .expect("the library attachment thread starts");
    }

    fn start(kernel: KernelHandle, profile: PathBuf) -> Self {
        let state = Arc::new((Mutex::new(AttachmentState::Pending), Condvar::new()));
        Self::attempt(kernel, profile, state.clone());
        Self { state }
    }

    fn retry_if_failed(&self, kernel: &KernelHandle, profile: &Path) {
        {
            let (lock, _) = &*self.state;
            let mut state = lock.lock().expect("attachment");
            if !matches!(*state, AttachmentState::Failed(_)) {
                return;
            }
            *state = AttachmentState::Pending;
        }
        Self::attempt(kernel.clone(), profile.to_path_buf(), self.state.clone());
    }

    pub fn wait(&self) -> Result<()> {
        let (lock, ready) = &*self.state;
        let mut state = lock.lock().expect("attachment");
        loop {
            match &*state {
                AttachmentState::Ready => return Ok(()),
                AttachmentState::Failed(error) => anyhow::bail!("{error}"),
                AttachmentState::Pending => {
                    state = ready.wait(state).expect("attachment");
                }
            }
        }
    }

    fn ready(&self) -> bool {
        let (lock, _) = &*self.state;
        matches!(*lock.lock().expect("attachment"), AttachmentState::Ready)
    }
}

pub fn attachment_unready(profile: &Path) -> bool {
    ATTACHMENTS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .expect("attachments")
        .get(profile)
        .is_some_and(|attachment| !attachment.ready())
}

pub fn attachment(kernel: &KernelHandle, profile: &Path) -> Attachment {
    let attachments = ATTACHMENTS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut attachments = attachments.lock().expect("attachments");
    if let Some(attachment) = attachments.get(profile).cloned() {
        drop(attachments);
        attachment.retry_if_failed(kernel, profile);
        return attachment;
    }
    let attachment = Attachment::start(kernel.clone(), profile.to_path_buf());
    attachments.insert(profile.to_path_buf(), attachment.clone());
    attachment
}

pub fn new_project() -> Value {
    pm_model::json::parse(
        r##"{"name":"Untitled","compId":"main","compName":"Composition","w":1280,"h":720,"fps":30,"dur":5,"bg":"#22242B","work":[0,5],"layers":[],"assets":{},"comps":{}}"##,
    ).expect("the default project is valid JSON")
}

pub fn absolute_file_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };
    canonicalish(&absolute)
}

pub fn stable_file_id(path: &Path) -> String {
    let canonical = absolute_file_path(path);
    let bytes = canonical.as_os_str().as_encoded_bytes();
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("P-file-{hash:016x}")
}

fn trailing_directory_syntax(path: &Path) -> Option<&'static str> {
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.ends_with(b"/.") {
        Some("/.")
    } else if bytes.ends_with(b"/") {
        Some("/")
    } else {
        None
    }
}

fn restore_trailing_directory_syntax(path: PathBuf, trailing: Option<&str>) -> PathBuf {
    let Some(trailing) = trailing else {
        return path;
    };
    if path
        .as_os_str()
        .as_encoded_bytes()
        .ends_with(trailing.as_bytes())
    {
        return path;
    }
    let mut out = path.into_os_string();
    out.push(trailing);
    PathBuf::from(out)
}

fn canonicalish(path: &Path) -> PathBuf {
    if let Ok(canonical) = path.canonicalize() {
        return canonical;
    }
    let trailing = trailing_directory_syntax(path);
    let mut ancestor = path.to_path_buf();
    let mut suffix = Vec::new();
    loop {
        if let Ok(canonical) = ancestor.canonicalize() {
            let mut out = canonical;
            for part in suffix.iter().rev() {
                out.push(part);
            }
            return restore_trailing_directory_syntax(out, trailing);
        }
        let Some(part) = ancestor.file_name().map(std::ffi::OsStr::to_os_string) else {
            return path.to_path_buf();
        };
        suffix.push(part);
        if !ancestor.pop() {
            return path.to_path_buf();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_paths_resolve_symlinked_ancestors_without_collapsing_dotdot() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let work = base.join("work");
        let elsewhere = base.join("elsewhere");
        let target = elsewhere.join("target");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let link = work.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let missing = work.join("link").join("..").join("missing.pmv");
        assert_eq!(
            absolute_file_path(&missing),
            elsewhere.canonicalize().unwrap().join("missing.pmv")
        );

        std::fs::remove_dir_all(&target).unwrap();
        let unresolved = absolute_file_path(&missing);
        assert!(unresolved.ends_with(missing.strip_prefix(base).unwrap()));
        assert!(unresolved.to_string_lossy().contains("link/.."));
    }

    #[test]
    fn a_failed_attachment_retries_after_the_profile_lock_clears() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let profile = base.join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        let blocker = pm_kernel::persistence::LibraryWriter::open(&profile, DiskFormat::V1_3, None)
            .unwrap_or_else(|decision| panic!("profile lock fixture opens: {decision:?}"));
        let actor = pm_kernel::KernelActor::spawn(Default::default());
        let kernel = actor.handle();

        let first = attachment(&kernel, &profile);
        assert!(first.wait().is_err());
        assert!(attachment_unready(&profile));

        drop(blocker);
        let retry = attachment(&kernel, &profile);
        retry.wait().unwrap();
        assert!(!attachment_unready(&profile));

        actor.shutdown();
    }

    #[test]
    fn fallback_normalization_preserves_trailing_directory_syntax() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let canonical = base.canonicalize().unwrap();
        let dir = base.join("dir");
        let mut slash = dir.into_os_string();
        slash.push("/");
        let slash = PathBuf::from(slash);
        let mut dot = base.join("dir").into_os_string();
        dot.push("/.");
        let dot = PathBuf::from(dot);

        let mut expected_slash = canonical.join("dir").into_os_string();
        expected_slash.push("/");
        assert_eq!(
            absolute_file_path(&slash).as_os_str(),
            expected_slash.as_os_str()
        );
        let mut expected_dot = canonical.join("dir").into_os_string();
        expected_dot.push("/.");
        assert_eq!(
            absolute_file_path(&dot).as_os_str(),
            expected_dot.as_os_str()
        );

        let file = base.join("missing").join("file");
        let normalized = absolute_file_path(&file);
        assert_eq!(normalized, canonical.join("missing").join("file"));
        assert!(!normalized.as_os_str().as_encoded_bytes().ends_with(b"/"));
    }

    #[test]
    fn file_project_ids_are_stable_for_equivalent_paths() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let file = base.join("project.pmv");
        std::fs::write(&file, b"project").unwrap();
        let direct = stable_file_id(&file);
        let indirect = stable_file_id(
            &base
                .join("..")
                .join(base.file_name().unwrap())
                .join("project.pmv"),
        );
        assert_eq!(direct, indirect);
        let link = base.join("linked.pmv");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert_eq!(direct, stable_file_id(&link));
        assert!(direct.starts_with("P-file-"));
    }
}
