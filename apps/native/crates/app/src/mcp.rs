//! App-owned MCP connections. Every tool runs through `McpSession` on an MCP
//! worker, against the app's actor. This layer adds the app's session fence.
use pm_kernel::{session::*, *};
pub use pm_mcp::app_host::{Host, Operation};
use pm_mcp::{Automation, Error, McpSession, Result, transport::ToolConnection};
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError, atomic::Ordering},
};

/// The session fence, taken as soon as no other transition holds it. An
/// open the Library already made for this window (a new tab's project)
/// waits its turn behind another tab's open, a recovery question, say,
/// rather than being dropped (PM-454).
pub(crate) async fn take_fence(host: &Host, executor: &gpui::BackgroundExecutor) -> Operation {
    loop {
        if let Some(operation) = host.try_operation() {
            return operation;
        }
        executor.timer(std::time::Duration::from_millis(50)).await;
    }
}

/// The running app's tool host, for Aero's runs and completion checks.
static AUTOMATION: std::sync::OnceLock<Arc<Mutex<Automation>>> = std::sync::OnceLock::new();
static COMPLETION_HOST: std::sync::OnceLock<Arc<Host>> = std::sync::OnceLock::new();
pub(crate) fn aero_launcher() -> pm_agents::aero::Launcher {
    pm_agents::aero::Launcher(Arc::new(|request, scope, token| {
        let host = AUTOMATION
            .get()
            .ok_or("Powermove's tool host is still starting.")?;
        let project = request
            .project
            .as_deref()
            .ok_or("Open a project to use Aero.")?;
        pm_mcp::session::aero_tools::Tools::open(
            host.clone(),
            project,
            None,
            scope,
            request.access,
            Some(token),
        )
        .map(|tools| {
            let during = || -> Box<dyn std::any::Any> { Box::new(agent_scripts::script()) };
            let tools = pm_mcp::session::aero_tools::LiveTools::new(tools, token, during);
            Box::new(tools) as Box<dyn pm_agents::aero::Session>
        })
        .map_err(|e| e.to_string())
    }))
}

/// Agent scripts running now (MCP `run_script`, Aero `script`), counted for
/// the viewer's agent glow (`agent_glow`).
pub mod agent_scripts {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    static RUNNING: AtomicUsize = AtomicUsize::new(0);
    static STARTED: AtomicU64 = AtomicU64::new(0);

    /// Agent scripts running now, and how many have started so far.
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct Scripts {
        pub running: usize,
        pub generation: u64,
    }
    pub fn scripts() -> Scripts {
        Scripts {
            running: RUNNING.load(Ordering::Acquire),
            generation: STARTED.load(Ordering::Acquire),
        }
    }

    /// Held for as long as an agent's script runs.
    pub struct Running(());
    impl Drop for Running {
        fn drop(&mut self) {
            RUNNING.fetch_sub(1, Ordering::AcqRel);
        }
    }
    /// An agent script starts (MCP `run_script`, Aero `script` `run`).
    pub fn script() -> Running {
        STARTED.fetch_add(1, Ordering::AcqRel);
        RUNNING.fetch_add(1, Ordering::AcqRel);
        Running(())
    }
}

/// Live GPUI bridge delegate for `pm_mcp::services::McpServices` when running inside the app.
pub(crate) struct LiveBridgeServices;

impl pm_mcp::services::McpServices for LiveBridgeServices {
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
}

#[cfg(target_os = "linux")]
#[path = "mcp_export.rs"]
mod export;
#[cfg(target_os = "linux")]
#[path = "mcp_import.rs"]
mod import;

#[cfg(target_os = "linux")]
struct LinuxEngine {
    progress: Mutex<std::collections::HashMap<u64, pm_mcp::export_jobs::Progress>>,
    host: Arc<Host>,
    desktop: Option<Arc<dyn pm_engine_service::runtime::EngineHost>>,
}

#[cfg(target_os = "linux")]
impl LinuxEngine {
    fn connect(
        automation: &mut Automation,
        host: Arc<Host>,
        desktop: Option<Arc<dyn pm_engine_service::runtime::EngineHost>>,
    ) {
        let engine = Arc::new(Self { host, desktop, progress: Default::default() });
        automation.export_child = engine.clone();
        automation.media_importer = Some(engine.clone());
        automation.media_registry = Some(engine.clone());
        automation.threads = Some(engine.clone());
        automation.engine = Some(engine);
    }

    fn published_at(&self, id: &str, document: u64, revision: u64) -> Result<Arc<Published>> {
        self.host.kernel.published(id)
            .filter(|p| p.snapshot.doc_id == document && p.revision() == revision)
            .ok_or_else(|| Error::conflict("The composition changed during engine work"))
    }

    fn published(&self, frozen: &pm_mcp::services::FrozenProject) -> Result<Arc<Published>> {
        let mut published = self.published_at(&frozen.project_id, frozen.document_id, frozen.revision)?;
        if let Some(comp) = frozen.project["compId"].as_str()
            && published.snapshot.open_comp().as_deref() != Some(comp)
        {
            let targeted = pm_mcp::automation::composition_snapshot(&published.snapshot, comp)?;
            Arc::make_mut(&mut published).snapshot = targeted;
        }
        Ok(published)
    }

    fn capture_frames(
        &self,
        p: &Published,
        times: &[f64],
        size: [u32; 2],
        deadline: Option<std::time::Duration>,
    ) -> anyhow::Result<Vec<Vec<u8>>> {
        // Headless MCP has no window device. Only create a GPU and font
        // broker if a caller requests a rendered frame.
        let fonts;
        let headless;
        let engine = if let Some(desktop) = &self.desktop {
            desktop.as_ref()
        } else {
            let gpu = pm_gpu::device::Gpu::new("Powermove MCP capture")?;
            fonts = crate::linux::engine::Fonts::start()?;
            headless = pm_engine_service::runtime::LinuxEngineHost::new(
                gpu.device, gpu.queue, fonts.render(),
            )?;
            &headless
        };
        crate::poster::capture_frames(engine, &self.host.profile, p, times, size, deadline)
    }
}

#[cfg(target_os = "linux")]
#[path = "mcp_media.rs"]
pub(crate) mod media_io;

#[cfg(target_os = "linux")]
impl LinuxEngine {
    fn lab_definition(
        &self,
        request: &pm_mcp::effect_lab::Request,
        context: &pm_mcp::effect_lab::Context,
        _stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<pm_protocol::definitions::DefinitionSnapshot> {
        use pm_protocol::definitions::{DefinitionKind, DefinitionOrigin};
        if request.extension_id.is_some()
            || context.stage.as_ref().is_some_and(|stage| {
                pm_mcp::extensions::is_draft(stage, &request.effect_id)
            })
        {
            return Err(Error::invalid(crate::seams::extensions::LINUX_UNAVAILABLE));
        }
        pm_render::effects::versions::builtin_snapshot()
            .definitions
            .into_iter()
            .find(|definition| {
                definition.kind == DefinitionKind::Effect
                    && matches!(definition.origin, DefinitionOrigin::BuiltIn)
                    && definition.id.as_str() == request.effect_id
            })
            .ok_or_else(|| Error::invalid(format!(
                "Unknown built-in effect {}. Linux can only preview built-in effects.",
                request.effect_id
            )))
    }

    fn snapshot_frames(
        &self,
        request: &pm_mcp::CaptureRequest,
        frozen: &pm_mcp::services::FrozenProject,
    ) -> Result<Vec<Vec<u8>>> {
        let p = self.published(frozen)?;
        let (w, h) = pm_export::render::composition_size(
            &p.snapshot.document, &p.snapshot.render_comp(),
        ).map_err(export::failed)?;
        let scale = (f64::from(request.width.clamp(160, 8192)) / f64::from(w))
            .min(8192. / f64::from(h)).min(1.);
        let size = [w, h].map(|v| ((f64::from(v) * scale).round() as u32).max(2));
        self.capture_frames(&p, &request.times, size, None).map_err(export::failed)
    }

    fn sheet_frames(
        &self,
        request: &pm_mcp::media_tools::SheetRequest,
        times: &[f64],
    ) -> Result<Vec<Vec<u8>>> {
        let p = self.published(&request.request.snapshot)?;
        let size = [request.plan.cell_width, request.plan.cell_height];
        self.capture_frames(&p, times, size, Some(std::time::Duration::from_secs(45)))
            .map_err(export::failed)
    }
}

/// The tool host shared by every connection to this app.
#[derive(Clone)]
pub struct Tools {
    pub host: Arc<Host>,
    pub automation: Arc<Mutex<Automation>>,
}
impl Tools {
    /// Aero and completion checks work through this host (once, at startup).
    pub fn keep(&self) {
        let _ = AUTOMATION.set(self.automation.clone());
        let _ = COMPLETION_HOST.set(self.host.clone());
    }
    pub fn new(host: Arc<Host>, exports: PathBuf) -> Self {
        let mut automation = Automation::attached(host.clone(), exports);
        automation.services = Some(Arc::new(LiveBridgeServices));
        #[cfg(target_os = "linux")]
        {
            LinuxEngine::connect(&mut automation, host.clone(), None);
        }
        Self {
            automation: Arc::new(Mutex::new(automation)),
            host,
        }
    }
    #[cfg(target_os = "linux")]
    pub fn connect_engine(&self, engine: Arc<dyn pm_engine_service::runtime::EngineHost>) {
        LinuxEngine::connect(&mut self.automation.lock().unwrap(), self.host.clone(), Some(engine));
    }

    pub fn connect(&self) -> Connection {
        let session = McpSession::new(self.automation.clone());
        Connection {
            host: self.host.clone(),
            lost: session.connection_lost(),
            session: Arc::new(Mutex::new(session)),
            slot: Default::default(),
            progress: None,
            listening: None,
        }
    }
}
pub struct Connection {
    host: Arc<Host>,
    session: Arc<Mutex<McpSession>>,
    lost: Arc<std::sync::atomic::AtomicBool>,
    /// The script the run's model is writing now, if it runs already.
    slot: pm_mcp::live::Slot,
    progress: Option<Box<dyn FnMut(Value) + Send>>,
    listening: Option<pm_agents::live::Listening>,
}
impl Connection {
    /// The session, once no script the model is writing holds it.
    fn session(&self) -> MutexGuard<'_, McpSession> {
        self.slot.stop();
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }
    #[cfg(test)]
    pub fn dispatch(&mut self, name: &str, args: &Value) -> Result<Value> {
        let mut session = self.session();
        let _operation = admit_for(&self.host, name, args, session.active_project(), false)?;
        session.dispatch(name, args)
    }
}
/// One of a script's calls, admitted as a direct call is.
fn script_call(host: &Host, session: &mut McpSession, name: &str, args: Value) -> Result<Value> {
    let _operation = admit_for(host, name, &args, session.active_project(), true)?;
    session.script_call(name, args)
}
/// Resolves the recovery target for `name` using the exact same project routing
/// that `McpSession::dispatch` uses, so an ignored `projectId` argument can
/// never bypass a recovering key window.
/// - `None`: tool never touches a recovering project (`list_projects`, Store reads,
///   `create_project`, `manage_project(list|create)`).
/// - `Some(Some(project_id))`: check whether `project_id` is recovering.
/// - `Some(None)`: check whether the active target window itself is recovering.
fn recovery_target<'a>(
    name: &str,
    args: &'a Value,
    active_project: Option<&'a str>,
) -> Option<Option<&'a str>> {
    match name {
        "list_projects" | "store_search" | "store_extension" | "store_source" | "create_project" => {
            None
        }
        "open_project" => Some(args.get("projectId").and_then(Value::as_str)),
        "manage_project" => match args.get("operation").and_then(Value::as_str) {
            Some("list" | "create") => None,
            _ => Some(
                args.get("projectId")
                    .and_then(Value::as_str)
                    .or(active_project),
            ),
        },
        // `start_session` and all session-bound tools ignore `args["projectId"]`:
        // they route strictly to the pinned active project or active target window.
        _ => Some(active_project),
    }
}

/// UI open/close and session-changing MCP requests take the exclusive
/// fence; inspection, capture, panel, and render tools take a shared fence
/// so parallel agent calls and subagents never reject each other with
/// "A project operation is in progress". `run_script` takes none itself:
/// each of its calls is admitted here as a direct call is, so opening or
/// closing a project waits for one call, never for the whole script.
fn admit_for(
    host: &Host,
    name: &str,
    args: &Value,
    active_project: Option<&str>,
    wait: bool,
) -> Result<Option<Operation>> {
    const UNFENCED: [&str; 10] = [
        "run_script",
        "export_video",
        "apply_commands",
        "edit_layer_strips",
        "edit_video",
        "edit_3d",
        "list_projects",
        "store_search",
        "store_extension",
        "store_source",
    ];
    const EXCLUSIVE: [&str; 4] = [
        "open_project",
        "create_project",
        "manage_project",
        "save_project",
    ];
    let target = recovery_target(name, args, active_project);
    let check_recovery = || -> Result<()> {
        if let Some(project) = target
            && let Some(err) = host.recovering_error_for(project)
        {
            return Err(err);
        }
        Ok(())
    };
    check_recovery()?;
    let acquire = || {
        if EXCLUSIVE.contains(&name) {
            let op = host.try_operation();
            if op.is_some() {
                host.exclusive_for(name);
            }
            op
        } else {
            host.try_shared_operation()
        }
    };
    // Finishing waits out a save or an open another call is making (w237:
    // two finish_session calls failed while a parallel save wrote for 5-7 s).
    let patience = if name == "finish_session" { 120 } else { 2 };
    let operation = if UNFENCED.contains(&name) {
        None
    } else if let Some(op) = acquire() {
        Some(op)
    } else if wait && !host.closing.load(Ordering::Acquire) && !host.is_awaiting_recovery() {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(patience);
        let mut acquired = None;
        while std::time::Instant::now() < deadline {
            if host.closing.load(Ordering::Acquire) || host.is_awaiting_recovery() {
                break;
            }
            check_recovery()?;
            std::thread::sleep(std::time::Duration::from_millis(25));
            if let Some(op) = acquire() {
                acquired = Some(op);
                break;
            }
        }
        Some(acquired.ok_or_else(|| host.fenced())?)
    } else {
        Some(acquire().ok_or_else(|| host.fenced())?)
    };
    // Re-check after acquiring the fence to close any TOCTOU window where the
    // target project entered recovery while this caller waited for `Operation`.
    check_recovery()?;
    if host.closing.load(Ordering::Acquire) {
        return Err(Error::conflict(
            "The app is closing. Finish or cancel the close first.",
        ));
    }
    Ok(operation)
}
impl ToolConnection for Connection {
    fn bind_agent_run(&mut self, token: &str) {
        self.session().set_agent_run(token);
        if !pm_agents::launch::grants::resolve(token)
            .is_some_and(|(_, access)| access != pm_agents::Access::Editor)
        {
            return;
        }
        let (host, slot) = (self.host.clone(), self.slot.clone());
        let session = Arc::downgrade(&self.session);
        self.listening = Some(pm_agents::live::listen(token, Arc::new(move |call, json| {
            let Some(session) = session.upgrade() else { return };
            let host = host.clone();
            slot.written(call, json, move |script| {
                let mut session = session.lock().unwrap_or_else(PoisonError::into_inner);
                let _running = agent_scripts::script();
                session
                    .call_live_script(script, |session, name, args| {
                        script_call(&host, session, name, args)
                    })
                    .map(Ok)
            });
        })));
    }
    fn bind_client(&mut self, name: &str, version: &str) {
        self.session().set_client(name, version);
    }
    fn instructions(&self) -> Option<String> {
        self.session().client_instructions()
    }
    fn list(&mut self) -> Result<Value> {
        Ok(self.session().tools())
    }
    fn invoke(&mut self, name: &str, args: Value) -> Result<Value> {
        let script = name == pm_mcp::script::TOOL;
        // Nobody is asked here: a script's calls carry their own checks.
        if script && let Some(ran) = self.slot.adopt(&args, &mut self.progress, &mut |_| false) {
            return ran;
        }
        let progress = self.progress.take();
        let mut session = self.session();
        ToolConnection::set_progress(&mut *session, progress);
        if name != "finish_session" {
            session.wait_for_pause()?;
        }
        if script {
            let _running = agent_scripts::script();
            return Ok(session.call_script_with(&args, |session, name, args| {
                script_call(&self.host, session, name, args)
            }));
        }
        Ok(match admit_for(&self.host, name, &args, session.active_project(), true) {
            Ok(_operation) => session.call(name, args),
            Err(error) => pm_mcp::failure(error),
        })
    }
    fn set_progress(&mut self, sink: Option<Box<dyn FnMut(Value) + Send>>) {
        if sink.is_none() {
            ToolConnection::set_progress(&mut *self.session(), None);
        }
        self.progress = sink;
    }
    fn lost_flag(&self) -> Option<Arc<std::sync::atomic::AtomicBool>> {
        Some(self.lost.clone())
    }
    fn disconnect(&mut self) -> Result<()> {
        self.listening = None;
        self.session().close()
    }
}

fn lock_holder_pid(profile: &std::path::Path) -> Option<u64> {
    let bytes = std::fs::read(profile.join("store/library.lock")).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value["pid"].as_u64().filter(|pid| *pid > 0)
}

pub fn attach(kernel: &KernelHandle, profile: &std::path::Path) -> anyhow::Result<()> {
    match kernel
        .shell(ShellCall::AttachLibrary {
            profile: profile.to_owned(),
            format: if cfg!(target_os = "linux") {
                pm_kernel::persistence::DiskFormat::V1_3
            } else {
                pm_kernel::persistence::DiskFormat::V1_2
            },
            electron_profile: None,
        })
        .wait()
    {
        Some(Ok(ShellReply::Library(pm_kernel::locks::OpenDecision::Writable))) => Ok(()),
        Some(Ok(ShellReply::Library(pm_kernel::locks::OpenDecision::AsCopy(
            pm_kernel::locks::CopyReason::Locked,
        )))) => match lock_holder_pid(profile) {
            Some(pid) => anyhow::bail!(
                "The library is currently open in another Powermove process (PID {pid})."
            ),
            None => anyhow::bail!("The library is currently open in another Powermove process."),
        },
        other => anyhow::bail!("Cannot attach isolated native library: {other:?}"),
    }
}

#[cfg(all(test, target_os = "macos"))]
#[path = "mcp_tests.rs"]
mod tests;

/// Host-owned run completion and result actions, on the panel worker.
pub fn completion(
    operation: &str,
    project: &str,
    run: &str,
    payload: &Value,
) -> std::result::Result<Value, String> {
    completion_on(
        COMPLETION_HOST
            .get()
            .ok_or("Completion host is not ready")?,
        AUTOMATION.get().ok_or("Completion host is not ready")?,
        operation,
        project,
        run,
        payload,
    )
}
fn completion_on(
    host: &Host,
    automation: &Mutex<Automation>,
    operation: &str,
    project: &str,
    run: &str,
    payload: &Value,
) -> std::result::Result<Value, String> {
    // MCP thread/delegation calls already hold this lease. Read-only checks
    // and private receipt bookkeeping must not reacquire it recursively.
    let _operation = if matches!(operation, "apply" | "undo") {
        Some(
            host.try_operation()
                .ok_or("The project is changing. Try this action again.")?,
        )
    } else if operation == "openPanel" {
        Some(
            host.try_shared_operation()
                .ok_or("The project is changing. Try this action again.")?,
        )
    } else {
        None
    };
    automation
        .lock()
        .map_err(|_| "Completion host stopped")?
        .completion_action(operation, project, run, payload)
        .map_err(|e| e.to_string())
}
