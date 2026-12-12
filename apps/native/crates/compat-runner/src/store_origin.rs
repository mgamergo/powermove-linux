//! Shared public Store endpoint and development isolation. The Linux
//! read-only catalog uses this without linking the extension host.
pub const ORIGIN: &str = "https://cloud.trypowermove.com";
/// Where Powermove Cloud is for a build that must never reach it: a
/// loopback port nothing listens on (every request fails as offline).
pub const OFFLINE_ORIGIN: &str = "http://127.0.0.1:9";

/// Whether this build may run on a local development cloud.
pub const LOCAL_CLOUD: bool = cfg!(debug_assertions) || cfg!(feature = "dev-cloud-origin");
/// The local development cloud `PM_CLOUD_ORIGIN` names, when this build may
/// use one and the address is an HTTP loopback origin with an explicit port.
pub(crate) fn local_cloud() -> Option<&'static str> {
    static LOCAL: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();
    *LOCAL.get_or_init(|| {
        local_cloud_from(
            LOCAL_CLOUD,
            std::env::var("PM_CLOUD_ORIGIN").ok().as_deref(),
        )
        .map(|origin| &*Box::leak(origin.into_boxed_str()))
    })
}
pub(crate) fn local_cloud_from(allowed: bool, raw: Option<&str>) -> Option<String> {
    let url = url::Url::parse(raw.filter(|_| allowed)?).ok()?;
    (url.scheme() == "http"
        && matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
        && url.port().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none())
    .then(|| url.as_str().trim_end_matches('/').to_owned())
}
/// Launched by a lane (`pm-gui` and the lane launchers set this on every
/// lane app), whatever the build.
pub fn lane_launch() -> bool {
    std::env::var_os("PM_NATIVE_NO_ORIGINAL").is_some()
}
pub(crate) fn choose_origin(dev: Option<&'static str>, debug: bool, lane: bool) -> &'static str {
    match dev {
        Some(origin) => origin,
        None if debug || lane => OFFLINE_ORIGIN,
        None => ORIGIN,
    }
}
