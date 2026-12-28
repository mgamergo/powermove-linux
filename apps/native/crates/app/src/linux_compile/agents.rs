//! Agent-provider environment on Linux.
//!
//! Provider credentials live in the desktop Secret Service. Aero uses the
//! Powermove account worker independently of the other providers' keys.
use pm_agents::edge::{Net, ReqwestNet, Reroute};
#[cfg(not(test))]
use pm_agents::edge::{KeychainMode, SecretService, keychain_mode};
use std::path::PathBuf;
use std::sync::Arc;

/// Both the application and project runtimes use the same account and tool host.
pub fn environment(
    profile: PathBuf,
    cx: &mut gpui::App,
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
    environment.user_mcp = crate::user_mcp::switch(cx);
    let net: Arc<dyn Net> = Arc::new(ReqwestNet);
    environment.net = Some(Reroute::from_env(&environment.vars, net));
    environment.secrets = Some(secrets(&profile));
    if pm_agents::aero::available()
        && let Some(account) = crate::cloud::aero_account(cx)
    {
        environment.powermove = Some(account);
        environment.aero = Some(crate::mcp::aero_launcher());
    }
    (environment, Arc::new(pm_agents::account::open_in_browser))
}

/// Provider and speech keys use the same Secret Service and review isolation.
pub fn secrets(profile: &std::path::Path) -> Arc<dyn pm_agents::edge::Secrets> {
    #[cfg(test)]
    return Arc::new(pm_agents::edge::FakeKeychain(profile.join("fake-agent-keychain.json")));
    #[cfg(not(test))]
    {
        let _ = profile;
        match keychain_mode(&std::env::vars().collect()) {
            KeychainMode::Real => Arc::new(SecretService),
            KeychainMode::Fake(store) => Arc::new(store),
            KeychainMode::Refused(why) => Arc::new(pm_agents::edge::RefusedKeychain(why)),
        }
    }
}
