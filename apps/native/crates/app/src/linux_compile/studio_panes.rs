pub struct Pane;
#[derive(Default)]
pub struct PaneScenes;

impl crate::session::Controller {
    /// Studio panes are outside the compile closure.
    pub(crate) fn publish_studio_panes(&self, _published: &pm_kernel::Published) {}
    pub(crate) fn sync_studio_panes(&mut self, _cx: &mut gpui::Context<Self>) {}
}
