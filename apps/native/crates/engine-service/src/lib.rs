//! In-process native rendering and playback. Callers own window presentation.
pub mod audio;
pub mod clock;
pub mod color;
#[cfg(target_os = "macos")]
pub mod compat;
#[cfg(any(target_os = "macos", all(target_os = "linux", feature = "kernel")))]
pub mod export_estimate;
#[cfg(any(target_os = "macos", all(target_os = "linux", feature = "kernel")))]
pub use export_estimate::{ExportEstimate, ExportEstimateState, PresetEstimate};
#[cfg(target_os = "macos")]
mod font_warm;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod frame_codec;
mod frame_inputs;
pub use frame_inputs::draws_studio;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod jobs;
#[cfg(target_os = "macos")]
pub mod layers;
pub mod media;
pub mod memory;
pub mod policy;
pub use policy::Quality;
#[cfg(target_os = "macos")]
mod present;
pub mod qos;
#[cfg(target_os = "macos")]
mod render;
#[cfg(target_os = "linux")]
#[path = "render_linux.rs"]
mod render;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod render_cache;
pub mod resources;
pub mod runtime;
mod scopes;
pub mod sequence_watch;
#[cfg(target_os = "macos")]
mod settle;
pub use scopes::ScopeResult;
#[cfg(target_os = "macos")]
mod picker_sample;
pub mod studio;
#[cfg(target_os = "macos")]
pub mod surface;
#[cfg(target_os = "macos")]
pub use surface::{SurfaceQueryKind, SurfaceReply};
#[cfg(target_os = "macos")]
pub mod trace;
pub mod transport;

/// What the viewer shows of the picture: a display mode of the presenter
/// alone. It never reaches a render, the render cache, a capture, the
/// scopes or an export (a capture is drawn again without it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum Channels {
    #[default]
    Rgb = 0,
    Red = 1,
    Green = 2,
    Blue = 3,
    /// Alpha as grey: white where opaque.
    Alpha = 4,
    /// The picture, with what is transparent tinted.
    AlphaOverlay = 5,
    /// The picture, with what its delivery cannot hold tinted: light over
    /// the peak (SDR white, or an HDR project's master) magenta, colour
    /// outside the delivery's gamut (Rec. 709, or Rec. 2020 for HDR) cyan.
    RangeOverlay = 6,
}

thread_local! {
    // Studio captures use a separate renderer, reached through the compositor
    // on this same worker. Exact reads and offscreen jobs keep their own policy.
    static MATERIAL_PLAYBACK: std::cell::RefCell<Option<pm_render::media::Interrupt>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(feature = "kernel")]
pub use pm_kernel::document::Snapshot;
/// Standalone CLI snapshot when the optional kernel adapter is disabled.
#[cfg(not(feature = "kernel"))]
#[derive(Clone)]
pub struct Snapshot {
    pub doc_id: u64,
    pub revision: u64,
    pub document: std::sync::Arc<pm_model::Document>,
}
#[cfg(not(feature = "kernel"))]
impl Snapshot {
    pub fn open_comp(&self) -> Option<String> {
        self.document
            .to_value()?
            .as_object()?
            .get("compId")?
            .as_str()
            .map(str::to_owned)
    }
}

#[cfg(all(target_os = "linux", feature = "kernel"))]
pub mod linux_audio;
#[cfg(all(target_os = "linux", feature = "kernel"))]
pub mod linux_viewer;

pub use runtime::{ExportActivity, MediaCatalog, MediaMode, OverlayGeometry, OverlayLine};

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceQueryKind {
    Hover,
    Click,
    FocusGuide,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Debug)]
pub struct SurfaceReply {
    pub stamp: crate::policy::Stamp,
    pub time: pm_protocol::common::Ticks,
    pub hit: Option<pm_render::scene3d::provider::SurfaceHit>,
    pub grid: Option<pm_render::scene3d::provider::FocusGrid>,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Debug, Default)]
pub struct PlaybackTick {
    pub status: runtime::ViewerStatus,
    pub stamp: Option<crate::policy::Stamp>,
    pub playing: bool,
    pub running: bool,
}

#[cfg(target_os = "macos")]
include!("macos.rs");
