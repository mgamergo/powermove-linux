use anyhow::{Context, Result, bail};
use pm_kernel::{
    Call, Caller, Command, KernelHandle, LayerCommand, Published,
    Request, WriteBody,
    commands::layers::AddLayer,
    locks::OpenDecision,
    persistence::DiskFormat,
    session::{CloseExpectation, SessionHandle, SessionSource, ShellCall, ShellReply},
};
use pm_model::{Map, Value};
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

#[cfg(test)]
mod resolve_tests {
    #[test]
    fn an_explicit_profile_override_wins_without_reading_xdg() {
        let profile = std::path::PathBuf::from("/throwaway/powermove-profile");
        assert_eq!(super::resolve(Some(profile.clone())).unwrap(), profile);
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

    fn failure(&self) -> Option<String> {
        let (lock, _) = &*self.state;
        match &*lock.lock().expect("attachment") {
            AttachmentState::Failed(error) => Some(error.clone()),
            _ => None,
        }
    }

    fn ready(&self) -> bool {
        let (lock, _) = &*self.state;
        matches!(*lock.lock().expect("attachment"), AttachmentState::Ready)
    }
}

pub fn attachment_failure(profile: &Path) -> Option<String> {
    ATTACHMENTS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .expect("attachments")
        .get(profile)
        .and_then(Attachment::failure)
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

pub async fn shell(kernel: &KernelHandle, call: ShellCall) -> Result<ShellReply> {
    let call = match call {
        ShellCall::SaveAs {
            session,
            path,
            replace,
        } => ShellCall::SaveAs {
            session,
            path: absolute_file_path(&path),
            replace,
        },
        call => call,
    };
    Ok(kernel
        .shell(call)
        .await
        .context("The project service stopped")??)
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectIdentity {
    File(String),
    Library(String),
}

pub fn source_identity(source: &SessionSource) -> Option<ProjectIdentity> {
    match source {
        SessionSource::File(path) => Some(ProjectIdentity::File(stable_file_id(path))),
        SessionSource::Library { project, .. } => {
            Some(ProjectIdentity::Library(project.clone()))
        }
        SessionSource::New(_) => None,
    }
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

fn metadata_file_path(meta: &Value) -> Option<PathBuf> {
    Some(PathBuf::from(
        meta.get("file")?.get("path")?.as_str()?,
    ))
}

fn same_file_path(left: &Path, right: &Path) -> bool {
    left == right || absolute_file_path(left) == absolute_file_path(right)
}

struct LibraryFileEntry {
    id: String,
    recorded: PathBuf,
}

fn library_file_entry(profile: &Path, path: &Path) -> Option<LibraryFileEntry> {
    let store = pm_kernel::library::LibraryStore::open(profile);
    for row in store.projects().ok()? {
        let Some(meta) = store
            .read(&format!("projectMeta.{}", row.id))
            .ok()
            .flatten()
        else {
            continue;
        };
        let Some(recorded) = metadata_file_path(&meta) else {
            continue;
        };
        if same_file_path(&recorded, path) {
            return Some(LibraryFileEntry {
                id: row.id,
                recorded,
            });
        }
    }
    None
}

pub fn library_project_file(profile: &Path, project: &str) -> Option<PathBuf> {
    let store = pm_kernel::library::LibraryStore::open(profile);
    let meta = store.read(&format!("projectMeta.{project}")).ok()??;
    let path = metadata_file_path(&meta)?;
    let backing = store.dir().parent()?.join("recovery-files");
    let has_body =
        path.starts_with(backing) && store.read(&format!("project.{project}")).ok()?.is_some();
    (!has_body).then_some(path)
}

fn id_available_for_file(
    store: &pm_kernel::library::LibraryStore,
    id: &str,
    path: &Path,
) -> bool {
    let meta = store.read(&format!("projectMeta.{id}")).ok().flatten();
    if let Some(recorded) = meta.as_ref().and_then(metadata_file_path) {
        return same_file_path(&recorded, path);
    }
    !store.dir().join(format!("project.{id}.json")).exists()
}

struct FileOpen {
    id: String,
    path: PathBuf,
}

fn file_open(profile: &Path, path: &Path) -> FileOpen {
    let directory_ended = trailing_directory_syntax(path).is_some();
    let path = absolute_file_path(path);
    if !directory_ended
        && let Some(entry) = library_file_entry(profile, &path)
    {
        return FileOpen {
            id: entry.id,
            path: entry.recorded,
        };
    }
    let store = pm_kernel::library::LibraryStore::open(profile);
    let stable = stable_file_id(&path);
    if id_available_for_file(&store, &stable, &path) {
        return FileOpen { id: stable, path };
    }
    for suffix in 1u32.. {
        let candidate = format!("{stable}-o{suffix}");
        if id_available_for_file(&store, &candidate, &path) {
            return FileOpen {
                id: candidate,
                path,
            };
        }
    }
    unreachable!("a finite project id suffix is always available")
}

pub async fn open(
    kernel: &KernelHandle,
    profile: &Path,
    source: SessionSource,
) -> Result<(SessionHandle, Arc<Published>, Option<String>)> {
    let (id, source) = match source {
        SessionSource::File(path) => {
            let open = file_open(profile, &path);
            (open.id, SessionSource::File(open.path))
        }
        SessionSource::Library { ref project, .. } => (project.clone(), source),
        SessionSource::New(ref value) => {
            let id = value
                .get("id")
                .and_then(pm_model::Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| pm_kernel::new_id("P"));
            (id, source)
        }
    };
    match shell(
        kernel,
        ShellCall::Open {
            id,
            source,
            electron_profile: None,
        },
    )
    .await?
    {
        ShellReply::Opened {
            session, decision, ..
        } => {
            let published = kernel
                .published(&session.project)
                .context("The project was not published")?;
            let notice = match decision {
                OpenDecision::AsCopy(reason) => {
                    Some(format!("Opened as a library copy ({reason:?})"))
                }
                OpenDecision::Writable => None,
            };
            Ok((session, published, notice))
        }
        _ => bail!("The project could not be opened"),
    }
}

pub async fn recent(kernel: &KernelHandle) -> Result<Vec<(String, String)>> {
    match shell(kernel, ShellCall::Recent).await? {
        ShellReply::Recent(rows) => Ok(rows
            .iter()
            .filter_map(|row| {
                Some((
                    row.get("id")?.as_str()?.into(),
                    row.get("name")
                        .and_then(|name| name.as_str())
                        .unwrap_or("Untitled")
                        .into(),
                ))
            })
            .collect()),
        _ => bail!("Recent projects did not load"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseOutcome {
    Closed,
    Mismatch,
}

pub async fn close(
    kernel: &KernelHandle,
    session: SessionHandle,
    discard: bool,
    expectation: Option<CloseExpectation>,
) -> Result<CloseOutcome> {
    let call = if let Some(expectation) = expectation {
        ShellCall::CloseIf {
            session,
            expectation,
        }
    } else if discard {
        ShellCall::DiscardClose(session)
    } else {
        ShellCall::Close(session)
    };
    match shell(kernel, call).await? {
        ShellReply::Closed { .. } => Ok(CloseOutcome::Closed),
        ShellReply::CloseMismatch if expectation.is_some() => Ok(CloseOutcome::Mismatch),
        _ => bail!("The project did not close"),
    }
}

pub fn transaction(published: &Published, label: &str, commands: Vec<Command>) -> Request {
    Request::new(
        Caller::native(),
        Call::Transact {
            label: Some(label.to_owned()),
            body: WriteBody::Commands(commands),
            expected_revision: Some(published.revision()),
        },
    )
    .with_document(published.snapshot.doc_id)
}

pub fn add_layer(
    kind: &str,
    name: Option<String>,
    time: f64,
    duration: Option<f64>,
    content: Map,
) -> (String, Command) {
    let id = pm_kernel::new_id("L");
    let command = LayerCommand::Add(Box::new(AddLayer {
        id: id.clone(),
        layer_type: kind.into(),
        comp: None,
        name,
        from: None,
        duration,
        content,
        properties: Map::new(),
        color: None,
        index: None,
        parent: None,
        blend: None,
        motion_blur: None,
        visible: None,
        shy: None,
        collapsed: None,
        track: None,
        time,
    }));
    (id, command.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_paths_resolve_symlinked_ancestors_without_collapsing_dotdot() {
        let base = std::env::temp_dir().join(format!(
            "pm-a8-canonicalish-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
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
        assert!(unresolved.ends_with(missing.strip_prefix(&base).unwrap()));
        assert!(unresolved.to_string_lossy().contains("link/.."));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn attachment_failure_reports_the_cached_failure() {
        let profile = std::env::temp_dir().join(format!(
            "pm-a8-attachment-state-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let error = "The profile is in use or read-only".to_owned();
        let attachment = Attachment {
            state: std::sync::Arc::new((
                std::sync::Mutex::new(AttachmentState::Failed(error.clone())),
                std::sync::Condvar::new(),
            )),
        };
        ATTACHMENTS
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .expect("attachments")
            .insert(profile.clone(), attachment);
        assert_eq!(attachment_failure(&profile), Some(error));
        ATTACHMENTS
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .expect("attachments")
            .remove(&profile);
        assert_eq!(attachment_failure(&profile), None);
    }

    #[test]
    fn a_failed_attachment_retries_after_the_profile_lock_clears() {
        pollster::block_on(async {
            let base = std::env::temp_dir().join(format!(
                "pm-a8-attachment-retry-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let profile = base.join("profile");
            std::fs::create_dir_all(&profile).unwrap();
            let blocker = pm_kernel::persistence::LibraryWriter::open(
                &profile,
                DiskFormat::V1_3,
                None,
            )
            .unwrap_or_else(|decision| panic!("profile lock fixture opens: {decision:?}"));
            let actor = pm_kernel::KernelActor::spawn(Default::default());
            let kernel = actor.handle();

            let first = attachment(&kernel, &profile);
            assert!(first.wait().is_err());
            assert!(attachment_failure(&profile).is_some());

            drop(blocker);
            let retry = attachment(&kernel, &profile);
            retry.wait().unwrap();
            assert_eq!(attachment_failure(&profile), None);

            let (session, _, _) = open(&kernel, &profile, SessionSource::New(new_project()))
                .await
                .unwrap();
            shell(&kernel, ShellCall::DeferClose(session)).await.unwrap();
            actor.shutdown();
            std::fs::remove_dir_all(&base).unwrap();
        });
    }

    #[test]
    fn fallback_normalization_preserves_trailing_directory_syntax() {
        let base = std::env::temp_dir().join(format!(
            "pm-a8-trailing-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();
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
        assert!(
            !normalized
                .as_os_str()
                .as_encoded_bytes()
                .ends_with(b"/")
        );
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn file_project_ids_are_stable_for_equivalent_paths() {
        let base = std::env::temp_dir().join(format!(
            "pm-a8-id-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();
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

    fn attach(kernel: &KernelHandle, profile: &Path) {
        kernel
            .shell(ShellCall::AttachLibrary {
                profile: profile.to_path_buf(),
                format: DiskFormat::V1_3,
                electron_profile: None,
            })
            .wait()
            .expect("kernel answers")
            .expect("library attaches");
    }

    fn save_new(kernel: &KernelHandle, id: &str) {
        let opened = kernel
            .shell(ShellCall::Open {
                id: id.into(),
                source: SessionSource::New(new_project()),
                electron_profile: None,
            })
            .wait()
            .expect("kernel answers")
            .expect("project opens");
        let ShellReply::Opened { session, .. } = opened else {
            panic!("project opens");
        };
        let saved = kernel
            .shell(ShellCall::Save(session))
            .wait()
            .expect("kernel answers")
            .expect("project saves");
        assert!(matches!(saved, ShellReply::Saved { .. }));
    }

    fn recent_ids(kernel: &KernelHandle) -> Vec<String> {
        let recent = kernel
            .shell(ShellCall::Recent)
            .wait()
            .expect("kernel answers")
            .expect("recent rows load");
        let ShellReply::Recent(rows) = recent else {
            panic!("recent rows load");
        };
        rows.iter()
            .filter_map(|row| row.get("id")?.as_str().map(str::to_owned))
            .collect()
    }

    #[test]
    fn save_as_moves_the_file_entry_and_reopening_the_old_file_uses_a_fresh_id() {
        pollster::block_on(async {
            let base = std::env::temp_dir().join(format!(
                "pm-a8-save-as-id-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&base).unwrap();
            let profile = base.join("profile");
            let first = base.join("first.pmv");
            let second = base.join("second.pmv");
            let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../acceptance/data/fixtures/portable-media.pmv");
            std::fs::copy(&fixture, &first).unwrap();
            let actor = pm_kernel::KernelActor::spawn(Default::default());
            let kernel = actor.handle();
            attach(&kernel, &profile);

            let (session, _, _) = open(&kernel, &profile, SessionSource::File(first.clone()))
                .await
                .unwrap();
            let original_id = session.project.clone();
            assert_eq!(original_id, stable_file_id(&first));
            let saved = shell(
                &kernel,
                ShellCall::SaveAs {
                    session: session.clone(),
                    path: second.clone(),
                    replace: false,
                },
            )
            .await
            .unwrap();
            assert!(matches!(saved, ShellReply::Saved { .. }));
            shell(&kernel, ShellCall::DeferClose(session)).await.unwrap();

            let (reopened_first, first_published, _) =
                open(&kernel, &profile, SessionSource::File(first.clone()))
                    .await
                    .unwrap();
            assert_ne!(reopened_first.project, original_id);
            assert_eq!(
                first_published
                    .session
                    .as_ref()
                    .map(|session| &session.destination),
                Some(&pm_kernel::session::SessionDestination::File(first.clone()))
            );

            let (reopened_second, _, _) =
                open(&kernel, &profile, SessionSource::File(second.clone()))
                    .await
                    .unwrap();
            assert_eq!(reopened_second.project, original_id);
            shell(&kernel, ShellCall::DeferClose(reopened_second))
                .await
                .unwrap();
            shell(&kernel, ShellCall::DeferClose(reopened_first.clone()))
                .await
                .unwrap();

            let (again_first, _, _) = open(&kernel, &profile, SessionSource::File(first.clone()))
                .await
                .unwrap();
            assert_eq!(again_first.project, reopened_first.project);
            shell(&kernel, ShellCall::DeferClose(again_first))
                .await
                .unwrap();
            actor.shutdown();
            std::fs::remove_dir_all(&base).unwrap();
        });
    }

    #[test]
    fn save_as_through_a_symlinked_folder_reopens_the_same_project() {
        pollster::block_on(async {
            let base = std::env::temp_dir().join(format!(
                "pm-a8-save-as-link-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let real = base.join("real");
            std::fs::create_dir_all(&real).unwrap();
            let link = base.join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let profile = base.join("profile");
            let actor = pm_kernel::KernelActor::spawn(Default::default());
            let kernel = actor.handle();
            attach(&kernel, &profile);

            let (session, _, _) = open(&kernel, &profile, SessionSource::New(new_project()))
                .await
                .unwrap();
            let row = session.project.clone();
            let linked = link.join("saved.pmv");
            let saved = shell(
                &kernel,
                ShellCall::SaveAs {
                    session: session.clone(),
                    path: linked.clone(),
                    replace: false,
                },
            )
            .await
            .unwrap();
            assert!(matches!(saved, ShellReply::Saved { .. }));
            let canonical = real.canonicalize().unwrap().join("saved.pmv");
            assert_eq!(
                kernel.published(&row).and_then(|published| published
                    .session
                    .as_ref()
                    .map(|session| session.destination.clone())),
                Some(pm_kernel::session::SessionDestination::File(canonical.clone()))
            );
            shell(&kernel, ShellCall::DeferClose(session)).await.unwrap();

            let (reopened_session, reopened, _) =
                open(&kernel, &profile, SessionSource::File(linked))
                    .await
                    .unwrap();
            assert_eq!(reopened_session.project, row);
            assert_eq!(
                reopened.session.as_ref().map(|session| &session.destination),
                Some(&pm_kernel::session::SessionDestination::File(canonical))
            );
            shell(&kernel, ShellCall::DeferClose(reopened_session))
                .await
                .unwrap();
            actor.shutdown();
            std::fs::remove_dir_all(&base).unwrap();
        });
    }

    #[test]
    fn legacy_symlink_file_rows_reopen_from_symlink_and_canonical_spellings() {
        pollster::block_on(async {
            let base = std::env::temp_dir().join(format!(
                "pm-a8-legacy-link-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let real = base.join("real");
            std::fs::create_dir_all(&real).unwrap();
            let link = base.join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let profile = base.join("profile");
            let actor = pm_kernel::KernelActor::spawn(Default::default());
            let kernel = actor.handle();
            attach(&kernel, &profile);

            let (session, _, _) = open(&kernel, &profile, SessionSource::New(new_project()))
                .await
                .unwrap();
            let row = session.project.clone();
            let linked = link.join("legacy.pmv");
            // Rows written before Save As was canonicalized recorded the spelling
            // the person chose, here one through a symlinked folder.
            let saved = kernel
                .shell(ShellCall::SaveAs {
                    session: session.clone(),
                    path: linked.clone(),
                    replace: false,
                })
                .wait()
                .expect("kernel answers")
                .expect("legacy save completes");
            assert!(matches!(saved, ShellReply::Saved { .. }));
            shell(&kernel, ShellCall::DeferClose(session)).await.unwrap();

            let canonical = real.canonicalize().unwrap().join("legacy.pmv");
            for spelling in [linked.clone(), canonical] {
                let (reopened_session, reopened, _) =
                    open(&kernel, &profile, SessionSource::File(spelling))
                        .await
                        .unwrap();
                assert_eq!(reopened_session.project, row);
                assert_eq!(
                    reopened.session.as_ref().map(|session| &session.destination),
                    Some(&pm_kernel::session::SessionDestination::File(
                        linked.clone()
                    ))
                );
                shell(&kernel, ShellCall::DeferClose(reopened_session))
                    .await
                    .unwrap();
            }
            for suffix in ["/", "/."] {
                let mut directory_spelling = linked.clone().into_os_string();
                directory_spelling.push(suffix);
                let result = open(
                    &kernel,
                    &profile,
                    SessionSource::File(PathBuf::from(directory_spelling)),
                )
                .await;
                assert!(
                    result.is_err(),
                    "a directory-ending file spelling must not open the recorded file"
                );
            }
            actor.shutdown();
            std::fs::remove_dir_all(&base).unwrap();
        });
    }

    #[test]
    fn library_opens_use_the_row_id_and_file_backed_destination() {
        pollster::block_on(async {
            let base = std::env::temp_dir().join(format!(
                "pm-a8-library-open-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&base).unwrap();
            let profile = base.join("profile");
            let actor = pm_kernel::KernelActor::spawn(Default::default());
            let kernel = actor.handle();
            attach(&kernel, &profile);

            let (session, _, _) = open(&kernel, &profile, SessionSource::New(new_project()))
                .await
                .unwrap();
            let row = session.project.clone();
            let file = base.join("backed.pmv");
            let saved = shell(
                &kernel,
                ShellCall::SaveAs {
                    session: session.clone(),
                    path: file.clone(),
                    replace: false,
                },
            )
            .await
            .unwrap();
            assert!(matches!(saved, ShellReply::Saved { .. }));
            assert_eq!(library_project_file(&profile, &row), Some(file.clone()));
            shell(&kernel, ShellCall::DeferClose(session)).await.unwrap();

            let (reopened_session, reopened, _) = open(
                &kernel,
                &profile,
                SessionSource::Library {
                    profile: profile.clone(),
                    project: row.clone(),
                },
            )
            .await
            .unwrap();
            assert_eq!(reopened_session.project, row);
            assert_eq!(
                reopened.session.as_ref().map(|session| &session.destination),
                Some(&pm_kernel::session::SessionDestination::File(file))
            );
            shell(&kernel, ShellCall::DeferClose(reopened_session))
                .await
                .unwrap();
            actor.shutdown();
        });
    }

    #[test]
    fn recent_projects_persist_newest_first_across_library_opens() {
        let base = std::env::temp_dir().join(format!(
            "pm-a8-recent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let actor = pm_kernel::KernelActor::spawn(Default::default());
        let kernel = actor.handle();
        attach(&kernel, &base);
        save_new(&kernel, "P-recent-a");
        save_new(&kernel, "P-recent-b");
        assert_eq!(recent_ids(&kernel)[..2], ["P-recent-b", "P-recent-a"]);
        actor.shutdown();

        let actor = pm_kernel::KernelActor::spawn(Default::default());
        let kernel = actor.handle();
        attach(&kernel, &base);
        assert_eq!(recent_ids(&kernel)[..2], ["P-recent-b", "P-recent-a"]);
        actor.shutdown();
    }
}
