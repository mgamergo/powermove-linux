#[derive(Default)]
pub struct OverrideWindows;

/// Extension raster overriding is outside the compile closure. The engine's
/// compat store is macOS-only, so this is intentionally a no-op boundary; the
/// inventory names extension execution as unavailable.
pub(crate) fn published(
    _engine: &std::sync::Arc<dyn pm_engine_service::runtime::EngineHost>,
    _published: &pm_kernel::Published,
) {
}

/// Extension raster jobs are unavailable in this closure, so no overrides are
/// ever constructed. The type exists so the shared export coordinator keeps
/// one admission shape across platforms.

impl OverrideWindows {
    pub(crate) fn of(&self, _doc_id: u64) -> Option<JobOverrides> {
        None
    }
}

pub(crate) struct JobOverrides;

pub(crate) type ExportWaiting = std::sync::Arc<std::sync::Mutex<Option<String>>>;

impl JobOverrides {
    pub(crate) fn pin(
        &self,
        _session: &mut pm_engine_service::jobs::JobSession,
        _published: &std::sync::Arc<pm_kernel::Published>,
        _look: bool,
    ) -> ExportWaiting {
        ExportWaiting::default()
    }

    pub(crate) fn pin_current(&self, _session: &mut pm_engine_service::jobs::JobSession) {}
}
