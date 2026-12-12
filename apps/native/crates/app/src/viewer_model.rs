//! Portable viewer presentation model: output modes, composition-locked
//! overlays, playback-quality policy mapping, rulers/grid geometry and the
//! command-to-viewer-action table. Platform presenters own only their pixels.
use pm_engine_service::{Channels, MediaMode, OverlayLine, color::Mastering};

/// The viewer's output transform. SDR keeps the platform's SDR output (the
/// extended-linear P3 layer on macOS, the existing sRGB display path on Linux);
/// PQ and HLG relabel output BT.2100 and apply the engine's explicit mastering
/// transform.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutputMode {
    #[default]
    Sdr,
    /// An HDR project's light in the EDR output, up to the display's headroom.
    Edr,
    Pq,
    Hlg,
}
/// Explicit mastering peaks (nits) of an SDR project; an HDR project's come
/// from the project. Dynamic display headroom never edits authored light; it
/// is telemetry for the display mapping.
pub const SOURCE_PEAK: f32 = 1000.;
pub const TARGET_PEAK: f32 = 1000.;
impl OutputMode {
    pub const ALL: [OutputMode; 4] = [
        OutputMode::Sdr,
        OutputMode::Edr,
        OutputMode::Pq,
        OutputMode::Hlg,
    ];
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "sdr" | "linear" | "p3" => Some(Self::Sdr),
            "edr" => Some(Self::Edr),
            "pq" | "hdr10" | "st2084" => Some(Self::Pq),
            "hlg" => Some(Self::Hlg),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Sdr => "sdr",
            Self::Edr => "edr",
            Self::Pq => "pq",
            Self::Hlg => "hlg",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            // macOS presents the SDR view in its extended-linear P3 layer;
            // Linux's display pass delivers the existing sRGB SDR path.
            #[cfg(target_os = "linux")]
            Self::Sdr => "SDR (sRGB)",
            #[cfg(not(target_os = "linux"))]
            Self::Sdr => "SDR (Extended Linear P3)",
            Self::Edr => "HDR EDR (Extended Linear P3)",
            Self::Pq => "HDR PQ (BT.2100)",
            Self::Hlg => "HDR HLG (BT.2100)",
        }
    }
    pub fn mastering(self) -> Mastering {
        match self {
            Self::Sdr => Mastering::LinearP3,
            Self::Edr => Mastering::Edr,
            Self::Pq => Mastering::Pq {
                source_peak: SOURCE_PEAK,
                target_peak: TARGET_PEAK,
            },
            Self::Hlg => Mastering::Hlg {
                source_peak: SOURCE_PEAK,
                target_peak: TARGET_PEAK,
            },
        }
    }
    /// `PM_NATIVE_VIEWER_OUTPUT=sdr|edr|pq|hlg` selects the launch mode
    /// (verification). Platforms still refuse modes outside their capability.
    pub fn from_env() -> Self {
        std::env::var("PM_NATIVE_VIEWER_OUTPUT")
            .ok()
            .and_then(|s| Self::parse(&s))
            .unwrap_or_default()
    }
}

/// The viewer's default view for a project's Output: what its delivery shows.
fn default_view(output: pm_protocol::color::ProjectOutput) -> OutputMode {
    use pm_protocol::color::ProjectOutput;
    match output {
        ProjectOutput::Sdr => OutputMode::Sdr,
        ProjectOutput::Pq => OutputMode::Pq,
        ProjectOutput::Hlg => OutputMode::Hlg,
    }
}

/// The view after the Output changes from `was` to `now`.
pub(crate) fn next_view(
    was: pm_protocol::color::ProjectOutput,
    now: pm_protocol::color::ProjectOutput,
    view: OutputMode,
) -> OutputMode {
    if view == default_view(was) {
        default_view(now)
    } else {
        view
    }
}

/// The output modes Linux's SDR wgpu presentation implements today.
pub const LINUX_OUTPUT_MODES: [OutputMode; 1] = [OutputMode::Sdr];

/// Independent gates for Linux HDR presentation. The compositor/output gate is
/// probed from Wayland color-management; the presenter gate is GPUI/wgpu's
/// ability to label and encode the window for that signal. Both must be true.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LinuxOutputSupport {
    pub compositor_pq: bool,
    pub compositor_hlg: bool,
    pub presenter_pq: bool,
    pub presenter_hlg: bool,
}

impl LinuxOutputSupport {
    pub(crate) fn supports(self, mode: OutputMode) -> bool {
        match mode {
            OutputMode::Sdr => true,
            OutputMode::Edr => false,
            OutputMode::Pq => self.compositor_pq && self.presenter_pq,
            OutputMode::Hlg => self.compositor_hlg && self.presenter_hlg,
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn linux_output_support(
    probe: &crate::linux_output::LinuxHdrProbe,
    presenter_pq: bool,
    presenter_hlg: bool,
) -> LinuxOutputSupport {
    LinuxOutputSupport {
        compositor_pq: probe.compositor_supports(true),
        compositor_hlg: probe.compositor_supports(false),
        presenter_pq,
        presenter_hlg,
    }
}

/// The compositor-side detail of a refused Linux output mode for viewer
/// messages: which system gates are missing, or why the probe itself is
/// unavailable. Every Linux output path reports through this one helper so a
/// refusal never differs between shells.
#[cfg(target_os = "linux")]
pub(crate) fn linux_gate_detail(
    probe: &crate::linux_output::LinuxHdrProbe,
    mode: OutputMode,
) -> String {
    if let Some(error) = &probe.unavailable {
        return format!(" Wayland probe unavailable: {error}.");
    }
    let missing = probe.missing(mode == OutputMode::Pq);
    if missing.is_empty() {
        String::new()
    } else {
        format!(" System gates missing: {}.", missing.join(", "))
    }
}

/// An output mode the platform presenter truthfully refuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputUnsupported(pub OutputMode);
impl std::fmt::Display for OutputUnsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} output is not available on this platform",
            self.0.label()
        )
    }
}
impl std::error::Error for OutputUnsupported {}

/// SMPTE ST 2046-1 safe areas: action safe 93 %, title safe 90 % of each axis.
pub const ACTION_SAFE: f32 = 0.93;
pub const TITLE_SAFE: f32 = 0.90;
/// Linear P3 RGBA. Neutral grey safe areas, accent-blue guides; both partly
/// transparent so the picture stays readable under them.
pub(crate) const SAFE_COLOR: [f32; 4] = [0.75, 0.75, 0.75, 0.7];
pub(crate) const GUIDE_COLOR: [f32; 4] = [0.05, 0.35, 1.0, 0.7];

/// A look's guide paint (sRGB) as the engine's linear P3, at the stock
/// alpha so the picture reads through; `stock` when the look sets none.
fn guide_paint(paint: Option<u32>, stock: [f32; 4]) -> [f32; 4] {
    let Some(rgb) = paint else { return stock };
    let linear = |s: u32| {
        let v = ((rgb >> s) & 255) as f32 / 255.;
        if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    let (r, g, b) = (linear(16), linear(8), linear(0));
    [
        0.822_462 * r + 0.177_538 * g,
        0.033_194 * r + 0.966_806 * g,
        0.017_083 * r + 0.072_397 * g + 0.910_520 * b,
        stock[3],
    ]
}
fn rect(lines: &mut Vec<OverlayLine>, scale: f32, color: [f32; 4]) {
    let (a, b) = ((1. - scale) / 2., (1. + scale) / 2.);
    for ends in [[a, a, b, a], [b, a, b, b], [b, b, a, b], [a, b, a, a]] {
        lines.push(OverlayLine { ends, color });
    }
}
/// Normalized to the content viewport, so they register with the picture at
/// any zoom, size or display (the engine draws them in the same pass). The
/// viewer scope's `materials.guides` colours them, in both viewers.
pub fn overlay_lines(
    safe: bool,
    guides: bool,
    look: &pm_design::look::materials::Guides,
) -> Vec<OverlayLine> {
    let mut lines = vec![];
    let safe_color = guide_paint(look.safe, SAFE_COLOR);
    let guide_color = guide_paint(look.color, GUIDE_COLOR);
    if safe {
        rect(&mut lines, ACTION_SAFE, safe_color);
        rect(&mut lines, TITLE_SAFE, safe_color);
    }
    if guides {
        for third in [1. / 3., 2. / 3.] {
            lines.push(OverlayLine {
                ends: [third, 0., third, 1.],
                color: guide_color,
            });
            lines.push(OverlayLine {
                ends: [0., third, 1., third],
                color: guide_color,
            });
        }
        // Centre cross, 4 % of each axis.
        lines.push(OverlayLine {
            ends: [0.48, 0.5, 0.52, 0.5],
            color: guide_color,
        });
        lines.push(OverlayLine {
            ends: [0.5, 0.48, 0.5, 0.52],
            color: guide_color,
        });
    }
    lines
}
/// The finest step in composition pixels (1, 2 or 5 × 10ⁿ) whose spacing
/// on screen is at least `least` points at `scale`.
pub fn grid_step(scale: f64, least: f64) -> f64 {
    let mut base = 1.;
    while base < 1e7 {
        for m in [1., 2., 5.] {
            if base * m * scale >= least {
                return base * m;
            }
        }
        base *= 10.;
    }
    base
}

/// The grid's composition-pixel positions inside `[0, span]`, excluding the
/// composition edge as the GPUI painter does.
pub fn grid_positions(span: f64, scale: f64, least: f64) -> Vec<f64> {
    let step = grid_step(scale, least);
    let mut positions = Vec::new();
    let mut at = step;
    while at < span {
        positions.push(at);
        at += step;
    }
    positions
}

/// Where a guide let go at `at` lands: on the composition's edge or centre
/// within `reach` pixels, else on a whole pixel.
pub fn guide_settle(at: f64, size: f64, reach: f64) -> f64 {
    [0., size / 2., size]
        .into_iter()
        .find(|t| (at - t).abs() <= reach)
        .unwrap_or(at.round())
}

/// The Resolution pop-up (Preview Resolution), read from the same view state
/// the panel writes. The engine renders at it; `Auto` adapts while playing.
pub fn engine_quality(
    chosen: pm_panel_viewerchrome::state::Quality,
) -> pm_engine_service::policy::Quality {
    use pm_engine_service::policy::Quality as Q;
    use pm_panel_viewerchrome::state::Quality as Chosen;
    match chosen {
        Chosen::Auto => Q::Auto,
        Chosen::Full => Q::Full,
        Chosen::Half => Q::Half,
        Chosen::Quarter => Q::Quarter,
    }
}

/// Menu tags. Stable: automation names the same actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Output(OutputMode),
    /// View › Channels: what the viewer shows of the picture.
    Channels(Channels),
    Rulers,
    Grid,
    ClearGuides,
    LockGuides,
    Snapping,
    SafeAreas,
    Guides,
    Popout,
    Media(MediaMode),
    ToggleProxies,
    ApplyLut,
    /// An index of the camera-log table, or the file's own reading.
    Interpret(Option<usize>),
    /// The Interpret Footage sheet: every member of the clip's colour reading.
    InterpretFootage,
    CleanAperture,
    RenderSelection,
    KeepRendered,
    DeleteRendered,
    Skimming,
    AudioSkimming,
}
/// View › Channels, in the order of the menu, with their palette commands
/// and After Effects' keys (⌥1 to ⌥4; the overlay ⌥5).
pub const CHANNELS: [(Channels, &str, &str); 7] = [
    (Channels::Rgb, "RGB", "viewer.showRGB"),
    (Channels::Red, "Red", "viewer.showRed"),
    (Channels::Green, "Green", "viewer.showGreen"),
    (Channels::Blue, "Blue", "viewer.showBlue"),
    (Channels::Alpha, "Alpha", "viewer.showAlpha"),
    (
        Channels::AlphaOverlay,
        "Alpha Overlay",
        "viewer.showAlphaOverlay",
    ),
    (
        Channels::RangeOverlay,
        "Over-Range and Out-of-Gamut",
        "viewer.showRangeOverlay",
    ),
];
/// View › Viewer Media, in the order of the menu.
pub(crate) const MEDIA_MODES: [(MediaMode, &str); 4] = [
    (MediaMode::Automatic, "Automatic"),
    (MediaMode::Originals, "Originals"),
    (MediaMode::ProxyPreferred, "Proxy Preferred"),
    (MediaMode::ProxyOnly, "Proxy Only"),
];
impl Action {
    /// Every action the View menu can hold; an item's tag is its place here.
    /// New actions go at the end, so earlier tags stay as they are.
    pub(crate) const ALL: [Action; 40] = [
        Action::Output(OutputMode::Sdr),
        Action::Output(OutputMode::Pq),
        Action::Output(OutputMode::Hlg),
        Action::SafeAreas,
        Action::Guides,
        Action::Popout,
        Action::Media(MediaMode::Automatic),
        Action::Media(MediaMode::Originals),
        Action::Media(MediaMode::ProxyPreferred),
        Action::Media(MediaMode::ProxyOnly),
        Action::ToggleProxies,
        Action::Output(OutputMode::Edr),
        Action::ApplyLut,
        Action::Interpret(None),
        Action::Interpret(Some(0)),
        Action::Interpret(Some(1)),
        Action::Interpret(Some(2)),
        Action::Interpret(Some(3)),
        Action::Interpret(Some(4)),
        Action::Interpret(Some(5)),
        Action::CleanAperture,
        Action::RenderSelection,
        Action::KeepRendered,
        Action::DeleteRendered,
        Action::Skimming,
        Action::AudioSkimming,
        Action::InterpretFootage,
        Action::Channels(Channels::Rgb),
        Action::Channels(Channels::Red),
        Action::Channels(Channels::Green),
        Action::Channels(Channels::Blue),
        Action::Channels(Channels::Alpha),
        Action::Channels(Channels::AlphaOverlay),
        Action::Channels(Channels::RangeOverlay),
        Action::Rulers,
        Action::Grid,
        Action::ClearGuides,
        Action::LockGuides,
        Action::Snapping,
        Action::Interpret(Some(6)),
    ];
    pub(crate) fn tag(self) -> isize {
        Self::ALL.iter().position(|a| *a == self).unwrap() as isize
    }
    pub(crate) fn from_tag(tag: isize) -> Option<Self> {
        usize::try_from(tag)
            .ok()
            .and_then(|i| Self::ALL.get(i).copied())
    }
}

pub(crate) const GUIDE_TOGGLES: [(&str, Action); 2] = [
    ("Lock Guides", Action::LockGuides),
    ("Viewer Snapping", Action::Snapping),
];
pub(crate) fn guide_checked(action: Action, locked: bool, snapping: bool) -> bool {
    match action {
        Action::LockGuides => locked,
        Action::Snapping => snapping,
        _ => false,
    }
}

pub(crate) fn proxies_checked(media: MediaMode) -> bool {
    matches!(media, MediaMode::ProxyPreferred | MediaMode::ProxyOnly)
}

/// Development builds: a View-menu render action by its menu title, for
/// on-screen reviews that must not press a menu item.
#[cfg(debug_assertions)]
pub fn review_action(title: &str) -> Option<Action> {
    match title {
        "Render Selection" => Some(Action::RenderSelection),
        "Keep Rendered" => Some(Action::KeepRendered),
        "Delete Rendered Frames" => Some(Action::DeleteRendered),
        _ => None,
    }
}

/// The viewer action a palette or keyboard command names.
pub fn command_action(command: &str) -> Option<Action> {
    if let Some((mode, _, _)) = CHANNELS.iter().find(|(_, _, c)| *c == command) {
        return Some(Action::Channels(*mode));
    }
    Some(match command {
        "viewer.safeAreas" => Action::SafeAreas,
        "viewer.rulers" => Action::Rulers,
        "viewer.grid" => Action::Grid,
        "viewer.clearGuides" => Action::ClearGuides,
        "viewer.lockGuides" => Action::LockGuides,
        "viewer.snapping" => Action::Snapping,
        "viewer.guides" => Action::Guides,
        "viewer.popout" => Action::Popout,
        "viewer.toggleProxies" => Action::ToggleProxies,
        "viewer.renderSelection" => Action::RenderSelection,
        "viewer.keepRendered" => Action::KeepRendered,
        "viewer.deleteRendered" => Action::DeleteRendered,
        "viewer.applyLut" => Action::ApplyLut,
        _ => return None,
    })
}

/// `viewer.output` carries its mode as its first string argument.
pub fn output_command(mode: OutputMode) -> (String, Vec<serde_json::Value>) {
    ("viewer.output".into(), vec![serde_json::json!(mode.name())])
}
pub fn output_command_action(command: &str, args: &[serde_json::Value]) -> Option<Action> {
    if command == "viewer.output" {
        return args
            .first()
            .and_then(serde_json::Value::as_str)
            .and_then(OutputMode::parse)
            .map(Action::Output);
    }
    command
        .strip_prefix("viewer.output.")
        .and_then(OutputMode::parse)
        .map(Action::Output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_viewer_opens_on_the_outputs_view_and_keeps_a_chosen_one() {
        use pm_protocol::color::ProjectOutput::{Hlg, Pq, Sdr};
        assert_eq!(super::default_view(Sdr), OutputMode::Sdr);
        assert_eq!(super::default_view(Pq), OutputMode::Pq);
        assert_eq!(super::default_view(Hlg), OutputMode::Hlg);
        assert_eq!(super::next_view(Sdr, Hlg, OutputMode::Sdr), OutputMode::Hlg);
        assert_eq!(super::next_view(Hlg, Pq, OutputMode::Hlg), OutputMode::Pq);
        assert_eq!(super::next_view(Pq, Sdr, OutputMode::Pq), OutputMode::Sdr);
        // EDR, chosen by the person, survives a change of output.
        assert_eq!(super::next_view(Pq, Hlg, OutputMode::Edr), OutputMode::Edr);
        assert_eq!(super::next_view(Sdr, Pq, OutputMode::Hlg), OutputMode::Hlg);
    }

    #[test]
    fn output_modes_parse_and_carry_their_mastering() {
        for mode in OutputMode::ALL {
            assert_eq!(OutputMode::parse(mode.name()), Some(mode));
            assert!(!mode.label().is_empty());
        }
        assert_eq!(OutputMode::parse("HDR10"), Some(OutputMode::Pq));
        assert_eq!(OutputMode::parse("st2084"), Some(OutputMode::Pq));
        assert_eq!(OutputMode::parse("linear"), Some(OutputMode::Sdr));
        assert_eq!(OutputMode::parse("unknown"), None);
        #[cfg(target_os = "linux")]
        assert_eq!(OutputMode::Sdr.label(), "SDR (sRGB)");
        assert_eq!(OutputMode::Sdr.mastering(), Mastering::LinearP3);
        assert_eq!(OutputMode::Edr.mastering(), Mastering::Edr);
        assert!(matches!(
            OutputMode::Pq.mastering(),
            Mastering::Pq {
                source_peak: SOURCE_PEAK,
                target_peak: TARGET_PEAK
            }
        ));
        assert!(matches!(
            OutputMode::Hlg.mastering(),
            Mastering::Hlg {
                source_peak: SOURCE_PEAK,
                target_peak: TARGET_PEAK
            }
        ));
    }

    #[test]
    fn safe_areas_and_guides_are_centred_normalized_geometry_at_any_aspect() {
        let lines = overlay_lines(true, true, &Default::default());
        assert_eq!(lines.len(), 14);
        for size in [
            [1920., 1080.],
            [1080., 1920.],
            [2048., 858.],
            [1000., 1000.],
        ] {
            let [w, h] = size;
            let point = |[x, y]: [f32; 2]| [x as f64 * w, y as f64 * h];
            let first = lines[0].ends;
            let inset = point([first[0], first[1]]);
            let opposite = point([first[2], first[3]]);
            assert!((inset[0] - w * (1. - ACTION_SAFE as f64) / 2.).abs() < 1e-4);
            assert!((inset[1] - h * (1. - ACTION_SAFE as f64) / 2.).abs() < 1e-4);
            assert!((opposite[0] - w * (1. + ACTION_SAFE as f64) / 2.).abs() < 1e-4);
            assert_eq!(inset[1], opposite[1], "first safe-area line is horizontal");
        }
        let action = overlay_lines(true, false, &Default::default());
        assert_eq!(action.len(), 8);
        assert!(
            action
                .iter()
                .any(|line| { (line.ends[0] - (1. - TITLE_SAFE) / 2.).abs() < f32::EPSILON })
        );
        let guides = overlay_lines(false, true, &Default::default());
        assert_eq!(guides.len(), 6);
        assert!(
            guides
                .iter()
                .any(|line| line.ends == [1. / 3., 0., 1. / 3., 1.])
        );
        assert!(
            guides
                .iter()
                .any(|line| line.ends == [0., 2. / 3., 1., 2. / 3.])
        );
        assert!(
            guides
                .iter()
                .any(|line| line.ends == [0.48, 0.5, 0.52, 0.5])
        );
    }

    #[test]
    fn grid_geometry_steps_and_positions_are_composition_pixels() {
        assert_eq!(grid_step(1., 64.), 100.);
        assert_eq!(grid_step(0.5, 64.), 200.);
        assert_eq!(grid_step(0.25, 64.), 500.);
        assert_eq!(grid_step(4., 64.), 20.);
        assert_eq!(grid_step(8., 6.), 1.);
        assert_eq!(grid_positions(250., 1., 64.), vec![100., 200.]);
        assert_eq!(grid_positions(99., 1., 64.), Vec::<f64>::new());
    }

    #[test]
    fn quality_policy_mapping_is_total() {
        use pm_engine_service::policy::Quality as Q;
        use pm_panel_viewerchrome::state::Quality as Chosen;
        for (chosen, engine) in [
            (Chosen::Auto, Q::Auto),
            (Chosen::Full, Q::Full),
            (Chosen::Half, Q::Half),
            (Chosen::Quarter, Q::Quarter),
        ] {
            assert_eq!(engine_quality(chosen), engine);
        }
    }

    #[test]
    fn linux_output_support_requires_compositor_output_and_presenter() {
        let none = LinuxOutputSupport::default();
        assert!(none.supports(OutputMode::Sdr));
        assert!(!none.supports(OutputMode::Pq));
        assert!(!none.supports(OutputMode::Hlg));
        assert!(!none.supports(OutputMode::Edr));

        let pq = LinuxOutputSupport {
            compositor_pq: true,
            presenter_pq: true,
            ..LinuxOutputSupport::default()
        };
        assert!(pq.supports(OutputMode::Pq));
        assert!(!pq.supports(OutputMode::Hlg));
        assert!(pq.supports(OutputMode::Sdr));

        let compositor_only = LinuxOutputSupport {
            compositor_pq: true,
            compositor_hlg: true,
            ..LinuxOutputSupport::default()
        };
        assert!(compositor_only.supports(OutputMode::Sdr));
        assert!(!compositor_only.supports(OutputMode::Pq));
        assert!(!compositor_only.supports(OutputMode::Hlg));

        let presenter_only = LinuxOutputSupport {
            presenter_pq: true,
            presenter_hlg: true,
            ..LinuxOutputSupport::default()
        };
        assert!(presenter_only.supports(OutputMode::Sdr));
        assert!(!presenter_only.supports(OutputMode::Pq));
        assert!(!presenter_only.supports(OutputMode::Hlg));

        let both = LinuxOutputSupport {
            compositor_pq: true,
            compositor_hlg: true,
            presenter_pq: true,
            presenter_hlg: true,
        };
        assert!(both.supports(OutputMode::Sdr));
        assert!(both.supports(OutputMode::Pq));
        assert!(both.supports(OutputMode::Hlg));
        assert!(!both.supports(OutputMode::Edr));
    }

    #[test]
    fn palette_commands_map_to_viewer_actions() {
        assert_eq!(command_action("viewer.safeAreas"), Some(Action::SafeAreas));
        assert_eq!(command_action("viewer.guides"), Some(Action::Guides));
        assert_eq!(command_action("viewer.grid"), Some(Action::Grid));
        assert_eq!(
            command_action("viewer.showAlpha"),
            Some(Action::Channels(Channels::Alpha))
        );
        assert_eq!(command_action("viewer.applyLut"), Some(Action::ApplyLut));
        assert_eq!(command_action("notACommand"), None);
    }

    #[test]
    fn output_command_round_trips_through_arguments() {
        let (name, args) = output_command(OutputMode::Sdr);
        assert_eq!(
            output_command_action(&name, &args),
            Some(Action::Output(OutputMode::Sdr))
        );
        assert_eq!(
            output_command_action(&name, &[serde_json::json!("pq")]),
            Some(Action::Output(OutputMode::Pq))
        );
        assert_eq!(
            output_command_action(&name, &[serde_json::json!("bogus")]),
            None
        );
        assert_eq!(
            output_command_action("viewer.output.hlg", &[]),
            Some(Action::Output(OutputMode::Hlg))
        );
    }

    #[test]
    fn guide_toggles_follow_their_independent_states() {
        assert!(matches!(
            GUIDE_TOGGLES[0],
            ("Lock Guides", Action::LockGuides)
        ));
        assert!(matches!(
            GUIDE_TOGGLES[1],
            ("Viewer Snapping", Action::Snapping)
        ));
        for locked in [false, true] {
            for snapping in [false, true] {
                assert_eq!(guide_checked(GUIDE_TOGGLES[0].1, locked, snapping), locked);
                assert_eq!(
                    guide_checked(GUIDE_TOGGLES[1].1, locked, snapping),
                    snapping
                );
            }
        }
    }

    #[test]
    fn toggle_proxies_check_follows_viewer_media_mode() {
        for (mode, checked) in [
            (MediaMode::Automatic, false),
            (MediaMode::Originals, false),
            (MediaMode::ProxyPreferred, true),
            (MediaMode::ProxyOnly, true),
        ] {
            assert_eq!(proxies_checked(mode), checked, "{mode:?}");
        }
    }
}
