use std::path::{Path, PathBuf};
pub fn cache_root(profile: &Path) -> PathBuf {
    profile.join("media-cache")
}
pub fn objects_dir(profile: &Path) -> PathBuf {
    cache_root(profile).join("objects")
}

pub fn agent_pasted_records(
    _media: crate::platform::PastedMedia,
) -> Result<Vec<serde_json::Value>, String> {
    Err("agent paste attachments are unavailable in the Linux compile shell".into())
}

impl crate::session::Controller {
    /// Clipboard media import is outside the compile closure. Returning false
    /// leaves paste unhandled rather than reporting an import succeeded.
    pub(crate) fn paste_media(&mut self, _cx: &mut gpui::Context<Self>) -> bool {
        false
    }
    pub(crate) fn paste_figma(&mut self, _cx: &mut gpui::Context<Self>) -> bool {
        false
    }
    pub(crate) fn paste_shape_as_morph(
        &mut self,
        _layers: &[pm_model::Value],
        _cx: &mut gpui::Context<Self>,
    ) -> bool {
        false
    }
}
