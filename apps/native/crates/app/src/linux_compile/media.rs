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
