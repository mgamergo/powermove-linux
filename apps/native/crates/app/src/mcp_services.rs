//! Production hosts behind MCP's service traits. Everything here runs on MCP or
//! export workers. Exports and frames use the same child job as the Export panel.
use crate::mcp::Tools;
#[cfg(test)]
use pm_mcp::services::{MediaImport, MediaImporter, MediaRequest};
use crate::raster_overrides::OverrideWindows;
use anyhow::{Context, Result as AnyResult};
use pm_kernel::{KernelHandle, Published};
use pm_mcp::{
    CaptureRequest, EngineHook, Error, Result,
    export_jobs::Progress,
    media_tools::{FrameRequest, SheetRequest},
    services::{FrozenProject, McpServices},
    transport::ToolConnection,
};
use pm_model::json::to_canonical_string;
use pm_protocol::{
    color::{OutputColor, Precision},
    common::{FrameRate, SessionId, Size, TickRange, Ticks},
    priority::{AlphaOutput, ExportFormat, ExportSettings, JobSpec, JobState, QualityTier},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::{Duration, Instant},
};

type Resources = Arc<pm_engine_service::resources::ResourceSnapshot>;
/// Each open document's extension definitions (its window's), for the
/// captures and exports agents start; a request copies them when it starts.
static RESOURCES: Mutex<Option<HashMap<u64, Resources>>> = Mutex::new(None);
static SETTLED: std::sync::Condvar = std::sync::Condvar::new();
/// How long a capture or export waits for its window's extensions to load
/// before it goes ahead with what is registered (and says what is missing).
const EXTENSIONS_WAIT: Duration = Duration::from_secs(120);
/// Document `doc_id`'s window definitions (none: no window publication).
pub(crate) fn set_resources(doc_id: u64, resources: Option<Resources>) {
    let mut all = RESOURCES.lock().unwrap();
    let all = all.get_or_insert_with(HashMap::new);
    match resources {
        Some(resources) => all.insert(doc_id, resources),
        None => all.remove(&doc_id),
    };
    SETTLED.notify_all();
    if !all.contains_key(&doc_id) {
        NATIVE_ADMISSION.lock().unwrap().remove(&doc_id);
        NATIVE_CHANGED.notify_all();
    }
}
#[derive(Default)]
struct NativeProgress {
    identity: Arc<()>,
    revision: u64,
    loads: usize,
}
static NATIVE_ADMISSION: Mutex<std::collections::BTreeMap<u64, NativeProgress>> =
    Mutex::new(std::collections::BTreeMap::new());
static NATIVE_CHANGED: std::sync::Condvar = std::sync::Condvar::new();
pub(crate) struct NativeLoad {
    document: u64,
    identity: Arc<()>,
}
impl Drop for NativeLoad {
    fn drop(&mut self) {
        if let Some(progress) = NATIVE_ADMISSION.lock().unwrap().get_mut(&self.document)
            && Arc::ptr_eq(&progress.identity, &self.identity)
        {
            progress.loads = progress.loads.saturating_sub(1);
        }
        NATIVE_CHANGED.notify_all();
    }
}
pub(crate) fn begin_native_load(document: u64) -> NativeLoad {
    let mut all = NATIVE_ADMISSION.lock().unwrap();
    let progress = all.entry(document).or_default();
    progress.loads += 1;
    NativeLoad {
        document,
        identity: progress.identity.clone(),
    }
}
pub(crate) fn admit_native(document: u64, revision: u64) {
    NATIVE_ADMISSION
        .lock()
        .unwrap()
        .entry(document)
        .or_default()
        .revision = revision;
    NATIVE_CHANGED.notify_all();
}
fn native_ready(
    document: u64,
    revision: u64,
    wanted: bool,
    stop: &(dyn Fn() -> bool + Sync),
) -> AnyResult<()> {
    let deadline = Instant::now() + EXTENSIONS_WAIT;
    let mut all = NATIVE_ADMISSION.lock().unwrap();
    if !wanted && !all.contains_key(&document) {
        return Ok(());
    }
    loop {
        if stop() {
            return Err(anyhow::anyhow!(CAPTURE_STOPPED));
        }
        if all
            .get(&document)
            .is_some_and(|p| p.revision >= revision && p.loads == 0)
        {
            return Ok(());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(anyhow::anyhow!("Native extensions did not finish loading"));
        }
        all = NATIVE_CHANGED
            .wait_timeout(all, left.min(STOP_POLL))
            .unwrap()
            .0;
    }
}
/// The definitions some open window's extensions have settled on: the
/// profile's installed extensions, as any project open nowhere would load.
fn settled_resources(allowed: impl Fn(u64) -> bool) -> Option<Resources> {
    RESOURCES
        .lock()
        .unwrap()
        .as_ref()?
        .iter()
        .find(|(id, resources)| !resources.pending && allowed(**id))
        .map(|(_, resources)| resources.clone())
}
/// The wait for a document's extensions was stopped by who asked (a
/// cancelled export, a stopped capture).
#[derive(Debug, PartialEq)]
struct Stopped;
/// How often a waiting capture or export looks at its stop.
const STOP_POLL: Duration = Duration::from_millis(50);
/// Document `doc_id`'s definitions once its extensions have loaded: an
/// effect still loading is never exported or captured as not installed.
/// `wait: false` (an extension's own capture, which its realm may be loading
/// for) takes them as they are. A wait ends as soon as `stop` says so (the
/// person cancelled the export, the capture's task was stopped), not when
/// the extensions settle or the wait runs out.
fn resources_of(
    doc_id: u64,
    wait: bool,
    stop: &(dyn Fn() -> bool + Sync),
) -> std::result::Result<Option<Resources>, Stopped> {
    let deadline = Instant::now() + EXTENSIONS_WAIT;
    let mut all = RESOURCES.lock().unwrap();
    loop {
        let Some(resources) = all.as_ref().and_then(|all| all.get(&doc_id).cloned()) else {
            return Ok(None);
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if !wait || !resources.pending || left.is_zero() {
            return Ok(Some(resources));
        }
        if stop() {
            return Err(Stopped);
        }
        all = SETTLED.wait_timeout(all, left.min(STOP_POLL)).unwrap().0;
    }
}
/// A capture draws a missing effect bypassed, as the viewer does, but never
/// one its window's extensions may still register: past the wait it fails
/// saying the effect is still loading instead of showing the frame without it.
fn bypasses_missing(
    look: bool,
    resources: &pm_engine_service::resources::ResourceSnapshot,
) -> bool {
    look && !resources.pending
}
/// Install the production engine hosts. Call on a worker before serving.
pub fn connect_engine(
    tools: &Tools,
    activity: pm_engine_service::jobs::Activity,
    overrides: OverrideWindows,
) -> AnyResult<Arc<EngineJobs>> {
    connect_engine_with_executable(tools, activity, overrides, std::env::current_exe()?)
}

/// Shared service wiring for the app and an isolated engine-worker fixture.
pub(crate) fn connect_engine_with_executable(
    tools: &Tools,
    activity: pm_engine_service::jobs::Activity,
    overrides: OverrideWindows,
    executable: PathBuf,
) -> AnyResult<Arc<EngineJobs>> {
    let jobs = EngineJobs::new(
        tools.host.kernel.clone(),
        executable,
        activity,
        tools.host.profile.clone(),
        overrides,
    );
    let _ = jobs.app_host.set(Arc::downgrade(&tools.host));
    let mut automation = tools.automation.lock().unwrap();
    automation.export_child = jobs.clone();
    automation.media_importer = Some(jobs.clone());
    automation.speech = Some(crate::agent_speech::AgentSpeech::new(
        tools.host.kernel.clone(),
        tools.host.profile.clone(),
    ));
    automation.media_registry = Some(jobs.clone());
    automation.threads = Some(jobs.clone());
    automation.engine = Some(jobs.clone());
    let extensions = crate::extension_authoring::AppExtensions::new(tools.host.profile.clone());
    // Before any window scans: finish or undo a promotion a crash interrupted.
    if let Err(error) = pm_mcp::extensions::recover_all(&extensions) {
        eprintln!("Extension change recovery failed: {error}");
    }
    // Forks of built-in panels follow the shipped built-ins quietly: only a
    // launch after an update that changed one does any work, and only a clean
    // merge that builds replaces the fork (no prompt either way).
    {
        let profile = tools.host.profile.clone();
        std::thread::spawn(move || {
            let extensions = crate::extension_authoring::AppExtensions::new(profile);
            match pm_mcp::extensions::follow_shipped(&extensions) {
                Ok(outcomes) => {
                    for outcome in outcomes {
                        eprintln!("Fork follows the shipped built-in: {outcome}");
                    }
                }
                Err(error) => eprintln!("Following the shipped built-ins failed: {error}"),
            }
        });
    }
    // Then every extension's history: first versions, then the person's saves.
    crate::extension_history::start(tools.host.profile.clone());
    automation.extensions = Some(Arc::new(extensions));
    automation.store_reads = Some(Arc::new(StoreHttp));
    automation.services = Some(jobs.clone());
    Ok(jobs)
}

#[cfg(test)]
pub(crate) use crate::mcp::LiveBridgeServices;

impl McpServices for EngineJobs {
    fn control_call(
        &self,
        project: Option<&str>,
        op: &str,
        args: &serde_json::Value,
    ) -> Option<Result<serde_json::Value>> {
        crate::panel_bridge::live_bridge().and_then(|bridge| bridge.control_call(project, op, args))
    }

    fn capture_ui_snapshot(&self, project: Option<&str>) -> Option<Result<serde_json::Value>> {
        crate::panel_bridge::live_bridge().and_then(|bridge| bridge.capture_ui_snapshot(project))
    }

    fn record_ui_history(&self, project: Option<&str>, before: &serde_json::Value, after: &serde_json::Value) -> Option<Result<()>> {
        crate::panel_bridge::live_bridge().and_then(|bridge| {
            bridge.control_call(project, "ui.history.record", &serde_json::json!({"before":before,"after":after}))
                .map(|result|result.map(|_| ()))
        })
    }

    fn restore_ui_snapshot(
        &self,
        project: Option<&str>,
        snapshot: &serde_json::Value,
    ) -> Option<Result<()>> {
        crate::panel_bridge::live_bridge()
            .and_then(|bridge| bridge.restore_ui_snapshot(project, snapshot))
    }

    fn extension_ready_health(
        &self,
        project: Option<&str>,
        ids: &[String],
    ) -> Option<Result<serde_json::Value>> {
        let project_name = project?;
        let published = self.kernel.published(project_name)?;
        let _ = self.resources(&published, true, &|| false);
        let live_diag = crate::panel_bridge::live_bridge()
            .and_then(|bridge| bridge.extension_ready_health(Some(project_name), ids))
            .and_then(std::result::Result::ok);
        let roots = crate::extensions::roots(&self.profile);
        let Ok(mut rows) = pm_compat_runner::host::extension_health(&roots, Duration::from_secs(10))
        else {
            return None;
        };
        if let Some(diag) = live_diag {
            for row in &mut rows {
                let id_matches = row
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|id| ids.iter().any(|target| target == id));
                if id_matches {
                    if let Some(obj) = row.as_object_mut() {
                        obj.insert("nativeDiagnostics".to_string(), diag.clone());
                    }
                }
            }
        }
        Some(Ok(serde_json::Value::Array(rows)))
    }
}
/// The Store's public read routes over the system HTTP stack, for
/// `store_search`, `store_extension` and `store_source` (runs on MCP workers).
struct StoreHttp;
impl pm_mcp::store::StoreRead for StoreHttp {
    fn get(&self, request: pm_mcp::store::Request) -> Result<pm_mcp::store::Response> {
        let failed = |message: &str| Error {
            code: "store_error".into(),
            message: message.into(),
            backing: Some("native Store transport".into()),
        };
        let origin = url::Url::parse(pm_compat_runner::store_install::origin())
            .map_err(|_| Error::invalid("Invalid Store origin"))?;
        let mut url = origin
            .join(&request.path)
            .map_err(|_| Error::invalid("Invalid Store route"))?;
        if !request.path.starts_with("/v1/store/")
            || request.path.contains(['?', '#'])
            || url.origin() != origin.origin()
            || request.max_bytes > pm_mcp::store::JSON_LIMIT
        {
            return Err(Error::invalid("Invalid native Store read request"));
        }
        if !request.query.is_empty() {
            url.query_pairs_mut().extend_pairs(request.query);
        }
        // Never leaves the Store's origin, even by redirect. Transport errors
        // can carry hosts and system detail: none crosses MCP.
        let response = pm_compat_runner::net::get_within(
            pm_compat_runner::store_install::origin(),
            url.as_str(),
            request.max_bytes,
            30,
        )
        .map_err(|e| match e {
            pm_runtime_v8::Error::Host(m) if m.contains("sent elsewhere") => {
                failed("The Store redirected the read to another origin")
            }
            _ => failed("The Store didn't answer. Check the connection and try again."),
        })?;
        Ok(pm_mcp::store::Response {
            status: response.status,
            body: response.body,
        })
    }
}
struct HeadlessRuntime {
    actor: pm_kernel::KernelActor,
    tools: Tools,
    connection: crate::mcp::Connection,
}
impl HeadlessRuntime {
    fn shutdown(mut self, drain_exports: bool) -> Result<()> {
        let _ = self.connection.disconnect();
        let drained = if drain_exports {
            let export_jobs = self.tools.automation.lock().unwrap().export_jobs.clone();
            export_jobs.drain(export_jobs.limit)
        } else {
            Ok(())
        };
        let closed = self.tools.automation.lock().unwrap().close_headless();
        self.actor.shutdown();
        drained.and(closed)
    }
}

enum HeadlessMode {
    Idle,
    Proxy(pm_mcp::transport::Bridge),
    Headless(HeadlessRuntime),
    HandedOff,
}

struct HeadlessHandoff {
    mode: Arc<Mutex<HeadlessMode>>,
    export_jobs: Arc<pm_mcp::export_jobs::ExportJobs>,
}
impl pm_mcp::transport::HandoffHandler for HeadlessHandoff {
    fn check(&self) -> Result<()> {
        if self.export_jobs.has_running() {
            return Err(Error::invalid(
                "Powermove MCP is finishing a background export; try again once it completes.",
            ));
        }
        Ok(())
    }

    fn release(&self) -> Result<()> {
        let mut mode = self.mode.lock().unwrap_or_else(|e| e.into_inner());
        match std::mem::replace(&mut *mode, HeadlessMode::HandedOff) {
            HeadlessMode::Headless(runtime) => runtime.shutdown(false),
            other => {
                *mode = other;
                Ok(())
            }
        }
    }
}

fn wait_for_running_host(profile: &Path, timeout: Duration) -> Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        if pm_mcp::transport::has_running_host(profile)? {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

struct AdaptiveSession {
    profile: PathBuf,
    exports: PathBuf,
    agent_run: Option<String>,
    fonts: pm_render::text::host::RenderFonts,
    mode: Arc<Mutex<HeadlessMode>>,
    /// Kept on the stdio thread (never dropped inside a LoopbackServer handoff
    /// thread) so `LoopbackServer::shutdown()` can join cleanly on EOF.
    owned_servers: Vec<pm_mcp::transport::LoopbackServer>,
}

impl AdaptiveSession {
    fn new(
        profile: PathBuf,
        exports: PathBuf,
        agent_run: Option<String>,
        fonts: pm_render::text::host::RenderFonts,
    ) -> Self {
        Self {
            profile,
            exports,
            agent_run,
            fonts,
            mode: Arc::new(Mutex::new(HeadlessMode::Idle)),
            owned_servers: Vec::new(),
        }
    }

    fn start_headless(
        &self,
        launch: Option<PathBuf>,
    ) -> anyhow::Result<(HeadlessRuntime, pm_mcp::transport::LoopbackServer)> {
        let actor = pm_kernel::KernelActor::spawn(pm_kernel::KernelConfig {
            journal_root: Some(self.profile.join("journals")),
            backup_root: Some(self.profile.join("backups")),
            write_coordinator: Some(crate::file_coordination::system()),
            trash: Some(crate::file_coordination::trash()),
            text: Some(crate::text_host::text_host(&self.fonts)),
            ..Default::default()
        });
        let init = (|| -> anyhow::Result<(Tools, pm_mcp::transport::LoopbackServer)> {
            let host = crate::mcp::Host::new(actor.handle(), self.profile.clone());
            crate::mcp::attach(&host.kernel, &self.profile)?;
            if let Some(path) = launch {
                host.open(
                    crate::session::stable_id(&path),
                    pm_kernel::session::SessionSource::File(path),
                )?;
            }
            let tools = Tools::new(host, self.exports.clone());
            let jobs = connect_engine(&tools, Default::default(), Default::default())?;
            // Start the opened project's extensions now, but answer the agent at
            // once: a slow or failing load is each job's to wait for or report,
            // never a reason for the tool server not to start.
            if let Some(session) = tools.host.current()
                && let Some(published) = tools.host.kernel.published(&session.project)
            {
                std::thread::Builder::new()
                    .name("mcp-extensions-start".into())
                    .spawn(move || {
                        if let Err(error) = jobs.resources(&published, true, &never) {
                            eprintln!("Extensions of the opened project: {error}");
                        }
                    })?;
            }
            let export_jobs = tools.automation.lock().unwrap().export_jobs.clone();
            let shared = tools.clone();
            let handoff = HeadlessHandoff {
                mode: self.mode.clone(),
                export_jobs,
            };
            let server = pm_mcp::transport::LoopbackServer::start_headless_with(
                &self.profile,
                move || shared.connect(),
                handoff,
            )?;
            Ok((tools, server))
        })();
        match init {
            Ok((tools, server)) => {
                let mut connection = tools.connect();
                if let Some(run) = self.agent_run.as_deref() {
                    pm_mcp::transport::ToolConnection::bind_agent_run(&mut connection, run);
                }
                Ok((
                    HeadlessRuntime {
                        actor,
                        tools,
                        connection,
                    },
                    server,
                ))
            }
            Err(error) => {
                let _ = actor
                    .handle()
                    .shell(pm_kernel::session::ShellCall::ReleaseLibrary)
                    .wait();
                actor.shutdown();
                Err(error)
            }
        }
    }

    fn start_eager(&mut self, launch: Option<PathBuf>) -> anyhow::Result<()> {
        let (runtime, server) = self.start_headless(launch)?;
        self.owned_servers.push(server);
        *self.mode.lock().unwrap() = HeadlessMode::Headless(runtime);
        Ok(())
    }

    fn ensure_attached(&mut self, mode: &mut HeadlessMode) -> Result<()> {
        match mode {
            HeadlessMode::Headless(_) => return Ok(()),
            HeadlessMode::Proxy(bridge) => {
                if bridge.is_connected()
                    || pm_mcp::transport::has_running_host(&self.profile)?
                {
                    return Ok(());
                }
                *mode = HeadlessMode::Idle;
            }
            HeadlessMode::HandedOff => {
                let _ = wait_for_running_host(&self.profile, Duration::from_secs(3))?;
                *mode = HeadlessMode::Idle;
            }
            HeadlessMode::Idle => {}
        }
        if pm_mcp::transport::has_running_host(&self.profile)? {
            let bridge = pm_mcp::transport::Bridge::open(&self.profile, self.agent_run.clone())?;
            *mode = HeadlessMode::Proxy(bridge);
            return Ok(());
        }
        match self.start_headless(None) {
            Ok((runtime, server)) => {
                self.owned_servers.push(server);
                *mode = HeadlessMode::Headless(runtime);
                Ok(())
            }
            Err(error) => {
                if wait_for_running_host(&self.profile, Duration::from_secs(1))? {
                    let bridge =
                        pm_mcp::transport::Bridge::open(&self.profile, self.agent_run.clone())?;
                    *mode = HeadlessMode::Proxy(bridge);
                    return Ok(());
                }
                Err(Error::unavailable(error.to_string()))
            }
        }
    }
}

impl pm_mcp::transport::ToolConnection for AdaptiveSession {
    fn bind_agent_run(&mut self, token: &str) {
        self.agent_run = Some(token.to_owned());
        if let HeadlessMode::Headless(runtime) =
            &mut *self.mode.lock().unwrap_or_else(|e| e.into_inner())
        {
            runtime.connection.bind_agent_run(token);
        }
    }

    fn list(&mut self) -> Result<Value> {
        let mut mode = self.mode.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *mode {
            HeadlessMode::Idle | HeadlessMode::HandedOff => {
                Ok(json!(pm_mcp::catalog::served_tools()))
            }
            HeadlessMode::Proxy(bridge) => bridge.list(),
            HeadlessMode::Headless(runtime) => runtime.connection.list(),
        }
    }

    fn invoke(&mut self, name: &str, args: Value) -> Result<Value> {
        let mode_arc = self.mode.clone();
        let mut mode = mode_arc.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_attached(&mut mode)?;
        match &mut *mode {
            HeadlessMode::Proxy(bridge) => bridge.invoke(name, args),
            HeadlessMode::Headless(runtime) => runtime.connection.invoke(name, args),
            HeadlessMode::Idle | HeadlessMode::HandedOff => {
                Err(Error::unavailable("MCP host failed to attach"))
            }
        }
    }

    /// A call's progress lines: through the bridge to a running host (the
    /// headless host in this process has no channel back mid-call).
    fn invoke_progress(&mut self, name: &str, args: Value, on: &mut dyn FnMut(Value)) -> Result<Value> {
        let mode_arc = self.mode.clone();
        let mut mode = mode_arc.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_attached(&mut mode)?;
        match &mut *mode {
            HeadlessMode::Proxy(bridge) => bridge.invoke_progress(name, args, on),
            HeadlessMode::Headless(runtime) => runtime.connection.invoke(name, args),
            HeadlessMode::Idle | HeadlessMode::HandedOff => {
                Err(Error::unavailable("MCP host failed to attach"))
            }
        }
    }

    fn disconnect(&mut self) -> Result<()> {
        for mut server in self.owned_servers.drain(..) {
            server.shutdown();
        }
        let current = {
            let mut mode = self.mode.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *mode, HeadlessMode::Idle)
        };
        match current {
            HeadlessMode::Idle | HeadlessMode::HandedOff => Ok(()),
            HeadlessMode::Proxy(mut bridge) => bridge.disconnect(),
            // In a windowless owner, stdin EOF closes the client, not its export.
            HeadlessMode::Headless(runtime) => runtime.shutdown(true),
        }
    }
}

impl Drop for AdaptiveSession {
    fn drop(&mut self) {
        let _ = pm_mcp::transport::ToolConnection::disconnect(self);
    }
}

pub fn headless(
    profile: PathBuf,
    exports: PathBuf,
    launch: Option<PathBuf>,
    agent_run: Option<String>,
    eval: bool,
) -> anyhow::Result<()> {
    crate::mcp_extensions::run(move |fonts| -> anyhow::Result<()> {
        if eval {
            let actor = pm_kernel::KernelActor::spawn(pm_kernel::KernelConfig {
                journal_root: Some(profile.join("journals")),
                backup_root: Some(profile.join("backups")),
                write_coordinator: Some(crate::file_coordination::system()),
                trash: Some(crate::file_coordination::trash()),
                text: Some(crate::text_host::text_host(&fonts)),
                ..Default::default()
            });
            let host = crate::mcp::Host::new(actor.handle(), profile.clone());
            crate::mcp::attach(&host.kernel, &profile)?;
            if let Some(path) = launch {
                host.open(
                    crate::session::stable_id(&path),
                    pm_kernel::session::SessionSource::File(path),
                )?;
            }
            let tools = Tools::new(host, exports);
            let jobs = connect_engine(&tools, Default::default(), Default::default())?;
            if let Some(session) = tools.host.current()
                && let Some(published) = tools.host.kernel.published(&session.project)
            {
                std::thread::Builder::new()
                    .name("mcp-extensions-start".into())
                    .spawn(move || {
                        if let Err(error) = jobs.resources(&published, true, &never) {
                            eprintln!("Extensions of the opened project: {error}");
                        }
                    })?;
            }
            let shared = tools.clone();
            let server = pm_mcp::transport::LoopbackServer::start_unix_with(&profile, move || {
                shared.connect()
            })?;
            let result = pm_mcp::aero_rpc::serve(
                crate::headless_input::stdin(),
                std::io::stdout().lock(),
                tools.automation.clone(),
                profile,
            );
            drop(server);
            let exports = tools.automation.lock().unwrap().export_jobs.clone();
            let drained = exports.drain(exports.limit);
            let closed = tools.automation.lock().unwrap().close_headless();
            actor.shutdown();
            return result.and(drained).and(closed).map_err(Into::into);
        }
        let mut session = AdaptiveSession::new(profile, exports, agent_run, fonts);
        if launch.is_some() {
            session.start_eager(launch)?;
        }
        pm_mcp::transport::serve_stdio(
            crate::headless_input::stdin(),
            std::io::stdout().lock(),
            session,
        )
        .map_err(Into::into)
    })
}
struct ProjectExtensions {
    v4: Option<Arc<pm_builtins::Builtins>>,
    surfaces: HashMap<String, String>,
    project: String,
    host: Arc<pm_compat_runner::host::ExtensionHost>,
    /// Answers the raster overrides of this project's jobs, as a window's do.
    overrides: crate::raster_overrides::Overrides,
}
impl Drop for ProjectExtensions {
    fn drop(&mut self) {
        if let Some(runtime) = &self.v4 {
            runtime.close();
        }
    }
}
/// Starts engine child jobs from the running executable. `activity` lets the
/// viewer keep precedence over export bands, as it does for panel exports.
pub struct EngineJobs {
    kernel: KernelHandle,
    executable: PathBuf,
    activity: pm_engine_service::jobs::Activity,
    profile: PathBuf,
    cache: PathBuf,
    progress: Mutex<HashMap<u64, Progress>>,
    /// Whose extensions answer a project's raster overrides.
    overrides: OverrideWindows,
    /// Projects without a window still own the production V8 extension host.
    /// Its discovery, enabled preferences, reloads and Store confinement are
    /// identical to a window's; only DOM panels are absent.
    extensions: Mutex<HashMap<u64, ProjectExtensions>>,
    app_host: std::sync::OnceLock<std::sync::Weak<crate::mcp::Host>>,
}
impl EngineJobs {
    pub fn new(
        kernel: KernelHandle,
        executable: PathBuf,
        activity: pm_engine_service::jobs::Activity,
        profile: PathBuf,
        overrides: OverrideWindows,
    ) -> Arc<Self> {
        Arc::new(Self {
            kernel,
            executable,
            activity,
            cache: profile.join("cache/mcp"),
            profile,
            progress: Mutex::default(),
            overrides,
            extensions: Mutex::default(),
            app_host: Default::default(),
        })
    }

    fn settled_installed_resources(&self) -> Option<Resources> {
        let host = self.app_host.get().and_then(std::sync::Weak::upgrade);
        settled_resources(|id| {
            host.as_ref().is_none_or(|host| {
                let scope = host.project_extensions(id);
                scope.root.is_none() && scope.excluded.is_empty()
            })
        })
    }
    /// The definitions a job of `published` draws with: its window's, once
    /// that window's extensions have loaded when `wait` asks (ended early by
    /// `stop`: a cancelled export, a stopped capture), or with no window the
    /// same host started without a page.
    pub(crate) fn resources(
        &self,
        published: &Arc<Published>,
        wait: bool,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> AnyResult<Resources> {
        let settled = if wait {
            pm_compat_runner::host::settle_document(
                published.snapshot.doc_id,
                EXTENSIONS_WAIT,
                &|| stop(),
            )
            .map_err(|error| match error {
                pm_runtime_v8::Error::Host(message)
                    if message == pm_compat_runner::host::WAIT_STOPPED =>
                {
                    anyhow::anyhow!(CAPTURE_STOPPED)
                }
                error => anyhow::anyhow!("Extension definitions: {error}"),
            })?
        } else {
            None
        };
        // A settled owner is authoritative even if the UI has not replaced
        // an older pending pin yet. Do not wait on the UI a second time.
        let window = resources_of(published.snapshot.doc_id, wait && settled.is_none(), stop)
            .map_err(|Stopped| anyhow::anyhow!(CAPTURE_STOPPED))?;
        // A project open nowhere (Home's poster of its stored version): no
        // realm can load its extensions, as the kernel does not hold it, so
        // it draws with the definitions an open window has (the same
        // installed extensions), else with missing effects bypassed, as the
        // viewer draws them. Never a minute's wait for a load that cannot be.
        if window.is_none() && self.kernel.published(&published.project).is_none() {
            return Ok(self.settled_installed_resources().unwrap_or_default());
        }
        if let Some(mut resources) = window {
            if let Some(publication) = &settled {
                native_ready(
                    published.snapshot.doc_id,
                    publication.revision,
                    publication.native_surfaces,
                    stop,
                )?;
                resources = resources_of(published.snapshot.doc_id, false, stop)
                    .map_err(|Stopped| anyhow::anyhow!(CAPTURE_STOPPED))?
                    .ok_or_else(|| anyhow::anyhow!("The extension window closed"))?;
            }
            // Retire a worker host once the window owns this document again.
            self.extensions
                .lock()
                .unwrap()
                .remove(&published.snapshot.doc_id);
            if let Some(publication) = settled {
                // The owner can finish before the UI publishes its next pin.
                // Take definitions and availability from that single moment.
                let definitions = if publication.native_surfaces {
                    // native_ready waited for the window to pin its own
                    // isolates for this exact publication.
                    resources.definitions.clone()
                } else {
                    publication
                        .contributions
                        .as_deref()
                        .map(crate::extensions::definitions)
                        .unwrap_or_default()
                };
                let unavailable = crate::extensions::unavailable(&publication);
                if resources.definitions != definitions
                    || resources.unavailable != unavailable
                    || resources.pending
                {
                    let mut next = (*resources).clone();
                    next.generation += 1;
                    next.definitions = definitions;
                    next.unavailable = unavailable;
                    next.pending = !publication.settled;
                    next.loading = publication.loading;
                    return Ok(Arc::new(next));
                }
            }
            return Ok(resources);
        }
        let host = {
            let mut hosts = self.extensions.lock().unwrap();
            hosts.retain(|doc, entry| {
                // A closed/reopened document must not keep an old realm alive.
                self.kernel
                    .published(&entry.project)
                    .is_some_and(|p| p.snapshot.doc_id == *doc)
            });
            let entry = hosts.entry(published.snapshot.doc_id).or_insert_with(|| {
                // An extension that wraps the `raster` service draws here
                // as in a window: the same hooks, base rasters and fonts,
                // and a realm of its own for each delivery.
                let overrides = crate::raster_overrides::Overrides::windowless(
                    self.kernel.clone(),
                    published.project.clone(),
                    self.overrides.clone(),
                );
                let fonts = self.overrides.painters().fonts;
                let excluded = self
                    .app_host
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .map(|host| host.extension_exclusions(published.snapshot.doc_id))
                    .unwrap_or_default();
                let host = Arc::new(pm_compat_runner::host::ExtensionHost::start_scoped(
                    pm_compat_runner::host::HostConfig {
                        kernel: self.kernel.clone(),
                        project: published.project.clone(),
                        roots: crate::extensions::roots(&self.profile),
                        cache: self.profile.join("extensions-build"),
                        owner: None,
                        text: Some(crate::extensions::canvas_text(fonts)),
                        frames: None,
                        rasters: Some(overrides.hooks()),
                        clipboard: None,
                        vars: Some(crate::extensions::vars_source(&self.profile)),
                        wake: Arc::new(|| {}),
                    },
                    pm_compat_runner::host::ProjectScope {
                        excluded,
                        ..Default::default()
                    },
                ));
                overrides.connect(host.raster_inbox());
                crate::mcp_extensions::watch(&host);
                ProjectExtensions {
                    v4: None,
                    surfaces: HashMap::new(),
                    project: published.project.clone(),
                    host,
                    overrides,
                }
            });
            // A window that had taken the project over may have closed since.
            entry.overrides.register();
            entry.host.clone()
        };
        // Cancel reaches this wait too; a load no realm will finish answers
        // with its failure instead of a minute's wait.
        let (generation, value) = host
            .wait_contributions(Duration::from_secs(60), stop)
            .map_err(|error| match error {
                pm_runtime_v8::Error::Host(message)
                    if message == pm_compat_runner::host::WAIT_STOPPED =>
                {
                    anyhow::anyhow!(CAPTURE_STOPPED)
                }
                pm_runtime_v8::Error::Host(message) => anyhow::anyhow!(message),
                error => anyhow::anyhow!(error),
            })?;
        // Native v4 extensions have their own isolate. Windowless MCP needs
        // those isolates too: validation's temporary mounts are not providers.
        let wanted = host.surfaces();
        let (runtime, mounts) = {
            let mut hosts = self.extensions.lock().unwrap();
            let entry = hosts
                .get_mut(&published.snapshot.doc_id)
                .ok_or_else(|| anyhow::anyhow!("Extension project closed"))?;
            if entry.v4.is_none() && !wanted.is_empty() {
                entry.v4 = Some(Arc::new(pm_builtins::Builtins::new(
                    self.kernel.clone(),
                    &published.project,
                    || {},
                )?));
            }
            let runtime = entry.v4.clone();
            let gone: Vec<_> = entry
                .surfaces
                .keys()
                .filter(|id| !wanted.iter().any(|surface| surface["id"] == id.as_str()))
                .cloned()
                .collect();
            for id in gone {
                if let Some(runtime) = &runtime {
                    runtime.unmount_extension(&id);
                }
                entry.surfaces.remove(&id);
            }
            let mounts: Vec<_> = wanted
                .into_iter()
                .filter(|surface| {
                    let id = surface["id"].as_str().unwrap_or_default();
                    let hash = surface["graph"]["hash"].as_str().unwrap_or_default();
                    entry.surfaces.get(id).is_none_or(|old| old != hash)
                })
                .collect();
            (runtime, mounts)
        };
        if let Some(runtime) = &runtime {
            for surface in mounts {
                let id = surface["id"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("v4 extension id"))?;
                runtime.unmount_extension(id);
                let ticket = runtime.mount_extension(id, &surface["graph"], None)?;
                crate::ticket::answer(ticket, Instant::now() + Duration::from_secs(10))
                    .ok_or_else(|| anyhow::anyhow!("v4 effect activation timed out"))??;
                if let Some(error) = runtime.take_errors().first() {
                    return Err(anyhow::anyhow!("{id}: {error}"));
                }
                if let Some(entry) = self
                    .extensions
                    .lock()
                    .unwrap()
                    .get_mut(&published.snapshot.doc_id)
                {
                    entry.surfaces.insert(
                        id.into(),
                        surface["graph"]["hash"].as_str().unwrap_or_default().into(),
                    );
                }
            }
        }
        Ok(Arc::new(pm_engine_service::resources::ResourceSnapshot {
            generation,
            definitions: crate::extensions::native_effect_definitions(
                runtime.as_deref(),
                crate::extensions::definitions(&value),
            ),
            unavailable: crate::extensions::unavailable(&host.publication()),
            ..Default::default()
        }))
    }
    fn published(&self, frozen: &FrozenProject) -> Result<Arc<Published>> {
        let published = self.published_at(&frozen.project_id, frozen.document_id, frozen.revision)?;
        if let Some(comp) = frozen.project["compId"].as_str()
            && published.snapshot.open_comp().as_deref() != Some(comp)
        {
            // Render a private projection, without publishing editor navigation.
            let mut targeted = (*published).clone();
            targeted.snapshot =
                pm_mcp::automation::composition_snapshot(&published.snapshot, comp)?;
            return Ok(Arc::new(targeted));
        }
        Ok(published)
    }

    fn published_at(&self, id: &str, document: u64, revision: u64) -> Result<Arc<Published>> {
        self.kernel
            .published(id)
            .filter(|p| p.snapshot.doc_id == document && p.revision() == revision)
            .ok_or_else(|| Error::conflict("The composition changed during engine work"))
    }

}
#[path = "mcp_export.rs"]
mod export;
use export::{failed, finished};
#[cfg(test)]
use export::sheet_options;

/// One composition frame as PNG bytes, through the production export renderer.
/// The extension realm's `render.renderFrameTo`/`snapshot`: the open
/// composition of `project`, rendered by the engine as one PNG frame.
pub(crate) fn frame_renderer(
    kernel: KernelHandle,
    project: String,
    profile: PathBuf,
    overrides: OverrideWindows,
    capture: Capture,
) -> AnyResult<pm_compat_runner::FrameRenderer> {
    let jobs = EngineJobs::new(
        kernel.clone(),
        std::env::current_exe()?,
        Default::default(),
        profile,
        overrides,
    );
    let epochs = jobs.overrides.clone();
    let pins = jobs.clone();
    Ok(cached_frames(
        kernel,
        project,
        move |doc_id| epochs.of(doc_id).and_then(|o| o.epoch()),
        // An extension's own capture never waits for its realm's load.
        move |published, request| {
            pins.resources(
                published,
                capture != Capture::ExtensionSnapshot,
                request.stop,
            )
            .map_err(|e| e.to_string())
        },
        move |published, request, resources| {
            let root = published.snapshot.root().ok_or("No open project")?;
            let open = published.snapshot.open_comp();
            let comp = pm_kernel::model::comp_node(root, open.as_deref()).unwrap_or(root);
            let fps = comp
                .get("fps")
                .and_then(|n| n.to_value().as_f64())
                .unwrap_or(30.);
            std::fs::create_dir_all(&jobs.cache).map_err(|e| e.to_string())?;
            let look = Look {
                alpha: AlphaOutput::None,
                motion_blur: request.motion_blur,
            };
            // An extension's snapshot (renderFrameTo, PM.Export.snapshot) is a
            // delivery: offline media refuses, so no Media Offline card is ever
            // cached here or saved by an extension. Home's poster is a look at
            // the project and draws the card (its renderer is its own).
            frame(
                &jobs,
                published,
                fps,
                request.time,
                Size::new(request.width, request.height),
                look,
                request.stop,
                capture,
                resources,
            )
            .map_err(|e| e.to_string())
        },
    ))
}
/// A frame renderer that keeps the last few frames it drew: a panel that asks
/// for the same frame again (thumbnails, a check on every redraw) gets it
/// without a render. A kept frame is the same document revision drawn by the
/// same override wrappers (`epoch`) and the same extension definitions: the
/// resources are pinned (`pin`) before the lookup and `render` draws with
/// those, so a frame drawn before an extension reloaded is never the answer
/// after it. While extensions load nothing is kept or served: a frame drawn
/// then lacks, or is about to gain, an effect.
fn cached_frames(
    kernel: KernelHandle,
    project: String,
    epoch: impl Fn(u64) -> Option<u64> + Send + Sync + 'static,
    pin: impl Fn(
        &Arc<Published>,
        &pm_compat_runner::FrameRequest,
    ) -> std::result::Result<Resources, String>
    + Send
    + Sync
    + 'static,
    render: impl Fn(
        &Arc<Published>,
        &pm_compat_runner::FrameRequest,
        Resources,
    ) -> std::result::Result<Vec<u8>, String>
    + Send
    + Sync
    + 'static,
) -> pm_compat_runner::FrameRenderer {
    let cache: Mutex<std::collections::VecDeque<(String, Arc<Vec<u8>>)>> = Mutex::default();
    Arc::new(move |request: &pm_compat_runner::FrameRequest| {
        let published = match &request.published {
            Some(frozen) => frozen.clone(),
            None => kernel.published(&project).ok_or("No open project")?,
        };
        let doc_id = published.snapshot.doc_id;
        let resources = pin(&published, request)?;
        let key = if resources.pending {
            None
        } else {
            // A windowless v4 provider can change independently of the compat
            // publication number. A refreshed stale window pin can reuse that
            // number too: cache the actual pinned definitions, not just it.
            let pins = serde_json::to_vec(resources.as_ref()).map_err(|e| e.to_string())?;
            Some(format!(
                "{doc_id}:{}:{:?}:{}:{}:{}x{}:{}",
                published.revision(),
                epoch(doc_id),
                blake3::hash(&pins).to_hex(),
                request.time.to_bits(),
                request.width,
                request.height,
                request.motion_blur
            ))
        };
        if let Some(key) = &key
            && let Some((_, png)) = cache.lock().unwrap().iter().find(|(k, _)| k == key)
        {
            return Ok(png.as_ref().clone());
        }
        let png = render(&published, request, resources)?;
        if let Some(key) = key {
            let mut cache = cache.lock().unwrap();
            if cache.len() >= 4 {
                cache.pop_front();
            }
            cache.push_back((key, Arc::new(png.clone())));
        }
        Ok(png)
    })
}
/// How a captured frame looks: MCP captures keep alpha; an extension's
/// `renderFrameTo` is opaque over black with motion blur, as main draws it.
#[derive(Clone, Copy)]
pub(crate) struct Look {
    alpha: AlphaOutput,
    motion_blur: bool,
}
/// An agent's still and contact sheet: opaque over the composition's
/// background, as the viewer shows it (v1's snapshots were JPEGs).
const MCP_LOOK: Look = Look {
    alpha: AlphaOutput::None,
    motion_blur: false,
};
fn never() -> bool {
    false
}
const CAPTURE_STOPPED: &str = "The frame capture was stopped";
/// Renders one frame; `stop` cancels the export (a stopped task, a deadline).
/// Who asked for a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Capture {
    /// An agent's render_frames: a look at the project.
    AgentStill,
    /// An extension's renderFrameTo or PM.Export.snapshot: a delivery.
    ExtensionSnapshot,
    /// A composition sheet.
    Sheet,
    /// Home's poster frame of a project: a look at it.
    Poster,
}
impl Capture {
    /// An agent's still draws the Media Offline card; Home's poster draws
    /// offline media as nothing (the card says what is missing, quietly); a
    /// delivery refuses offline media, as an export does.
    pub(crate) fn draws_offline_cards(self) -> bool {
        matches!(self, Capture::AgentStill)
    }
}
#[allow(clippy::too_many_arguments)]
fn frame(
    jobs: &EngineJobs,
    published: &Arc<Published>,
    fps: f64,
    time: f64,
    size: Size,
    look: Look,
    stop: &(dyn Fn() -> bool + Sync),
    capture: Capture,
    resources: Resources,
) -> AnyResult<Vec<u8>> {
    // Home's poster draws 3D at Draft: a card needs the picture, not a
    // clean render. A project with no 3D asks for nothing.
    let studio_quality = (matches!(capture, Capture::Poster)
        && pm_engine_service::draws_studio(
            &published.snapshot.document,
            &published.snapshot.render_comp(),
        ))
    .then(|| serde_json::json!("draft"));
    frame_with(
        jobs,
        published,
        fps,
        time,
        size,
        look,
        stop,
        capture,
        studio_quality,
        resources,
    )
}
/// How many frames an agent's look renders at once: each is its own engine
/// job (a child process that opens, seeks and decodes its media), so they
/// run side by side instead of one after another.
const FRAMES_AT_ONCE: usize = 4;
/// Frames of `published` at `times` for an agent's look, in order, rendered
/// [`FRAMES_AT_ONCE`] at a time. Past `budget` no new frames start and those
/// finished are returned (at least one round).
#[allow(clippy::too_many_arguments)]
fn frames_side_by_side(
    jobs: &EngineJobs,
    published: &Arc<Published>,
    fps: f64,
    times: &[f64],
    size: Size,
    capture: Capture,
    resources: &Resources,
    budget: Option<Duration>,
) -> AnyResult<Vec<Vec<u8>>> {
    let started = Instant::now();
    let mut out = Vec::with_capacity(times.len());
    for round in times.chunks(FRAMES_AT_ONCE) {
        if !out.is_empty() && budget.is_some_and(|b| started.elapsed() > b) {
            break;
        }
        let rendered: Vec<AnyResult<Vec<u8>>> = std::thread::scope(|s| {
            let running: Vec<_> = round
                .iter()
                .map(|&time| {
                    let resources = resources.clone();
                    s.spawn(move || {
                        frame(jobs, published, fps, time, size, MCP_LOOK, &never, capture, resources)
                    })
                })
                .collect();
            running
                .into_iter()
                .map(|r| r.join().unwrap_or_else(|_| Err(anyhow::anyhow!("A frame render failed."))))
                .collect()
        });
        for bytes in rendered {
            out.push(bytes?);
        }
    }
    Ok(out)
}
#[allow(clippy::too_many_arguments)]
fn frame_with(
    jobs: &EngineJobs,
    published: &Arc<Published>,
    fps: f64,
    time: f64,
    size: Size,
    look: Look,
    stop: &(dyn Fn() -> bool + Sync),
    capture: Capture,
    studio_quality: Option<serde_json::Value>,
    resources: Resources,
) -> AnyResult<Vec<u8>> {
    let rate = pm_time::rate_from_document(None, fps)?.rate;
    let start = pm_time::ticks_from_seconds(time)?;
    let span = rate.den() as f64 / rate.num() as f64;
    let end = pm_time::ticks_from_seconds(time + span)?;
    let output = tempfile::tempdir_in(jobs.cache.as_path())?;
    let destination = output.path().join("frame");
    let settings = ExportSettings {
        format: ExportFormat::PngSequence { sixteen_bit: false },
        alpha: look.alpha,
        quality: QualityTier::High,
        size,
        frame_rate: FrameRate::new(u32::try_from(rate.num())?, u32::try_from(rate.den())?),
        range: TickRange {
            start: Ticks::new(start)?,
            end: Ticks::new(end)?,
        },
        audio: false,
        audio_index_playhead: None,
        motion_blur: look.motion_blur,
        color: OutputColor::SrgbImage,
        precision: Precision::Float16,
        dither: false,
        // A look at the project, as the viewer shows it: proxy-only media
        // draws from its proxy. Exports still refuse it without a choice.
        draft_from_proxies: true,
        delivery: Default::default(),
    };
    let handle = jobs.start(
        published,
        settings,
        destination,
        false,
        true,
        capture.draws_offline_cards(),
        capture == Capture::Poster,
        studio_quality,
        None,
        resources,
    )?;
    while matches!(
        handle.status().state,
        JobState::Queued | JobState::Running | JobState::WaitingForMedia
    ) {
        if stop() {
            handle.cancel();
            let _ = handle.wait();
            anyhow::bail!(CAPTURE_STOPPED);
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    let (directory, notes) = finished(handle)?;
    if capture == Capture::Poster {
        // What the poster left out, for Home's card to say quietly.
        let left_out = notes.iter().any(|n| n.starts_with("Exported without"));
        poster_left_out(&published.project, left_out);
    }
    first_png(&directory)
}
/// Projects whose last poster left offline media out.
static POSTER_LEFT_OUT: Mutex<Option<std::collections::HashSet<String>>> = Mutex::new(None);
fn poster_left_out(project: &str, left_out: bool) {
    let mut all = POSTER_LEFT_OUT.lock().unwrap();
    let all = all.get_or_insert_with(Default::default);
    if left_out {
        all.insert(project.to_owned());
    } else {
        all.remove(project);
    }
}
/// Whether `project`'s last poster left offline media out.
pub(crate) fn poster_missed_media(project: &str) -> bool {
    POSTER_LEFT_OUT
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|all| all.contains(project))
}
fn first_png(directory: &Path) -> AnyResult<Vec<u8>> {
    let mut frames = std::fs::read_dir(directory)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|e| e == "png"))
        .collect::<Vec<_>>();
    frames.sort();
    Ok(std::fs::read(
        frames.first().context("Render produced no frame")?,
    )?)
}
/// Import Media's kinds and types, plus the 3D models only agents import.
#[path = "mcp_import.rs"]
mod import;
#[path = "mcp_media.rs"]
mod media_io;
pub(crate) use media_io::{Rgba, decode_png, fit, image, png};
#[cfg(test)]
use media_io::picture_shift;
impl EngineJobs {
    fn prepare_definitions_on_host(&self, project: &str, document: u64, revision: u64) -> Result<()> {
        let published = self
            .kernel
            .published(project)
            .filter(|p| p.snapshot.doc_id == document && p.revision() == revision)
            .ok_or_else(|| Error::conflict("The project changed while loading its effects"))?;
        self.resources(&published, true, &|| false)
            .map(|_| ())
            .map_err(|error| Error::invalid(error.to_string()))
    }

    fn eval_registrations_on_host(&self, project: &str, document: u64, revision: u64) -> Result<Value> {
        use pm_protocol::definitions::DefinitionKind;
        let published = self.published_at(project, document, revision)?;
        let resources = self.resources(&published, true, &never).map_err(failed)?;
        let host = self
            .extensions
            .lock()
            .unwrap()
            .get(&document)
            .map(|entry| (entry.host.clone(), entry.v4.clone()));
        let mut owners = std::collections::BTreeMap::<String, String>::new();
        let mut panels = Vec::new();
        if let Some((host, runtime)) = host {
            let publication = host.publication();
            for (extension, definitions) in publication.provides {
                for id in definitions {
                    owners.insert(id, extension.clone());
                }
            }
            if let Some(contributions) = publication.contributions {
                for panel in contributions["panels"].as_array().into_iter().flatten() {
                    if let (Some(id), Some(owner)) =
                        (panel["id"].as_str(), panel["ownerId"].as_str())
                    {
                        panels.push(json!({"id":id,"extension":owner,"parameters":[]}));
                    }
                }
            }
            for (owner, definition) in runtime.iter().flat_map(|rt| rt.extension_effects()) {
                owners.insert(definition.id.as_str().into(), owner);
            }
        }
        let definitions = |kind| {
            resources.definitions.iter().filter(|def| def.kind == kind).map(|def| {
            let id = def.id.as_str();
            json!({"id":id,"extension":owners.get(id),"parameters":def.params.iter().map(|param|param.key()).collect::<Vec<_>>()})
        }).collect::<Vec<_>>()
        };
        Ok(
            json!({"registeredEffects":definitions(DefinitionKind::Effect),
            "registeredTransitions":definitions(DefinitionKind::Transition),"registeredPanels":panels}),
        )
    }

    fn extension_probe_on_host(
        &self,
        project: &str,
        document: u64,
        revision: u64,
        ids: &[String],
    ) -> Result<Value> {
        use pm_protocol::definitions::DefinitionKind;
        let published = self.published_at(project, document, revision)?;
        let resources = self.resources(&published, true, &never).map_err(failed)?;
        let registrations = self.eval_registrations(project, document, revision)?;
        let owned = ["registeredEffects", "registeredTransitions"]
            .into_iter()
            .flat_map(|key| registrations[key].as_array().into_iter().flatten())
            .filter(|row| {
                row["extension"]
                    .as_str()
                    .is_some_and(|id| ids.iter().any(|expected| expected == id))
            })
            .filter_map(|row| row["id"].as_str())
            .collect::<std::collections::BTreeSet<_>>();
        // Authored definitions are namespaced by the optional registration
        // origin in a live window. Do not infer ownership from source files.
        let mut probes = Vec::new();
        for definition in &resources.definitions {
            if matches!(
                definition.kind,
                DefinitionKind::Effect | DefinitionKind::Transition
            ) && owned.contains(definition.id.as_str())
            {
                probes.push(crate::effect_lab::probe(definition).map_err(failed)?);
            }
        }
        Ok(json!(probes))
    }

    fn measure_frame_time_on_host(
        &self,
        project: &str,
        document: u64,
        revision: u64,
        args: &Value,
    ) -> Result<Value> {
        let target = args["target"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| Error::invalid("Name the enabled effect or transition to measure."))?;
        let times = args["times"]
            .as_array()
            .filter(|times| !times.is_empty() && times.len() <= 24)
            .ok_or_else(|| Error::invalid("Supply from 1 to 24 frame times."))?;
        let samples = args["samples"]
            .as_u64()
            .filter(|n| (1..=32).contains(n))
            .ok_or_else(|| Error::invalid("Choose from 1 to 32 paired measurements."))?;
        let width = args["width"]
            .as_u64()
            .filter(|n| (160..=1920).contains(n))
            .ok_or_else(|| Error::invalid("Choose an output width from 160 to 1920."))?
            as u32;
        let published = self.published_at(project, document, revision)?;
        let comp = published.snapshot.render_comp();
        let comp = comp.as_str();
        let original = &published.snapshot.document;
        let mut raw: Value = serde_json::from_str(&to_canonical_string(
            &original
                .to_value()
                .ok_or_else(|| Error::invalid("Missing composition"))?,
        ))
        .map_err(failed)?;
        // The stored document keeps every composition, the main one included,
        // under comps; a document without that entry keeps its layers at the root.
        let project_node = if raw["comps"].get(comp).is_some() {
            &mut raw["comps"][comp]
        } else {
            &mut raw
        };
        let w = project_node["w"].as_f64().unwrap_or(1920.);
        let h = project_node["h"].as_f64().unwrap_or(1080.);
        let height = (h * f64::from(width) / w).round().clamp(2., 1920.) as u32;
        let mut active = Vec::new();
        for layer in project_node["layers"].as_array_mut().into_iter().flatten() {
            if layer["on"] == false {
                continue;
            }
            let from = layer["from"].as_f64().unwrap_or_default();
            let end = from + layer["dur"].as_f64().unwrap_or_default();
            for effect in layer["fx"].as_array_mut().into_iter().flatten() {
                if (effect["type"] == target || effect["id"] == target) && effect["on"] != false {
                    effect["on"] = json!(false);
                    active.push((from, end));
                }
            }
            for edge in ["transitionIn", "transitionOut"] {
                if layer[edge]["type"] == target {
                    let duration = layer[edge]["dur"].as_f64().unwrap_or_default();
                    active.push(if edge == "transitionIn" {
                        (from, from + duration)
                    } else {
                        (end - duration, end)
                    });
                    layer[edge] = Value::Null;
                }
            }
        }
        if active.is_empty() {
            return Err(Error::invalid(format!(
                "{target} is not a switched-on effect or transition of a switched-on layer in composition {comp}. Name an effect type, effect id or transition type the composition uses."
            )));
        }
        let times = times
            .iter()
            .map(|time| {
                time.as_f64()
                    .filter(|time| {
                        time.is_finite()
                            && active.iter().any(|(from, end)| time >= from && time < end)
                    })
                    .ok_or_else(|| {
                        Error::invalid(format!("{target} is not active at frame time {time}."))
                    })
            })
            .collect::<Result<Vec<_>>>()?;
        let mut disabled = pm_model::Document::new(
            Some(pm_model::json::parse(&raw.to_string()).map_err(failed)?),
            revision + 1,
        );
        disabled.set_saving_app_version(original.saving_app_version().map(str::to_owned));
        let resources = self.resources(&published, true, &never).map_err(failed)?;
        let media = crate::media::for_session(
            &published.snapshot,
            &published.media,
            published.path.as_deref(),
            &crate::media::cache_root(&self.profile),
        )
        .map_err(failed)?;
        let resolver = pm_render::MapResolver {
            paths: media.catalog.originals.into_iter().collect(),
            ..Default::default()
        };
        let mut renderer = pm_render::Renderer::headless().map_err(failed)?;
        let failures = renderer
            .set_document_effects(original, &resources.definitions)
            .map_err(failed)?;
        if !failures.is_empty() || !renderer.missing_effects().is_empty() {
            return Err(Error::invalid(
                "Some effects failed to load. Fix the definitions before timing the project.",
            ));
        }
        let mut request =
            pm_render::RenderRequest::sized(Size::new(width, height), Precision::Float16);
        request.export = true;
        let mut enabled_ms = Vec::new();
        let mut disabled_ms = Vec::new();
        for time in times {
            let ticks =
                Ticks::new(pm_time::ticks_from_seconds(time).map_err(failed)?).map_err(failed)?;
            let mut render = |tree: &pm_model::Document| -> Result<f64> {
                let started = Instant::now();
                let frame = renderer
                    .render(tree, comp, ticks, &request, &resolver)
                    .map_err(failed)?;
                if !frame.failures.is_empty() {
                    return Err(Error::invalid(format!(
                        "Frame {time} failed: {:?}",
                        frame.failures
                    )));
                }
                renderer.wait_idle();
                let ms = started.elapsed().as_secs_f64() * 1000.;
                renderer.recycle(frame);
                Ok(ms)
            };
            render(original)?;
            render(&disabled)?;
            for i in 0..samples {
                if i % 2 == 0 {
                    enabled_ms.push(render(original)?);
                    disabled_ms.push(render(&disabled)?);
                } else {
                    disabled_ms.push(render(&disabled)?);
                    enabled_ms.push(render(original)?);
                }
            }
        }
        self.published_at(project, document, revision)?;
        Ok(json!({"revision":revision,"enabledMs":enabled_ms,"disabledMs":disabled_ms}))
    }

    fn snapshot_frames(&self, request: &CaptureRequest, frozen: &FrozenProject) -> Result<Vec<Vec<u8>>> {
        let published = self.published(frozen)?;
        let project = &frozen.project;
        let (w, h) = (
            project["w"].as_f64().unwrap_or(1920.),
            project["h"].as_f64().unwrap_or(1080.),
        );
        let fps = project["fps"].as_f64().unwrap_or(30.);
        // Electron's snapshot width is a maximum: small compositions retain
        // their authored pixel grid instead of being enlarged for an agent.
        let scale = (f64::from(request.width.clamp(160, 8192)) / w).min(1.0);
        let width = (w * scale).round().max(2.0) as u32;
        let height = (h * scale).round().max(2.0) as u32;
        std::fs::create_dir_all(&self.cache)?;
        // render_frames is a look at the project: offline media draws the
        // Media Offline card. Nothing caches these stills.
        let resources = self.resources(&published, true, &never).map_err(failed)?;
        let size = Size::new(width, height);
        frames_side_by_side(
            self,
            &published,
            fps,
            &request.times,
            size,
            Capture::AgentStill,
            &resources,
            None,
        )
        .map_err(failed)
    }
    fn layout_on_host(&self, request: &FrameRequest) -> Result<pm_mcp::media_tools::Layout> {
        let times: Vec<f64> = request.frames.iter().map(|f| f.source).collect();
        let frames = self.source_frames(&request.request, &times, (request.width, request.height))?;
        let frames_out = frames
            .iter()
            .map(|(pixels, w, h)| pm_mcp::media_tools::FrameLayout {
                faces: crate::faces::in_one(pixels, *w, *h),
                bodies: crate::faces::bodies_in_one(pixels, *w, *h),
                text: crate::overlays::text_lines(pixels, *w, *h),
            })
            .collect();
        Ok(pm_mcp::media_tools::Layout { frames: frames_out, graphics: crate::overlays::graphics(&frames) })
    }
    fn faces_on_host(&self, request: &FrameRequest) -> Result<Vec<[f64; 4]>> {
        let times: Vec<f64> = request.frames.iter().map(|f| f.source).collect();
        let frames = self.source_frames(&request.request, &times, (request.width, request.height))?;
        Ok(crate::faces::detect(&frames))
    }
    /// Each cell is a full engine job, so a long sheet returns a finished prefix.
    fn sheet_frames(&self, request: &SheetRequest, times: &[f64]) -> Result<Vec<Vec<u8>>> {
        let frozen = &request.request.snapshot;
        let published = self.published(frozen)?;
        let fps = frozen.project["fps"].as_f64().unwrap_or(30.);
        let size = Size::new(request.plan.cell_width, request.plan.cell_height);
        std::fs::create_dir_all(&self.cache)?;
        let resources = self.resources(&published, true, &never).map_err(failed)?;
        frames_side_by_side(
            self,
            &published,
            fps,
            times,
            size,
            Capture::Sheet,
            &resources,
            Some(Duration::from_secs(45)),
        )
        .map_err(failed)
    }
}

impl EngineJobs {
    fn lab_definition(
        &self,
        request: &pm_mcp::effect_lab::Request,
        context: &pm_mcp::effect_lab::Context,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<pm_protocol::definitions::DefinitionSnapshot> {
        use pm_protocol::definitions::{DefinitionKind, DefinitionSnapshot};
        let find = |defs: &[DefinitionSnapshot]| {
            defs.iter()
                .find(|definition| {
                    definition.kind == DefinitionKind::Effect
                        && definition.id.as_str() == request.effect_id
                })
                .cloned()
        };
        let staged = request.extension_id.as_deref().or_else(|| {
            // Stage and live start with the same files. Prefer an explicitly
            // selected draft, or a new/changed package named like its effect.
            context.stage.as_ref().and_then(|stage| {
                pm_mcp::extensions::is_draft(stage, &request.effect_id)
                    .then_some(request.effect_id.as_str())
            })
        });
        if let Some(id) = staged {
            let stage = context.stage.as_ref().ok_or_else(|| {
                Error::invalid("This session has no extension staging directory.")
            })?;
            let scratch = tempfile::tempdir()?;
            let host = crate::extension_authoring::AppExtensions::new(self.profile.clone());
            let manifest = pm_mcp::extensions::preview_source(&host, stage, id, scratch.path())?;
            let definitions =
                crate::extension_authoring::effect_definitions(scratch.path(), &manifest)
                    .map_err(Error::invalid)?;
            return find(&definitions).ok_or_else(|| {
                Error::invalid(format!(
                    "Staged extension {id} did not register effect {}.",
                    request.effect_id
                ))
            });
        }

        let resources = match &context.project {
            Some(project) => {
                let published = self.published_at(&project.id, project.document, project.revision)?;
                Some(self.resources(&published, true, stop).map_err(failed)?)
            }
            None => self.settled_installed_resources(),
        };
        if let Some(definition) = resources.as_ref().and_then(|r| find(&r.definitions)) {
            return Ok(definition);
        }
        if let Some(definition) =
            find(&pm_render::effects::versions::builtin_snapshot().definitions)
        {
            return Ok(definition);
        }
        if resources.is_none()
            && let Some(definition) = find(&self.lab_installed_definitions(stop)?)
        {
            return Ok(definition);
        }
        Err(Error::invalid(format!(
            "Unknown effect {}. For a staged effect, supply its extensionId.",
            request.effect_id
        )))
    }

    /// A project-free session can still use installed effects. Start the
    /// production windowless loader on a private actor, seeded with the live
    /// enable/disable preferences. The scratch document never enters the app.
    fn lab_installed_definitions(
        &self,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<Vec<pm_protocol::definitions::DefinitionSnapshot>> {
        use pm_kernel::state::{StateOp, StateTransaction};
        let actor = pm_kernel::KernelActor::spawn(pm_kernel::KernelConfig::default());
        let kernel = actor.handle();
        let ops = self
            .kernel
            .state()
            .extensions
            .values()
            .cloned()
            .map(StateOp::Extension)
            .collect();
        kernel
            .state_transaction(StateTransaction {
                expected_revision: None,
                ops,
            })
            .wait()
            .ok_or_else(|| Error::unavailable("private extension loader"))?
            .map_err(Error::kernel)?;
        let document = pm_model::json::parse(&pm_compat_runner::initial()["document"].to_string())
            .map_err(Error::kernel)?;
        let project = "effect-lab";
        kernel
            .open(project, pm_kernel::OpenSource::Untitled(document))
            .wait()
            .ok_or_else(|| Error::unavailable("private extension loader"))?
            .map_err(Error::kernel)?;
        let jobs = EngineJobs::new(
            kernel.clone(),
            self.executable.clone(),
            Default::default(),
            self.profile.clone(),
            self.overrides.clone(),
        );
        let published = kernel
            .published(project)
            .ok_or_else(|| Error::unavailable("private extension loader"))?;
        let resources = jobs.resources(&published, true, stop).map_err(failed)?;
        Ok(resources.definitions.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pm_engine_service::resources::ResourceSnapshot;

    /// A picture slid 2 px right reads as a 2/64 slide; the same picture as 0 (w236).
    #[test]
    fn picture_shift_finds_the_slide_between_two_frames() {
        let (w, h) = (64u32, 36u32);
        let px = |dx: i64| -> Rgba {
            let mut v = vec![0u8; (w * h * 4) as usize];
            for y in 0..h as i64 {
                for x in 0..w as i64 {
                    let at = ((y * w as i64 + x) * 4) as usize;
                    let g = (((x - dx).rem_euclid(64) * 37 + y * 11) % 200) as u8;
                    v[at..at + 3].copy_from_slice(&[g, g, g]);
                }
            }
            (v, w, h)
        };
        assert_eq!(picture_shift(&px(0), &px(0)), 0.);
        assert!((picture_shift(&px(0), &px(2)) - 2. / 64.).abs() < 1e-9);
    }

    /// Every Export sheet option an agent gives reaches the export as the
    /// sheet sets it; absent ones keep today's defaults.
    #[test]
    fn native_readiness_waits_for_admission_and_mount_completion() {
        let document = u64::MAX - 810;
        let load = begin_native_load(document);
        admit_native(document, 7);
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            tx.send(native_ready(document, 8, true, &|| false).is_ok())
                .unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_millis(10)).is_err());
        admit_native(document, 8);
        assert!(rx.recv_timeout(Duration::from_millis(10)).is_err());
        drop(load);
        assert!(rx.recv_timeout(Duration::from_secs(2)).unwrap());
        waiter.join().unwrap();
        set_resources(document, None);
    }
    #[test]
    fn native_readiness_old_generation_cannot_release_a_new_mount() {
        let document = u64::MAX - 811;
        let old = begin_native_load(document);
        set_resources(document, None);
        let new = begin_native_load(document);
        drop(old);
        assert_eq!(NATIVE_ADMISSION.lock().unwrap()[&document].loads, 1);
        drop(new);
        set_resources(document, None);
    }
    #[test]
    fn an_agents_export_options_are_the_sheets() {
        use pm_promedia::export_panel::{
            AudioCoding, Codec, ColorTag, DynamicRange, Profile, Scale,
        };
        let project = json!({"w": 1920, "h": 1080, "fps": 29.97});
        let agent = |args: Value| {
            let options = pm_mcp::services::VideoOptions::parse(&args).unwrap();
            sheet_options(&project, &options)
        };
        let plain = agent(json!({})).unwrap();
        assert_eq!(
            (plain.scale.clone(), plain.width, plain.height, plain.fps),
            (Scale::Preset(1.), 1920, 1080, 29.97)
        );
        assert_eq!(
            (plain.quality.as_str(), plain.range.as_str()),
            ("high", "all")
        );
        assert!(!plain.use_proxies && plain.captions_burn);
        let prores = agent(json!({
            "format": "prores",
            "profile": "422hq",
            "colorTag": "rec709",
            "timecode": "01:00:00;00",
            "audioCoding": "pcmFloat",
            "fps": 23.976,
            "useProxies": true,
            "captionsBurn": true,
            "captionsSidecar": "vtt",
            "dynamicRange": "hlg",
            "scale": "custom",
            "width": 1280,
            "height": 720,
            "motionBlur": false,
            "range": "work",
        }))
        .unwrap();
        assert_eq!(prores.profile, Profile::Hq);
        assert_eq!(prores.color_tag, ColorTag::Rec709);
        assert_eq!(prores.timecode, "01:00:00;00");
        assert_eq!(prores.audio_coding, AudioCoding::PcmFloat);
        assert_eq!(prores.fps, 23.976);
        assert!(prores.use_proxies && prores.captions_burn && !prores.mblur);
        assert_eq!(prores.captions_sidecar, "vtt");
        assert_eq!(prores.dynamic_range, DynamicRange::Hlg);
        assert_eq!(
            (
                prores.scale,
                prores.width,
                prores.height,
                prores.range.as_str()
            ),
            (Scale::Custom("custom".into()), 1280, 720, "work")
        );
        let hlg = agent(json!({"dynamicRange": "hlg", "dolbyVision": false})).unwrap();
        assert!(!hlg.dolby_vision && plain.dolby_vision);
        let mp4 = agent(json!({"codec": "hevc", "quality": "draft", "scale": 0.5})).unwrap();
        assert_eq!(
            (mp4.codec, mp4.quality.as_str(), mp4.scale),
            (Codec::Hevc, "draft", Scale::Preset(0.5))
        );
        // A choice the sheet does not offer is refused, as the sheet would.
        assert!(agent(json!({"quality": "best"})).is_err());
        let refused = pm_mcp::services::VideoOptions::parse(&json!({"width": 1280})).unwrap_err();
        assert!(
            refused.message.contains("custom size"),
            "{}",
            refused.message
        );
        let refused = pm_mcp::services::VideoOptions::parse(
            &json!({"format": "prores", "profile": "422", "alpha": true}),
        )
        .unwrap_err();
        assert!(refused.message.contains("4444"), "{}", refused.message);
    }
    /// An agent export takes the name it asked for while that file isn't
    /// there (w242), a fresh name when it is, and replaces it only when it
    /// asked to.
    #[test]
    fn an_agent_replaces_only_when_it_asks_to() {
        let dir = tempfile::tempdir().unwrap();
        let file_name = pm_mcp::services::export_file_name;
        assert_eq!(file_name(dir.path(), "Film", "mp4", false), "Film.mp4");
        std::fs::write(dir.path().join("Film.mp4"), b"x").unwrap();
        assert_eq!(file_name(dir.path(), "Film", "mp4", true), "Film.mp4");
        assert_eq!(file_name(dir.path(), "Film", "mp4", false), "Film 2.mp4");
        // Names are kept as asked (w262: "Ep. 3 — final" came back as Ep__3___final).
        assert_eq!(file_name(dir.path(), "Ep. 3 — final", "mp4", false), "Ep. 3 — final.mp4");
        let parse = |args| {
            pm_mcp::services::VideoOptions::parse(&args)
                .unwrap()
                .replace
        };
        assert!(parse(json!({"replace": true})));
        assert!(!parse(json!({})));
    }
    /// A capture's pin from its window alone (production adds the pageless
    /// host for a project with no window).
    fn window_pin(
        wait: bool,
    ) -> impl Fn(
        &Arc<Published>,
        &pm_compat_runner::FrameRequest,
    ) -> std::result::Result<Resources, String> {
        move |published, request| {
            resources_of(published.snapshot.doc_id, wait, request.stop)
                .map_err(|Stopped| CAPTURE_STOPPED.to_owned())?
                .ok_or_else(|| "no window".to_owned())
        }
    }
    fn snapshot(generation: u64, pending: bool) -> Option<Resources> {
        Some(Arc::new(ResourceSnapshot {
            generation,
            pending,
            ..Default::default()
        }))
    }
    /// An export, poster or agent still of a document whose window is still
    /// loading extensions waits for them; an extension's own capture (its
    /// realm may be the one loading) takes what is registered.
    /// A capture taken after the wait while an extension still loads (one
    /// that hangs) is refused, never drawn without that extension's effect.
    #[test]
    fn a_capture_never_bypasses_an_effect_still_loading() {
        let loaded = ResourceSnapshot::default();
        let loading = ResourceSnapshot {
            pending: true,
            ..Default::default()
        };
        assert!(bypasses_missing(true, &loaded));
        assert!(!bypasses_missing(true, &loading));
        assert!(!bypasses_missing(false, &loaded));
    }
    /// A frame an extension captured (a GLSL-only effect: no override
    /// wrapper, so no epoch moves) is not the answer after that effect's
    /// extension reloaded with other code, at the same document revision:
    /// the kept frame is of the definitions it was drawn with, nothing is
    /// kept or served while the reload runs, and each render draws with the
    /// resources pinned for its lookup.
    #[test]
    fn a_kept_capture_is_never_served_after_its_effect_reloaded() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let actor = pm_kernel::KernelActor::spawn(pm_kernel::KernelConfig::default());
        let kernel = actor.handle();
        let project = json!({"id":"p","name":"Film","compId":"c","w":64,"h":36,"fps":25,"dur":1,
            "bg":"#000000","comps":{},"layers":[],"assets":{}});
        kernel
            .open(
                "capture-cache",
                pm_kernel::OpenSource::Untitled(
                    pm_model::json::parse(&project.to_string()).unwrap(),
                ),
            )
            .wait()
            .unwrap()
            .unwrap();
        let doc = kernel.published("capture-cache").unwrap().snapshot.doc_id;
        let renders = Arc::new(AtomicUsize::new(0));
        let count = renders.clone();
        // Stands in for the engine child: the "pixels" are the generation of
        // the definitions the frame was drawn with; a frame drawn while they
        // load is refused, as the engine refuses it.
        let capture = cached_frames(
            kernel.clone(),
            "capture-cache".into(),
            |_| None,
            window_pin(false),
            move |_, _, resources| {
                count.fetch_add(1, Ordering::Relaxed);
                if resources.pending {
                    return Err("still loading".into());
                }
                let mut pixels = resources.generation.to_le_bytes().to_vec();
                if let Some(source) = resources.definitions.first().and_then(|d| d.glsl.as_ref()) {
                    pixels.extend_from_slice(source.source.as_bytes());
                }
                Ok(pixels)
            },
        );
        let ask = || {
            capture(&pm_compat_runner::FrameRequest {
                time: 0.5,
                width: 64,
                height: 36,
                motion_blur: true,
                stop: &never,
                published: None,
            })
        };
        let drawn = |generation: u64| Ok(generation.to_le_bytes().to_vec());
        set_resources(doc, snapshot(1, false));
        assert_eq!(ask(), drawn(1));
        assert_eq!(ask(), drawn(1));
        assert_eq!(renders.load(Ordering::Relaxed), 1, "the same frame is kept");
        // The reload starts: the old frame is not the answer, and what is
        // drawn meanwhile is not kept.
        set_resources(doc, snapshot(2, true));
        assert_eq!(ask(), Err("still loading".into()));
        assert_eq!(ask(), Err("still loading".into()));
        assert_eq!(renders.load(Ordering::Relaxed), 3);
        // The reloaded code: drawn again with it, at the same revision.
        set_resources(doc, snapshot(3, false));
        assert_eq!(ask(), drawn(3));
        assert_eq!(ask(), drawn(3));
        assert_eq!(renders.load(Ordering::Relaxed), 4);
        // A native provider changes while the compat host and document stay
        // unchanged. The first new pin must replace the kept frame anyway.
        let mut definition = pm_render::all_builtin_definitions()
            .definitions
            .into_iter()
            .find(|d| d.glsl.is_some())
            .unwrap();
        for round in ["first native registration", "native source reload"] {
            definition
                .glsl
                .as_mut()
                .unwrap()
                .source
                .push_str(&format!("\n// {round}"));
            let mut expected = 3u64.to_le_bytes().to_vec();
            expected.extend_from_slice(definition.glsl.as_ref().unwrap().source.as_bytes());
            set_resources(
                doc,
                Some(Arc::new(ResourceSnapshot {
                    generation: 3,
                    definitions: vec![definition.clone()],
                    ..Default::default()
                })),
            );
            assert_eq!(ask(), Ok(expected.clone()));
            assert_eq!(ask(), Ok(expected));
        }
        assert_eq!(
            renders.load(Ordering::Relaxed),
            6,
            "each native source gets one fresh frame"
        );
        set_resources(doc, None);
        actor.shutdown();
    }
    #[test]
    fn captures_wait_for_their_window_extensions_to_load() {
        let doc = 0x5e77_1ed0;
        set_resources(doc, snapshot(1, true));
        let of = |wait| resources_of(doc, wait, &never).unwrap();
        assert_eq!(of(false).map(|r| r.pending), Some(true));
        let waiter = std::thread::spawn(move || {
            resources_of(doc, true, &never)
                .unwrap()
                .map(|r| r.generation)
        });
        std::thread::sleep(Duration::from_millis(150));
        assert!(!waiter.is_finished(), "a capture went ahead while loading");
        set_resources(doc, snapshot(2, true));
        std::thread::sleep(Duration::from_millis(50));
        assert!(!waiter.is_finished(), "still loading");
        set_resources(doc, snapshot(3, false));
        assert_eq!(waiter.join().unwrap(), Some(3));
        set_resources(doc, None);
        assert!(of(true).is_none());
    }
    /// Cancelling an agent's export in Background Tasks while it waits for
    /// extensions that are still loading ends the wait at once (it used to
    /// last until they settled, or two minutes); so does stopping a still.
    #[test]
    fn a_cancelled_export_or_stopped_still_stops_waiting_for_extensions_at_once() {
        let doc = 0x5e77_1ed1;
        set_resources(doc, snapshot(1, true));
        // The export, as `export_video` waits: its Background Tasks row's
        // Cancel is the stop.
        let task = crate::export_coordinator::AgentExport::start("Film", "p-wait", 10).unwrap();
        let id = task.id();
        let waiting = std::thread::spawn(move || {
            let stopped = resources_of(doc, true, &|| task.cancelled());
            task.finish(Err("cancelled".into()));
            stopped.map(|_| ())
        });
        std::thread::sleep(Duration::from_millis(200));
        assert!(!waiting.is_finished(), "it waits while extensions load");
        assert!(crate::export_coordinator::cancel_export(id));
        let cancelled = Instant::now();
        assert_eq!(waiting.join().unwrap(), Err(Stopped));
        assert!(cancelled.elapsed() < Duration::from_secs(2));
        // A still whose task is stopped: no render is started for it.
        let actor = pm_kernel::KernelActor::spawn(pm_kernel::KernelConfig::default());
        let kernel = actor.handle();
        let project = json!({"id":"p","name":"Film","compId":"c","w":64,"h":36,"fps":25,"dur":1,
            "bg":"#000000","comps":{},"layers":[],"assets":{}});
        kernel
            .open(
                "still-wait",
                pm_kernel::OpenSource::Untitled(
                    pm_model::json::parse(&project.to_string()).unwrap(),
                ),
            )
            .wait()
            .unwrap()
            .unwrap();
        let open = kernel.published("still-wait").unwrap().snapshot.doc_id;
        set_resources(open, snapshot(1, true));
        let still = cached_frames(
            kernel.clone(),
            "still-wait".into(),
            |_| None,
            window_pin(true),
            |_, _, _| panic!("a stopped still was rendered"),
        );
        let started = Instant::now();
        let stop = move || started.elapsed() > Duration::from_millis(150);
        let answer = still(&pm_compat_runner::FrameRequest {
            time: 0.,
            width: 64,
            height: 36,
            motion_blur: false,
            stop: &stop,
            published: None,
        });
        assert_eq!(answer, Err(CAPTURE_STOPPED.to_owned()));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the stop was honoured after {:?}",
            started.elapsed()
        );
        set_resources(doc, None);
        set_resources(open, None);
        actor.shutdown();
    }
}

#[cfg(test)]
mod relink_tests {
    use super::*;
    use pm_kernel::{KernelActor, KernelConfig, persistence::DiskFormat, session::*};

    const RATE: usize = 48_000;
    const CLICKS: [usize; 3] = [4_800, 24_000, 14_400];

    #[test]
    fn layer_media_resolves_original_with_trim_offset_and_retime() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = clip(&root, "clip.mkv", &[]);
        let actor = KernelActor::spawn(KernelConfig::default());
        let kernel = actor.handle();
        let asset = json!({"id":"a","name":"clip.mkv","kind":"video","format":"mkv","w":64,"h":64,"fps":25,"dur":1,"timing":2,"sourcePath":path});
        let layer = json!({"id":"l","name":"Trimmed","type":"video","from":5,"dur":0.3,
            "p":{},"d":{"asset":"a","trim":{"v":0.2,"kf":[],"expr":null},"speed":{"v":2,"kf":[],"expr":null}}});
        let project = json!({"id":"p","compId":"c","w":64,"h":64,"fps":25,"dur":8,
            "layers":[layer],"assets":{"a":asset},"comps":{}});
        kernel
            .open(
                "p",
                pm_kernel::OpenSource::Untitled(
                    pm_model::json::parse(&project.to_string()).unwrap(),
                ),
            )
            .wait()
            .unwrap()
            .unwrap();
        let jobs = EngineJobs::new(
            kernel.clone(),
            PathBuf::new(),
            Default::default(),
            root,
            OverrideWindows::default(),
        );
        let (published, _) = root_of(&kernel);
        // MCP freezes the realized composition, not the kernel's canonical storage.
        let project: Value = serde_json::from_str(&to_canonical_string(
            &pm_model::canonical::realize_project(published.snapshot.document.to_value().unwrap()),
        ))
        .unwrap();
        let request = MediaRequest {
            operation: pm_mcp::services::MediaOperation::Probe,
            snapshot: FrozenProject {
                project_id: "p".into(),
                document_id: published.snapshot.doc_id,
                revision: published.snapshot.revision,
                project: Arc::new(project.clone()),
            },
            asset: Some(project["assets"]["a"].clone()),
            layer: Some(project["layers"][0].clone()),
            arguments: json!({}),
        };
        let result = pm_mcp::media_tools::run(jobs.as_ref(), &request)
            .unwrap()
            .value;
        assert_eq!(result["asset"]["id"], "a");
        assert_eq!(result["layer"]["id"], "l");
        assert_eq!(result["layer"]["from"], json!(5.));
        assert_eq!(result["layer"]["duration"], json!(0.3));
        assert_eq!(result["layer"]["sourceStart"], json!(0.2));
        assert_eq!(result["layer"]["sourceEnd"], json!(0.8));
        assert_eq!(
            result["layer"]["from"].as_f64().unwrap()
                + result["layer"]["duration"].as_f64().unwrap(),
            5.3
        );
        // Asset inspection still uses source time and has no clip metadata.
        let mut asset_request = request.clone();
        asset_request.layer = None;
        let asset_result = pm_mcp::media_tools::run(jobs.as_ref(), &asset_request)
            .unwrap()
            .value;
        assert_eq!(asset_result["asset"]["id"], "a");
        assert!(asset_result.get("layer").is_none());
        actor.shutdown();
    }

    fn ffmpeg_path() -> PathBuf {
        pm_paths::ffmpeg_binary()
    }

    /// A one-second clip with a picture and one mono PCM stream per click.
    fn clip(root: &Path, name: &str, clicks: &[usize]) -> PathBuf {
        let path = root.join(name);
        let mut command = std::process::Command::new(ffmpeg_path());
        command.args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"]);
        command.args(["-i", "testsrc2=size=64x64:rate=25:duration=1"]);
        for at in clicks {
            command
                .args(["-f", "lavfi", "-i"])
                .arg(format!("aevalsrc='0.9*eq(n\\,{at})':s={RATE}:d=1"));
        }
        command.args(["-map", "0:v"]);
        for k in 0..clicks.len() {
            command.args(["-map", &format!("{}:a", k + 1)]);
        }
        command.args(["-c:v", "mpeg4", "-pix_fmt", "yuv420p", "-c:a", "pcm_s16le"]);
        assert!(command.arg(&path).status().unwrap().success());
        path
    }

    fn root_of(kernel: &KernelHandle) -> (Arc<Published>, Value) {
        let published = kernel.published("p").unwrap();
        let root = serde_json::from_str(&to_canonical_string(
            &published.snapshot.root().unwrap().to_value(),
        ))
        .unwrap();
        (published, root)
    }

    /// The clicks heard from `asset` as the only clip, through the mix graph.
    fn heard(kernel: &KernelHandle, asset: &str) -> Vec<usize> {
        let (_, mut root) = root_of(kernel);
        root["layers"] = json!([{"id":"V","type":"video","name":"V","from":0,"dur":1,"on":true,
            "solo":false,"group":null,"parent":null,"p":{},"fx":[],"masks":[],
            "d":{"asset":asset,"trim":0,"speed":1,"embeddedAudio":true}}]);
        let source = PathBuf::from(root["assets"][asset]["sourcePath"].as_str().unwrap());
        let doc =
            pm_model::Document::new(Some(pm_model::json::parse(&root.to_string()).unwrap()), 1);
        let cache = pm_audio::SourceCache::new(64 << 20, 0);
        let resolver = move |_: &str| Some(source.clone());
        let graph =
            pm_audio::MixGraph::build(&doc, "c", &mut pm_eval::Evaluator::new(), &cache, &resolver)
                .unwrap();
        let mut mixer = pm_audio::Mixer::new(
            pm_audio::MixFormat::stereo(RATE as u32),
            Arc::new(doc),
            Arc::new(graph),
            pm_eval::Evaluator::new(),
            cache.clone(),
        );
        let mut left = vec![];
        let summary = pm_audio::offline::render(&mut mixer, 0, RATE as i64, 4096, |_, inter| {
            left.extend(inter.iter().step_by(2).copied());
            Ok(())
        })
        .unwrap();
        cache.shutdown();
        assert!(summary.errors.is_empty(), "{:?}", summary.errors);
        CLICKS
            .iter()
            .enumerate()
            .filter(|(_, at)| left[*at - 2..*at + 3].iter().any(|v| v.abs() > 0.2))
            .map(|(k, _)| k)
            .collect()
    }

    /// The agent's source frames read the file as every other path does:
    /// an untagged HD FFV1 clip as a v1 project showed it (Rec. 601, with
    /// `videoColor`), natively (Rec. 709), and with a matrix chosen in
    /// Interpret Footage over the v1 reading (the native picture again).
    #[test]
    fn the_agents_source_frames_follow_interpret_footage_and_the_v1_reading() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let clip = root.join("untagged.mkv");
        let made = std::process::Command::new(ffmpeg_path())
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=25",
            ])
            .args(["-frames:v", "2", "-c:v", "ffv1", "-pix_fmt", "yuv420p"])
            .arg(&clip)
            .status()
            .unwrap();
        assert!(made.success());
        let actor = KernelActor::spawn(KernelConfig {
            journal_root: Some(root.join("journals")),
            ..Default::default()
        });
        let kernel = actor.handle();
        kernel
            .shell(ShellCall::AttachLibrary {
                profile: root.clone(),
                format: DiskFormat::V1_2,
                electron_profile: None,
            })
            .wait()
            .unwrap()
            .unwrap();
        let asset = |id: &str, extra: Value| {
            let mut a = json!({"id":id,"name":"untagged.mkv","kind":"video","format":"mkv",
                "w":1280,"h":720,"dur":0.08,"fps":25,"timing":2,"sourcePath":clip});
            for (k, v) in extra.as_object().unwrap() {
                a[k] = v.clone();
            }
            a
        };
        let project = json!({"id":"p","name":"Film","compId":"c","w":64,"h":36,"fps":25,"dur":1,
        "bg":"#000000","comps":{},"layers":[],"assets":{
            "native": asset("native", json!({})),
            "v1": asset("v1", json!({"videoColor":"electron"})),
            "chosen": asset("chosen", json!({"videoColor":"electron","interpret":{"matrix":"bt709"}})),
        }});
        kernel
            .shell(ShellCall::Open {
                id: "p".into(),
                source: SessionSource::New(pm_model::json::parse(&project.to_string()).unwrap()),
                electron_profile: None,
            })
            .wait()
            .unwrap()
            .unwrap();
        let jobs = EngineJobs::new(
            kernel.clone(),
            PathBuf::new(),
            Default::default(),
            root.clone(),
            OverrideWindows::default(),
        );
        let frames = |id: &str| -> Vec<u8> {
            let (published, project) = root_of(&kernel);
            let request = MediaRequest {
                operation: pm_mcp::services::MediaOperation::SampleFrames,
                snapshot: FrozenProject {
                    project_id: "p".into(),
                    document_id: published.snapshot.doc_id,
                    revision: published.revision(),
                    project: Arc::new(project),
                },
                arguments: json!({}),
                asset: Some(json!({"id": id})),
                layer: None,
            };
            let times = [0.0];
            jobs.source_frames(&request, &times, (64, 36))
                .unwrap()
                .remove(0)
                .0
        };
        let apart =
            |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap();
        let (native, v1, chosen) = (frames("native"), frames("v1"), frames("chosen"));
        assert!(apart(&native, &v1) > 8, "the v1 reading is another picture");
        assert!(
            apart(&native, &chosen) <= 1,
            "a chosen matrix wins over the v1 reading"
        );
        actor.shutdown();
    }

    /// An agent loads a LUT as Apply LUT… does: `import_media` reads and
    /// keeps the file as a `lut` asset (the record the menu writes), which
    /// `add_effect applyColorLut` takes as its input; a broken file is
    /// refused in a sentence and changes nothing.
    #[test]
    fn an_agent_imports_a_lut_file_as_a_lut_asset() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let actor = KernelActor::spawn(KernelConfig {
            journal_root: Some(root.join("journals")),
            ..Default::default()
        });
        let kernel = actor.handle();
        kernel
            .shell(ShellCall::AttachLibrary {
                profile: root.clone(),
                format: DiskFormat::V1_2,
                electron_profile: None,
            })
            .wait()
            .unwrap()
            .unwrap();
        let project = json!({"id":"p","name":"Film","compId":"c","w":64,"h":64,"fps":25,"dur":1,
            "bg":"#000000","comps":{},"layers":[],"assets":{}});
        kernel
            .shell(ShellCall::Open {
                id: "p".into(),
                source: SessionSource::New(pm_model::json::parse(&project.to_string()).unwrap()),
                electron_profile: None,
            })
            .wait()
            .unwrap()
            .unwrap();
        let jobs = EngineJobs::new(
            kernel.clone(),
            PathBuf::new(),
            Default::default(),
            root.clone(),
            OverrideWindows::default(),
        );
        let import = |path: &Path| {
            let (published, project) = root_of(&kernel);
            jobs.import(&MediaImport {
                frozen: FrozenProject {
                    project_id: "p".into(),
                    document_id: published.snapshot.doc_id,
                    revision: published.revision(),
                    project: Arc::new(project),
                },
                path: path.to_owned(),
                folder: None,
                replace: None,
                expected_fingerprint: None,
                writer: 1,
                sequence: None,
                svg: None,
            })
        };
        let mut table = String::from("LUT_3D_SIZE 2\n");
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    table.push_str(&format!("{} {} {}\n", r as f64 * 0.9, g, b));
                }
            }
        }
        let file = root.join("Warm.cube");
        std::fs::write(&file, table).unwrap();
        let imported = import(&file).unwrap();
        assert_eq!(
            (imported.status, imported.kind.as_str()),
            ("imported", "lut")
        );
        let asset = &root_of(&kernel).1["assets"][&imported.asset];
        assert_eq!(asset["kind"], "lut");
        assert_eq!(asset["format"], "cube");
        assert_eq!(asset["name"], "Warm.cube");
        let kept = PathBuf::from(asset["sourcePath"].as_str().unwrap());
        assert_ne!(kept, file, "a retained copy outlives the original");
        std::fs::remove_file(&file).unwrap();
        assert!(kept.is_file());
        let broken = root.join("Broken.cube");
        std::fs::write(&broken, "LUT_3D_SIZE 2\n0 0 0\n").unwrap();
        let revision = root_of(&kernel).0.revision();
        let refused = import(&broken).unwrap_err().to_string();
        assert!(
            refused.starts_with("This LUT couldn’t be read."),
            "{refused}"
        );
        assert_eq!(root_of(&kernel).0.revision(), revision);
    }

    /// An agent's relink keeps which audio streams are heard, exactly as a
    /// person's does (`pm_builtins` tests the full table).
    #[test]
    fn an_agent_relink_keeps_which_audio_streams_are_heard() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let actor = KernelActor::spawn(KernelConfig {
            journal_root: Some(root.join("journals")),
            ..Default::default()
        });
        let kernel = actor.handle();
        kernel
            .shell(ShellCall::AttachLibrary {
                profile: root.clone(),
                format: DiskFormat::V1_2,
                electron_profile: None,
            })
            .wait()
            .unwrap()
            .unwrap();
        let entry =
            |index: u32, on: bool| json!({"index":index,"channels":1,"sampleRate":48000,"on":on});
        let project = json!({"id":"p","name":"Film","compId":"c","w":640,"h":360,"fps":25,"dur":1,
            "bg":"#000000","comps":{},"layers":[],"assets":{
                "older":{"id":"older","name":"Older.mov","kind":"video","dur":1},
                "muted":{"id":"muted","name":"Muted.mov","kind":"video","dur":1,
                    "audioStreams":[entry(1, true), entry(2, false)]},
                "first_off":{"id":"first_off","name":"First off.mov","kind":"video","dur":1,
                    "audioStreams":[entry(1, false), entry(2, true)]},
                "late":{"id":"late","name":"Late.mp4","kind":"video","dur":1}}});
        kernel
            .shell(ShellCall::Open {
                id: "p".into(),
                source: SessionSource::New(pm_model::json::parse(&project.to_string()).unwrap()),
                electron_profile: None,
            })
            .wait()
            .unwrap()
            .unwrap();
        let jobs = EngineJobs::new(
            kernel.clone(),
            PathBuf::new(),
            Default::default(),
            root.clone(),
            OverrideWindows::default(),
        );
        let ffmpeg = ffmpeg_path();
        let recorder = clip(&root, "recorder.mov", &CLICKS[..2]);
        let mono = clip(&root, "mono.mov", &CLICKS[2..]);
        let relink = |asset: &str, path: &Path| {
            let (published, project) = root_of(&kernel);
            let replaced = jobs
                .import(&MediaImport {
                    frozen: FrozenProject {
                        project_id: "p".into(),
                        document_id: published.snapshot.doc_id,
                        revision: published.revision(),
                        project: Arc::new(project),
                    },
                    path: path.to_owned(),
                    folder: None,
                    replace: Some(asset.into()),
                    expected_fingerprint: None,
                    writer: 1,
                    sequence: None,
                    svg: None,
                })
                .unwrap();
            assert_eq!(replaced.status, "replaced");
        };
        relink("older", &recorder);
        assert_eq!(heard(&kernel, "older"), [0]);
        relink("muted", &recorder);
        assert_eq!(heard(&kernel, "muted"), [0]);
        relink("first_off", &mono);
        assert_eq!(heard(&kernel, "first_off"), Vec::<usize>::new());
        assert_eq!(
            root_of(&kernel).1["assets"]["first_off"]["audioStreams"],
            json!([entry(1, false)])
        );
        // An older asset measures its clip as it reads it: twenty frames
        // 0.4 s into the file end 1.2 s in.
        let late = root.join("late.mp4");
        let status = std::process::Command::new(&ffmpeg)
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"])
            .args([
                "-i",
                "testsrc2=size=64x64:rate=25:duration=0.8",
                "-c:v",
                "mpeg4",
            ])
            .args(["-output_ts_offset", "0.4"])
            .arg(&late)
            .status()
            .unwrap();
        assert!(status.success());
        relink("late", &late);
        let dur = root_of(&kernel).1["assets"]["late"]["dur"]
            .as_f64()
            .unwrap();
        assert!((dur - 1.2).abs() < 1e-3, "{dur}");
    }
}
