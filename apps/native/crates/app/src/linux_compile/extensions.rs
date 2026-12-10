//! Linux compile-closure extension state. Hosting is capability-gated off, so
//! this type stores only the resource snapshot and inert project records.
use pm_engine_service::resources::ResourceSnapshot;
use std::sync::Arc;

pub struct Extensions {
    pub resources: Arc<ResourceSnapshot>,
    pub host: Option<Host>,
}

/// Inert extension-host handle. It is never constructed by the compile
/// closure; methods exist so shared controller code typechecks without
/// executing extensions.
pub struct Host;

impl Host {
    pub fn read_records(&self, read: impl FnOnce(std::vec::IntoIter<serde_json::Value>)) {
        read(Vec::new().into_iter());
    }
    pub fn view(&self) -> u64 {
        0
    }
    pub fn set_window_shown(&self, _shown: bool) {}
    pub fn shell_state(&self, _state: serde_json::Value) {}
}

impl Default for Extensions {
    fn default() -> Self {
        Self {
            resources: Arc::new(ResourceSnapshot::default()),
            host: None,
        }
    }
}

pub fn hosting_available() -> bool {
    false
}

pub fn unavailable_reason() -> &'static str {
    crate::seams::extensions::LINUX_UNAVAILABLE
}

impl crate::session::Controller {
    /// Extension execution is capability-gated off; there is no busy realm
    /// whose prompt needs presentation.
    pub(crate) fn present_busy_prompt(&mut self, _cx: &mut gpui::Context<Self>) {}

    pub(crate) fn reset_extensions(&mut self) {
        self.extensions.host = None;
    }

    pub(crate) fn start_extensions_for(&mut self, _project: String, _cx: &mut gpui::Context<Self>) {
    }

    pub(crate) fn awaiting_extension_effects(&self) -> bool {
        false
    }
}
