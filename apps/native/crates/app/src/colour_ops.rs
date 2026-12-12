//! Portable colour-file grading operations: LUT validation/retention and
//! kernel command construction for LUT and CDL import/export. Presentation
//! and scopes stay in the host shell.
use pm_kernel::{Call, Caller, Request, WriteBody};
use pm_kernel::{Command, Published};
use pm_model::{Map, Value};
use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

/// A camera's log curve with the gamut it records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CameraLog {
    pub label: &'static str,
    pub transfer: &'static str,
    pub primaries: &'static str,
}

/// Interpret Footage's camera readings, in menu order.
pub const CAMERA_LOGS: [CameraLog; 7] = [
    CameraLog {
        label: "Apple Log",
        transfer: "appleLog",
        primaries: "bt2020",
    },
    // iPhone 17 Pro: the Apple Log curve in Apple Wide Gamut.
    CameraLog {
        label: "Apple Log 2 (Apple Wide Gamut)",
        transfer: "appleLog",
        primaries: "appleWideGamut",
    },
    CameraLog {
        label: "S-Log3 (S-Gamut3.Cine)",
        transfer: "sLog3",
        primaries: "sGamut3Cine",
    },
    CameraLog {
        label: "S-Log3 (S-Gamut3)",
        transfer: "sLog3",
        primaries: "sGamut3",
    },
    CameraLog {
        label: "V-Log (V-Gamut)",
        transfer: "vLog",
        primaries: "vGamut",
    },
    CameraLog {
        label: "LogC3 EI 800 (AWG3)",
        transfer: "logC3",
        primaries: "awgGen3",
    },
    CameraLog {
        label: "LogC4 (AWG4)",
        transfer: "logC4",
        primaries: "awgGen4",
    },
];

/// The video or image asset a layer shows.
pub(crate) fn layer_asset(p: &Published, layer: &str) -> Option<String> {
    let root = p.snapshot.root()?;
    let at = pm_kernel::model::find_layer(root, layer)?;
    let node = pm_kernel::model::layer_at(root, &at)?;
    let value = node.get("d")?.get("asset")?.to_value();
    value.as_str().map(str::to_owned)
}

/// Edits the Interpret Footage overrides of the asset `layer` shows.
pub(crate) fn edit_interpretation(
    p: &Published,
    layer: &str,
    edit: impl FnOnce(&mut Map),
) -> Result<Command, String> {
    let asset_id = layer_asset(p, layer).ok_or("Select a video clip to interpret")?;
    edit_asset_interpretation(p, &asset_id, edit)
}

/// [`edit_interpretation`] of media `asset_id` itself (a Project panel item).
pub(crate) fn edit_asset_interpretation(
    p: &Published,
    asset_id: &str,
    edit: impl FnOnce(&mut Map),
) -> Result<Command, String> {
    let asset_id = asset_id.to_owned();
    let root = p.snapshot.root().ok_or("Project closed")?;
    let saved = root
        .get("assets")
        .and_then(|assets| assets.get(&asset_id))
        .and_then(|asset| asset.get("interpret"))
        .map(pm_model::Node::to_value);
    let mut interpret = saved
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_else(Map::new);
    edit(&mut interpret);
    Ok(pm_kernel::MediaCommand::SetInterpretation {
        asset_id,
        interpret: (!interpret.is_empty()).then_some(Value::Object(interpret)),
    }
    .into())
}

/// Reads the selected clip's asset with `log`, or as the file says with `None`.
pub fn interpret_command(
    p: &Published,
    layer: &str,
    log: Option<CameraLog>,
) -> Result<Command, String> {
    edit_interpretation(p, layer, |interpret| match log {
        Some(log) => {
            interpret.insert("transfer", Value::from(log.transfer));
            interpret.insert("primaries", Value::from(log.primaries));
        }
        None => {
            interpret.remove("transfer");
            interpret.remove("primaries");
        }
    })
}

/// Switches the selected clip between its full encoded frame, the default, and
/// the file's clean aperture. A file without one stays full.
pub fn clean_aperture_command(p: &Published, layer: &str) -> Result<Command, String> {
    edit_interpretation(p, layer, |interpret| {
        if interpret.get("cleanAperture").is_some() {
            interpret.remove("cleanAperture");
        } else {
            interpret.insert("cleanAperture", Value::from(true));
        }
    })
}

/// The first Apply Color LUT on `layer` that needs a file: one the Effects
/// browser added with none yet, or one whose LUT is in `missing`.
fn open_lut_effect(
    p: &Published,
    layer: &str,
    missing: &std::collections::BTreeSet<String>,
) -> Option<String> {
    let root = p.snapshot.root()?;
    let at = pm_kernel::model::find_layer(root, layer)?;
    let effects = pm_kernel::model::layer_at(root, &at)?.get("fx")?.to_value();
    effects.as_array()?.iter().find_map(|effect| {
        let id = effect.get("id")?.as_str()?;
        let asset = effect
            .get("inputs")
            .and_then(|inputs| inputs.get("lut"))
            .and_then(|lut| lut.get("assetId"));
        let open = effect.get("type")?.as_str()? == "applyColorLut"
            && asset.is_none_or(|asset| {
                asset.is_null() || asset.as_str().is_some_and(|id| missing.contains(id))
            });
        open.then(|| id.to_owned())
    })
}

/// A LUT file's format by its extension, or `None` for a file that is not
/// one (`.cube` or `.3dl`).
pub(crate) fn lut_file(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?;
    if extension.eq_ignore_ascii_case("cube") {
        Some("cube")
    } else if extension.eq_ignore_ascii_case("3dl") {
        Some("3dl")
    } else {
        None
    }
}

/// Whether `path` names an ASC CDL file Import CDL accepts.
pub(crate) fn cdl_file_type(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["cc", "cdl", "ccc"]
                .iter()
                .any(|wanted| extension.eq_ignore_ascii_case(wanted))
        })
}

/// The asset record of a retained LUT file, as Apply LUT… and an agent's
/// import write it.
pub(crate) fn lut_asset(name: &str, path: &Path) -> Value {
    let mut asset = Map::new();
    asset.insert("name", Value::from(name));
    asset.insert("kind", Value::from("lut"));
    asset.insert("format", Value::from(lut_format(name)));
    asset.insert("sourcePath", Value::from(path.to_string_lossy().as_ref()));
    Value::Object(asset)
}

/// A LUT file's format, from its name: `3dl`, or `cube`.
fn lut_format(name: &str) -> &'static str {
    let extension = Path::new(name).extension().and_then(|e| e.to_str());
    if extension.is_some_and(|e| e.eq_ignore_ascii_case("3dl")) {
        "3dl"
    } else {
        "cube"
    }
}

/// Adds the LUT as an asset on `layer`'s Apply Color LUT that needs a file (an
/// empty one, or one whose LUT is in `missing`: a relink), or on a new one, in
/// one Undo step. `path` is the retained copy of the file.
pub fn lut_commands(
    p: &Published,
    layer: &str,
    asset_id: &str,
    name: &str,
    path: &Path,
    missing: &std::collections::BTreeSet<String>,
) -> Result<Vec<Command>, String> {
    use pm_kernel::commands::effects::{
        AddEffect, EffectCommand, EffectPatch, saved_builtin_definition,
    };
    let mut input = Map::new();
    input.insert("kind", Value::from("asset"));
    input.insert("assetId", Value::from(asset_id));
    let mut inputs = Map::new();
    inputs.insert("lut", Value::Object(input));
    let inputs = Some(Value::Object(inputs));
    let effect = match open_lut_effect(p, layer, missing) {
        Some(effect) => EffectCommand::Set {
            layer_id: layer.to_owned(),
            effect,
            patch: EffectPatch {
                inputs,
                ..Default::default()
            },
        },
        None => EffectCommand::Add(Box::new(AddEffect {
            layer_id: layer.to_owned(),
            effect_id: pm_kernel::new_id("f"),
            definition: saved_builtin_definition(
                &p.snapshot.document,
                "applyColorLut",
                Some(&Value::from(2)),
                0.,
                0.,
            )
            .map_err(|e| e.to_string())?,
            parameters: Map::new(),
            inputs,
            open: true,
            enabled: true,
            enabled_animation: None,
            index: None,
        })),
    };
    Ok(vec![
        pm_kernel::MediaCommand::AddAsset {
            asset_id: asset_id.to_owned(),
            asset: lut_asset(name, path),
        }
        .into(),
        effect.into(),
    ])
}

/// The first Color Wheels on `layer`, by effect id.
fn color_wheels(p: &Published, layer: &str) -> Option<String> {
    let root = p.snapshot.root()?;
    let at = pm_kernel::model::find_layer(root, layer)?;
    let effects = pm_kernel::model::layer_at(root, &at)?.get("fx")?.to_value();
    effects.as_array()?.iter().find_map(|effect| {
        (effect.get("type")?.as_str()? == "colorWheels")
            .then(|| effect.get("id")?.as_str().map(str::to_owned))
            .flatten()
    })
}

/// Whether `layer` already has a Color Wheels correction Export CDL can read.
pub(crate) fn has_color_wheels(p: &Published, layer: &str) -> bool {
    color_wheels(p, layer).is_some()
}

/// Import CDL: `cdl` onto `layer`'s first Color Wheels at the playhead (as a
/// value typed into each control: a key where the control is animated), or
/// on a new Color Wheels, in one Undo step. Balance, exposure and contrast
/// are left as they are; lift becomes 0, as a CDL has none.
pub fn cdl_commands(
    p: &Published,
    layer: &str,
    cdl: &pm_color::cdl::Cdl,
    time: f64,
) -> Result<Vec<Command>, String> {
    use pm_kernel::commands::effects::{AddEffect, EffectCommand, saved_builtin_definition};
    use pm_kernel::commands::properties::{KeyMode, SetProperty};
    let values = pm_color::cdl::to_wheels(cdl)?;
    Ok(match color_wheels(p, layer) {
        Some(effect) => values
            .into_iter()
            .map(|(key, value)| {
                let mut set =
                    SetProperty::new(layer, &format!("{effect}.{key}"), Value::from(value), time);
                set.mode = KeyMode::Auto;
                pm_kernel::PropertyCommand::Set(set).into()
            })
            .collect(),
        None => {
            let mut parameters = Map::new();
            for (key, value) in values {
                parameters.insert(key.as_str(), Value::from(value));
            }
            vec![
                EffectCommand::Add(Box::new(AddEffect {
                    layer_id: layer.to_owned(),
                    effect_id: pm_kernel::new_id("f"),
                    definition: saved_builtin_definition(
                        &p.snapshot.document,
                        "colorWheels",
                        None,
                        0.,
                        0.,
                    )
                    .map_err(|e| e.to_string())?,
                    parameters,
                    inputs: None,
                    open: true,
                    enabled: true,
                    enabled_animation: None,
                    index: None,
                }))
                .into(),
            ]
        }
    })
}

/// Export CDL: the correction `layer`'s first Color Wheels grades with at
/// `time` (keys and expressions evaluated as the renderer does), named after
/// the layer.
pub fn layer_cdl(p: &Published, layer: &str, time: f64) -> Result<pm_color::cdl::Cdl, String> {
    let effect =
        color_wheels(p, layer).ok_or("The layer has no Color Wheels to export as a CDL.")?;
    let root = p.snapshot.root().ok_or("No project is open.")?;
    let at = pm_kernel::model::find_layer(root, layer).ok_or("The layer is gone.")?;
    let node = pm_kernel::model::layer_at(root, &at).ok_or("The layer is gone.")?;
    let fx = node.get("fx").map(|f| f.to_value()).unwrap_or(Value::Null);
    let params = fx
        .as_array()
        .and_then(|list| {
            list.iter()
                .find(|e| e.get("id").and_then(Value::as_str) == Some(&effect))
        })
        .and_then(|e| e.get("p"))
        .cloned()
        .unwrap_or(Value::Null);
    let open = p.snapshot.open_comp().map(|c| c.as_str().to_owned());
    let mut mirror = pm_kernel::QueryMirror::new(p);
    let queries = mirror.queries();
    let mut failed = None;
    let mut cdl = pm_color::cdl::from_wheels(|key| {
        let raw = params.get(key).cloned().unwrap_or(Value::Null);
        let animated = raw
            .get("kf")
            .and_then(Value::as_array)
            .is_some_and(|k| !k.is_empty())
            || raw.get("expr").and_then(Value::as_str).is_some();
        let value = if animated {
            let mut q = Map::new();
            q.insert("op", Value::from("evP"));
            q.insert(
                "comp",
                at.comp_id
                    .clone()
                    .or(open.clone())
                    .map_or(Value::Null, Value::from),
            );
            q.insert("open", open.clone().map_or(Value::Null, Value::from));
            q.insert("layer", Value::Number(at.index as f64));
            q.insert("t", Value::Number(time));
            q.insert("key", Value::from(format!("{effect}.{key}")));
            q.insert("prop", raw);
            queries
                .query(&Value::Object(q))
                .ok()
                .and_then(|v| v.as_f64())
        } else {
            raw.get("v").and_then(Value::as_f64)
        };
        value.unwrap_or_else(|| {
            failed = Some(key.to_owned());
            0.
        })
    })?;
    if let Some(key) = failed {
        return Err(format!("The Color Wheels’ {key} can’t be read."));
    }
    cdl.id = node
        .get("name")
        .and_then(|n| n.to_value().as_str().map(str::to_owned))
        .filter(|name| !name.is_empty());
    Ok(cdl)
}

/// Worker: validates the LUT and keeps a copy that outlives the original.
pub(crate) fn retain_lut(profile: &Path, path: &Path) -> Result<PathBuf, String> {
    let unreadable = |reason: String| format!("This LUT couldn’t be read. {reason}");
    let size = std::fs::metadata(path)
        .map_err(|e| unreadable(e.to_string()))?
        .len();
    if size > pm_color::lut::MAX_FILE_BYTES {
        return Err("This LUT is too large.".into());
    }
    let text = std::fs::read_to_string(path).map_err(|e| unreadable(e.to_string()))?;
    pm_color::lut::CubeLut::parse_format(lut_format(&path.to_string_lossy()), &text)
        .and_then(|lut| lut.gpu())
        .map_err(|e| unreadable(e.to_string()))?;
    let archive = pm_kernel::media_archive::Archive::open(profile).map_err(|e| e.to_string())?;
    let original = archive
        .retain_path(path, "text/plain", &AtomicBool::new(false))
        .map_err(|e| e.to_string())?;
    Ok(original.path())
}

pub(crate) fn transact(p: &Published, label: &str, commands: Vec<Command>) -> Request {
    Request::new(
        Caller::native(),
        Call::Transact {
            label: Some(label.into()),
            body: WriteBody::Commands(commands),
            expected_revision: Some(p.revision()),
        },
    )
    .with_document(p.snapshot.doc_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lut_file_types_and_a_small_cube_validate_and_retain() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("Invert.cube");
        std::fs::write(
            &source,
            "LUT_3D_SIZE 2\n1 1 1\n0 1 1\n1 0 1\n0 0 1\n1 1 0\n0 1 0\n1 0 0\n0 0 0\n",
        )
        .unwrap();
        assert_eq!(lut_file(&source), Some("cube"));
        assert_eq!(lut_file(&dir.path().join("Look.3dl")), Some("3dl"));
        assert_eq!(lut_file(&dir.path().join("notes.txt")), None);
        let retained = retain_lut(dir.path(), &source).unwrap();
        assert_ne!(retained, source);
        let text = std::fs::read_to_string(&retained).unwrap();
        let parsed = pm_color::lut::CubeLut::parse(&text).unwrap();
        assert_eq!(parsed.apply([0., 0., 0.]).unwrap(), [1., 1., 1.]);
    }

    #[test]
    fn malformed_and_wrong_type_files_are_refused_before_retention() {
        let dir = tempfile::tempdir().unwrap();
        let malformed = dir.path().join("Broken.cube");
        std::fs::write(&malformed, "LUT_3D_SIZE 2\n0 0 0\n").unwrap();
        assert!(retain_lut(dir.path(), &malformed).is_err());
        let wrong = dir.path().join("Grade.cc");
        std::fs::write(&wrong, "<ColorCorrection/>").unwrap();
        assert_eq!(lut_file(&wrong), None);
    }

    #[test]
    fn cdl_file_types_and_a_small_cc_round_trip() {
        for name in ["grade.cc", "grade.cdl", "grade.ccc"] {
            assert!(cdl_file_type(Path::new(name)), "{name}");
        }
        assert!(!cdl_file_type(Path::new("grade.cube")));
        let text = r#"<ColorCorrection id="shot"><SOPNode><Slope>1.1 0.98 0.9</Slope><Offset>-0.02 0 0.015</Offset><Power>0.95 1 1.05</Power></SOPNode><SatNode><Saturation>1.2</Saturation></SatNode></ColorCorrection>"#;
        let cdl = pm_color::cdl::parse(text).unwrap();
        let written = pm_color::cdl::write(&cdl, pm_color::cdl::Layout::of("grade.cc"));
        let back = pm_color::cdl::parse(&written).unwrap();
        assert_eq!(back.slope, cdl.slope);
        assert_eq!(back.offset, cdl.offset);
        assert_eq!(back.power, cdl.power);
        assert_eq!(back.saturation, cdl.saturation);
    }

    fn kernel_fixture() -> (pm_kernel::KernelActor, pm_kernel::KernelHandle) {
        let project = r##"{"id":"colour-ops","name":"Colour ops","compId":"c","w":64,"h":64,"fps":30,"dur":2,"bg":"#000000","backgroundFill":{"type":"none","angle":0,"stops":[]},"colorDepth":16,"assets":{},"comps":{},"layers":[{"id":"solid","type":"solid","name":"Solid","from":0,"dur":2,"on":true,"lock":false,"p":{"opacity":{"v":100,"kf":[]},"position.x":{"v":0,"kf":[]},"position.y":{"v":0,"kf":[]},"anchor.x":{"v":0,"kf":[]},"anchor.y":{"v":0,"kf":[]},"scale.x":{"v":100,"kf":[]},"scale.y":{"v":100,"kf":[]},"rotation":{"v":0,"kf":[]}},"d":{"w":32,"h":32,"color":"#408040"},"fx":[]}]}"##;
        let actor = pm_kernel::KernelActor::spawn(pm_kernel::KernelConfig::default());
        let kernel = actor.handle();
        kernel
            .open(
                "colour-ops",
                pm_kernel::OpenSource::Untitled(pm_model::json::parse(project).unwrap()),
            )
            .wait()
            .unwrap()
            .unwrap();
        (actor, kernel)
    }

    fn effects(kernel: &pm_kernel::KernelHandle) -> Vec<serde_json::Value> {
        let p = kernel.published("colour-ops").unwrap();
        let root = p.snapshot.root().unwrap();
        let at = pm_kernel::model::find_layer(root, "solid").unwrap();
        let effects = pm_kernel::model::layer_at(root, &at)
            .unwrap()
            .get("fx")
            .unwrap()
            .to_value();
        serde_json::from_str(&pm_model::json::to_canonical_string(&effects)).unwrap()
    }

    #[test]
    fn lut_commands_reach_the_kernel_and_relink_a_missing_lut() {
        let (actor, kernel) = kernel_fixture();
        let missing = std::collections::BTreeSet::new();
        let apply = |asset: &str, name: &str, missing: &std::collections::BTreeSet<String>| {
            let p = kernel.published("colour-ops").unwrap();
            let path = Path::new(name);
            let commands = lut_commands(&p, "solid", asset, name, path, missing).unwrap();
            let ack = kernel
                .call_blocking("colour-ops", transact(&p, "Apply LUT", commands))
                .unwrap();
            assert!(
                !matches!(ack.reply, pm_kernel::Reply::Throw(_)),
                "{:?}",
                ack.reply
            );
        };
        apply("first", "Look.cube", &missing);
        let first = effects(&kernel);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["type"], "applyColorLut");
        assert_eq!(first[0]["inputs"]["lut"]["assetId"], "first");

        apply("second", "Look.3dl", &["first".to_owned()].into());
        let relinked = effects(&kernel);
        assert_eq!(relinked.len(), 1, "the missing LUT relinks in place");
        assert_eq!(relinked[0]["inputs"]["lut"]["assetId"], "second");
        let p = kernel.published("colour-ops").unwrap();
        let assets = p.snapshot.root().unwrap().get("assets").unwrap();
        assert_eq!(
            assets
                .get("second")
                .unwrap()
                .get("format")
                .unwrap()
                .to_value()
                .as_str(),
            Some("3dl")
        );

        apply("third", "Other.cube", &missing);
        assert_eq!(effects(&kernel).len(), 2, "a present LUT stacks");
        actor.shutdown();
    }

    #[test]
    fn cdl_commands_round_trip_through_the_kernel() {
        let (actor, kernel) = kernel_fixture();
        let cdl = pm_color::cdl::parse(
            r#"<ColorCorrection id="shot"><SOPNode><Slope>1.1 0.98 0.9</Slope><Offset>-0.02 0 0.015</Offset><Power>0.95 1 1.05</Power></SOPNode><SatNode><Saturation>1.2</Saturation></SatNode></ColorCorrection>"#,
        )
        .unwrap();
        let run = |label: &str, commands: Vec<Command>| {
            let p = kernel.published("colour-ops").unwrap();
            let ack = kernel
                .call_blocking("colour-ops", transact(&p, label, commands))
                .unwrap();
            assert!(
                !matches!(ack.reply, pm_kernel::Reply::Throw(_)),
                "{:?}",
                ack.reply
            );
        };
        let p = kernel.published("colour-ops").unwrap();
        assert_eq!(
            layer_cdl(&p, "solid", 0.).unwrap_err(),
            "The layer has no Color Wheels to export as a CDL."
        );
        run("Import CDL", cdl_commands(&p, "solid", &cdl, 0.).unwrap());
        let added = effects(&kernel);
        assert_eq!(added.len(), 1);
        assert_eq!(added[0]["type"], "colorWheels");
        assert_eq!(added[0]["p"]["gainRed"]["v"], 1.1);
        let back = layer_cdl(&kernel.published("colour-ops").unwrap(), "solid", 0.).unwrap();
        for channel in 0..3 {
            assert!((back.slope[channel] - cdl.slope[channel]).abs() < 1e-9);
            assert!((back.offset[channel] - cdl.offset[channel]).abs() < 1e-9);
            assert!((back.power[channel] - cdl.power[channel]).abs() < 1e-9);
        }
        assert!((back.saturation - cdl.saturation).abs() < 1e-9);

        let other = pm_color::cdl::Cdl {
            slope: [0.9, 1., 1.2],
            ..Default::default()
        };
        run(
            "Import CDL",
            cdl_commands(
                &kernel.published("colour-ops").unwrap(),
                "solid",
                &other,
                0.,
            )
            .unwrap(),
        );
        assert_eq!(effects(&kernel).len(), 1, "no second Color Wheels");
        let back = layer_cdl(&kernel.published("colour-ops").unwrap(), "solid", 0.).unwrap();
        assert!((back.slope[0] - 0.9).abs() < 1e-9, "{back:?}");
        assert!((back.slope[2] - 1.2).abs() < 1e-9, "{back:?}");
        actor.shutdown();
    }
}
