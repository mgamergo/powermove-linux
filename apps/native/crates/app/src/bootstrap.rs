//! Shared native startup construction.
//!
//! The kernel, MCP host and tool set are platform-neutral. The viewer engine
//! is not: macOS starts `pm_engine_service::EngineService`, while Linux's
//! current shipping shell keeps playback/rendering in its legacy engine path
//! until the C09 runtime seam exists. `finish` therefore carries the engine
//! as a type chosen by the platform and takes the engine-to-MCP connection as
//! a callback; it never substitutes a pretend Linux engine service.

use anyhow::Result;
use pm_kernel::{KernelActor, KernelConfig};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The kernel and its MCP host, before any platform engine is connected.
pub struct KernelStartup {
    pub actor: KernelActor,
    pub mcp_host: Arc<crate::mcp::Host>,
}

/// The startup dependency set used by both shells. `Engine` is the real
/// platform engine dependency; on Linux this is currently a unit value until
/// C09 introduces the runtime seam.
pub struct Bootstrap<Engine> {
    pub actor: KernelActor,
    pub engine: Engine,
    pub mcp_host: Arc<crate::mcp::Host>,
    pub tools: crate::mcp::Tools,
}

/// Starts the kernel and creates its MCP host. The closure adds platform
/// storage/kernel hooks without changing the common profile, journal, backup
/// and text-host construction.
pub fn start_kernel(
    profile: &Path,
    text: Option<pm_kernel::text_host::SharedTextHost>,
    platform: impl FnOnce(&mut KernelConfig),
) -> KernelStartup {
    let mut config = KernelConfig {
        journal_root: Some(profile.join("journals")),
        text,
        backup_root: Some(profile.join("backups")),
        ..Default::default()
    };
    platform(&mut config);
    let actor = KernelActor::spawn(config);
    let mcp_host = crate::mcp::Host::new(actor.handle(), profile.to_owned());
    KernelStartup { actor, mcp_host }
}

/// Grants MCP automation the agent workspaces/tokens this process issued.
/// The server itself starts only after the library is attached.
fn install_agent_automation(automation: &mut pm_mcp::Automation) {
    automation.agent_workspace = Some(Arc::new(pm_agents::launch::grants::workspace));
    automation.agent_grants = Some(Arc::new(|token: &str| {
        pm_agents::launch::grants::resolve(token).map(|(run, access)| {
            let access = if access == pm_agents::Access::Editor {
                "editor"
            } else {
                "project"
            };
            (run, access.to_owned())
        })
    }));
    automation.agent_projects = Some(Arc::new(pm_agents::launch::grants::project));
}

/// Connects the platform engine to the shared tool host, then installs the
/// still/automation entry points in the same order on every platform.
pub fn finish<Engine>(
    kernel: KernelStartup,
    exports: PathBuf,
    engine: Engine,
    connect_engine: impl FnOnce(&Engine, &crate::mcp::Tools) -> Result<()>,
    configure_automation: impl FnOnce(&mut pm_mcp::Automation),
) -> Result<Bootstrap<Engine>> {
    let tools = crate::mcp::Tools::new(kernel.mcp_host.clone(), exports);
    connect_engine(&engine, &tools)?;
    tools.keep_for_stills();
    {
        let mut automation = tools.automation.lock().unwrap();
        configure_automation(&mut automation);
        install_agent_automation(&mut automation);
    }
    Ok(Bootstrap {
        actor: kernel.actor,
        engine,
        mcp_host: kernel.mcp_host,
        tools,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pm_kernel::persistence::DiskFormat;
    use pm_kernel::session::{ShellCall, ShellReply};

    #[test]
    fn bootstrap_constructs_a_kernel_whose_temp_profile_library_attaches() {
        let temporary = tempfile::tempdir().unwrap();
        let profile = temporary.path().join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        let kernel = start_kernel(&profile, None, |_| {});
        let bootstrap = finish(kernel, profile.join("exports"), (), |_, _| Ok(()), |_| {}).unwrap();

        let attached = bootstrap
            .actor
            .handle()
            .shell(ShellCall::AttachLibrary {
                profile: profile.clone(),
                format: DiskFormat::V1_3,
                electron_profile: None,
            })
            .wait();
        assert!(matches!(
            attached,
            Some(Ok(ShellReply::Library(
                pm_kernel::locks::OpenDecision::Writable
            )))
        ));
        let mut connection = bootstrap.tools.connect();
        let listed = connection
            .dispatch("list_projects", &serde_json::json!({}))
            .unwrap();
        assert!(
            listed["projects"].as_array().is_some(),
            "the bootstrap MCP connection reaches the attached library: {listed}"
        );
        bootstrap.actor.shutdown();
    }
}
