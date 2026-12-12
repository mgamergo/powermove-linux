//! Agent-provider environment on Linux.
//!
//! Powermove-managed provider keys use the desktop Secret Service. Provider
//! runtimes keep their own isolated homes under the throwaway or default
//! profile (`pm_agents::launch::Environment`); in particular Codex owns its
//! `codex-runtime/auth.json` store, as it does in the macOS build.
use pm_agents::edge::{KeychainMode, Net, ReqwestNet, Reroute, SecretService, keychain_mode};
use std::path::PathBuf;
use std::sync::Arc;

/// The environment the Agent panel and Settings › Accounts use on Linux.
///
/// Settings › Providers' own keys use the Secret Service independently of
/// Aero, which Linux does not attach. Runtime sign-in remains available either
/// way.
pub fn environment(
    profile: PathBuf,
) -> (
    pm_agents::launch::Environment,
    Arc<pm_agents::account::Opener>,
) {
    let mut environment = pm_agents::launch::Environment::current(
        profile.clone(),
        pm_mcp::catalog::names(),
        pm_mcp::catalog::composition_names(),
    );
    environment.keychain_prefix = "com.powermove.native".into();
    let net: Arc<dyn Net> = Arc::new(ReqwestNet);
    environment.net = Some(Reroute::from_env(&environment.vars, net));
    environment.secrets = match keychain_mode(&environment.vars) {
        KeychainMode::Real => Some(Arc::new(SecretService)),
        KeychainMode::Fake(store) => Some(Arc::new(store)),
        KeychainMode::Refused(why) => Some(Arc::new(pm_agents::edge::RefusedKeychain(why))),
    };
    #[cfg(test)]
    {
        // Unit tests never consult the desktop Secret Service. The fake store
        // stays inside the test's temporary profile and uses the production
        // Secrets boundary rather than bypassing account behavior.
        environment.secrets = Some(Arc::new(pm_agents::edge::FakeKeychain(
            profile.join("fake-agent-keychain.json"),
        )));
    }
    (environment, Arc::new(pm_agents::account::open_in_browser))
}
