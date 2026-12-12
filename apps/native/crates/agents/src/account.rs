//! Provider sign-in. Each runtime owns its credentials inside its isolated home;
//! Powermove only starts its login and reads who is connected. Every process runs
//! on an account worker, so reading a status never waits.
use crate::{
    Provider,
    launch::{Environment, is_valid_model_id},
    runtime::Runtime,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    time::{Duration, Instant},
};
use zeroize::{Zeroize, Zeroizing};

const REQUEST: Duration = Duration::from_secs(15);
const MODELS: Duration = Duration::from_secs(30);
const LOGIN: Duration = Duration::from_secs(600);
const DETAIL_LIMIT: usize = 500;
const KEY_LOGIN_FAILED: &str = "Codex couldn’t sign in with that API key.";
const KEY_LOGIN_CANCELLED: &str = "The API-key sign-in was cancelled.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Checking,
    /// Waiting for the user to finish in their browser.
    Connecting,
    Connected,
    Disconnected,
    Unavailable,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub state: State,
    pub email: Option<String>,
    pub plan: Option<String>,
    pub detail: Option<String>,
    /// Codex signed in with an OpenAI API key (its `account/read` says
    /// `apiKey`). Codex never hands out the key, so none is shown.
    pub api_key: bool,
    /// A sign-in URL too long to show inline; Settings offers it as a copy
    /// action instead. Never a credential.
    pub copy_url: Option<String>,
    /// The runtime's first download (sign-in fetches it): its progress, or
    /// why it stopped.
    pub download: Option<Download>,
}
impl Status {
    fn of(state: State, detail: Option<String>) -> Self {
        Self {
            state,
            email: None,
            plan: None,
            detail: detail.map(|d| d.chars().take(DETAIL_LIMIT).collect()),
            api_key: false,
            copy_url: None,
            download: None,
        }
    }
    fn downloading(download: Download, detail: String) -> Self {
        Self {
            download: Some(download),
            ..Self::of(State::Connecting, Some(detail))
        }
    }
}
/// Where a runtime's download stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Download {
    /// Received of total bytes (total when the registry says).
    Receiving {
        received: u64,
        total: Option<u64>,
    },
    Verifying,
    Installing,
    Failed(DownloadFailure),
}
impl Download {
    /// The bar's fraction, 0–1, while bytes arrive against a known total.
    pub fn fraction(self) -> Option<f64> {
        match self {
            Self::Receiving {
                received,
                total: Some(total),
            } if total > 0 => Some((received as f64 / total as f64).min(1.)),
            _ => None,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadFailure {
    Offline,
    Checksum,
    Cancelled,
    Other,
}
impl DownloadFailure {
    fn of(error: &std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::Interrupted => Self::Cancelled,
            std::io::ErrorKind::NotConnected => Self::Offline,
            std::io::ErrorKind::InvalidData => Self::Checksum,
            _ => Self::Other,
        }
    }
    /// One short line (Settings shows it under the row's title).
    pub fn message(self, runtime: &str) -> String {
        match self {
            Self::Offline => "Couldn’t connect.".into(),
            Self::Checksum => "Download failed its checksum.".into(),
            Self::Cancelled => "Download cancelled.".into(),
            Self::Other => format!("Couldn’t install {runtime}."),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    pub id: String,
    pub label: String,
    pub efforts: Vec<String>,
    /// The model the provider runs when none is chosen.
    pub default: bool,
    /// Other ids the provider accepts for this model (Claude's resolved
    /// `claude-opus-5-5` for `opus`), so a saved one still reads as its name.
    pub aliases: Vec<String>,
    /// The reasoning effort the provider runs this model at when none is
    /// chosen, when it says (Codex does; Claude Code does not).
    pub default_effort: Option<String>,
}
struct Slot {
    status: Status,
    models: Vec<Model>,
    finding_models: bool,
    worker: bool,
    /// What runs when the current worker finishes. A sign-out outranks a sign-in.
    next: Option<Job>,
    cancel: Arc<AtomicBool>,
}
pub type Opener = dyn Fn(&str) -> Result<BrowserLaunch, String> + Send + Sync;
/// A browser open whose helper may report success or failure after spawning.
pub struct BrowserLaunch {
    outcome: Option<Receiver<Result<(), String>>>,
}
impl BrowserLaunch {
    pub fn finished() -> Self {
        Self { outcome: None }
    }
    pub fn with_outcome(outcome: Receiver<Result<(), String>>) -> Self {
        Self {
            outcome: Some(outcome),
        }
    }
    fn failed(&mut self) -> bool {
        let outcome = self.outcome.as_ref().map(|outcome| outcome.try_recv());
        match outcome {
            Some(Ok(Err(_))) => {
                self.outcome = None;
                true
            }
            Some(Ok(Ok(()))) | Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.outcome = None;
                false
            }
            _ => false,
        }
    }
}
/// The browser hop, a parameter because it is the one step a test must not take.
pub fn open_in_browser(url: &str) -> Result<BrowserLaunch, String> {
    // A macOS development or lane build never opens the person's browser (a
    // provider's sign-in page included): it says what it would have opened.
    // Linux development builds do use xdg-open so the port's sign-in path can
    // be exercised; PM_NATIVE_NO_ORIGINAL still suppresses the hop.
    let mac_lane = cfg!(debug_assertions) && cfg!(target_os = "macos");
    if (mac_lane && std::env::var_os("PM_NATIVE_ALLOW_BROWSER").as_deref() != Some(std::ffi::OsStr::new("1")))
        || std::env::var_os("PM_NATIVE_NO_ORIGINAL").is_some() {
        eprintln!("Powermove (development build) would open: {url}");
        return Ok(BrowserLaunch::finished());
    }
    #[cfg(target_os = "macos")]
    let opener = "/usr/bin/open";
    #[cfg(target_os = "linux")]
    let opener = "xdg-open";
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    return Err("Opening a browser is not implemented on this platform.".into());
    #[cfg(target_os = "macos")]
    {
        Command::new(opener)
            .arg(url)
            .status()
            .map_err(|e| e.to_string())?
            .success()
            .then(BrowserLaunch::finished)
            .ok_or_else(|| "The browser could not be opened.".to_owned())
    }
    #[cfg(target_os = "linux")]
    {
        // xdg-open can remain attached to the browser it delegated to.
        // Waiting here would hold OAuth polling hostage, so only spawning is
        // synchronous; a thread reaps the helper whenever it exits.
        let mut child = Command::new(opener)
            .arg(url)
            .spawn()
            .map_err(|e| format!("The browser could not be opened: {e}"))?;
        let (send, outcome) = mpsc::channel();
        std::thread::spawn(move || {
            let result = child
                .wait()
                .map_err(|error| error.to_string())
                .and_then(|status| {
                    status
                        .success()
                        .then_some(())
                        .ok_or_else(|| format!("xdg-open exited with {status}"))
                });
            let _ = send.send(result);
        });
        Ok(BrowserLaunch::with_outcome(outcome))
    }
}
pub struct Accounts {
    environment: Environment,
    open: Arc<Opener>,
    changed: Arc<dyn Fn() + Send + Sync>,
    slots: Mutex<BTreeMap<&'static str, Slot>>,
    revision: AtomicU64,
    closed: AtomicBool,
    keys: Mutex<Keys>,
    /// Aero on the Powermove account, and the refresh that last asked.
    aero: Mutex<(crate::inference::Standing, u64)>,
}
/// API keys from Settings › Providers, for Claude Code and Codex.
#[derive(Default)]
struct Keys {
    anthropic: KeyState,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyState {
    /// The saved key, masked.
    pub masked: Option<String>,
    pub models: Vec<Model>,
    pub detail: Option<String>,
    pub checking: bool,
}
struct KeyLogin {
    key: Zeroizing<String>,
    completion: Option<mpsc::Sender<Result<(), String>>>,
}
impl KeyLogin {
    fn wipe_key(&mut self) {
        let mut key = std::mem::take(&mut *self.key);
        key.zeroize();
    }
    fn finish(mut self, result: Result<(), String>) {
        self.wipe_key();
        if let Some(completion) = self.completion.take() {
            let _ = completion.send(result);
        }
    }
}
impl Drop for KeyLogin {
    fn drop(&mut self) {
        self.wipe_key();
        if let Some(completion) = self.completion.take() {
            let _ = completion.send(Err(KEY_LOGIN_FAILED.into()));
        }
    }
}
#[derive(Clone, Copy, PartialEq)]
enum JobKind {
    Refresh,
    Connect,
    Disconnect,
    /// Sign Codex in with the OpenAI API key this job owns.
    ConnectKey,
}
enum Job {
    Refresh,
    Connect,
    Disconnect,
    ConnectKey(KeyLogin),
}
impl Job {
    fn kind(&self) -> JobKind {
        match self {
            Self::Refresh => JobKind::Refresh,
            Self::Connect => JobKind::Connect,
            Self::Disconnect => JobKind::Disconnect,
            Self::ConnectKey(_) => JobKind::ConnectKey,
        }
    }
}
fn drain_key_job(job: Option<Job>, reason: &str) -> Option<Job> {
    match job {
        Some(Job::ConnectKey(login)) => {
            login.finish(Err(reason.into()));
            None
        }
        job => job,
    }
}
impl Accounts {
    pub fn new(
        environment: Environment,
        open: Arc<Opener>,
        changed: Arc<dyn Fn() + Send + Sync>,
    ) -> Arc<Self> {
        let slot = || Slot {
            status: Status::of(State::Checking, None),
            models: vec![],
            finding_models: false,
            worker: false,
            next: None,
            cancel: Arc::default(),
        };
        Arc::new(Self {
            environment,
            open,
            changed,
            slots: Mutex::new(BTreeMap::from([("chatgpt", slot()), ("claude", slot())])),
            revision: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            keys: Mutex::default(),
            aero: Mutex::default(),
        })
    }
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }
    pub fn status(&self, provider: Provider) -> Status {
        self.slots.lock().unwrap().get(provider.name()).map_or_else(
            || Status::of(State::Disconnected, None),
            |s| s.status.clone(),
        )
    }
    pub fn models(&self, provider: Provider) -> Vec<Model> {
        self.slots
            .lock()
            .unwrap()
            .get(provider.name())
            .map_or_else(Vec::new, |s| s.models.clone())
    }
    /// True during the model request, not while waiting for sign-in.
    pub fn finding_models(&self, provider: Provider) -> bool {
        self.slots
            .lock()
            .unwrap()
            .get(provider.name())
            .is_some_and(|s| s.finding_models)
    }
    /// Reads who is signed in again (Try Again): for Aero, its plan, credits
    /// and catalogue.
    pub fn refresh(self: &Arc<Self>, provider: Provider) {
        if provider == Provider::Aero {
            return self.refresh_aero();
        }
        self.start(provider, Job::Refresh);
    }
    pub fn connect(self: &Arc<Self>, provider: Provider) {
        self.start(provider, Job::Connect);
    }
    /// OpenAI's second way in: Codex saves `key` in the shared Keychain item.
    pub fn connect_openai_key(self: &Arc<Self>, key: String) {
        let _ = self.connect_openai_key_zeroizing(Zeroizing::new(key));
    }
    /// The zeroizing form secure fields use. The queued job owns the key until
    /// it is handed to Codex or wiped; the receiver reports that completion.
    pub fn connect_openai_key_zeroizing(
        self: &Arc<Self>,
        key: Zeroizing<String>,
    ) -> mpsc::Receiver<Result<(), String>> {
        let (completion, result) = mpsc::channel();
        self.start(
            Provider::Chatgpt,
            Job::ConnectKey(KeyLogin {
                key,
                completion: Some(completion),
            }),
        );
        result
    }
    pub fn anthropic(&self) -> KeyState {
        self.keys.lock().unwrap().anthropic.clone()
    }
    /// Saves the Anthropic API key in the Keychain and lists its models.
    pub fn set_anthropic_key(self: &Arc<Self>, key: String) -> Result<(), String> {
        self.set_anthropic_key_zeroizing(Zeroizing::new(key))
    }
    /// The zeroizing form secure fields use. The trimmed key is borrowed all
    /// the way to the credential-store write; no second plain string is made.
    pub fn set_anthropic_key_zeroizing(
        self: &Arc<Self>,
        key: Zeroizing<String>,
    ) -> Result<(), String> {
        let key = key.trim();
        if !crate::keys::valid_key(key) {
            return Err("That doesn’t look like an API key.".into());
        }
        #[cfg(target_os = "linux")]
        let unavailable = "The desktop Secret Service is unavailable.";
        #[cfg(not(target_os = "linux"))]
        let unavailable = "The Keychain is unavailable.";
        let secrets = self.environment.secrets.clone().ok_or(unavailable)?;
        if let Err(error) = secrets.write(
            &crate::keys::anthropic_service(&self.environment),
            "api-key",
            key.as_bytes(),
        ) {
            #[cfg(target_os = "linux")]
            {
                self.keys.lock().unwrap().anthropic.detail = Some(error.clone());
                self.bump();
            }
            return Err(error);
        }
        self.refresh_anthropic();
        Ok(())
    }
    /// Removes the key on a worker; the row follows when it is gone.
    pub fn remove_anthropic_key(self: &Arc<Self>) -> Result<(), String> {
        let secrets = self
            .environment
            .secrets
            .clone()
            .ok_or("The Keychain is unavailable.")?;
        let this = self.clone();
        std::thread::spawn(move || {
            let service = crate::keys::anthropic_service(&this.environment);
            match secrets.delete(&service, "api-key") {
                Ok(()) => this.keys.lock().unwrap().anthropic = KeyState::default(),
                Err(error) => this.keys.lock().unwrap().anthropic.detail = Some(error),
            }
            this.bump();
        });
        Ok(())
    }
    /// Reads the saved Anthropic key and lists its models, off this thread.
    /// Switch off: nothing is read. The Keychain is read on a worker, never
    /// on the calling thread.
    pub fn refresh_anthropic(self: &Arc<Self>) {
        if !self.environment.provider_keys() {
            return;
        }
        let (Some(secrets), Some(net)) = (
            self.environment.secrets.clone(),
            self.environment.net.clone(),
        ) else {
            return;
        };
        let this = self.clone();
        std::thread::spawn(move || {
            let key = match crate::keys::anthropic_key(secrets.as_ref(), &this.environment) {
                Ok(Some(key)) => key,
                Ok(None) => {
                    this.keys.lock().unwrap().anthropic = KeyState::default();
                    return this.bump();
                }
                Err(error) => {
                    #[cfg(target_os = "linux")]
                    let state = KeyState {
                        detail: Some(error),
                        ..KeyState::default()
                    };
                    #[cfg(not(target_os = "linux"))]
                    let state = {
                        let _ = error;
                        KeyState::default()
                    };
                    this.keys.lock().unwrap().anthropic = state;
                    return this.bump();
                }
            };
            {
                let mut keys = this.keys.lock().unwrap();
                keys.anthropic.masked = Some(crate::keys::mask(&key));
                keys.anthropic.checking = true;
            }
            this.bump();
            let listed = crate::keys::anthropic_models(net.as_ref(), &key);
            {
                let mut keys = this.keys.lock().unwrap();
                keys.anthropic.checking = false;
                match listed {
                    Ok(models) => {
                        keys.anthropic.models = models;
                        keys.anthropic.detail = None;
                    }
                    Err(detail) => keys.anthropic.detail = Some(detail),
                }
            }
            this.bump();
        });
    }
    /// Where Aero stands: signed out, on Free, or its models and credits.
    pub fn aero(&self) -> crate::inference::Standing {
        self.aero.lock().unwrap().0.clone()
    }
    /// Reads Aero's plan, credits and models from the Powermove account on a
    /// worker (the account changed, a turn spent credits). Switch off:
    /// nothing is read. The newest refresh's answer wins.
    pub fn refresh_aero(self: &Arc<Self>) {
        if !self.environment.providers() {
            return;
        }
        let asked = {
            let mut aero = self.aero.lock().unwrap();
            aero.1 += 1;
            aero.1
        };
        let this = self.clone();
        std::thread::spawn(move || {
            let standing = crate::inference::standing(&this.environment);
            let mut aero = this.aero.lock().unwrap();
            if aero.1 == asked && aero.0 != standing {
                aero.0 = standing;
                drop(aero);
                this.bump();
            }
        });
    }
    /// Sign-out wins over a login still waiting on the browser.
    pub fn disconnect(self: &Arc<Self>, provider: Provider) {
        if let Some(slot) = self.slots.lock().unwrap().get(provider.name()) {
            slot.cancel.store(true, Ordering::Release);
        }
        self.start(provider, Job::Disconnect);
    }
    /// Stops waiting logins. Workers exit on their own.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        for slot in self.slots.lock().unwrap().values_mut() {
            slot.cancel.store(true, Ordering::Release);
            if let Some(next) = slot.next.take() {
                slot.next = drain_key_job(Some(next), KEY_LOGIN_CANCELLED);
            }
        }
    }
    pub fn cancel_openai_key_saves(&self) {
        let mut slots = self.slots.lock().unwrap();
        let Some(slot) = slots.get_mut(Provider::Chatgpt.name()) else {
            return;
        };
        slot.cancel.store(true, Ordering::Release);
        if let Some(next) = slot.next.take() {
            slot.next = drain_key_job(Some(next), KEY_LOGIN_CANCELLED);
        }
    }
    fn start(self: &Arc<Self>, provider: Provider, job: Job) {
        let name = provider.name();
        let cancel = {
            let mut slots = self.slots.lock().unwrap();
            let Some(slot) = slots.get_mut(name) else {
                return;
            };
            if self.closed.load(Ordering::Acquire) {
                return;
            }
            if slot.worker {
                // Runs once the current worker finishes; a refresh then is redundant.
                if !matches!(job, Job::Refresh) && !matches!(slot.next, Some(Job::Disconnect)) {
                    if let Some(Job::ConnectKey(replaced)) = slot.next.take() {
                        replaced.finish(Err("That API-key sign-in was replaced.".into()));
                    }
                    slot.next = Some(job);
                }
                return;
            }
            slot.worker = true;
            slot.cancel = Arc::default();
            slot.cancel.clone()
        };
        if matches!(job, Job::Connect | Job::ConnectKey(_)) {
            self.publish(provider, Status::of(State::Checking, None));
        }
        let this = self.clone();
        let spawned = std::thread::Builder::new()
            .name("pm-agent-account".into())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    this.run(provider, job, &cancel)
                }));
                let panicked = outcome.is_err();
                let status = outcome.unwrap_or_else(|_| {
                    Status::of(
                        State::Unavailable,
                        Some("The account worker stopped unexpectedly.".into()),
                    )
                });
                let next = {
                    let mut slots = this.slots.lock().unwrap();
                    let slot = slots.get_mut(provider.name()).unwrap();
                    slot.status = status;
                    slot.finding_models = false;
                    slot.worker = false;
                    let next = slot.next.take();
                    if panicked {
                        drain_key_job(next, KEY_LOGIN_FAILED)
                    } else {
                        next
                    }
                };
                this.bump();
                if let Some(next) = next {
                    this.start(provider, next);
                }
            });
        if let Err(error) = spawned {
            let mut slots = self.slots.lock().unwrap();
            let slot = slots.get_mut(name).unwrap();
            slot.worker = false;
            if let Some(next) = slot.next.take() {
                slot.next = drain_key_job(Some(next), KEY_LOGIN_FAILED);
            }
            drop(slots);
            self.publish(
                provider,
                Status::of(State::Unavailable, Some(error.to_string())),
            );
        }
    }
    fn run(&self, provider: Provider, job: Job, cancel: &AtomicBool) -> Status {
        let result = match provider {
            Provider::Chatgpt => self.chatgpt(job, cancel),
            Provider::Claude => self.claude(job.kind(), cancel, MODELS),
            Provider::Compatible | Provider::Aero => Ok(Status::of(State::Disconnected, None)),
        };
        result.unwrap_or_else(|detail| Status::of(State::Unavailable, Some(detail)))
    }
    fn publish(&self, provider: Provider, status: Status) {
        if let Some(slot) = self.slots.lock().unwrap().get_mut(provider.name()) {
            slot.status = status;
        }
        self.bump();
    }
    fn bump(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
        (self.changed)();
    }
    fn set_models(&self, provider: Provider, models: Vec<Model>) {
        if let Some(slot) = self.slots.lock().unwrap().get_mut(provider.name()) {
            slot.models = models;
            slot.finding_models = false;
        }
        self.bump();
    }
    fn ensure_runtime(
        &self,
        provider: Provider,
        runtime: Runtime,
        job: JobKind,
        cancel: &AtomicBool,
    ) -> Result<PathBuf, Status> {
        if let Some(binary) = self.environment.binary(runtime) {
            return Ok(binary);
        }
        match job {
            JobKind::Refresh => return Err(Status::of(State::Disconnected, None)),
            JobKind::Disconnect => {
                self.set_models(provider, vec![]);
                // A download the person cancelled says so until they try again.
                let failed = self
                    .status(provider)
                    .download
                    .filter(|d| matches!(d, Download::Failed(_)));
                let mut status = Status::of(State::Disconnected, None);
                if let Some(Download::Failed(why)) = failed {
                    status.detail = Some(why.message(runtime.title()));
                    status.download = failed;
                }
                return Err(status);
            }
            JobKind::Connect | JobKind::ConnectKey => {}
        }
        let label = runtime.title();
        let failed = |why: DownloadFailure| {
            let mut status = Status::of(State::Disconnected, Some(why.message(label)));
            status.download = Some(Download::Failed(why));
            status
        };
        if cancel.load(Ordering::Acquire) {
            return Err(failed(DownloadFailure::Cancelled));
        }
        let root = self.environment.runtimes_root();
        let arch = match crate::runtime::current_arch() {
            Ok(arch) => arch,
            Err(error) => return Err(Status::of(State::Unavailable, Some(error.to_string()))),
        };
        let pin = crate::runtime::bundled_pin(runtime, arch);
        if let Err(error) = crate::runtime::ensure_pin_compatible(&pin) {
            return Err(Status::of(State::Unavailable, Some(error.to_string())));
        }
        let mut registry = crate::runtime::NpmRegistry::for_vars(&self.environment.vars);
        let mut probe = crate::runtime::NativeProbe::default();
        // The bar moves in whole percents (or every 4 MB with no total).
        let mut shown = None;
        let mut progress = |phase: crate::runtime::Phase| {
            if cancel.load(Ordering::Acquire) {
                return false;
            }
            let (download, step) = match phase {
                crate::runtime::Phase::Downloading { received, total } => (
                    Download::Receiving { received, total },
                    match total {
                        Some(total) if total > 0 => received.min(total) * 100 / total,
                        _ => received >> 22,
                    },
                ),
                crate::runtime::Phase::Verifying => (Download::Verifying, u64::MAX - 1),
                crate::runtime::Phase::Installing => (Download::Installing, u64::MAX),
            };
            if shown != Some(step) {
                shown = Some(step);
                self.publish(
                    provider,
                    Status::downloading(download, download_line(download, label)),
                );
            }
            true
        };
        let installed = crate::runtime::install_with(
            &root,
            &self.environment.app_version,
            &pin,
            &mut registry,
            &mut probe,
            &mut progress,
        );
        match installed {
            Ok(binary) => {
                if !crate::launch::grants::any_live() {
                    let _ = crate::runtime::prune_inactive(&root, runtime);
                }
                if cancel.load(Ordering::Acquire) {
                    return Err(failed(DownloadFailure::Cancelled));
                }
                Ok(binary)
            }
            Err(error) => Err(failed(if cancel.load(Ordering::Acquire) {
                DownloadFailure::Cancelled
            } else {
                DownloadFailure::of(&error)
            })),
        }
    }
    fn chatgpt(&self, job: Job, cancel: &AtomicBool) -> Result<Status, String> {
        let (kind, key_login) = match job {
            Job::ConnectKey(login) => (JobKind::ConnectKey, Some(login)),
            job => (job.kind(), None),
        };
        let key = key_login.as_ref().map(|login| login.key.as_str());
        let result = self.chatgpt_work(kind, key, cancel);
        if let Some(login) = key_login {
            let success = matches!(
                &result,
                Ok(status) if status.state == State::Connected && status.api_key
            );
            login.finish(if success {
                Ok(())
            } else {
                Err("Codex couldn’t sign in with that API key.".into())
            });
        }
        result
    }
    fn chatgpt_work(
        &self,
        job: JobKind,
        key: Option<&str>,
        cancel: &AtomicBool,
    ) -> Result<Status, String> {
        let binary = match self.ensure_runtime(Provider::Chatgpt, Runtime::Codex, job, cancel) {
            Ok(binary) => binary,
            Err(status) => return Ok(status),
        };
        let mut peer = Peer::start(&binary, &["app-server"], self.environment.codex_vars()?)?;
        peer.request(
            "initialize",
            json!({"clientInfo":{"name":"powermove","title":"Powermove","version":self.environment.app_version},
                "capabilities":{"experimentalApi":true}}),
            REQUEST,
        )?;
        peer.notify("initialized", json!({}))?;
        match job {
            JobKind::Refresh => {}
            JobKind::Disconnect => {
                peer.request("account/logout", json!({}), REQUEST)?;
                // Signed out only once Codex itself says so (P1-4): live runs
                // on the old sign-in stop when the identity generation moves.
                let mut status = chatgpt_status(&mut peer)?;
                if status.state != State::Disconnected {
                    status.detail =
                        Some("Codex couldn’t remove the sign-in. Try Sign Out again.".into());
                    return Ok(status);
                }
                if self.environment.provider_keys() {
                    crate::codex_auth::identity_changed();
                }
                self.set_models(Provider::Chatgpt, vec![]);
                return Ok(Status::of(State::Disconnected, None));
            }
            JobKind::ConnectKey => {
                let Some(key) = key else {
                    return chatgpt_status(&mut peer);
                };
                let key = key.trim();
                if !crate::keys::valid_openai_key(key) {
                    return Ok(Status::of(
                        State::Disconnected,
                        Some("That doesn’t look like an API key.".into()),
                    ));
                }
                peer.request_api_key_login(key, REQUEST, cancel)
                    .map_err(|_| "Codex couldn’t sign in with that API key.".to_owned())?;
            }
            JobKind::Connect => {
                let status = chatgpt_status(&mut peer)?;
                if status.state != State::Disconnected {
                    return Ok(status);
                }
                let started = peer.request(
                    "account/login/start",
                    json!({"type":"chatgpt","useHostedLoginSuccessPage":true,"appBrand":"chatgpt"}),
                    REQUEST,
                )?;
                let (Some(login), Some(url)) =
                    (started["loginId"].as_str(), started["authUrl"].as_str())
                else {
                    return Ok(Status::of(
                        State::Disconnected,
                        Some("Codex did not return a ChatGPT sign-in URL.".into()),
                    ));
                };
                // A development build against the local fakes signs in on a
                // loopback issuer; everything else only on OpenAI's own.
                let fake = cfg!(debug_assertions)
                    && self
                        .environment
                        .vars
                        .get("PM_AGENT_FAKE_BROWSER")
                        .is_some_and(|v| v == "1")
                    && url.starts_with("http://127.0.0.1:");
                let url = if fake {
                    url.to_owned()
                } else {
                    trusted_auth_url(url)?
                };
                let mut browser = match (self.open)(&url) {
                    Ok(browser) => browser,
                    Err(error) => {
                        // Do not leave Codex's OAuth login armed when no browser
                        // ever reached the user.
                        let _ =
                            peer.request("account/login/cancel", json!({"loginId":login}), REQUEST);
                        return Err(error);
                    }
                };
                self.publish(
                    Provider::Chatgpt,
                    Status::of(
                        State::Connecting,
                        Some("Finish signing in in your browser.".into()),
                    ),
                );
                let (manual, copy_url) = manual_sign_in_detail(&url);
                if let Some(failure) =
                    wait_for_login(&mut peer, login, cancel, &mut browser, || {
                        let mut status = Status::of(State::Connecting, Some(manual.clone()));
                        status.copy_url = copy_url.clone();
                        self.publish(Provider::Chatgpt, status);
                    })?
                {
                    return Ok(Status::of(State::Disconnected, Some(failure)));
                }
            }
        }
        let mut status = chatgpt_status(&mut peer)?;
        // A new sign-in or key is a new identity: turns on the old one end.
        if matches!(job, JobKind::Connect | JobKind::ConnectKey)
            && status.state == State::Connected
            && self.environment.provider_keys()
        {
            crate::codex_auth::identity_changed();
        }
        if status.state == State::Connected {
            self.slots
                .lock()
                .unwrap()
                .get_mut(Provider::Chatgpt.name())
                .unwrap()
                .finding_models = true;
            self.bump();
            match chatgpt_models(&mut peer) {
                Ok(models) => self.set_models(Provider::Chatgpt, models),
                Err(_) => {
                    status.detail = Some(if self.models(Provider::Chatgpt).is_empty() {
                        "Couldn't load ChatGPT models. The provider's default is still available."
                            .into()
                    } else {
                        "Couldn't refresh ChatGPT models. Showing the last known models.".into()
                    });
                }
            }
        }
        Ok(status)
    }
    fn claude(
        &self,
        job: JobKind,
        cancel: &AtomicBool,
        discovery_timeout: Duration,
    ) -> Result<Status, String> {
        let binary = match self.ensure_runtime(Provider::Claude, Runtime::Claude, job, cancel) {
            Ok(binary) => binary,
            Err(status) => return Ok(status),
        };
        let vars = self.environment.claude_vars()?;
        if job == JobKind::Disconnect {
            let (code, output) = run(&binary, &["auth", "logout"], &vars, REQUEST, cancel)?;
            if code != Some(0) {
                // Still signed in: say so rather than show a sign-out that didn't happen.
                let mut status = claude_status(&binary, &vars, cancel)?;
                let output = output.trim();
                status.detail = Some(if output.is_empty() {
                    "Claude Code couldn't sign out.".to_owned()
                } else {
                    format!("Claude Code couldn't sign out: {output}")
                });
                return Ok(status);
            }
            self.set_models(Provider::Claude, vec![]);
            return Ok(Status::of(State::Disconnected, None));
        }
        let mut status = claude_status(&binary, &vars, cancel)?;
        if job == JobKind::Connect && status.state == State::Disconnected {
            self.publish(
                Provider::Claude,
                Status::of(
                    State::Connecting,
                    Some("Finish signing in in your browser.".into()),
                ),
            );
            let login = ["auth", "login", "--claudeai"];
            let (code, output) = match run(&binary, &login, &vars, LOGIN, cancel) {
                Ok(finished) => finished,
                Err(detail) => return Ok(Status::of(State::Disconnected, Some(detail))),
            };
            if code != Some(0) {
                let detail = output.trim();
                return Ok(Status::of(
                    State::Disconnected,
                    Some(if detail.is_empty() {
                        "Claude sign-in was not completed.".to_owned()
                    } else {
                        detail.to_owned()
                    }),
                ));
            }
            status = claude_status(&binary, &vars, cancel)?;
        }
        if status.state == State::Connected {
            self.slots
                .lock()
                .unwrap()
                .get_mut(Provider::Claude.name())
                .unwrap()
                .finding_models = true;
            self.bump();
            match claude_models(&binary, vars, discovery_timeout) {
                Ok(models) => self.set_models(Provider::Claude, models),
                Err(detail) => {
                    let slots = self.slots.lock().unwrap();
                    status.detail = Some(if slots[Provider::Claude.name()].models.is_empty() {
                        detail
                    } else {
                        format!("{detail} Showing the last known models.")
                    });
                }
            }
        }
        Ok(status)
    }
}
fn text(value: &Value, limit: usize) -> Option<String> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= limit)
        .map(str::to_owned)
}
/// The manual-browser fallback: inline only when the whole detail fits the
/// status limit and the URL itself is within the display cap. Longer URLs stay
/// copyable out of band so the settings row never carries a truncated link.
fn manual_sign_in_detail(url: &str) -> (String, Option<String>) {
    const DISPLAYED_URL_LIMIT: usize = 500;
    let inline = format!("Couldn't open a browser — open this URL manually: {url}");
    if !cfg!(target_os = "linux")
        || (url.chars().count() <= DISPLAYED_URL_LIMIT && inline.chars().count() <= DETAIL_LIMIT)
    {
        (inline, None)
    } else {
        (
            "Couldn't open a browser — use Copy Sign-in URL.".into(),
            Some(url.to_owned()),
        )
    }
}
fn trusted_auth_url(raw: &str) -> Result<String, String> {
    let url = url::Url::parse(raw).map_err(|e| e.to_string())?;
    let host = url.host_str().unwrap_or_default().to_lowercase();
    let trusted = ["chatgpt.com", "openai.com"]
        .iter()
        .any(|root| host == *root || host.ends_with(&format!(".{root}")));
    if url.scheme() == "https" && trusted && url.username().is_empty() && url.password().is_none() {
        Ok(url.to_string())
    } else {
        Err("Codex returned an unsafe ChatGPT sign-in URL.".into())
    }
}
/// The row's one line while a runtime downloads.
fn download_line(download: Download, runtime: &str) -> String {
    match download {
        Download::Receiving { .. } => match download.fraction() {
            Some(f) => format!("Downloading {runtime} · {}%", (f * 100.).floor() as u64),
            None => format!("Downloading {runtime}…"),
        },
        Download::Verifying => format!("Verifying {runtime}…"),
        Download::Installing => format!("Installing {runtime}…"),
        Download::Failed(why) => why.message(runtime),
    }
}
fn chatgpt_status(peer: &mut Peer) -> Result<Status, String> {
    let read = peer.request("account/read", json!({"refreshToken":false}), REQUEST)?;
    let account = &read["account"];
    if account["type"] == "apiKey" {
        // Codex signed in with an OpenAI API key (the second way in under Settings › Providers).
        return Ok(Status {
            api_key: true,
            ..Status::of(State::Connected, None)
        });
    }
    if account["type"] != "chatgpt" {
        return Ok(Status::of(State::Disconnected, None));
    }
    Ok(Status {
        state: State::Connected,
        email: text(&account["email"], 320),
        plan: text(&account["planType"], 80).map(|p| plan_name(&p)),
        detail: None,
        api_key: false,
        copy_url: None,
        download: None,
    })
}
fn chatgpt_models(peer: &mut Peer) -> Result<Vec<Model>, String> {
    let mut models = Vec::<Model>::new();
    let mut seen = vec![];
    let mut cursor = None::<String>;
    for _ in 0..5 {
        let mut params = json!({"limit":100,"includeHidden":false});
        if let Some(cursor) = &cursor {
            params["cursor"] = json!(cursor);
        }
        let page = peer.request("model/list", params, REQUEST)?;
        let entries = page["data"]
            .as_array()
            .ok_or("Codex returned an invalid model list.")?;
        for entry in entries {
            let id = entry["model"].as_str().or(entry["id"].as_str());
            let Some(id) = id.filter(|id| is_valid_model_id(id)) else {
                continue;
            };
            if entry["hidden"] == true || models.iter().any(|m| m.id == id) {
                continue;
            }
            let name = text(&entry["displayName"], 120);
            models.push(Model {
                id: id.into(),
                label: codex_model_label(name.as_deref().unwrap_or(id)),
                efforts: entry["supportedReasoningEfforts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|e| text(&e["reasoningEffort"], 16))
                    .collect(),
                default: entry["isDefault"] == true,
                aliases: vec![],
                default_effort: text(&entry["defaultReasoningEffort"], 16),
            });
        }
        if page["nextCursor"].is_null() {
            return if models.is_empty() {
                Err("Codex returned no usable models.".into())
            } else {
                Ok(models)
            };
        }
        let next = text(&page["nextCursor"], 500)
            .filter(|c| !seen.contains(c))
            .ok_or("Codex returned an invalid model list cursor.")?;
        cursor = Some(next.clone());
        seen.push(next);
    }
    Err("Codex returned too many model list pages.".into())
}

/// A display name for GPT model identifiers; preserves other model names.
pub fn codex_model_label(label: &str) -> String {
    let Some((_, rest)) = label
        .split_once('-')
        .filter(|(family, _)| family.eq_ignore_ascii_case("gpt"))
    else {
        return label.to_owned();
    };
    let (version, tier) = rest.split_once(['-', ' ']).unwrap_or((rest, ""));
    if !version
        .split('.')
        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    {
        return label.to_owned();
    }
    let tier = tier.trim_start();
    if let Some(first) = tier.chars().next() {
        format!(
            "GPT-{version} {}{}",
            first.to_ascii_uppercase(),
            &tier[first.len_utf8()..]
        )
    } else {
        format!("GPT-{version}")
    }
}
/// `None` once the login finished; otherwise why it didn't.
fn wait_for_login(
    peer: &mut Peer,
    login: &str,
    cancel: &AtomicBool,
    browser: &mut BrowserLaunch,
    mut browser_failed: impl FnMut(),
) -> Result<Option<String>, String> {
    let deadline = Instant::now() + LOGIN;
    let outcome = loop {
        if browser.failed() {
            browser_failed();
        }
        if cancel.load(Ordering::Acquire) {
            break Some("Sign-in was cancelled.".to_owned());
        }
        if Instant::now() > deadline {
            break Some("ChatGPT sign-in timed out. Try connecting again.".to_owned());
        }
        match peer.lines.recv_timeout(Duration::from_millis(100)) {
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err("The ChatGPT runtime stopped during sign-in.".into());
            }
            Ok(line) => {
                let message = serde_json::from_str::<Value>(&line).unwrap_or_default();
                if message["method"] == "account/updated" {
                    break None;
                }
                if message["method"] == "account/login/completed"
                    && message["params"]["loginId"] == login
                {
                    break (message["params"]["success"] == false).then(|| {
                        text(&message["params"]["error"], DETAIL_LIMIT)
                            .unwrap_or_else(|| "ChatGPT sign-in was not completed.".to_owned())
                    });
                }
            }
        }
    };
    if outcome.is_some() {
        let _ = peer.request("account/login/cancel", json!({"loginId":login}), REQUEST);
    }
    Ok(outcome)
}
/// A provider's plan id as Settings shows it: "plus" → "Plus", "max" →
/// "Max", "team_pro" → "Team Pro".
pub fn plan_name(id: &str) -> String {
    id.split(['_', '-', ' '])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}
/// Claude Code's own report of its sign-in.
pub(crate) fn claude_status_of(
    binary: &PathBuf,
    vars: &BTreeMap<String, String>,
) -> Result<Status, String> {
    claude_status(binary, vars, &AtomicBool::new(false))
}
/// Claude Code may run on Settings › Providers' Anthropic key only when its
/// own status says plainly that it is signed out: a timeout, an error, an
/// unreadable answer or "checking" never moves a signed-in person onto a
/// metered key. The launch and the picker use this one condition.
pub fn claude_key_fallback(status: &Result<Status, String>) -> bool {
    matches!(status, Ok(status) if status.state == State::Disconnected)
}
fn claude_status(
    binary: &PathBuf,
    vars: &BTreeMap<String, String>,
    cancel: &AtomicBool,
) -> Result<Status, String> {
    let (code, output) = run(binary, &["auth", "status"], vars, REQUEST, cancel)?;
    if matches!(code, Some(126 | 127)) {
        return Err("Claude could not be started. Check its installation and try again.".into());
    }
    let value = serde_json::from_str::<Value>(output.trim())
        .map_err(|_| "Claude Code did not return an account status.")?;
    match value["loggedIn"].as_bool() {
        Some(false) => return Ok(Status::of(State::Disconnected, None)),
        Some(true) => {}
        None => return Err("Claude Code did not return an account status.".into()),
    }
    Ok(Status {
        state: State::Connected,
        email: text(&value["email"], 320),
        // The plan in words; how it signed in (`authMethod`, e.g. a token) is
        // no plan and never shown.
        plan: text(&value["subscriptionType"], 80).map(|p| claude_plan(&p, &claude_account(vars))),
        detail: None,
        api_key: false,
        copy_url: None,
        download: None,
    })
}
/// The `oauthAccount` Claude Code keeps in its config file in our
/// `CLAUDE_CONFIG_DIR` (`.config.json` when present, else `.claude.json`),
/// or null. Never its credentials, which may live in the Keychain.
fn claude_account(vars: &BTreeMap<String, String>) -> Value {
    let Some(dir) = vars.get("CLAUDE_CONFIG_DIR").map(PathBuf::from) else {
        return Value::Null;
    };
    let legacy = dir.join(".config.json");
    let path = if legacy.is_file() { legacy } else { dir.join(".claude.json") };
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .map(|config| config["oauthAccount"].clone())
        .unwrap_or_default()
}
/// Claude Code says "max" for both $100 and $200 plans; the rate-limit tier
/// its bootstrap stores in `oauthAccount` tells them apart: 20x is Ultra, 5x
/// is Max. An unknown tier keeps the plain name rather than guess.
fn claude_plan(subscription: &str, account: &Value) -> String {
    let tier = text(&account["organizationRateLimitTier"], 80)
        .or_else(|| text(&account["userRateLimitTier"], 80));
    match (subscription, tier.as_deref()) {
        ("max", Some("default_claude_max_20x")) => "Ultra".into(),
        ("max", Some("default_claude_max_5x")) => "Max".into(),
        _ => plan_name(subscription),
    }
}
/// Claude Code answers an initialize control request without a user prompt.
fn claude_models(
    binary: &PathBuf,
    vars: BTreeMap<String, String>,
    timeout: Duration,
) -> Result<Vec<Model>, String> {
    let mut peer = Peer::start(
        binary,
        &[
            "--print",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--tools",
            "",
            "--setting-sources",
            "",
        ],
        vars,
    )?;
    peer.write(&json!({"type":"control_request","request_id":"models",
        "request":{"subtype":"initialize"}}))?;
    let timed_out = "Claude model discovery timed out.";
    let deadline = Instant::now() + timeout;
    loop {
        let wait = deadline
            .checked_duration_since(Instant::now())
            .ok_or(timed_out)?;
        let line = peer.lines.recv_timeout(wait).map_err(|error| match error {
            RecvTimeoutError::Timeout => timed_out,
            RecvTimeoutError::Disconnected => "Claude Code exited before returning models.",
        })?;
        let message = serde_json::from_str::<Value>(&line).unwrap_or_default();
        if message["type"] != "control_response" || message["response"]["request_id"] != "models" {
            continue;
        }
        let reply = &message["response"];
        if reply["subtype"] != "success" {
            return Err("Claude Code rejected the model discovery request.".into());
        }
        let list = reply["response"]["models"]
            .as_array()
            .ok_or("Claude Code's model discovery reply is missing the model list.")?;
        let models = claude_listing(list.iter());
        if models.is_empty() {
            return Err("Claude Code returned no usable models.".into());
        }
        return Ok(models);
    }
}
/// The family and version a Claude model id names: `claude-opus-5-5` →
/// ("opus", "5.5"), `claude-opus-5-5[1m]` the same, `claude-3-5-sonnet-20241022`
/// → ("sonnet", "3.5"). A dated snapshot suffix is no part of the version.
fn claude_version(id: &str) -> Option<(String, String)> {
    let rest = id.strip_prefix("claude-")?;
    let rest = rest.split('[').next().unwrap_or(rest);
    let parts: Vec<&str> = rest.split('-').collect();
    let family = parts
        .iter()
        .find(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphabetic()))?;
    let version: Vec<&str> = parts
        .iter()
        .copied()
        .filter(|p| (1..=2).contains(&p.len()) && p.chars().all(|c| c.is_ascii_digit()))
        .collect();
    (!version.is_empty()).then(|| (family.to_ascii_lowercase(), version.join(".")))
}
/// A display name with its version after the family word ("Opus (1M context)"
/// → "Opus 5.5 (1M context)"); a name that is not the family's, or already
/// carries the version, stays as given.
fn versioned(name: &str, family: &str, version: &str) -> String {
    if let Some((first, suffix)) = name.split_once('-')
        && first.eq_ignore_ascii_case(family)
        && let Some(tail) = suffix.strip_prefix(version)
        && (tail.is_empty() || tail.starts_with([' ', '(']))
    {
        return format!("{first} {version}{tail}");
    }
    if name.contains(version) {
        return name.to_owned();
    }
    let first = name.split_whitespace().next().unwrap_or_default();
    if !first.eq_ignore_ascii_case(family) {
        return name.to_owned();
    }
    format!("{first} {version}{}", &name[first.len()..])
}
/// Claude Code's model list as the pickers show it: one row per model under
/// its own name. Claude's own "Default (recommended)" row is no model; the
/// model it resolves to is marked as the default instead.
fn claude_listing<'a>(entries: impl Iterator<Item = &'a Value>) -> Vec<Model> {
    let entries: Vec<&Value> = entries.collect();
    let valid = |v: &Value| {
        v.as_str()
            .filter(|id| is_valid_model_id(id))
            .map(str::to_owned)
    };
    let default = entries
        .iter()
        .find(|e| e["value"] == "default")
        .and_then(|e| valid(&e["resolvedModel"]));
    let mut models = Vec::<Model>::new();
    for entry in entries {
        let Some(id) = valid(&entry["value"]) else {
            continue;
        };
        let resolved = valid(&entry["resolvedModel"]).filter(|r| *r != id);
        if id == "default" {
            continue;
        }
        if models.iter().any(|m| m.id == id || m.aliases.contains(&id)) {
            continue;
        }
        let efforts = entry["supportedEffortLevels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| text(e, 16))
            .collect::<Vec<_>>();
        // Two names for one resolved model: the first listed keeps it.
        let resolved = resolved.filter(|r| !models.iter().any(|m| m.aliases.contains(r)));
        let is_default = default
            .as_ref()
            .is_some_and(|d| *d == id || resolved.as_ref() == Some(d))
            && !models.iter().any(|m| m.default);
        // Claude Code names its aliases without a version ("Opus"); the
        // picker shows the one it runs, read from the id the alias resolves
        // to (`claude-opus-5-5` → "Opus 5.5"). The alias stays the value.
        let named = text(&entry["displayName"], 120).unwrap_or_else(|| id.clone());
        let label = resolved
            .as_deref()
            .or(Some(id.as_str()))
            .and_then(claude_version)
            .map_or_else(
                || named.clone(),
                |(family, version)| versioned(&named, &family, &version),
            );
        models.push(Model {
            label,
            id,
            efforts,
            default: is_default,
            aliases: resolved.into_iter().collect(),
            default_effort: None,
        });
    }
    // A default no listed row names still shows, under its own id.
    if let Some(d) = default.filter(|d| !models.iter().any(|m| m.default || m.id == *d)) {
        let efforts = models
            .first()
            .map(|m| m.efforts.clone())
            .unwrap_or_default();
        models.insert(
            0,
            Model {
                id: d.clone(),
                label: claude_version(&d).map_or_else(
                    || d.clone(),
                    |(mut family, version)| {
                        family[..1].make_ascii_uppercase();
                        format!("{family} {version}")
                    },
                ),
                efforts,
                default: true,
                aliases: vec![],
                default_effort: None,
            },
        );
    }
    models
}
/// A short-lived newline-JSON peer. Dropping it ends the process.
pub(crate) struct Peer {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next: u64,
}
impl Peer {
    pub(crate) fn start(
        binary: &PathBuf,
        args: &[&str],
        vars: BTreeMap<String, String>,
    ) -> Result<Self, String> {
        let mut child = Command::new(binary)
            .args(args)
            .env_clear()
            .envs(vars)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("The agent runtime could not be started: {e}"))?;
        let stdin = child.stdin.take().ok_or("Runtime stdin is unavailable")?;
        let stdout = child.stdout.take().ok_or("Runtime stdout is unavailable")?;
        let (sender, lines) = mpsc::channel();
        std::thread::Builder::new()
            .name("pm-agent-account-read".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            child,
            stdin: Some(stdin),
            lines,
            next: 1,
        })
    }
    fn write(&mut self, message: &Value) -> Result<(), String> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or("The agent runtime stopped responding.")?;
        writeln!(stdin, "{message}")
            .and_then(|_| stdin.flush())
            .map_err(|_| "The agent runtime stopped responding.".to_owned())
    }
    fn write_bytes(&mut self, message: &[u8]) -> Result<(), String> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or("The agent runtime stopped responding.")?;
        stdin
            .write_all(message)
            .and_then(|_| stdin.write_all(b"\n"))
            .and_then(|_| stdin.flush())
            .map_err(|_| "The agent runtime stopped responding.".to_owned())
    }
    pub(crate) fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        self.write(&json!({"method":method,"params":params}))
    }
    fn response(&mut self, id: u64, wait: Duration) -> Result<Value, String> {
        let deadline = Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self
                .lines
                .recv_timeout(left)
                .map_err(|_| "The agent runtime stopped responding.".to_owned())?;
            let message = serde_json::from_str::<Value>(&line).unwrap_or_default();
            if message["id"] != id {
                continue;
            }
            return match message["error"]["message"].as_str() {
                Some(error) => Err(error.chars().take(DETAIL_LIMIT).collect()),
                None => Ok(message["result"].clone()),
            };
        }
    }
    pub(crate) fn request(
        &mut self,
        method: &str,
        params: Value,
        wait: Duration,
    ) -> Result<Value, String> {
        let id = self.next;
        self.next += 1;
        self.write(&json!({"method":method,"id":id,"params":params}))?;
        self.response(id, wait)
    }
    /// Read an API-key login response without copying an echoed key or peer
    /// error text out of the received line. `IgnoredAny` skips nested strings.
    fn response_api_key_login(
        &mut self,
        id: u64,
        wait: Duration,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        #[derive(serde::Deserialize)]
        struct LoginResponse {
            #[serde(default)]
            id: Option<u64>,
            #[serde(default)]
            error: Option<serde::de::IgnoredAny>,
            #[serde(default)]
            result: Option<serde::de::IgnoredAny>,
        }
        let deadline = Instant::now() + wait;
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err("Sign-in was cancelled.".to_owned());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("The agent runtime stopped responding.".to_owned());
            }
            let line = match self.lines.recv_timeout(left.min(Duration::from_millis(50))) {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("The agent runtime stopped responding.".to_owned());
                }
            };
            let line = Zeroizing::new(line);
            let message = serde_json::from_str::<LoginResponse>(&line).unwrap_or(LoginResponse {
                id: None,
                error: None,
                result: None,
            });
            if message.id != Some(id) {
                continue;
            }
            return if message.error.is_some() {
                Err("Codex couldn’t sign in with that API key.".to_owned())
            } else {
                let _ = message.result;
                Ok(())
            };
        }
    }
    /// Serialize an API-key login straight from the borrowed key into a
    /// zeroizing byte buffer: no serde `Value` or display `String` owns it.
    fn request_api_key_login(
        &mut self,
        key: &str,
        wait: Duration,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        #[derive(serde::Serialize)]
        struct Params<'a> {
            #[serde(rename = "type")]
            kind: &'static str,
            #[serde(rename = "apiKey")]
            api_key: &'a str,
        }
        #[derive(serde::Serialize)]
        struct Login<'a> {
            method: &'static str,
            id: u64,
            params: Params<'a>,
        }
        let id = self.next;
        self.next += 1;
        let mut message = Zeroizing::new(Vec::with_capacity(key.len().saturating_mul(6) + 128));
        serde_json::to_writer(
            &mut *message,
            &Login {
                method: "account/login/start",
                id,
                params: Params {
                    kind: "apiKey",
                    api_key: key,
                },
            },
        )
        .map_err(|_| "The agent runtime stopped responding.".to_owned())?;
        if cancel.load(Ordering::Acquire) {
            return Err("Sign-in was cancelled.".to_owned());
        }
        self.write_bytes(&message)?;
        self.response_api_key_login(id, wait, cancel)
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
/// Runs one CLI step, bounded and cancellable. Returns its code and combined output.
fn run(
    binary: &PathBuf,
    args: &[&str],
    vars: &BTreeMap<String, String>,
    wait: Duration,
    cancel: &AtomicBool,
) -> Result<(Option<i32>, String), String> {
    let mut child = Command::new(binary)
        .args(args)
        .env_clear()
        .envs(vars)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("The agent runtime could not be started: {e}"))?;
    let collect = |mut pipe: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = pipe.read_to_string(&mut text);
            text
        })
    };
    let out = collect(Box::new(child.stdout.take().ok_or("Runtime stdout")?));
    let err = collect(Box::new(child.stderr.take().ok_or("Runtime stderr")?));
    let deadline = Instant::now() + wait;
    let code = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status.code();
        }
        if cancel.load(Ordering::Acquire) || Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Sign-in was cancelled or timed out. Try again.".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut output = out.join().unwrap_or_default();
    if output.trim().is_empty() {
        output = err.join().unwrap_or_default();
    }
    Ok((code, output))
}
#[cfg(test)]
mod tests {
    /// Item 6: Claude Code moves to the Anthropic key only on an explicit
    /// signed-out status, never on a timeout, an error or "checking".
    #[test]
    fn claude_falls_back_to_the_key_only_on_an_explicit_signed_out_status() {
        let of = |state| Ok(Status::of(state, None));
        assert!(claude_key_fallback(&of(State::Disconnected)));
        for state in [
            State::Connected,
            State::Unavailable,
            State::Checking,
            State::Connecting,
        ] {
            assert!(!claude_key_fallback(&of(state)), "{state:?}");
        }
        assert!(!claude_key_fallback(&Err(
            "Claude Code did not return an account status.".into()
        )));
    }
    use super::*;
    #[test]
    fn a_plan_reads_as_words() {
        assert_eq!(plan_name("plus"), "Plus");
        assert_eq!(plan_name("max"), "Max");
        assert_eq!(plan_name("team_pro"), "Team Pro");
    }
    /// Claude Code 2.1.280's bootstrap merges the server's tiers into
    /// `oauthAccount` in the config file; `auth status` says "max" for both.
    #[test]
    fn claude_max_reads_as_ultra_or_max_by_its_rate_limit_tier() {
        let account = |org: Value, user: Value| {
            json!({"accountUuid":"a","emailAddress":"person@example.com",
                "organizationType":"claude_max","organizationRateLimitTier":org,
                "userRateLimitTier":user,"seatTier":null})
        };
        let max20 = json!("default_claude_max_20x");
        let max5 = json!("default_claude_max_5x");
        assert_eq!(claude_plan("max", &account(max20.clone(), Value::Null)), "Ultra");
        assert_eq!(claude_plan("max", &account(max5.clone(), Value::Null)), "Max");
        assert_eq!(claude_plan("max", &account(Value::Null, max20.clone())), "Ultra");
        assert_eq!(claude_plan("max", &account(Value::Null, max5)), "Max");
        // Unknown or missing tier: today's label, never a guess.
        assert_eq!(claude_plan("max", &account(json!("default_claude_zero"), Value::Null)), "Max");
        assert_eq!(claude_plan("max", &account(Value::Null, Value::Null)), "Max");
        assert_eq!(claude_plan("max", &Value::Null), "Max");
        // Other plans keep their names whatever the tier.
        assert_eq!(claude_plan("pro", &account(max20.clone(), Value::Null)), "Pro");
        assert_eq!(claude_plan("team", &account(max20, Value::Null)), "Team");
        assert_eq!(claude_plan("enterprise", &Value::Null), "Enterprise");
    }
    #[test]
    fn claude_status_reads_the_tier_from_its_own_config_dir() {
        let fake = FakeClaude::new();
        let dir = fake.0.join("claude-runtime");
        std::fs::create_dir(&dir).unwrap();
        let mut vars = fake.vars("");
        vars.insert("CLAUDE_CONFIG_DIR".into(), dir.display().to_string());
        vars.insert(
            "STATUS".into(),
            r#"{"loggedIn":true,"authMethod":"claude.ai","email":"person@example.com","subscriptionType":"max"}"#.into(),
        );
        let plan = |vars: &BTreeMap<String, String>| claude_status_of(&fake.binary(), vars).unwrap().plan;
        // No config yet (bootstrap hasn't run): today's label.
        assert_eq!(plan(&vars).as_deref(), Some("Max"));
        let config = |tier: &str| {
            json!({"oauthAccount":{"accountUuid":"a","organizationRateLimitTier":tier}}).to_string()
        };
        std::fs::write(dir.join(".claude.json"), config("default_claude_max_20x")).unwrap();
        assert_eq!(plan(&vars).as_deref(), Some("Ultra"));
        std::fs::write(dir.join(".claude.json"), config("default_claude_max_5x")).unwrap();
        assert_eq!(plan(&vars).as_deref(), Some("Max"));
        // Claude Code prefers a legacy `.config.json` when it exists.
        std::fs::write(dir.join(".config.json"), config("default_claude_max_20x")).unwrap();
        assert_eq!(plan(&vars).as_deref(), Some("Ultra"));
        // An unreadable config keeps today's label.
        std::fs::write(dir.join(".config.json"), "{").unwrap();
        assert_eq!(plan(&vars).as_deref(), Some("Max"));
    }
    #[test]
    fn sign_in_urls_stay_on_the_providers_own_https_hosts() {
        assert!(trusted_auth_url("https://auth.openai.com/login").is_ok());
        for bad in [
            "http://chatgpt.com/",
            "https://chatgpt.com.example.invalid/",
            "https://notopenai.com/",
            "https://user@openai.com/",
        ] {
            assert!(trusted_auth_url(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn claudes_default_row_is_no_model_and_marks_the_model_it_resolves_to() {
        // Claude Code 2.1's own initialize answer, trimmed to the read fields.
        let e = |value: &str, resolved: &str, name: &str| {
            json!({"value":value,"resolvedModel":resolved,"displayName":name,
                "supportedEffortLevels":["low","high"]})
        };
        let listed = [
            e("default", "claude-opus-5-5", "Default (recommended)"),
            e("opus", "claude-opus-5-5", "Opus"),
            e("fable", "claude-fable-5-2", "Fable"),
            e("sonnet", "claude-sonnet-5-5", "Sonnet"),
        ];
        let models = claude_listing(listed.iter());
        let rows: Vec<_> = models
            .iter()
            .map(|m| (m.id.as_str(), m.label.as_str(), m.default))
            .collect();
        assert_eq!(
            rows,
            [
                ("opus", "Opus 5.5", true),
                ("fable", "Fable 5.2", false),
                ("sonnet", "Sonnet 5.5", false)
            ]
        );
        assert_eq!(models[0].aliases, ["claude-opus-5-5"]);
        assert_eq!(models[0].efforts, ["low", "high"]);
        // A default no row names is still listed, under its id.
        // A 1M-context variant keeps its note after the version; a name
        // that is not the family's is left as given.
        let wide =
            claude_listing([e("opus[1m]", "claude-opus-5-5[1m]", "Opus (1M context)")].iter());
        assert_eq!(wide[0].label, "Opus 5.5 (1M context)");
        assert_eq!(wide[0].id, "opus[1m]");
        assert_eq!(
            versioned("Opus-5.5 (1M context)", "opus", "5.5"),
            "Opus 5.5 (1M context)"
        );
        assert_eq!(versioned("Best", "opus", "5.5"), "Best");
        assert_eq!(
            claude_version("claude-3-5-sonnet-20241022"),
            Some(("sonnet".into(), "3.5".into()))
        );
        let only = claude_listing([e("default", "claude-next", "Default (recommended)")].iter());
        assert_eq!(
            (only[0].id.as_str(), only[0].default),
            ("claude-next", true)
        );
        let only =
            claude_listing([e("default", "claude-haiku-4-5", "Default (recommended)")].iter());
        assert_eq!(
            (only[0].id.as_str(), only[0].label.as_str()),
            ("claude-haiku-4-5", "Haiku 4.5")
        );
    }

    struct FakeClaude(PathBuf);
    impl FakeClaude {
        fn new() -> Self {
            use std::os::unix::fs::PermissionsExt;

            let root = std::env::temp_dir().join(format!("pm-claude-{}", crate::runtime::unique()));
            std::fs::create_dir(&root).unwrap();
            let binary = root.join("claude");
            std::fs::write(
                &binary,
                r#"#!/bin/sh
if [ "$*" = "auth status" ]; then
    if [ -n "$STATUS" ]; then printf '%s\n' "$STATUS"; exit; fi
    printf '%s\n' '{"loggedIn":true,"subscriptionType":"pro"}'
    exit
fi
IFS= read -r request
case "$request" in *'"request_id":"models"'*'"subtype":"initialize"'*) ;; *) exit 2 ;; esac
case "$DISCOVERY" in
    slow) exec /bin/sleep 10 ;;
    exit) exit 1 ;;
    *) printf '%s\n' "$DISCOVERY" ;;
esac
"#,
            )
            .unwrap();
            std::fs::set_permissions(binary, std::fs::Permissions::from_mode(0o755)).unwrap();
            Self(root)
        }
        fn binary(&self) -> PathBuf {
            self.0.join("claude")
        }
        fn vars(&self, answer: &str) -> BTreeMap<String, String> {
            [("DISCOVERY".into(), answer.into())].into()
        }
    }
    impl Drop for FakeClaude {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // The public model fields from Claude Code 2.1.325's initialize reply.
    fn claude_reply() -> String {
        let models: Vec<_> = [
            ("default", "claude-opus-5-5", "Default (recommended)"),
            ("opus", "claude-opus-5-5", "Opus 5.5"),
            ("fable", "claude-fable-5-2", "Fable 5.2"),
            ("sonnet", "claude-sonnet-5-5", "Sonnet 5.5"),
            ("haiku", "claude-haiku-5-5", "Haiku 5.5"),
            ("claude-fable-5-1", "claude-fable-5-1", "Fable 5.1"),
            ("claude-haiku-4-5-20251001", "claude-haiku-4-5-20251001", "Haiku 4.5"),
            ("claude-sonnet-5", "claude-sonnet-5", "Sonnet 5"),
            ("claude-opus-5", "claude-opus-5", "Opus 5"),
            ("claude-fable-5", "claude-fable-5", "Fable 5"),
            ("claude-opus-4-8", "claude-opus-4-8", "Opus 4.8"),
            ("claude-opus-4-7", "claude-opus-4-7", "Opus 4.7"),
            ("claude-opus-4-6", "claude-opus-4-6", "Opus 4.6"),
            ("claude-sonnet-4-6", "claude-sonnet-4-6", "Sonnet 4.6"),
        ]
        .map(|(value, resolved, name)| {
            json!({"value":value,"resolvedModel":resolved,"displayName":name})
        })
        .into();
        json!({"type":"control_response","response":{
            "request_id":"models","subtype":"success","response":{"models":models}
        }})
        .to_string()
    }

    #[test]
    fn claude_discovery_reads_all_real_models_and_marks_the_default() {
        let fake = FakeClaude::new();
        let models = claude_models(&fake.binary(), fake.vars(&claude_reply()), MODELS).unwrap();
        assert_eq!(models.len(), 13);
        assert_eq!(
            (models[0].id.as_str(), models[0].label.as_str()),
            ("opus", "Opus 5.5")
        );
        assert!(models[0].default);
        assert!(!models[1..].iter().any(|model| model.default));
        assert_eq!(models[1].label, "Fable 5.2");
        assert_eq!(models[2].label, "Sonnet 5.5");
        assert_eq!(models[3].label, "Haiku 5.5");
        assert_eq!(models[12].id, "claude-sonnet-4-6");
    }

    #[test]
    fn claude_discovery_distinguishes_a_timeout_from_an_exited_process() {
        let fake = FakeClaude::new();
        let binary = fake.binary();
        let slow = claude_models(&binary, fake.vars("slow"), Duration::from_millis(150));
        assert!(slow.unwrap_err().contains("timed out"));
        let exited = claude_models(&binary, fake.vars("exit"), MODELS);
        assert!(exited.unwrap_err().contains("exited"));
    }

    #[test]
    fn claude_publishes_discovery_progress_until_the_failure_status_arrives() {
        let fake = FakeClaude::new();
        let source = Arc::new(Mutex::new(std::sync::Weak::<Accounts>::new()));
        let read = source.clone();
        let (send, changes) = mpsc::channel();
        let provider = Provider::Claude;
        let accounts = Accounts::new(
            Environment {
                profile: fake.0.join("profile"),
                vars: [
                    ("CLAUDE_BINARY".into(), fake.binary().display().to_string()),
                    ("DISCOVERY".into(), "exit".into()),
                ]
                .into(),
                ..Default::default()
            },
            Arc::new(|_| panic!("a refresh never opens a browser")),
            Arc::new(move || {
                if let Some(accounts) = read.lock().unwrap().upgrade() {
                    let _ = send.send((
                        accounts.finding_models(provider),
                        accounts.status(provider).detail,
                    ));
                }
            }),
        );
        *source.lock().unwrap() = Arc::downgrade(&accounts);
        accounts.refresh(provider);
        let wait = Duration::from_secs(5);
        assert_eq!(changes.recv_timeout(wait).unwrap(), (true, None));
        let (finding, detail) = changes.recv_timeout(wait).unwrap();
        assert!(!finding);
        assert!(detail.unwrap().contains("exited"));
    }

    #[test]
    fn claude_failed_refresh_keeps_the_last_good_catalog_and_reports_why() {
        let fake = FakeClaude::new();
        let mut accounts = Accounts::new(
            Environment {
                profile: fake.0.join("profile"),
                vars: [
                    ("CLAUDE_BINARY".into(), fake.binary().display().to_string()),
                    ("DISCOVERY".into(), claude_reply()),
                ]
                .into(),
                ..Default::default()
            },
            Arc::new(|_| panic!("a refresh never opens a browser")),
            Arc::new(|| {}),
        );
        let cancel = AtomicBool::default();
        let provider = Provider::Claude;
        assert_eq!(
            accounts.run(provider, Job::Refresh, &cancel).state,
            State::Connected
        );
        let good = accounts.models(provider);
        assert_eq!(good.len(), 13);
        for (answer, reason) in [
            ("exit", "exited"),
            ("slow", "timed out"),
            (
                r#"{"type":"control_response","response":{"request_id":"models","subtype":"error"}}"#,
                "rejected",
            ),
            (
                r#"{"type":"control_response","response":{"request_id":"models","subtype":"success","response":{}}}"#,
                "missing",
            ),
            (
                r#"{"type":"control_response","response":{"request_id":"models","subtype":"success","response":{"models":[]}}}"#,
                "no usable models",
            ),
        ] {
            Arc::get_mut(&mut accounts)
                .unwrap()
                .environment
                .vars
                .insert("DISCOVERY".into(), answer.into());
            let timeout = if answer == "slow" {
                Duration::from_millis(150)
            } else {
                MODELS
            };
            let status = accounts.claude(JobKind::Refresh, &cancel, timeout).unwrap();
            assert_eq!(accounts.models(provider), good, "{answer}");
            assert_eq!(status.state, State::Connected);
            let detail = status.detail.unwrap();
            assert!(detail.contains(reason), "{detail}");
            assert!(detail.contains("last known"), "{detail}");
        }
    }
    /// App Server that answers slowly, has no model list, and signs in at once.
    const SLOW_CODEX: &str = r#"#!/usr/bin/python3
import json, os, sys, time
flag = os.path.join(os.environ['CODEX_HOME'], 'in')
for line in sys.stdin:
    r = json.loads(line)
    m, i = r.get('method'), r.get('id')
    if m == 'account/read':
        time.sleep(0.3)
        a = {'type': 'chatgpt', 'email': 'user@example.invalid'} if os.path.exists(flag) else None
        print(json.dumps({'id': i, 'result': {'account': a}}), flush=True)
    elif m == 'account/login/start':
        open(flag, 'w').close()
        print(json.dumps({'id': i, 'result': {'loginId': 'l', 'authUrl': 'https://chatgpt.com/auth'}}), flush=True)
        print(json.dumps({'method': 'account/login/completed', 'params': {'loginId': 'l', 'success': True}}), flush=True)
    elif m == 'model/list':
        print(json.dumps({'id': i, 'error': {'code': -32601, 'message': 'no models'}}), flush=True)
    elif i is not None:
        print(json.dumps({'id': i, 'result': {}}), flush=True)
"#;
    #[test]
    fn chatgpt_discovery_keeps_the_installed_codex_catalog_across_failure() {
        use std::os::unix::fs::PermissionsExt;
        let fake = FakeClaude::new();
        let codex = fake.0.join("codex");
        let script = r#"#!/usr/bin/python3
import json, os, sys
for line in sys.stdin:
    r = json.loads(line)
    m, i = r.get('method'), r.get('id')
    if i is None:
        continue
    answer = {'id': i, 'result': {}}
    if m == 'account/read':
        answer['result'] = {'account': {'type': 'chatgpt'}}
    elif m == 'model/list':
        mode = os.environ.get('DISCOVERY')
        if mode == 'error':
            del answer['result']
            answer['error'] = {'code': -32601, 'message': 'no models'}
        elif mode != 'malformed':
            answer['result'] = {'data': [] if mode == 'empty' else [
                {'model': 'gpt-6.2-sol', 'displayName': 'GPT-6.2-Sol', 'isDefault': True,
                 'supportedReasoningEfforts': [{'reasoningEffort': 'low'}],
                 'defaultReasoningEffort': 'low'},
                {'model': 'gpt-6.2-astra', 'displayName': 'GPT-6.2-Astra', 'isDefault': False},
                {'model': 'gpt-6.1-terra', 'displayName': 'GPT-6.1 Terra', 'isDefault': False},
                {'model': 'gpt-6.1-sol', 'displayName': 'GPT-6.1-Sol'},
                {'model': 'gpt-6-astra', 'displayName': 'GPT-6-Astra'},
                {'model': 'gpt-5.6-terra'}
            ]}
    print(json.dumps(answer), flush=True)
"#;
        std::fs::write(&codex, script).unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut accounts = Accounts::new(
            Environment {
                profile: fake.0.join("profile"),
                vars: [("CODEX_BINARY".into(), codex.display().to_string())].into(),
                ..Default::default()
            },
            Arc::new(|_| panic!("a refresh never opens a browser")),
            Arc::new(|| {}),
        );
        let provider = Provider::Chatgpt;
        let cancel = AtomicBool::default();
        assert_eq!(
            accounts.run(provider, Job::Refresh, &cancel).state,
            State::Connected
        );
        let good = accounts.models(provider);
        assert_eq!(
            good.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            [
                "gpt-6.2-sol",
                "gpt-6.2-astra",
                "gpt-6.1-terra",
                "gpt-6.1-sol",
                "gpt-6-astra",
                "gpt-5.6-terra"
            ]
        );
        assert!(good[0].default);
        assert_eq!(
            good.iter().map(|m| m.label.as_str()).collect::<Vec<_>>(),
            [
                "GPT-6.2 Sol",
                "GPT-6.2 Astra",
                "GPT-6.1 Terra",
                "GPT-6.1 Sol",
                "GPT-6 Astra",
                "GPT-5.6 Terra"
            ],
        );
        assert_eq!(good[0].efforts, ["low"]);
        for mode in ["error", "empty", "malformed"] {
            Arc::get_mut(&mut accounts)
                .unwrap()
                .environment
                .vars
                .insert("DISCOVERY".into(), mode.into());
            assert_eq!(
                accounts.run(provider, Job::Refresh, &cancel).state,
                State::Connected
            );
            assert_eq!(accounts.models(provider), good, "{mode}");
        }
    }
    #[test]
    fn a_sign_in_during_a_refresh_runs_after_it_and_a_missing_model_list_still_connects() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("pm-account-slow-{}", std::process::id()));
        std::fs::create_dir_all(root.join("home")).unwrap();
        let codex = root.join("codex");
        std::fs::write(&codex, SLOW_CODEX).unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
        let environment = Environment {
            profile: root.join("profile"),
            vars: BTreeMap::from([
                ("HOME".into(), root.join("home").display().to_string()),
                ("PATH".into(), std::env::var("PATH").unwrap()),
                ("CODEX_BINARY".into(), codex.display().to_string()),
            ]),
            ..Default::default()
        };
        let opened = Arc::new(Mutex::new(vec![]));
        let record = opened.clone();
        let accounts = Accounts::new(
            environment,
            Arc::new(move |url: &str| {
                record.lock().unwrap().push(url.to_owned());
                Ok(BrowserLaunch::finished())
            }),
            Arc::new(|| {}),
        );
        accounts.refresh(Provider::Chatgpt);
        accounts.connect(Provider::Chatgpt);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while accounts.status(Provider::Chatgpt).state != State::Connected {
            assert!(
                std::time::Instant::now() < deadline,
                "{:?}",
                accounts.status(Provider::Chatgpt)
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            opened.lock().unwrap().as_slice(),
            ["https://chatgpt.com/auth"]
        );
        assert!(accounts.models(Provider::Chatgpt).is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn long_manual_sign_in_urls_move_to_the_copy_channel() {
        let short = "https://chatgpt.com/auth";
        let (detail, copy) = manual_sign_in_detail(short);
        assert!(detail.contains(short));
        assert_eq!(copy, None);
        let long = format!("https://chatgpt.com/auth?state={}", "x".repeat(600));
        let (detail, copy) = manual_sign_in_detail(&long);
        #[cfg(target_os = "linux")]
        {
            assert_eq!(copy, Some(long.clone()));
            assert!(!detail.contains(&long));
            assert!(detail.contains("Copy Sign-in URL"));
        }
        #[cfg(not(target_os = "linux"))]
        {
            assert_eq!(copy, None);
            assert!(detail.contains(&long));
        }
    }

    #[test]
    fn a_browser_spawn_failure_cancels_codex_login() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("pm-account-spawn-{}", std::process::id()));
        std::fs::create_dir_all(root.join("home")).unwrap();
        let codex = root.join("codex");
        std::fs::write(&codex, r#"#!/usr/bin/python3
import json, os, sys
for line in sys.stdin:
    r = json.loads(line)
    m, i = r.get('method'), r.get('id')
    if m == 'account/read':
        print(json.dumps({'id': i, 'result': {'account': None}}), flush=True)
    elif m == 'account/login/start':
        print(json.dumps({'id': i, 'result': {'loginId': 'l', 'authUrl': 'https://chatgpt.com/auth'}}), flush=True)
    elif m == 'account/login/cancel':
        open(os.path.join(os.environ['CODEX_HOME'], 'login-cancelled'), 'w').close()
        print(json.dumps({'id': i, 'result': {}}), flush=True)
    elif i is not None:
        print(json.dumps({'id': i, 'result': {}}), flush=True)
"#).unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
        let environment = Environment {
            profile: root.join("profile"),
            vars: BTreeMap::from([
                ("HOME".into(), root.join("home").display().to_string()),
                ("PATH".into(), std::env::var("PATH").unwrap()),
                ("CODEX_BINARY".into(), codex.display().to_string()),
                (
                    "PM_AGENT_FAKE_KEYCHAIN".into(),
                    root.join("fake-keychain.json").display().to_string(),
                ),
            ]),
            ..Default::default()
        };
        let accounts = Accounts::new(
            environment,
            Arc::new(|_| Err("spawn failed".into())),
            Arc::new(|| {}),
        );
        let status = accounts.run(Provider::Chatgpt, Job::Connect, &AtomicBool::new(false));
        assert_eq!(status.state, State::Unavailable);
        assert_eq!(status.detail.as_deref(), Some("spawn failed"));
        assert!(root.join("profile/codex-runtime/login-cancelled").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    fn fake_codex_root(name: &str, script: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let root =
            std::env::temp_dir().join(format!("pm-account-{name}-{}", crate::runtime::unique()));
        std::fs::create_dir_all(root.join("home")).unwrap();
        let codex = root.join("codex");
        std::fs::write(&codex, script).unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
        root
    }

    fn fake_codex_environment(root: &std::path::Path) -> Environment {
        Environment {
            profile: root.join("profile"),
            vars: BTreeMap::from([
                ("HOME".into(), root.join("home").display().to_string()),
                ("PATH".into(), std::env::var("PATH").unwrap()),
                (
                    "CODEX_BINARY".into(),
                    root.join("codex").display().to_string(),
                ),
                (
                    "PM_AGENT_FAKE_KEYCHAIN".into(),
                    root.join("fake-keychain.json").display().to_string(),
                ),
            ]),
            ..Default::default()
        }
    }

    fn wait_for_slot(name: &'static str, accounts: &Accounts, worker: bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while accounts.slots.lock().unwrap()[name].worker != worker {
            assert!(
                Instant::now() < deadline,
                "worker state never became {worker}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn close_fails_a_queued_key_login_and_wipes_its_owner() {
        let root = fake_codex_root("close-queued-key", SLOW_CODEX);
        let accounts = Accounts::new(
            fake_codex_environment(&root),
            Arc::new(|_| panic!("a refresh never opens a browser")),
            Arc::new(|| {}),
        );
        accounts.refresh(Provider::Chatgpt);
        wait_for_slot("chatgpt", &accounts, true);
        let result = accounts
            .connect_openai_key_zeroizing(Zeroizing::new("sk-test-queued-close".to_owned()));
        assert!(matches!(
            accounts.slots.lock().unwrap()["chatgpt"].next,
            Some(Job::ConnectKey(_))
        ));
        accounts.close();
        assert_eq!(
            result.recv_timeout(Duration::from_secs(2)),
            Ok(Err("The API-key sign-in was cancelled.".into()))
        );
        assert!(accounts.slots.lock().unwrap()["chatgpt"].next.is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_worker_panic_fails_a_queued_key_login_and_frees_the_slot() {
        let root = fake_codex_root("panic-queued-key", SLOW_CODEX);
        let (entered, opener_entered) = mpsc::channel();
        let (release, opener_release) = mpsc::channel();
        let opener_release = Mutex::new(opener_release);
        let accounts = Accounts::new(
            fake_codex_environment(&root),
            Arc::new(move |_| {
                entered.send(()).unwrap();
                opener_release.lock().unwrap().recv().unwrap();
                panic!("intentional test panic in the account worker")
            }),
            Arc::new(|| {}),
        );
        accounts.connect(Provider::Chatgpt);
        opener_entered
            .recv_timeout(Duration::from_secs(5))
            .expect("the worker reached the browser opener");
        let result = accounts
            .connect_openai_key_zeroizing(Zeroizing::new("sk-test-queued-panic".to_owned()));
        assert!(matches!(
            accounts.slots.lock().unwrap()["chatgpt"].next,
            Some(Job::ConnectKey(_))
        ));
        release.send(()).unwrap();
        assert_eq!(
            result.recv_timeout(Duration::from_secs(5)),
            Ok(Err(KEY_LOGIN_FAILED.into()))
        );
        wait_for_slot("chatgpt", &accounts, false);
        assert!(accounts.slots.lock().unwrap()["chatgpt"].next.is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_api_key_login_error_never_echoes_the_key() {
        use std::os::unix::fs::PermissionsExt;
        let root =
            std::env::temp_dir().join(format!("pm-account-key-error-{}", std::process::id()));
        std::fs::create_dir_all(root.join("home")).unwrap();
        let codex = root.join("codex");
        std::fs::write(&codex, r#"#!/usr/bin/python3
import json, os, sys
for line in sys.stdin:
    r = json.loads(line)
    m, i = r.get('method'), r.get('id')
    if m == 'initialize':
        print(json.dumps({'id': i, 'result': {}}), flush=True)
    elif m == 'account/login/start':
        open(os.path.join(os.environ['CODEX_HOME'], 'login-request'), 'w').write(line)
        key = r.get('params', {}).get('apiKey', '')
        print(json.dumps({'id': i, 'error': {'code': -32000, 'message': 'refused key ' + key}}), flush=True)
    elif m == 'account/read':
        print(json.dumps({'id': i, 'result': {'account': None}}), flush=True)
    elif i is not None:
        print(json.dumps({'id': i, 'result': {}}), flush=True)
"#).unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
        let environment = Environment {
            profile: root.join("profile"),
            vars: BTreeMap::from([
                ("HOME".into(), root.join("home").display().to_string()),
                ("PATH".into(), std::env::var("PATH").unwrap()),
                ("CODEX_BINARY".into(), codex.display().to_string()),
                (
                    "PM_AGENT_FAKE_KEYCHAIN".into(),
                    root.join("fake-keychain.json").display().to_string(),
                ),
            ]),
            ..Default::default()
        };
        let accounts = Accounts::new(
            environment,
            Arc::new(|_| panic!("an API-key login never opens a browser")),
            Arc::new(|| {}),
        );
        let key = "sk-test-not-a-real-key";
        let (completion, result) = mpsc::channel();
        let status = accounts.run(
            Provider::Chatgpt,
            Job::ConnectKey(KeyLogin {
                key: Zeroizing::new(key.to_owned()),
                completion: Some(completion),
            }),
            &AtomicBool::new(false),
        );
        assert!(matches!(result.recv_timeout(REQUEST), Ok(Err(_))));
        assert_eq!(status.state, State::Unavailable);
        assert_eq!(
            status.detail.as_deref(),
            Some("Codex couldn’t sign in with that API key.")
        );
        assert!(!status.detail.as_deref().unwrap().contains(key));
        let request =
            std::fs::read_to_string(root.join("profile/codex-runtime/login-request")).unwrap();
        let request: Value = serde_json::from_str(&request).unwrap();
        assert_eq!(request["method"], "account/login/start");
        assert_eq!(request["params"]["type"], "apiKey");
        assert_eq!(request["params"]["apiKey"], key);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_browser_helper_failure_is_reported_while_login_keeps_polling() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("pm-account-browser-{}", std::process::id()));
        std::fs::create_dir_all(root.join("home")).unwrap();
        let codex = root.join("codex");
        std::fs::write(&codex, SLOW_CODEX).unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
        let environment = Environment {
            profile: root.join("profile"),
            vars: BTreeMap::from([
                ("HOME".into(), root.join("home").display().to_string()),
                ("PATH".into(), std::env::var("PATH").unwrap()),
                ("CODEX_BINARY".into(), codex.display().to_string()),
                (
                    "PM_AGENT_FAKE_KEYCHAIN".into(),
                    root.join("fake-keychain.json").display().to_string(),
                ),
            ]),
            ..Default::default()
        };
        let source = Arc::new(Mutex::new(std::sync::Weak::<Accounts>::new()));
        let read = source.clone();
        let (send, changes) = mpsc::channel();
        let accounts = Accounts::new(
            environment,
            Arc::new(move |_| {
                let (send_exit, outcome) = mpsc::channel();
                send_exit.send(Err("exit 1".to_owned())).unwrap();
                Ok(BrowserLaunch::with_outcome(outcome))
            }),
            Arc::new(move || {
                if let Some(accounts) = read.lock().unwrap().upgrade() {
                    let _ = send.send(accounts.status(Provider::Chatgpt));
                }
            }),
        );
        *source.lock().unwrap() = Arc::downgrade(&accounts);
        accounts.connect(Provider::Chatgpt);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut manual = false;
        let mut connected = false;
        while Instant::now() < deadline && !connected {
            let status = changes.recv_timeout(Duration::from_secs(10)).unwrap();
            if let Some(detail) = &status.detail {
                if detail.contains("open this URL manually: https://chatgpt.com/auth") {
                    assert_eq!(status.state, State::Connecting);
                    manual = true;
                }
            }
            connected = status.state == State::Connected;
        }
        assert!(manual, "the xdg-open failure was never published");
        assert!(connected, "the sign-in did not keep polling to completion");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn codex_keeps_its_own_file_login_and_never_reads_the_persons() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = std::env::temp_dir().join(format!("pm-account-{}", std::process::id()));
        let shared = root.join("home/.codex");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(shared.join("auth.json"), "{}").unwrap();
        let environment = Environment {
            profile: root.join("profile"),
            vars: BTreeMap::from([
                ("HOME".into(), root.join("home").display().to_string()),
                ("CODEX_HOME".into(), shared.display().to_string()),
            ]),
            ..Default::default()
        };
        let vars = environment.codex_vars().unwrap();
        let home = PathBuf::from(&vars["CODEX_HOME"]);
        assert_eq!(home, root.join("profile/codex-runtime"));
        assert_eq!(
            std::fs::metadata(&home).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // The person's own login is never copied in: they sign in inside Powermove.
        assert!(!home.join("auth.json").exists());
        let config = std::fs::read_to_string(home.join("config.toml")).unwrap();
        assert!(config.contains(if cfg!(target_os = "linux") {
            "cli_auth_credentials_store = \"keyring\""
        } else {
            "cli_auth_credentials_store = \"file\""
        }));
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn refresh_without_bundled_runtime_reports_disconnected_ready_for_on_demand_download() {
        let root =
            std::env::temp_dir().join(format!("pm-account-missing-{}", crate::runtime::unique()));
        let accounts = Accounts::new(
            Environment {
                profile: root.join("profile"),
                resources: None,
                ..Default::default()
            },
            Arc::new(|_| panic!("refresh never opens a browser")),
            Arc::new(|| {}),
        );
        let cancel = AtomicBool::default();
        for provider in [Provider::Chatgpt, Provider::Claude] {
            let status = accounts.run(provider, Job::Refresh, &cancel);
            assert_eq!(status.state, State::Disconnected, "{provider:?}");
            assert_eq!(status.detail, None, "{provider:?}");
        }
    }
}
