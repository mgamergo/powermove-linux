//! Linux keeps extension data inert and surfaces missing render definitions
//! alongside the preview. Only registered built-ins can be reactivated.
use pm_engine_service::resources::ResourceSnapshot;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub struct Extensions {
    pub resources: Arc<ResourceSnapshot>,
    pub host: Option<Host>,
    pub contributed: Vec<(String, String)>,
    pub(crate) surfaces: BTreeMap<String, (String, String)>,
    known_panels: BTreeSet<String>,
    pub(crate) preview_warning: Option<String>,
}

/// Inert extension-host handle. It is never constructed by the compile
/// closure; methods exist so shared controller code typechecks without
/// executing extensions.
pub struct Host;

impl Host {
    pub fn records(&self) -> Vec<serde_json::Value> { Vec::new() }
    pub fn read_records(&self, read: impl FnOnce(std::vec::IntoIter<serde_json::Value>)) {
        read(Vec::new().into_iter());
    }
    pub fn view(&self) -> u64 {
        0
    }
    pub fn set_window_shown(&self, _shown: bool) {}
    pub fn shell_state(&self, _state: serde_json::Value) {}
    pub fn answer(&self, _answer: u64, _value: serde_json::Value) {}
}

impl Extensions {
    pub fn owns_panel(&self, id: &str) -> bool {
        self.known_panels.contains(id)
    }
}

impl Default for Extensions {
    fn default() -> Self {
        Self {
            resources: Arc::new(ResourceSnapshot::default()),
            host: None,
            contributed: Vec::new(),
            surfaces: BTreeMap::new(),
            known_panels: BTreeSet::new(),
            preview_warning: None,
        }
    }
}

/// The status line while `what` waits for this window's extensions to load.
pub(crate) fn starts_once_loaded(what: &str, resources: &ResourceSnapshot) -> String {
    match resources.loading.as_slice() {
        [] => format!("{what} starts once extensions have loaded"),
        [(_, one)] => format!("{what} starts once {one} has loaded"),
        [(_, one), rest @ ..] => {
            format!(
                "{what} starts once {one} and {} more have loaded",
                rest.len()
            )
        }
    }
}

pub fn unavailable_reason() -> &'static str {
    crate::seams::extensions::LINUX_UNAVAILABLE
}

impl crate::session::Controller {
    pub(crate) fn reconcile_missing_definitions(&mut self) {
        use crate::seams::extensions::{
            ExtensionCapabilityGate, LinuxExtensionCapability, builtin_definitions,
            preview_preflight,
        };
        let Some(published) = self.published.as_ref() else {
            self.extensions.preview_warning = None;
            return;
        };
        let report = preview_preflight(
            &published.snapshot.document,
            &published.snapshot.render_comp(),
            &LinuxExtensionCapability.hosting(),
        );
        let warning = report.preview_notice();
        if warning != self.extensions.preview_warning
            && let Some(message) = &warning
        {
            self.errors.borrow_mut().push("Project preview", message);
        }
        self.extensions.preview_warning = warning;
        if !report.reconcile_builtins {
            return;
        }
        // The kernel validates the saved effect revision and removes only a
        // stale marker, without creating an undo step or dirtying the project.
        let ids = |kind: &str| {
            builtin_definitions()
                .iter()
                .filter(|(k, _)| k == kind)
                .map(|(_, id)| id.clone())
                .collect()
        };
        let _ = self.kernel.call(
            &published.project,
            pm_kernel::Request::new(
                pm_kernel::Caller::native(),
                pm_kernel::Call::ReconcileMissingDefinitions {
                    effects: BTreeSet::new(),
                    builtin_effects: ids("effect"),
                    transitions: ids("transition"),
                },
            )
            .with_document(published.snapshot.doc_id)
            .outside_revision(published.revision()),
        );
    }

    pub(crate) fn show_extension_notice(&mut self, message: String, cx: &mut gpui::Context<Self>) {
        use gpui::AppContext;
        self.action_toast =
            Some(cx.new(|cx| crate::action_toast::ToastView::notice(None, message, cx)));
        cx.notify();
    }
    /// Extension execution is capability-gated off; there is no busy realm
    /// whose prompt needs presentation.
    pub(crate) fn present_busy_prompt(&mut self, _cx: &mut gpui::Context<Self>) {}

    pub(crate) fn reset_extensions(&mut self) {
        self.extensions.host = None;
        self.extensions.preview_warning = None;
    }

    pub(crate) fn start_extensions_for(&mut self, _project: String, _cx: &mut gpui::Context<Self>) {
    }

    pub(crate) fn awaiting_extension_effects(&self) -> bool {
        false
    }

    pub(crate) fn extension_panel(
        &mut self,
        _id: &str,
        _rect: pm_shell::layout::Rect,
        _cx: &mut gpui::Context<Self>,
    ) -> Option<gpui::AnyElement> {
        None
    }

    pub(crate) fn extension_build_rendered(&self, _id: &str) -> bool {
        false
    }
}
pub(crate) const V4_TOOL: &str = "extension.v4tool:";
