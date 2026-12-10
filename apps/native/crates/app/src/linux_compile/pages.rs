#[derive(Default)]
pub struct Pages;

impl Pages {
    /// Pages (Settings/Store surfaces in the window strip) are outside the
    /// compile closure. Opening one is a no-op state refusal here, never a
    /// hidden successful page mount.
    pub fn open(&mut self, _page: &str) {}
    pub fn leave(&mut self) {}
}

impl crate::session::Controller {
    pub(crate) fn sync_pages(&self) {}

    /// Pages cannot open in this compile closure, so leaving one is a
    /// truthful no-op here.
    pub(crate) fn leave_page(&mut self, _cx: &mut gpui::Context<Self>) {}
}
