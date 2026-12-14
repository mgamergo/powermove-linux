//! S018 typed drafts. Invalid input stays visible and never reaches the kernel.
use crate::seams::sheet::{
    EditPolicy, SheetBlueprint, SheetButtonSpec, SheetNumberRow, SheetPairField, SheetPairRow,
    SheetPopupRow, SheetRowSpec, SheetSwatchRow, SheetTextRow,
};
use crate::surfaces::{dialog_model::number_text, library_failure::Failure};
use pm_builtins::{MASTERING_PEAKS, RESOLUTIONS};
pub use pm_protocol::color::ProjectOutput;
use pm_model::json::Value;
use pm_services::ServiceErrorCode;

#[cfg(test)]
#[path = "new_project_tests.rs"]
mod tests;

pub const NAME_ERROR: &str = "Enter a name.";
pub const SIZE_ERROR: &str = "Enter a size from 16 to 8192 pixels.";
pub const FPS_ERROR: &str = "Enter a frame rate from 1 to 240 fps.";
pub const DURATION_ERROR: &str = "Enter a duration up to 1 hour.";
pub const DROP_FRAME_ERROR: &str = "Use colons for timecode at this frame rate.";
pub const LINK_AX: &str = "Lock aspect ratio";
pub const SHEET_TITLE: &str = "New Project";
pub const CUSTOM_PRESET: &str = "Custom";
pub const DEFAULT_MASTERING_PEAK: u16 = 1000;

#[derive(Clone, Debug, PartialEq)]
pub struct Format {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration: f64,
    /// Authored colour string, not a converted/rounded rendering value.
    pub background: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NewProject {
    pub name: String,
    pub format: Format,
    /// The project's Output, as Settings › Project › Color sets it.
    pub output: ProjectOutput,
    /// Nits; read only for an HDR output.
    pub mastering_peak: u16,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Validation {
    pub name: Option<&'static str>,
    pub size: Option<&'static str>,
    pub fps: Option<&'static str>,
    pub duration: Option<&'static str>,
}
impl Validation {
    pub fn valid(&self) -> bool {
        self.name.is_none() && self.size.is_none() && self.fps.is_none() && self.duration.is_none()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NewProjectForm {
    pub name: String,
    pub width: String,
    pub height: String,
    pub fps: String,
    pub duration: String,
    /// The frame rate and duration the sheet opened with, exact, and the
    /// text each shows: left as shown, the exact value is the one created
    /// (2206 frames at 30 fps show `73.53`).
    pub seeded: [(String, f64); 2],
    pub background: String,
    /// SDR unless the person picks HDR; never seeded from the open project.
    pub output: ProjectOutput,
    pub mastering_peak: u16,
    pub preset: Option<usize>,
    /// S018 review answer: inspector Link toggle, initially on.
    pub linked: Option<bool>,
    /// Stale-target guard: the originating window/project generation.
    pub owner: String,
    pub submitting: bool,
}

/// Home's defaults for a window with no project.
pub fn default_format() -> Format {
    Format {
        width: 1920,
        height: 1080,
        fps: 30.,
        duration: 10.,
        background: "#09090A".into(),
    }
}

/// S018's Current seed: the open composition's format. A key the composition
/// doesn't author comes from the project, and a missing background from the
/// shipped default.
pub fn current_format(published: Option<&pm_kernel::Published>) -> Option<Format> {
    let snapshot = &published?.snapshot;
    let root = snapshot.root()?;
    let open = snapshot.open_comp();
    let comp = pm_kernel::model::comp_node(root, open.as_deref()).unwrap_or(root);
    let get = |key: &str| comp.get(key).or_else(|| root.get(key));
    let number = |key: &str| get(key).and_then(pm_model::Node::as_f64);
    Some(Format {
        width: number("w")? as u32,
        height: number("h")? as u32,
        fps: number("fps")?,
        duration: number("dur")?,
        background: get("bg")
            .and_then(pm_model::Node::as_str)
            .map_or_else(|| default_format().background, str::to_owned),
    })
}

fn danger_note(text: Option<&'static str>) -> Option<crate::seams::sheet::SheetRowNote> {
    text.map(|text| crate::seams::sheet::SheetRowNote {
        text: text.into(),
        reserve: Some(text.into()),
        kind: crate::seams::sheet::SheetNoteKind::Danger,
    })
}

/// The New Project row tree shared by platform presenters. The empty popup
/// item is the separator before Custom; its index is part of the native popup
/// numbering, exactly as on AppKit.
pub fn blueprint(form: &NewProjectForm) -> SheetBlueprint {
    let errors = form.validation();
    let custom = RESOLUTIONS.len() + 1;
    let mut resolutions = RESOLUTIONS
        .iter()
        .map(|(label, _, _)| (*label).to_owned())
        .collect::<Vec<_>>();
    resolutions.push(String::new());
    resolutions.push(CUSTOM_PRESET.into());
    let (create_label, create_enabled, cancel_enabled) = form.buttons();
    let (image, accessibility, tooltip) = form.link_presentation();
    SheetBlueprint {
        title: SHEET_TITLE.into(),
        line: None,
        warning: None,
        wide: false,
        rows: vec![
            SheetRowSpec::Text(SheetTextRow {
                id: "name".into(),
                label: "Name".into(),
                value: form.name.clone(),
                secure: false,
                enabled: !form.submitting,
                edit: EditPolicy::CONTINUOUS,
                note: danger_note(errors.name),
            }),
            SheetRowSpec::Popup(SheetPopupRow {
                id: "resolution".into(),
                label: "Resolution".into(),
                items: resolutions,
                selected: form.preset.unwrap_or(custom),
                enabled: !form.submitting,
                note: None,
            }),
            SheetRowSpec::Pair(SheetPairRow {
                label: "Size".into(),
                first: SheetPairField {
                    id: "width".into(),
                    label: "Width".into(),
                    value: form.width.clone(),
                },
                second: SheetPairField {
                    id: "height".into(),
                    label: "Height".into(),
                    value: form.height.clone(),
                },
                unit: String::new(),
                enabled: !form.submitting,
                edit: EditPolicy::END_EDITING,
                trailing_button: Some(SheetButtonSpec {
                    id: "link".into(),
                    label: String::new(),
                    enabled: !form.submitting,
                    default: false,
                    cancel: false,
                    image: Some(image.into()),
                    accessibility_label: Some(accessibility.into()),
                    tooltip: Some(tooltip.into()),
                    toggle: true,
                    selected: form.linked == Some(true),
                }),
                note: danger_note(errors.size),
            }),
            SheetRowSpec::Number(SheetNumberRow {
                id: "fps".into(),
                label: "Frame Rate".into(),
                value: form.fps.clone(),
                unit: "fps".into(),
                enabled: !form.submitting,
                edit: EditPolicy::CONTINUOUS,
                note: danger_note(errors.fps),
            }),
            SheetRowSpec::Number(SheetNumberRow {
                id: "duration".into(),
                label: "Duration".into(),
                value: form.duration.clone(),
                unit: "s".into(),
                enabled: !form.submitting,
                edit: EditPolicy::CONTINUOUS,
                note: danger_note(errors.duration),
            }),
            SheetRowSpec::Swatch(SheetSwatchRow {
                id: "background".into(),
                label: "Background".into(),
                value: form.background.clone(),
                enabled: !form.submitting,
                note: None,
            }),
            SheetRowSpec::Popup(SheetPopupRow {
                id: "output".into(),
                label: "Output".into(),
                items: ProjectOutput::ALL.iter().map(|o| o.label().to_owned()).collect(),
                selected: ProjectOutput::ALL.iter().position(|o| *o == form.output).unwrap_or_default(),
                enabled: !form.submitting,
                note: None,
            }),
            SheetRowSpec::Popup(SheetPopupRow {
                id: "masteringPeak".into(),
                label: "Mastering Peak".into(),
                items: MASTERING_PEAKS.iter().map(|p| format!("{p} nits")).collect(),
                selected: MASTERING_PEAKS.iter().position(|p| *p == form.mastering_peak).unwrap_or_default(),
                enabled: !form.submitting && form.output.hdr(),
                note: None,
            }),
            SheetRowSpec::Button(SheetButtonSpec {
                enabled: cancel_enabled,
                ..SheetButtonSpec::action("cancel", "Cancel", false, true)
            }),
            SheetRowSpec::Button(SheetButtonSpec {
                enabled: create_enabled,
                ..SheetButtonSpec::action("create", create_label, true, false)
            }),
        ],
        footer: vec!["cancel".into(), "create".into()],
        footer_leading: None,
        sheet_keys: true,
    }
}

impl NewProjectForm {
    /// Current format wins; default is supplied by app settings, never invented
    /// in the UI. All names (including Trash) participate in uniquing.
    pub fn new(
        owner: String,
        current: Option<&Format>,
        default: &Format,
        names: &[String],
    ) -> Self {
        let seed = current.unwrap_or(default);
        Self {
            name: unique("Untitled", names),
            width: seed.width.to_string(),
            height: seed.height.to_string(),
            fps: number_text(seed.fps),
            duration: number_text(seed.duration),
            seeded: [
                (number_text(seed.fps), seed.fps),
                (number_text(seed.duration), seed.duration),
            ],
            background: seed.background.clone(),
            output: ProjectOutput::Sdr,
            mastering_peak: DEFAULT_MASTERING_PEAK,
            preset: RESOLUTIONS
                .iter()
                .position(|(_, w, h)| *w == seed.width && *h == seed.height),
            linked: Some(true),
            owner,
            submitting: false,
        }
    }
    pub fn choose_preset(&mut self, index: Option<usize>) -> Result<(), Failure> {
        if self.submitting {
            return Err(Failure::Busy);
        }
        if let Some(i) = index {
            let (_, w, h) = RESOLUTIONS.get(i).ok_or(Failure::Stale)?;
            self.width = w.to_string();
            self.height = h.to_string();
        }
        self.preset = index;
        Ok(())
    }
    /// The Output and Mastering Peak pop-ups, by menu index.
    pub fn choose_output(&mut self, output: usize, peak: usize) -> Result<(), Failure> {
        if self.submitting {
            return Err(Failure::Busy);
        }
        self.output = *ProjectOutput::ALL.get(output).ok_or(Failure::Stale)?;
        self.mastering_peak = *MASTERING_PEAKS.get(peak).ok_or(Failure::Stale)?;
        Ok(())
    }
    /// AppKit text notifications call this after native editing. Editing either
    /// dimension always selects Custom, even when it matches a preset exactly.
    pub fn edit_size(&mut self, width: String, height: String) -> Result<(), Failure> {
        if self.submitting {
            return Err(Failure::Busy);
        }
        self.width = width;
        self.height = height;
        self.preset = None;
        Ok(())
    }
    pub fn validation(&self) -> Validation {
        let size_valid = [&self.width, &self.height].iter().all(|s| {
            s.trim()
                .parse::<u32>()
                .is_ok_and(|n| (16..=8192).contains(&n))
        });
        let fps = self.fps_value().filter(|n| (1.0..=240.0).contains(n));
        let duration = fps.and_then(|fps| self.duration_value(fps));
        Validation {
            name: self.name.trim().is_empty().then_some(NAME_ERROR),
            size: (!size_valid).then_some(SIZE_ERROR),
            fps: fps.is_none().then_some(FPS_ERROR),
            // Avoid blaming an untouched duration for an invalid frame rate.
            duration: if self.duration.contains(';')
                && fps.is_some_and(|f| drop_frames(f).is_none())
            {
                Some(DROP_FRAME_ERROR)
            } else {
                (fps.is_some() && !duration.is_some_and(|n| (0.1..=3600.0).contains(&n)))
                    .then_some(DURATION_ERROR)
            },
        }
    }
    pub fn values(&self) -> Option<NewProject> {
        if !self.validation().valid() {
            return None;
        }
        let fps = self.fps_value()?;
        Some(NewProject {
            name: self.name.trim().into(),
            format: Format {
                width: self.width.trim().parse().ok()?,
                height: self.height.trim().parse().ok()?,
                fps,
                duration: self.duration_value(fps)?,
                background: self.background.clone(),
            },
            output: self.output,
            mastering_peak: self.mastering_peak,
        })
    }
    /// The frame rate: as it opened while its text is, else as typed.
    fn fps_value(&self) -> Option<f64> {
        let (shown, exact) = &self.seeded[0];
        if self.fps.trim() == shown {
            Some(*exact)
        } else {
            finite(&self.fps)
        }
    }
    /// The duration: as it opened while its text is, else as typed.
    fn duration_value(&self, fps: f64) -> Option<f64> {
        let (shown, exact) = &self.seeded[1];
        if self.duration.trim() == shown {
            Some(*exact)
        } else {
            parse_duration(&self.duration, fps)
        }
    }
    pub fn can_create(&self) -> bool {
        !self.submitting && self.values().is_some()
    }
}

fn finite(s: &str) -> Option<f64> {
    s.trim().parse::<f64>().ok().filter(|n| n.is_finite())
}

/// Seconds or HH:MM:SS:FF non-drop timecode. Never truncates a numeric prefix.
/// Frame count uses nominal rounded-up rate; frame duration uses exact rate.
pub fn parse_duration(input: &str, fps: f64) -> Option<f64> {
    if !fps.is_finite() || !(1.0..=240.0).contains(&fps) {
        return None;
    }
    let s = input.trim();
    if !s.contains(':') {
        return finite(s);
    }
    let drop = if s.contains(';') {
        if s.bytes().filter(|b| *b == b';').count() != 1
            || s.matches(':').count() != 2
            || s.split_once(';')
                .is_some_and(|(_, tail)| tail.contains(':'))
        {
            return None;
        }
        Some(drop_frames(fps)?)
    } else {
        None
    };
    let parts: Vec<_> = s.split([':', ';']).collect();
    if parts.len() != 4
        || parts
            .iter()
            .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let n: Vec<u32> = parts
        .iter()
        .map(|s| s.parse::<u32>())
        .collect::<Result<_, _>>()
        .ok()?;
    if n[1] >= 60 || n[2] >= 60 || f64::from(n[3]) >= fps.ceil() {
        return None;
    }
    // Timecode counts frames, including at 30000/1001. N3: preserve source time.
    let nominal_frames = (f64::from(n[0]) * 3600.0 + f64::from(n[1]) * 60.0 + f64::from(n[2]))
        * fps.ceil()
        + f64::from(n[3]);
    let skipped = if let Some(drop) = drop {
        // SMPTE drop-frame skips labels at each minute except multiples of ten.
        if !n[1].is_multiple_of(10) && n[2] == 0 && n[3] < drop {
            return None;
        }
        let minutes = u64::from(n[0]) * 60 + u64::from(n[1]);
        (minutes - minutes / 10) * u64::from(drop)
    } else {
        0
    };
    Some((nominal_frames - skipped as f64) / fps)
}

fn drop_frames(fps: f64) -> Option<u32> {
    if (fps - 29.97).abs() < 0.0001 || (fps - 30000. / 1001.).abs() < 0.0001 {
        Some(2)
    } else if (fps - 59.94).abs() < 0.0001 || (fps - 60000. / 1001.).abs() < 0.0001 {
        Some(4)
    } else {
        None
    }
}
impl NewProjectForm {
    pub fn buttons(&self) -> (&'static str, bool, bool) {
        (
            if self.submitting {
                "Creating…"
            } else {
                "Create"
            },
            self.can_create(),
            !self.submitting,
        )
    }
    pub fn link_presentation(&self) -> (&'static str, &'static str, &'static str) {
        if self.linked == Some(true) {
            ("link", LINK_AX, "Unlock Aspect Ratio")
        } else {
            // SF Symbols has no `link.slash`: an unlocked link is the same
            // chain, drawn faint (`show_link`).
            ("link", LINK_AX, "Lock Aspect Ratio")
        }
    }
    /// Native width/height notifications call this for the edited dimension.
    pub fn edit_dimension(&mut self, width: bool, draft: String) -> Result<(), Failure> {
        if self.submitting {
            return Err(Failure::Busy);
        }
        let ratio = finite(&self.width)
            .zip(finite(&self.height))
            .filter(|(w, h)| *w > 0. && *h > 0.);
        if self.linked == Some(true)
            && let Some(((w, h), value)) = ratio.zip(finite(&draft))
        {
            if width {
                self.height = (value * h / w).round().to_string();
            } else {
                self.width = (value * w / h).round().to_string();
            }
        }
        if width {
            self.width = draft;
        } else {
            self.height = draft;
        }
        self.preset = None;
        Ok(())
    }
}
pub fn unique(base: &str, names: &[String]) -> String {
    let names: std::collections::BTreeSet<_> = names.iter().map(String::as_str).collect();
    if !names.contains(base) {
        return base.into();
    }
    for suffix in 2_u64.. {
        let name = format!("{base} {suffix}");
        if !names.contains(name.as_str()) {
            return name;
        }
    }
    unreachable!("finite library cannot contain every u64 suffix")
}

pub(crate) fn project_value(id: &str, values: &NewProject) -> Result<Value, Failure> {
    let format = &values.format;
    // Validate again at the drivable service boundary, not just in the form.
    if values.name.trim().is_empty()
        || !(16..=8192).contains(&format.width)
        || !(16..=8192).contains(&format.height)
        || !format.fps.is_finite()
        || !(1.0..=240.0).contains(&format.fps)
        || !format.duration.is_finite()
        || !(0.1..=3600.0).contains(&format.duration)
        || !valid_colour(&format.background)
    {
        return Err(Failure::Service(ServiceErrorCode::InvalidInput));
    }
    // Use the existing JSON bridge and canonical project shape. No float
    // coercion or extension/document rewriting at this presentation boundary.
    let mut value = serde_json::json!({
        "id":id,"compId":pm_kernel::new_id("C"),"compName":"Main","comps":{},
        "name":values.name.trim(),"w":format.width,"h":format.height,"fps":format.fps,
        "dur":format.duration,"work":[0,format.duration],"bg":format.background,
        "assets":{},"layers":[],"params":{},"markers":[],
    });
    pm_kernel::model::set_new_project_output(
        &mut value,
        values.output,
        f64::from(values.mastering_peak),
    )
    .map_err(|_| Failure::Service(ServiceErrorCode::InvalidInput))?;
    pm_model::json::parse(&value.to_string())
        .map_err(|_| Failure::Service(ServiceErrorCode::InvalidData))
}

fn valid_colour(value: &str) -> bool {
    matches!(value.len(), 7 | 9)
        && value.starts_with('#')
        && value[1..].bytes().all(|b| b.is_ascii_hexdigit())
}
