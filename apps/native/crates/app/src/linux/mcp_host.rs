//! Linux `--powermove-mcp` process mode and its adaptive headless host.
use anyhow::{Context as _, Result, bail, ensure};
use pm_kernel::{KernelActor, KernelConfig};
use pm_mcp::transport::{self, HandoffHandler, LoopbackServer, ToolConnection};
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// The launch arguments an agent provider receives. This mode is intentionally
/// separate from editor launch arguments so MCP never starts the Linux GUI or
/// requires a display.
pub(crate) struct Launch {
    pub profile: PathBuf,
    pub agent_run: Option<String>,
}

pub(crate) fn parse(args: &[std::ffi::OsString]) -> Result<Option<Launch>> {
    if !args.iter().any(|arg| arg == "--powermove-mcp") {
        return Ok(None);
    }
    let mut profile = None;
    let mut agent_run = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--powermove-mcp" {
            continue;
        }
        if arg == "--profile" {
            ensure!(profile.is_none(), "--profile was supplied twice");
            profile = Some(PathBuf::from(
                args.next().context("--profile needs a directory")?,
            ));
        } else if arg == "--agent-run" {
            ensure!(agent_run.is_none(), "--agent-run was supplied twice");
            agent_run = Some(
                args.next()
                    .context("--agent-run needs a token")?
                    .to_str()
                    .context("--agent-run must be UTF-8")?
                    .to_owned(),
            );
        } else {
            bail!("--powermove-mcp accepts only --profile and --agent-run");
        }
    }
    if agent_run.is_none() {
        agent_run = pm_agents::mcp_grant_env();
    }
    let profile = super::project::resolve(profile)?;
    ensure!(
        profile.is_absolute(),
        "--powermove-mcp needs an absolute profile directory"
    );
    Ok(Some(Launch { profile, agent_run }))
}

pub(crate) fn run(launch: Launch) -> Result<()> {
    crate::headless_input::route_signals();
    // External stdio clients use the same adaptive lifecycle from launch even
    // when another host is already running. If that host exits, this process can
    // become the headless owner instead of stranding the provider's MCP client.
    let session = AdaptiveSession::new(launch.profile, launch.agent_run);
    transport::serve_stdio(crate::headless_input::stdin(), std::io::stdout().lock(), session)
        .map_err(Into::into)
}

enum Mode {
    Idle,
    Headless(Headless),
    Proxy(transport::Bridge),
    HandedOff,
}

struct Headless {
    actor: KernelActor,
    tools: crate::mcp::Tools,
    connection: crate::mcp::Connection,
    _fonts: super::engine::Fonts,
}
impl Headless {
    fn shutdown(mut self, drain_exports: bool) -> pm_mcp::Result<()> {
        let _ = self.connection.disconnect();
        let export_jobs = self.tools.automation.lock().unwrap().export_jobs.clone();
        let drained = if drain_exports {
            export_jobs.drain(export_jobs.limit)
        } else {
            Ok(())
        };
        let closed = self.tools.automation.lock().unwrap().close_headless();
        self.actor.shutdown();
        drained.and(closed)
    }
}

struct AdaptiveSession {
    profile: PathBuf,
    agent_run: Option<String>,
    mode: Arc<Mutex<Mode>>,
    owned_servers: Vec<LoopbackServer>,
    pending_reset: bool,
    reservation_wait_started: Option<Instant>,
}

fn bounded_reservation_wait(
    stored_remaining: Duration,
    first_seen: Instant,
    now: Instant,
) -> Option<Duration> {
    let deadline = first_seen + transport::HANDOFF_RESERVATION_WAIT_BUDGET;
    let budget = deadline.saturating_duration_since(now);
    if budget.is_zero() || stored_remaining.is_zero() {
        return None;
    }
    Some(stored_remaining.min(budget))
}

impl AdaptiveSession {
    fn new(profile: PathBuf, agent_run: Option<String>) -> Self {
        Self {
            profile,
            agent_run,
            mode: Arc::new(Mutex::new(Mode::Idle)),
            owned_servers: Vec::new(),
            pending_reset: false,
            reservation_wait_started: None,
        }
    }

    fn start_headless(&self) -> anyhow::Result<(Headless, LoopbackServer)> {
        let fonts = super::engine::Fonts::start()?;
        let actor = KernelActor::spawn(KernelConfig {
            journal_root: Some(self.profile.join("journals")),
            backup_root: Some(self.profile.join("backups")),
            text: Some(fonts.kernel()),
            ..Default::default()
        });
        let init = (|| -> anyhow::Result<(crate::mcp::Tools, LoopbackServer)> {
            crate::transcription::install(&self.profile);
            crate::cloud::headless(&self.profile);
            let host = crate::mcp::Host::new(actor.handle(), self.profile.clone());
            crate::mcp::attach(&host.kernel, &self.profile)?;
            let tools = crate::mcp::Tools::new(host, self.profile.join("exports"));
            tools.automation.lock().unwrap().speech = Some(crate::agent_speech::AgentSpeech::new(
                tools.host.kernel.clone(),
                tools.host.profile.clone(),
            ));
            let export_jobs = tools.automation.lock().unwrap().export_jobs.clone();
            let handoff = HeadlessHandoff {
                export_jobs,
                mode: self.mode.clone(),
            };
            let shared = tools.clone();
            let server = LoopbackServer::start_headless_with(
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
                    ToolConnection::bind_agent_run(&mut connection, run);
                }
                Ok((
                    Headless {
                        actor,
                        tools,
                        connection,
                        _fonts: fonts,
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

    fn open_proxy(&self) -> pm_mcp::Result<transport::Bridge> {
        // Descriptor removal and replacement are nonatomic across a GUI/headless
        // handoff. Connecting carries no project mutation, so a short retry is safe;
        // tool requests themselves are never replayed after an uncertain write.
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        loop {
            match transport::Bridge::open(&self.profile, self.agent_run.clone()) {
                Ok(bridge) => return Ok(bridge),
                Err(error) if std::time::Instant::now() < deadline => {
                    let _ = error;
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Ensure there is an owner. A server-side session reset stays pending
    /// across failed takeover attempts until one later list/call can report it;
    /// the failed call itself is never replayed.
    fn ensure_attached(&mut self, mode: &mut Mode) -> pm_mcp::Result<()> {
        let mut detected_reset = false;
        let outcome = (|| {
            match mode {
                Mode::Headless(_) => return Ok(()),
                Mode::Proxy(bridge) => {
                    if bridge.is_connected() {
                        return Ok(());
                    }
                    detected_reset = true;
                    if transport::has_running_host(&self.profile)? {
                        *mode = Mode::Proxy(self.open_proxy()?);
                        return Ok(());
                    }
                    *mode = Mode::Idle;
                }
                Mode::HandedOff => {
                    detected_reset = true;
                    if wait_for_running_host(&self.profile, Duration::from_secs(3))? {
                        *mode = Mode::Proxy(self.open_proxy()?);
                        return Ok(());
                    }
                    *mode = Mode::Idle;
                }
                Mode::Idle => {}
            }
            // A live owner always wins over a stale or forged transfer
            // reservation: the reservation only orders the descriptor gap.
            if transport::has_running_host(&self.profile)? {
                self.reservation_wait_started = None;
                *mode = Mode::Proxy(self.open_proxy()?);
                return Ok(());
            }
            #[cfg(target_os = "linux")]
            if let Some(stored) = transport::handoff_reservation_remaining(&self.profile)? {
                // The GUI asked the former owner to yield. Its descriptor is
                // removed before it publishes the replacement, but the transfer
                // is reserved: wait rather than racing the library lock and
                // becoming an unintended headless owner. The budget is monotonic
                // per client, so rewriting or forging the stored expiry cannot
                // extend the wait.
                let first_seen = *self
                    .reservation_wait_started
                    .get_or_insert_with(Instant::now);
                if let Some(remaining) =
                    bounded_reservation_wait(stored, first_seen, Instant::now())
                    && wait_for_running_host(&self.profile, remaining)?
                {
                    self.reservation_wait_started = None;
                    *mode = Mode::Proxy(self.open_proxy()?);
                    return Ok(());
                }
            }
            match self.start_headless() {
                Ok((headless, server)) => {
                    self.owned_servers.push(server);
                    self.reservation_wait_started = None;
                    *mode = Mode::Headless(headless);
                    Ok(())
                }
                Err(error) => {
                    if wait_for_running_host(&self.profile, Duration::from_secs(1))? {
                        *mode = Mode::Proxy(self.open_proxy()?);
                        return Ok(());
                    }
                    Err(pm_mcp::Error::unavailable(error.to_string()))
                }
            }
        })();
        if detected_reset {
            self.pending_reset = true;
        }
        outcome?;
        self.reservation_wait_started = None;
        if self.pending_reset {
            self.pending_reset = false;
            return Err(pm_mcp::Error::invalid(
                "MCP host session reset; no command was replayed. Inspect project state before retrying",
            ));
        }
        Ok(())
    }
}

impl ToolConnection for AdaptiveSession {
    fn bind_agent_run(&mut self, token: &str) {
        self.agent_run = Some(token.to_owned());
        if let Mode::Headless(headless) = &mut *self.mode.lock().unwrap() {
            headless.connection.bind_agent_run(token);
        }
    }

    fn list(&mut self) -> pm_mcp::Result<Value> {
        let mode_arc = self.mode.clone();
        let mut mode = mode_arc.lock().unwrap();
        self.ensure_attached(&mut mode)?;
        match &mut *mode {
            Mode::Proxy(bridge) => bridge.list(),
            Mode::Headless(headless) => headless.connection.list(),
            Mode::Idle | Mode::HandedOff => {
                Err(pm_mcp::Error::unavailable("MCP host failed to attach"))
            }
        }
    }

    fn invoke(&mut self, name: &str, args: Value) -> pm_mcp::Result<Value> {
        let mode_arc = self.mode.clone();
        let mut mode = mode_arc.lock().unwrap();
        self.ensure_attached(&mut mode)?;
        match &mut *mode {
            Mode::Proxy(bridge) => bridge.invoke(name, args),
            Mode::Headless(headless) => headless.connection.invoke(name, args),
            Mode::Idle | Mode::HandedOff => {
                Err(pm_mcp::Error::unavailable("MCP host failed to attach"))
            }
        }
    }

    fn disconnect(&mut self) -> pm_mcp::Result<()> {
        for mut server in self.owned_servers.drain(..) {
            server.shutdown();
        }
        let current = {
            let mut mode = self.mode.lock().unwrap();
            std::mem::replace(&mut *mode, Mode::Idle)
        };
        match current {
            Mode::Idle | Mode::HandedOff => Ok(()),
            Mode::Proxy(mut bridge) => bridge.disconnect(),
            Mode::Headless(headless) => headless.shutdown(true),
        }
    }
}

impl Drop for AdaptiveSession {
    fn drop(&mut self) {
        let _ = self.disconnect();
    }
}

struct HeadlessHandoff {
    export_jobs: Arc<pm_mcp::export_jobs::ExportJobs>,
    mode: Arc<Mutex<Mode>>,
}

impl HandoffHandler for HeadlessHandoff {
    fn check(&self) -> pm_mcp::Result<()> {
        if self.export_jobs.has_running() {
            return Err(pm_mcp::Error::conflict(
                "The MCP host has running export jobs",
            ));
        }
        Ok(())
    }

    fn release(&self) -> pm_mcp::Result<()> {
        let mut mode = self.mode.lock().unwrap();
        match std::mem::replace(&mut *mode, Mode::HandedOff) {
            Mode::Headless(headless) => headless.shutdown(false),
            other => {
                *mode = other;
                Ok(())
            }
        }
    }
}

fn wait_for_running_host(profile: &std::path::Path, timeout: Duration) -> pm_mcp::Result<bool> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if transport::has_running_host(profile)? {
            return Ok(true);
        }
        if std::time::Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_far_future_reservation_expires_at_the_clients_monotonic_budget() {
        let first_seen = Instant::now();
        assert_eq!(
            bounded_reservation_wait(
                Duration::from_secs(3_600),
                first_seen,
                first_seen + transport::HANDOFF_RESERVATION_WAIT_BUDGET
                    + Duration::from_millis(1),
            ),
            None
        );
        let just_before = first_seen + transport::HANDOFF_RESERVATION_WAIT_BUDGET
            - Duration::from_millis(1);
        assert_eq!(
            bounded_reservation_wait(Duration::from_secs(3_600), first_seen, just_before),
            Some(Duration::from_millis(1))
        );
    }

    #[test]
    fn a_rewritten_reservation_does_not_restart_the_clients_budget() {
        let first_seen = Instant::now();
        let later = first_seen + transport::HANDOFF_RESERVATION_WAIT_BUDGET;
        assert_eq!(
            bounded_reservation_wait(
                transport::HANDOFF_RESERVATION_WAIT_BUDGET,
                first_seen,
                later,
            ),
            None
        );
    }
}
