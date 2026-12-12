pub use crate::scopes_panel::State as Scopes;

use crate::colour_ops::*;
use crate::platform::{PickKind, PlatformIo};
use crate::session::Controller;
use gpui::Context;
use pm_kernel::Published;
use std::{collections::BTreeSet, path::PathBuf};

fn media_entry_available(entry: &pm_kernel::project_io::MediaEntry) -> bool {
    use pm_kernel::project_io::MediaSource;
    match &entry.source {
        MediaSource::Memory(_) => true,
        MediaSource::Embedded { file, .. } => file.check(false).is_ok(),
        MediaSource::File { path, length, .. } => std::fs::metadata(path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() == *length),
    }
}

fn missing_lut_assets_in(
    assets: &pm_model::Value,
    media: &pm_kernel::project_io::MediaTable,
) -> BTreeSet<String> {
    assets
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(id, asset)| {
            if asset.get("kind").and_then(pm_model::Value::as_str) != Some("lut") {
                return false;
            }
            let Some(id) = id.as_str() else {
                return false;
            };
            let available = if let Some(entry) = media.get(id) {
                media_entry_available(entry)
            } else {
                asset
                    .get("sourcePath")
                    .and_then(pm_model::Value::as_str)
                    .is_some_and(|path| std::path::Path::new(path).is_file())
            };
            !available
        })
        .map(|(id, _)| id.to_string_lossy())
        .collect()
}

/// LUT assets whose retained source is absent, so Apply LUT can relink the
/// layer's open LUT effect instead of adding another one.
fn missing_lut_assets(p: &Published) -> BTreeSet<String> {
    let Some(assets) = p
        .snapshot
        .root()
        .and_then(|root| root.get("assets"))
        .map(|assets| assets.to_value())
    else {
        return BTreeSet::new();
    };
    missing_lut_assets_in(&assets, &p.media)
}

impl Controller {
    pub(crate) fn interpret_selected(&mut self, action: crate::viewer_model::Action, cx: &mut Context<Self>) {
        use crate::viewer_model::Action;
        let Some((p, layer)) = self.published.as_ref().zip(self.selected.as_ref()) else {
            return self.note("Select a video or image clip to interpret".into(), cx);
        };
        let command = match action {
            Action::InterpretFootage => {
                return match layer_asset(p, layer) {
                    Some(asset) => self.interpret_asset_sheet(asset, cx),
                    None => self.note("Select a video or image clip to interpret".into(), cx),
                };
            }
            Action::CleanAperture => clean_aperture_command(p, layer),
            Action::Interpret(index) => interpret_command(p, layer, index.and_then(|i| CAMERA_LOGS.get(i).copied())),
            _ => return,
        };
        match command {
            Ok(command) => { self.compile_kernel_request(transact(p, "Interpret Footage", vec![command]), cx); }
            Err(message) => self.note(message, cx),
        }
    }

    pub(crate) fn colour_file(&mut self, name: &str, path: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some((published, layer)) = self.published.clone().zip(self.selected.clone()) else {
            return self.note("Select a layer to grade".into(), cx);
        };
        let lut = name == "viewer.applyLut";
        let time = self.time();
        let export = if name.starts_with("color.export") {
            match layer_cdl(&published, &layer, time) {
                Ok(cdl) => Some(cdl),
                Err(message) => return self.note(message, cx),
            }
        } else { None };
        let agent = path.is_some();
        let pick = path.is_none().then(|| {
            let kind = if let Some(cdl) = &export {
                PickKind::Save {
                    suggested_name: format!("{}.cc", cdl.id.as_deref().unwrap_or("Grade")),
                    start: None,
                }
            } else if lut { PickKind::Lut } else { PickKind::Cdl };
            let owner = crate::seams::window::WindowRef::new(self.shell_window_id(cx));
            crate::platform::linux::io(cx).pick(&owner, kind)
        });
        let profile = self.profile.clone();
        let document = published.snapshot.doc_id;
        cx.spawn(async move |this, cx| {
            let path = match pick {
                Some(pick) => match pick.recv().await {
                    Ok(Ok(Some(paths))) => paths.into_iter().next(),
                    Ok(Err(error)) => {
                        let _ = this.update(cx, |v,cx| v.note(error.to_string(), cx));
                        return;
                    }
                    _ => None,
                },
                None => path,
            };
            let Some(path) = path else { return };
            let result = cx.background_executor().spawn(async move {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if let Some(cdl) = export {
                    use std::io::Write;
                    let text = pm_color::cdl::write(&cdl, pm_color::cdl::Layout::of(&name));
                    std::fs::OpenOptions::new().write(true).create_new(agent).create(!agent).truncate(!agent)
                        .open(&path).and_then(|mut file| file.write_all(text.as_bytes()))
                        .map_err(|e| format!("The CDL could not be written: {e}"))?;
                    return Ok(None);
                }
                let (label, commands) = if lut {
                    if lut_file(&path).is_none() { return Err("Choose a .cube or .3dl LUT.".into()); }
                    let retained = retain_lut(&profile, &path)?;
                    ("Apply LUT", lut_commands(&published, &layer, &pm_kernel::new_id("lut"), &name, &retained, &missing_lut_assets(&published))?)
                } else {
                    if !cdl_file_type(&path) { return Err("Choose an ASC CDL (.cc, .cdl or .ccc).".into()); }
                    let text = std::fs::read_to_string(&path).map_err(|e| format!("The CDL could not be read: {e}"))?;
                    ("Import CDL", cdl_commands(&published, &layer, &pm_color::cdl::parse(&text)?, time)?)
                };
                Ok(Some(transact(&published, label, commands)))
            }).await;
            let _ = this.update(cx, |v,cx| {
                if v.published.as_ref().map(|p| p.snapshot.doc_id) != Some(document) { return; }
                match result {
                    Ok(Some(request)) => { v.compile_kernel_request(request, cx); }
                    Ok(None) => v.note("Exported CDL".into(), cx),
                    Err(message) => v.note(message, cx),
                }
            });
        }).detach();
    }
}
