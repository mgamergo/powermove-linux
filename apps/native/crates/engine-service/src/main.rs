#[cfg(target_os = "macos")]
include!("main_macos.rs");

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--engine-job") {
        return pm_engine_service::jobs::run_child();
    }
    anyhow::bail!("pm-engine-service is a library; this binary handles --engine-job")
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!(
        "The engine service's export worker and benchmarks are unavailable on this platform"
    )
}
