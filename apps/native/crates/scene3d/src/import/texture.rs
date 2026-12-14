use crate::{Error, Result};
use image::RgbaImage;
pub use pm_geom3d::model_import::texture::{
    MAX_EDGE, capped, decode, encode, metallic_roughness, with_opacity,
};

pub fn resolve(uri: &str, read: &mut super::ResolveCompanion<'_>) -> Result<Option<RgbaImage>> {
    if let Some((metadata, payload)) = uri
        .strip_prefix("data:")
        .and_then(|data| data.split_once(','))
    {
        use base64::Engine;
        if metadata.ends_with(";base64") {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(payload)
                .map_err(|e| Error(format!("Cannot read or encode model texture: {e}")))?;
            return Ok(Some(capped(decode(&bytes)?)));
        }
    }
    Ok(read(uri)?
        .map(|bytes| decode(&bytes).map(capped))
        .transpose()?)
}
