#[derive(Default)]
pub struct Refresh;
impl Refresh {
    pub fn reset(&mut self) {}
}

impl crate::session::Controller {
    /// Media refresh workers are outside the compile closure.
    pub(crate) fn refresh_media(&mut self, _cx: &mut gpui::Context<Self>) {}
}
