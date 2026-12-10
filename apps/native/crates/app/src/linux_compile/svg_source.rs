#[derive(Default)]
pub struct Watch;

impl crate::session::Controller {
    /// Linked-SVG watching is outside the compile closure.
    pub(crate) fn watch_svg_sources(&mut self, _cx: &mut gpui::Context<Self>) {}

    pub(crate) fn reconcile_missing_definitions(&mut self) {}

    /// SVG import itself is outside this closure, so there is no import
    /// toast to present here.
    pub(crate) fn show_svg_import_toast(
        &mut self,
        _svg: &pm_builtins::svg_import::ImportedSvg,
        _document: u64,
        _cx: &mut gpui::Context<Self>,
    ) {
    }
}
