//! Worker adapter. The kernel remains the only writer; LibraryStore is read-only.
use super::{controller::*, model::*};
use crate::surfaces::new_project::project_value;
use pm_kernel::{
    KernelFailure, KernelHandle,
    library::{LibraryError, LibraryStore},
    session::{SessionSource, ShellCall, ShellReply},
};
use pm_model::json::Value;
use pm_services::ServiceErrorCode;
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{Arc, mpsc},
    thread,
};

/// Telemetry emitted by the library kernel. The sink is injected so this
/// portable model does not depend on application telemetry directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KernelTelemetry {
    ProjectCreated,
}

pub type TelemetrySink = Arc<dyn Fn(KernelTelemetry) + Send + Sync>;

/// A sink for hosts/tests that do not record telemetry.
pub fn noop_telemetry() -> TelemetrySink {
    Arc::new(|_| {})
}

/// The production application's telemetry sink.
pub fn production_telemetry() -> TelemetrySink {
    Arc::new(|event| match event {
        KernelTelemetry::ProjectCreated => {
            #[cfg(target_os = "macos")]
            crate::telemetry::project_created();
        }
    })
}
/// How long a project stays in the Trash: two weeks.
pub const TRASH_RETENTION_MS: f64 = 14. * 24. * 60. * 60. * 1000.;

pub struct KernelLibraryPort {
    tx: mpsc::SyncSender<Request>,
    rx: mpsc::Receiver<Completion>,
    kernel: Option<KernelHandle>,
}
impl KernelLibraryPort {
    /// A port with no worker behind it. `activate` replaces it in place when
    /// the host first shows the library, so project windows that never show
    /// Home do not each carry a library worker.
    pub fn inactive() -> Self {
        let (tx, _requests) = mpsc::sync_channel::<Request>(1);
        let (_responses, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            kernel: None,
        }
    }

    /// Start the worker behind an inactive port. The controller already holds
    /// this port, so activation mutates it rather than replacing the controller.
    pub fn activate(
        &mut self,
        kernel: KernelHandle,
        profile: PathBuf,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> std::io::Result<()> {
        *self = Self::start(kernel, profile, wake)?;
        Ok(())
    }

    /// wake posts onto the UI executor; it must never call JS or wait for UI.
    /// No UI-thread file access, joins, or blocking sends (including Drop).
    pub fn start(
        kernel: KernelHandle,
        profile: PathBuf,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> std::io::Result<Self> {
        Self::start_with_telemetry(kernel, profile, wake, production_telemetry())
    }

    /// Start with an explicit telemetry sink. Tests and non-application hosts
    /// inject their own sink rather than depending on app telemetry.
    pub fn start_with_telemetry(
        kernel: KernelHandle,
        profile: PathBuf,
        wake: Arc<dyn Fn() + Send + Sync>,
        telemetry: TelemetrySink,
    ) -> std::io::Result<Self> {
        let (tx, requests) = mpsc::sync_channel::<Request>(16);
        let (responses, rx) = mpsc::channel();
        let worker_kernel = kernel.clone();
        thread::Builder::new()
            .name("pm-library".into())
            .spawn(move || {
                let mut service = KernelLibrary::new(worker_kernel, profile, telemetry);
                while let Ok(request) = requests.recv() {
                    let completion = Completion {
                        serial: request.serial,
                        result: service.execute(request.command),
                    };
                    if responses.send(completion).is_err() {
                        break;
                    }
                    wake();
                }
            })?;
        Ok(Self {
            tx,
            rx,
            kernel: Some(kernel),
        })
    }
}

/// The kernel call that abandons a prepared open nobody will ever present.
fn abandoned_open_call(reply: &ShellReply) -> Option<ShellCall> {
    match reply {
        ShellReply::Opened { session, .. } => Some(ShellCall::DeferClose(session.clone())),
        ShellReply::RecoveryRequired { ticket, .. } => Some(ShellCall::ForgetRecovery {
            ticket: ticket.clone(),
        }),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
impl KernelLibraryPort {
    /// Home can close while its worker has an open in flight. Keep draining the
    /// replies nobody will present so their sessions and recovery tickets do
    /// not remain windowless; ordinary loads and failed opens need no cleanup.
    pub(crate) fn abandon(mut self) {
        let Some(kernel) = self.kernel.take() else {
            return;
        };
        let (_responses, replacement) = mpsc::channel();
        let rx = std::mem::replace(&mut self.rx, replacement);
        std::thread::spawn(move || {
            while let Ok(completion) = rx.recv() {
                let call = completion
                    .result
                    .as_ref()
                    .ok()
                    .and_then(|outcome| match outcome {
                        Outcome::Opened(reply) => abandoned_open_call(reply),
                        _ => None,
                    });
                if let Some(call) = call {
                    let _ = kernel.shell(call).wait();
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_abandoned_prepared_open_is_closed_or_forgotten() {
        let session = pm_kernel::session::SessionHandle {
            project: "project".into(),
            generation: "generation".into(),
        };
        assert!(matches!(
            abandoned_open_call(&ShellReply::Opened {
                session: session.clone(),
                info: pm_kernel::OpenInfo {
                    project: session.project.clone(),
                    revision: 0,
                    base_hash: String::new(),
                    journal: None,
                    history_entries: 0,
                    history_rejected: false,
                    history_error: None,
                    extension_bundle: Default::default(),
                },
                decision: pm_kernel::locks::OpenDecision::Writable,
                recovery: pm_kernel::session::RecoveryResult::None,
            }),
            Some(ShellCall::DeferClose(abandoned)) if abandoned == session
        ));
        assert!(matches!(
            abandoned_open_call(&ShellReply::RecoveryRequired {
                ticket: "ticket".into(),
                recovery: pm_kernel::session::RecoveryResult::None,
            }),
            Some(ShellCall::ForgetRecovery { ticket }) if ticket == "ticket"
        ));
        assert!(abandoned_open_call(&ShellReply::Changed(true)).is_none());
    }
}
#[cfg(test)]
impl KernelLibraryPort {
    /// A port whose requests stay queued for the test to inspect. No worker
    /// thread or kernel IO runs behind it.
    pub(crate) fn queued() -> (Self, mpsc::Receiver<Request>) {
        let (tx, requests) = mpsc::sync_channel::<Request>(16);
        let (_responses, rx) = mpsc::channel();
        (
            Self {
                tx,
                rx,
                kernel: None,
            },
            requests,
        )
    }
}

impl LibraryPort for KernelLibraryPort {
    fn enqueue(&mut self, request: Request) -> Result<(), Failure> {
        self.tx.try_send(request).map_err(|e| match e {
            mpsc::TrySendError::Full(_) => Failure::Busy,
            mpsc::TrySendError::Disconnected(_) => Failure::Service(ServiceErrorCode::Unavailable),
        })
    }
    fn poll(&mut self) -> Option<Completion> {
        self.rx.try_recv().ok()
    }
}

/// Worker-only implementation, also usable by headless agents/tests. No
/// DocumentStore, LibraryWriter, direct disk mutation or second writer lease.
pub struct KernelLibrary {
    pub kernel: KernelHandle,
    pub profile: PathBuf,
    telemetry: TelemetrySink,
}
impl KernelLibrary {
    pub fn new(kernel: KernelHandle, profile: PathBuf, telemetry: TelemetrySink) -> Self {
        Self {
            kernel,
            profile,
            telemetry,
        }
    }

    fn emit(&self, event: KernelTelemetry) {
        (self.telemetry)(event);
    }

    fn save(&self, session: pm_kernel::session::SessionHandle) -> Result<(), Failure> {
        let file_backed = self
            .kernel
            .published(&session.project)
            .and_then(|p| {
                p.session.as_ref().map(|s| {
                    matches!(
                        s.destination,
                        pm_kernel::session::SessionDestination::File(_)
                    )
                })
            })
            .ok_or(Failure::Stale)?;
        if !file_backed {
            // The kernel's file handoff deliberately excludes library saves.
            return match self.shell(ShellCall::Save(session))? {
                ShellReply::Saved { .. } => Ok(()),
                _ => Err(Failure::Service(ServiceErrorCode::Unavailable)),
            };
        }
        let plan = self
            .kernel
            .prepare_save(session, None)
            .wait()
            .ok_or(Failure::Service(ServiceErrorCode::Unavailable))?
            .map_err(kernel_failure)?;
        // File packing and IO execute on this worker, outside the actor.
        let completion = plan.run();
        match self
            .kernel
            .finish_save(completion)
            .wait()
            .ok_or(Failure::Service(ServiceErrorCode::Unavailable))?
            .map_err(kernel_failure)?
        {
            ShellReply::Saved { .. } => Ok(()),
            _ => Err(Failure::Service(ServiceErrorCode::Unavailable)),
        }
    }
    fn shell(&self, call: ShellCall) -> Result<ShellReply, Failure> {
        self.kernel
            .shell(call)
            .wait()
            .ok_or(Failure::Service(ServiceErrorCode::Unavailable))?
            .map_err(kernel_failure)
    }
    pub fn execute(&mut self, command: Command) -> Result<Outcome, Failure> {
        match command {
            Command::Load(query) => {
                // Projects two weeks in the Trash leave it (archived, never
                // removed from disk). A failure here never hides Home.
                let cutoff = pm_kernel::locks::now_ms() as f64 - TRASH_RETENTION_MS;
                let _ = self.shell(ShellCall::ExpireTrash(cutoff));
                let snapshot = self.snapshot()?;
                let rows = query.apply(&snapshot);
                Ok(Outcome::Loaded { snapshot, rows })
            }
            Command::Open(id) => {
                validate_id(&id)?;
                if self
                    .kernel
                    .published(&id)
                    .is_some_and(|p| p.session.is_some())
                {
                    return Ok(Outcome::Focus(id));
                }
                let reply = self
                    .kernel
                    .shell(ShellCall::PrepareOpen {
                        id: id.clone(),
                        source: SessionSource::Library {
                            profile: self.profile.clone(),
                            project: id.clone(),
                        },
                        electron_profile: None,
                    })
                    .wait()
                    .ok_or(Failure::Service(ServiceErrorCode::Unavailable))?;
                // Another window opened it meanwhile: bring that window forward.
                let reply = match reply {
                    Err(KernelFailure::AlreadyOpen(_)) => return Ok(Outcome::Focus(id)),
                    other => other.map_err(kernel_failure)?,
                };
                match reply {
                    ShellReply::Opened { .. } | ShellReply::RecoveryRequired { .. } => {
                        Ok(Outcome::Opened(reply))
                    }
                    _ => Err(Failure::Service(ServiceErrorCode::Unavailable)),
                }
            }
            Command::Create(values) => {
                self.emit(KernelTelemetry::ProjectCreated);
                let id = pm_kernel::new_id("P");
                let project = project_value(&id, &values)?;
                let reply = self.shell(ShellCall::Open {
                    id,
                    source: SessionSource::New(project),
                    electron_profile: None,
                })?;
                if !matches!(reply, ShellReply::Opened { .. }) {
                    return Err(Failure::Service(ServiceErrorCode::Unavailable));
                }
                Ok(Outcome::Opened(reply))
            }
            Command::Duplicate { id, name } => {
                validate_id(&id)?;
                if name.trim().is_empty() {
                    return Err(Failure::Service(ServiceErrorCode::InvalidInput));
                }
                let new_id = pm_kernel::new_id("P");
                changed(self.shell(ShellCall::Duplicate {
                    project: id,
                    id: new_id.clone(),
                    name,
                })?)?;
                Ok(Outcome::Duplicated(new_id))
            }
            Command::Rename { id, name } => {
                validate_id(&id)?;
                if name.trim().is_empty() {
                    return Err(Failure::Service(ServiceErrorCode::InvalidInput));
                }
                // A project no window has open is renamed where it is kept,
                // without opening it.
                let Some(published) = self.kernel.published(&id).filter(|p| p.session.is_some())
                else {
                    return match self.shell(ShellCall::Rename { project: id, name })? {
                        ShellReply::Changed(true) => Ok(Outcome::Changed),
                        ShellReply::HasUnsavedWork => Err(Failure::UnsavedWork),
                        ShellReply::Changed(false) => Err(Failure::RenameByOpening),
                        _ => Err(Failure::Stale),
                    };
                };
                let session = published.session.as_ref().expect("session").handle.clone();
                let call = pm_kernel::tx::Call::Transact {
                    label: Some("Rename Project".into()),
                    body: pm_kernel::WriteBody::Commands(vec![
                        pm_kernel::commands::comps::CompCommand::Set {
                            patch: Box::new(pm_kernel::commands::comps::CompPatch {
                                name: Some(name),
                                ..Default::default()
                            }),
                        }
                        .into(),
                    ]),
                    expected_revision: Some(published.revision()),
                };
                let ack = self
                    .kernel
                    .call(
                        &id,
                        pm_kernel::tx::Request::new(pm_kernel::tx::Caller::native(), call),
                    )
                    .wait()
                    .ok_or(Failure::Service(ServiceErrorCode::Unavailable))?
                    .map_err(kernel_failure)?;
                if matches!(ack.reply, pm_kernel::tx::Reply::Throw(_)) {
                    return Err(Failure::Stale);
                }
                self.save(session)?;
                Ok(Outcome::Changed)
            }
            Command::Trash(id) => {
                validate_id(&id)?;
                if self
                    .kernel
                    .published(&id)
                    .is_some_and(|p| p.session.is_some())
                {
                    return Err(Failure::Unsupported(
                        "Kernel Trash currently refuses open projects; add safe open-session Trash without closing or losing edits.",
                    ));
                }
                changed(self.shell(ShellCall::Trash(id))?)?;
                Ok(Outcome::Changed)
            }
            Command::PutBack(id) => {
                validate_id(&id)?;
                changed(self.shell(ShellCall::Restore(id))?)?;
                Ok(Outcome::Changed)
            }
            Command::Archive(id) => {
                validate_id(&id)?;
                changed(self.shell(ShellCall::Archive(Some(vec![id])))?)?;
                Ok(Outcome::Changed)
            }
            Command::EmptyTrash => {
                self.shell(ShellCall::Archive(None))?;
                Ok(Outcome::Changed)
            }
        }
    }
    pub fn snapshot(&self) -> Result<Snapshot, Failure> {
        let ShellReply::Recent(recent) = self.shell(ShellCall::Recent)? else {
            return Err(Failure::Service(ServiceErrorCode::Unavailable));
        };
        let store = LibraryStore::open(&self.profile);
        let trash = store.trash().map_err(library_failure)?;
        let mut rows = Vec::with_capacity(recent.len() + trash.len());
        let mut recents = BTreeSet::new();
        for raw in recent {
            let unsaved_new = raw.get("unsavedNew").and_then(Value::as_bool) == Some(true);
            let row = self.row(&store, raw, false)?;
            if !unsaved_new {
                recents.insert(row.id.clone());
            }
            rows.push(row);
        }
        for entry in trash {
            rows.push(self.row(&store, entry.raw, true)?);
        }
        Ok(Snapshot { rows, recents })
    }
    fn row(&self, store: &LibraryStore, raw: Value, trashed: bool) -> Result<Row, Failure> {
        let id = raw
            .get("id")
            .and_then(Value::as_str)
            .ok_or(Failure::Service(ServiceErrorCode::InvalidData))?
            .to_owned();
        validate_id(&id)?;
        let name = raw
            .get("name")
            .and_then(Value::as_str)
            .ok_or(Failure::Service(ServiceErrorCode::InvalidData))?
            .to_owned();
        let mut row = Row {
            modified_ms: raw
                .get("at")
                .and_then(Value::as_f64)
                .filter(|n| n.is_finite() && *n >= i64::MIN as f64 && *n < i64::MAX as f64)
                .map(|n| n as i64),
            deleted_ms: raw
                .get("deletedAt")
                .and_then(Value::as_f64)
                .filter(|n| n.is_finite() && *n >= i64::MIN as f64 && *n < i64::MAX as f64)
                .map(|n| n as i64),
            summary: Some(Summary {
                thumbnail: raw.get("thumb").and_then(Value::as_str).map(str::to_owned),
                duration_seconds: number(&raw, "dur"),
                width: dimension(&raw, "w"),
                height: dimension(&raw, "h"),
                fps: number(&raw, "fps"),
            }),
            id: id.clone(),
            name,
            trashed,
            file: None,
            edited: false,
            open: false,
        };
        let meta = match store
            .read(&format!("projectMeta.{id}"))
            .map_err(library_failure)?
        {
            Some(meta) => Some(meta),
            None => store
                .read(&format!("projectState.{id}"))
                .map_err(library_failure)?,
        };
        row.file = meta
            .as_ref()
            .and_then(|m| m.get("file"))
            .and_then(|f| f.get("path"))
            .and_then(Value::as_str)
            .map(PathBuf::from);
        if let Some(published) = self.kernel.published(&id) {
            row.open = published.session.is_some();
            row.edited = published.dirty;
            row.file = published.path.clone().or(row.file);
            if let Some(root) = published.snapshot.root() {
                let v = open_summary(root);
                if let Some(name) = v.get("name").and_then(Value::as_str) {
                    row.name = name.into();
                }
                let summary = row.summary.as_mut().expect("summary");
                summary.width = dimension(&v, "w").or(summary.width);
                summary.height = dimension(&v, "h").or(summary.height);
                summary.fps = number(&v, "fps").or(summary.fps);
                summary.duration_seconds = number(&v, "dur").or(summary.duration_seconds);
            }
        }
        // A backing file inside the profile (a duplicate's recovery copy) is
        // the library's own, not a file the person saved: not shown, not revealed.
        if row
            .file
            .as_ref()
            .is_some_and(|f| f.starts_with(&self.profile))
        {
            row.file = None;
        }
        Ok(row)
    }
}
/// The realized project's `name`, `w`, `h`, `fps` and `dur` (the open
/// composition's), read in place rather than realizing the whole document.
fn open_summary(root: &pm_model::Node) -> Value {
    let comp = root
        .get("compId")
        .and_then(|id| match id.kind() {
            pm_model::NodeKind::String(s) => s.as_str(),
            _ => None,
        })
        .and_then(|id| root.get("comps")?.get(id));
    let mut m = pm_model::json::Map::new();
    if let Some(name) = root.get("name") {
        m.insert("name", name.to_value());
    }
    for k in ["w", "h", "fps", "dur"] {
        if let Some(v) = comp.and_then(|c| c.get(k)).or_else(|| root.get(k)) {
            m.insert(k, v.to_value());
        }
    }
    Value::Object(m)
}
fn number(v: &Value, key: &str) -> Option<f64> {
    v.get(key)
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite() && *n > 0.0)
}
fn dimension(v: &Value, key: &str) -> Option<u32> {
    number(v, key)
        .filter(|n| n.fract() == 0.0 && *n <= u32::MAX as f64)
        .map(|n| n as u32)
}
fn validate_id(id: &str) -> Result<(), Failure> {
    if (1..=120).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        Ok(())
    } else {
        Err(Failure::Service(ServiceErrorCode::InvalidInput))
    }
}
fn changed(reply: ShellReply) -> Result<(), Failure> {
    if matches!(reply, ShellReply::Changed(true)) {
        Ok(())
    } else {
        Err(Failure::Stale)
    }
}
fn kernel_failure(failure: KernelFailure) -> Failure {
    // KernelFailure::Storage carries diagnostic text only. Never parse it or
    // leak it to product copy. The kernel owner must add typed IO classification.
    let detail = failure.to_string();
    let code = match failure {
        KernelFailure::NoProject(_) => ServiceErrorCode::NotFound,
        _ => ServiceErrorCode::Unavailable,
    };
    Failure::Kernel { code, detail }
}
fn library_failure(error: LibraryError) -> Failure {
    Failure::Service(match error {
        LibraryError::Io(e) => match e.kind() {
            std::io::ErrorKind::NotFound => ServiceErrorCode::NotFound,
            std::io::ErrorKind::PermissionDenied => ServiceErrorCode::PermissionDenied,
            std::io::ErrorKind::StorageFull => ServiceErrorCode::DiskFull,
            _ => ServiceErrorCode::Unavailable,
        },
        LibraryError::Json { .. } => ServiceErrorCode::InvalidData,
        LibraryError::InvalidKey(_) => ServiceErrorCode::InvalidInput,
    })
}

