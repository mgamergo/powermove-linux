//! Compile-shell telemetry surface. Product code keeps its event ownership;
//! this non-shipping closure records no analytics. Open state remains real so
//! control flow that waits for a first publication is unchanged.

#[derive(Debug)]
pub struct Opening {
    pub started: std::time::Instant,
    pub source: pm_telemetry::OpenSource,
    pub settled: bool,
}

pub fn project_created() {}

pub fn home_source() -> pm_telemetry::OpenSource {
    pm_telemetry::OpenSource::Recent
}

pub fn note_source(slot: &mut Option<Opening>, source: &pm_kernel::session::SessionSource) {
    use pm_kernel::session::SessionSource;
    let source = match source {
        SessionSource::File(_) => pm_telemetry::OpenSource::File,
        SessionSource::New(_) => pm_telemetry::OpenSource::New,
        SessionSource::Library { .. } => home_source(),
    };
    match slot {
        Some(opening) if !opening.settled => opening.source = source,
        _ => *slot = opening(source),
    }
}

pub fn opening(source: pm_telemetry::OpenSource) -> Option<Opening> {
    Some(Opening {
        started: std::time::Instant::now(),
        source,
        settled: false,
    })
}

pub fn project_opened(mut opening: Opening, _published: std::sync::Arc<pm_kernel::Published>) {
    opening.settled = true;
}

pub fn project_saved(_ms: u64, _file: Option<std::path::PathBuf>) {}

pub fn note_editor(
    _surface: pm_telemetry::Surface,
    _kernel: &pm_kernel::KernelHandle,
    _project: Option<&str>,
) {
}

pub fn tool_selected(_command: &str) {}

pub fn panels_shown(
    seen: &mut Option<std::collections::BTreeSet<String>>,
    open: &[&str],
    _store_owner: impl Fn(&str) -> Option<String>,
) {
    *seen = Some(open.iter().map(|id| (*id).to_owned()).collect());
}

pub struct ExportRun {
    started: std::time::Instant,
}

pub fn export_started(
    _options: &pm_promedia::export_panel::Options,
    _frames: Option<u64>,
) -> Option<ExportRun> {
    None
}

pub fn export_finished(
    _run: ExportRun,
    _outcome: pm_telemetry::Outcome,
    _error_kind: Option<&'static str>,
) {
}
