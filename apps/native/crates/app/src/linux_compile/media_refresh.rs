#[derive(Default)]
pub struct Refresh;
impl Refresh {
    pub fn reset(&mut self) {}
}

impl crate::session::Controller {
    /// Media refresh workers are outside the compile closure.
    pub(crate) fn refresh_media(&mut self, _cx: &mut gpui::Context<Self>) {}

    /// The controller's rendition-event hook. The shipping Linux editor
    /// applies rendition changes itself; this closure joins them with the
    /// media refresh worker.
    pub(crate) fn pro_media_changed(&mut self, _renditions: bool, _cx: &mut gpui::Context<Self>) {}
}
