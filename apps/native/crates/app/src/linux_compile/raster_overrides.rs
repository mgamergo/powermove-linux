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
