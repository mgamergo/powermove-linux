//! Platform-neutral first-launch planning. The presentation and drive remain
//! in `first_run`; this part decides which profile, migration source and
//! onboarding state a launch uses.
use pm_first_launch::{Config, Launch, onboarding_completed};
use std::path::{Path, PathBuf};

pub(crate) const APPLICATION_SUPPORT: &str = "Library/Application Support";

/// Durable onboarding marker. Written last, so leaving the flow runs it again.
pub fn write_marker(profile: &Path, choices: &serde_json::Value) -> std::io::Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let mut record = choices.clone();
    record["version"] = 1.into();
    let marker = pm_first_launch::ONBOARDING_MARKER;
    let target = profile.join(marker);
    let temporary = profile.join(format!("{marker}.{}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    file.write_all(format!("{record}\n").as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(temporary, target)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// Absent on an override with no source: isolated dev and test profiles.
    pub config: Option<Config>,
    /// Original-app discovery for extensions and Storage, independent of migration.
    pub original: Option<Config>,
    pub profile: PathBuf,
    pub launch: Launch,
    pub onboard: bool,
}
impl Plan {
    /// Migration keeps its isolated-profile rules. Original-app discovery also
    /// uses the shipped folder unless a synthetic run opts out explicitly.
    pub fn resolve(
        profile: Option<PathBuf>,
        electron: Option<PathBuf>,
        home: Option<std::ffi::OsString>,
    ) -> Option<Self> {
        let support = home
            .filter(|home| !home.is_empty())
            .map(|home| PathBuf::from(home).join(APPLICATION_SUPPORT));
        let isolated = profile.is_some();
        let defaults = support.as_deref().map(pm_first_launch::default_paths);
        let profile = profile.or_else(|| defaults.as_ref().map(|c| c.native_profile.clone()))?;
        let original = Self::original_source(
            &profile,
            electron.clone(),
            defaults.as_ref(),
            std::env::var_os("PM_NATIVE_NO_ORIGINAL").as_deref() == Some(std::ffi::OsStr::new("1")),
        );
        let config = match (electron, isolated) {
            (Some(electron_profile), _) => Some(Config {
                electron_profile,
                native_profile: profile.clone(),
            }),
            (None, false) => defaults,
            (None, true) => None,
        };
        let launch = config
            .as_ref()
            .map_or(Launch::Fresh, pm_first_launch::detect);
        // A development review may walk onboarding on an isolated profile.
        let review =
            cfg!(debug_assertions) && std::env::var_os("PM_NATIVE_REVIEW_ONBOARDING").is_some();
        // Until this app's own onboarding finishes (its marker, never the
        // original app's, which comes across with a copied library): a
        // copy, or a quit in the middle of the steps, still leads to them.
        Some(Self {
            onboard: (!isolated || review) && !onboarding_completed(&profile),
            config,
            original,
            profile,
            launch,
        })
    }
    fn original_source(
        profile: &Path,
        electron: Option<PathBuf>,
        defaults: Option<&Config>,
        disabled: bool,
    ) -> Option<Config> {
        if disabled {
            return None;
        }
        Some(Config {
            electron_profile: electron.or_else(|| defaults.map(|c| c.electron_profile.clone()))?,
            native_profile: profile.to_owned(),
        })
    }
    /// The original app for extension transfer and Storage; never enables migration.
    pub fn electron(&self) -> Option<PathBuf> {
        self.original
            .as_ref()
            .map(|c| c.electron_profile.clone())
            .filter(|p| p.is_dir())
    }
}
