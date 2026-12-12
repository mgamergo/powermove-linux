//! Platform-neutral engine/viewer ownership contract.
//!
//! The engine owns render and playback state. A runtime handle is only a
//! thread-safe command/status handle: dropping it never retires the view, and
//! callers use `retire` explicitly. Commands are accepted under one lock and
//! applied in acceptance order; status carries both sequence numbers so a
//! caller can tell an accepted command from one the runtime has applied.
//! Replacement attaches the successor to the resource feed before retiring
//! the predecessor, so no publication or feed attachment is dropped.

use crate::{Snapshot, policy};
use anyhow::{Context as _, Result, bail, ensure};
use pm_protocol::common::{PlaybackRate, Ticks};
use std::{
    any::Any,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

pub use pm_protocol::clock::TransportCommand;

/// Geometry is normalized to the content viewport. Colours are linear P3 RGBA.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OverlayLine {
    pub ends: [f32; 4],
    pub color: [f32; 4],
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OverlayGeometry {
    pub(crate) lines: Vec<OverlayLine>,
    pub(crate) channels: crate::Channels,
}

#[repr(C)]
pub(crate) struct OverlayParams {
    pub(crate) count: u32,
    pub(crate) reduced: u32,
    /// The source is the whole composition (a disk render cache frame).
    pub(crate) whole: u32,
    /// [`crate::Channels`]: the viewer's display mode (0 shows the picture).
    pub(crate) channels: u32,
    pub(crate) output: [f32; 4],
    pub(crate) canvas: [f32; 4],
    pub(crate) drawable: [f32; 2],
    /// [`crate::Channels::RangeOverlay`]: the peak in relative light (1.0 is
    /// SDR white), and 1 when the delivery's gamut is Rec. 2020.
    pub(crate) range: [f32; 2],
    pub(crate) lines: [OverlayLine; OverlayGeometry::MAX_LINES],
}

impl OverlayGeometry {
    /// Must match `viewer.metal`; the parameters stay inside Metal's 4 KiB inline limit.
    pub const MAX_LINES: usize = 120;

    pub fn new(lines: Vec<OverlayLine>) -> Result<Self> {
        ensure!(
            lines.len() <= Self::MAX_LINES,
            "at most {} locked overlay lines",
            Self::MAX_LINES
        );
        ensure!(
            lines
                .iter()
                .all(|l| l.ends.iter().chain(&l.color).all(|v| v.is_finite())
                    && (0. ..=1.).contains(&l.color[3])),
            "invalid overlay geometry"
        );
        Ok(Self {
            lines,
            channels: crate::Channels::Rgb,
        })
    }

    /// The same lines with the viewer showing `channels` of the picture.
    pub fn with_channels(self, channels: crate::Channels) -> Self {
        Self { channels, ..self }
    }

    /// The lines that can be drawn, at most [`Self::MAX_LINES`] of them: a
    /// line with a non-finite end or color is left out, and lines past the
    /// limit are dropped. Never fails: overlay geometry is derived from the
    /// person's document on the main thread, where an error has nowhere to go
    /// but a crash.
    pub fn lossy(lines: impl IntoIterator<Item = OverlayLine>) -> Self {
        Self {
            lines: lines
                .into_iter()
                .filter(|l| {
                    l.ends.iter().chain(&l.color).all(|v| v.is_finite())
                        && (0. ..=1.).contains(&l.color[3])
                })
                .take(Self::MAX_LINES)
                .collect(),
            channels: crate::Channels::Rgb,
        }
    }

    pub(crate) fn params(&self) -> OverlayParams {
        let mut p = OverlayParams {
            count: self.lines.len() as u32,
            reduced: 0,
            whole: 0,
            channels: self.channels as u32,
            output: [0.; 4],
            canvas: [0.; 4],
            drawable: [0.; 2],
            range: [1., 0.],
            lines: [OverlayLine::default(); Self::MAX_LINES],
        };
        p.lines[..self.lines.len()].copy_from_slice(&self.lines);
        p
    }
}

/// GPUI supplies geometry/bindings once; this native Rust evaluator runs on
/// the render worker against the very document and time used for the picture.
/// It must never call GPUI, JS, or wait for the main thread.
pub type LockedOverlayProvider =
    Arc<dyn Fn(&pm_model::Document, &str, Ticks) -> Result<OverlayGeometry> + Send + Sync>;

#[derive(Clone, Default, PartialEq)]
pub struct MediaCatalog {
    pub originals: BTreeMap<String, std::path::PathBuf>,
    pub proxies: BTreeMap<String, std::path::PathBuf>,
    /// Optimized media: full-size high-quality transcodes the viewer plays
    /// in Automatic in place of their originals (Final Cut's optimized
    /// media). Exports never read them.
    pub optimized: BTreeMap<String, std::path::PathBuf>,
    /// High-resolution originals whose preview should use a ready HD proxy.
    /// Runtime-only policy; never serialized into the project.
    pub automatic_proxies: BTreeSet<String>,
    /// Always Play Original: these assets never play a proxy or optimized
    /// media, in any mode.
    pub play_original: BTreeSet<String>,
    /// Assets the app is still resolving (just imported or relinked): the
    /// viewer draws nothing for them until they land, never Media Offline.
    pub resolving: BTreeSet<String>,
}

/// What the viewer plays for each clip (View › Media). Exports read
/// originals whatever this says; only an explicit draft export uses proxies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaMode {
    /// HD proxies for large sources, otherwise originals/optimized media.
    #[default]
    Automatic,
    /// Originals only: a clip whose original is missing is offline.
    Originals,
    /// A proxy where one exists, the original otherwise.
    ProxyPreferred,
    /// Proxies only: a clip without one is offline.
    ProxyOnly,
}

impl MediaCatalog {
    /// Export safety: a draft is the only path that can substitute proxy pixels.
    pub fn export_paths(&self, draft: bool) -> pm_export::render::MediaPaths {
        let mut paths = self.originals.clone();
        if draft {
            paths.extend(self.proxies.clone());
        }
        pm_export::render::MediaPaths {
            originals: self.copied(&paths),
            paths,
            ..Default::default()
        }
    }

    /// The originals of the assets `paths` draws from a proxy or optimized
    /// copy: Interpret Footage describes the original, and the renderer
    /// carries it to the copy (`pm_render::footage::for_copy`).
    pub(crate) fn copied(
        &self,
        paths: &BTreeMap<String, std::path::PathBuf>,
    ) -> BTreeMap<String, std::path::PathBuf> {
        self.originals
            .iter()
            .filter(|(id, original)| paths.get(*id).is_some_and(|path| path != *original))
            .map(|(id, original)| (id.clone(), original.clone()))
            .collect()
    }

    /// The file the viewer reads for each asset in `mode`.
    pub fn viewer_paths(&self, mode: MediaMode) -> BTreeMap<String, std::path::PathBuf> {
        // Most preferred last: each later map overrides the earlier ones.
        let order: &[&BTreeMap<String, std::path::PathBuf>] = match mode {
            MediaMode::Automatic => &[&self.proxies, &self.originals, &self.optimized],
            MediaMode::Originals => &[&self.originals],
            MediaMode::ProxyPreferred => &[&self.originals, &self.optimized, &self.proxies],
            MediaMode::ProxyOnly => &[&self.proxies],
        };
        let mut paths = BTreeMap::new();
        for map in order {
            paths.extend(map.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        if mode == MediaMode::Automatic {
            for id in &self.automatic_proxies {
                if let Some(proxy) = self.proxies.get(id) {
                    paths.insert(id.clone(), proxy.clone());
                }
            }
        }
        for id in &self.play_original {
            match self.originals.get(id) {
                Some(original) => paths.insert(id.clone(), original.clone()),
                None => paths.remove(id),
            };
        }
        paths
    }

    /// Assets the viewer draws from a proxy in `mode`.
    pub fn proxied(&self, mode: MediaMode) -> usize {
        let paths = self.viewer_paths(mode);
        self.proxies
            .iter()
            .filter(|(id, path)| {
                paths.get(*id) == Some(path) && self.originals.get(*id) != Some(path)
            })
            .count()
    }

    pub fn audio_paths(&self, mode: MediaMode) -> crate::media::MediaMap {
        crate::media::MediaMap(Arc::new(
            self.viewer_paths(mode)
                .into_iter()
                .map(|(k, v)| (k, Some(v)))
                .collect(),
        ))
    }
}

/// One viewer-open request. `surface: None` renders offscreen; a surface is
/// otherwise only an opaque presentation sink to the engine.
pub struct ViewerRequest {
    pub snapshot: Snapshot,
    pub composition: String,
    pub media: MediaCatalog,
    pub output: policy::Output,
    pub surface: Option<ViewerSurfaceHandle>,
    pub rate: pm_time::Rate,
    pub end: Option<i64>,
    pub audio: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ViewerId(pub u64);

/// An opaque frame texture owned by the platform presenter. Linux surfaces
/// downcast it to `wgpu::Texture`; tests and offscreen consumers can keep it
/// opaque. The engine never exposes a main-thread object through this type.
#[derive(Clone)]
pub struct ViewerTexture(Arc<dyn Any + Send + Sync>);

impl ViewerTexture {
    pub fn new<T: Any + Send + Sync>(texture: T) -> Self {
        Self(Arc::new(texture))
    }

    pub fn from_arc(texture: Arc<dyn Any + Send + Sync>) -> Self {
        Self(texture)
    }

    pub fn get<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.0.clone().downcast::<T>().ok()
    }

    pub fn opaque(&self) -> &Arc<dyn Any + Send + Sync> {
        &self.0
    }
}

impl std::fmt::Debug for ViewerTexture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ViewerTexture(..)")
    }
}

/// One frame the runtime produced. Presentation itself remains owned by the
/// app surface; engine workers only enqueue this immutable description.
#[derive(Clone, Debug)]
pub struct ViewerFrame {
    pub time: Ticks,
    pub size: (u32, u32),
    pub texture: ViewerTexture,
    pub mastering: crate::color::Mastering,
    pub cost_ms: f64,
    pub gpu_ms: f64,
    pub quality_scale: f64,
    pub failure: Option<String>,
}

/// Resolved media returned with a frame. The type-erased owner keeps any
/// extracted temporary files alive for asynchronous poster, waveform and
/// export-adjacent consumers after the runtime moves to another publication.
pub struct ViewerMedia {
    paths: Arc<pm_export::render::MediaPaths>,
    _owner: Arc<dyn Any + Send + Sync>,
}

impl ViewerMedia {
    pub fn owned(
        owner: Arc<dyn Any + Send + Sync>,
        paths: Arc<pm_export::render::MediaPaths>,
    ) -> Arc<Self> {
        Arc::new(Self {
            paths,
            _owner: owner,
        })
    }

    pub fn paths(&self) -> Arc<pm_export::render::MediaPaths> {
        self.paths.clone()
    }

    pub fn owner(&self) -> Arc<dyn Any + Send + Sync> {
        self._owner.clone()
    }
}

impl std::fmt::Debug for ViewerMedia {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ViewerMedia(..)")
    }
}

/// The result of one caller-driven legacy frame request. Runtimes whose
/// engine owns its presentation loop do not use this compatibility operation.
#[derive(Debug)]
pub struct ViewerDraw {
    pub frame: ViewerFrame,
    pub media: Option<Arc<ViewerMedia>>,
    pub quality_changed: bool,
}

/// The CPU pixel format of [`SettledFrame`]. `Srgb8RgbaPremultiplied` is
/// tightly packed top-down RGBA, one byte per channel, display-encoded sRGB,
/// with colour premultiplied by alpha. It is the editor composition's own
/// rendered frame, never a desktop/screen capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettledPixelFormat {
    Srgb8RgbaPremultiplied,
}

/// One explicit composition-frame readback. The runtime waits, at most
/// `timeout`, until the frame at `time` is settled: exact media decoded, no
/// stand-in/placeholder layer, and no extension, compatibility-raster, shader
/// fallback or still-read state still in flight. The pixels are then copied
/// GPU → CPU in [`SettledPixelFormat::Srgb8RgbaPremultiplied`].
#[derive(Clone, Debug)]
pub struct SettledFrameRequest {
    pub time: Ticks,
    pub size: [u32; 2],
    pub timeout: Duration,
}

impl SettledFrameRequest {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.size[0] > 0
                && self.size[1] > 0
                && self.size[0] <= pm_protocol::frame::MAX_OUTPUT_DIMENSION
                && self.size[1] <= pm_protocol::frame::MAX_OUTPUT_DIMENSION,
            "settled frame size {:?} is outside the output limits",
            self.size
        );
        ensure!(
            self.timeout <= Duration::from_secs(60),
            "settled frame capture timeout exceeds one minute"
        );
        Ok(())
    }
}

/// Pixels read back for a settled composition frame.
#[derive(Clone, Debug)]
pub struct SettledFrame {
    pub time: Ticks,
    pub size: [u32; 2],
    pub format: SettledPixelFormat,
    pub pixels: Vec<u8>,
}

impl SettledFrame {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.format == SettledPixelFormat::Srgb8RgbaPremultiplied,
            "unsupported settled frame pixel format"
        );
        ensure!(
            self.size[0] > 0
                && self.size[1] > 0
                && self.size[0] <= pm_protocol::frame::MAX_OUTPUT_DIMENSION
                && self.size[1] <= pm_protocol::frame::MAX_OUTPUT_DIMENSION,
            "settled frame size {:?} is outside the output limits",
            self.size
        );
        let expected = (self.size[0] as usize)
            .checked_mul(self.size[1] as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .context("settled frame size overflows the pixel buffer")?;
        ensure!(
            self.pixels.len() == expected,
            "settled frame pixel length {} does not match {:?}",
            self.pixels.len(),
            self.size
        );
        Ok(())
    }
}

/// A caller-driven frame request, used only by the legacy Linux adapter while
/// its presentation loop still lives in the shell. `scrubbing` selects the
/// interactive quality moment; it is presentation input, not a playback clock.
#[derive(Clone)]
pub struct ViewerDrawRequest {
    /// A gesture-time immutable document view. It does not replace the
    /// runtime's published state; it only pins this compatibility frame.
    pub snapshot: Option<Snapshot>,
    pub presentation_size: [u32; 2],
    pub channels: crate::Channels,
    pub scrubbing: bool,
}

/// Engine-facing presentation sink. Implementations marshal work back to the
/// app/main thread themselves and never expose GPUI, AppKit, or other
/// main-thread-only objects to engine workers.
pub trait ViewerFrameSink: Send + Sync + 'static {
    fn enqueue_present(&self, frame: ViewerFrame);
    fn set_overlay(&self, lines: Vec<OverlayLine>, geometry: OverlayGeometry);
    /// Platform adapters can recover a native presentation token without
    /// making the neutral contract name that platform type.
    fn as_any(&self) -> &dyn Any;
}

pub type ViewerSurfaceHandle = Arc<dyn ViewerFrameSink>;

/// Minimal app-owned surface contract. The app owns main-thread presentation;
/// the engine receives only the thread-safe handle created here.
pub trait ViewerSurface {
    fn engine_handle(&self) -> ViewerSurfaceHandle;
}

/// A frame sink useful in tests and for offscreen runtimes.
#[derive(Default)]
pub struct NullViewerSurface;

impl ViewerFrameSink for NullViewerSurface {
    fn enqueue_present(&self, _: ViewerFrame) {}
    fn set_overlay(&self, _: Vec<OverlayLine>, _: OverlayGeometry) {}
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Platform-neutral runtime status. `command_sequence` rises when a command
/// is accepted; `applied_sequence` rises when the runtime has applied it. In a
/// synchronous legacy adapter they can rise together; in a worker runtime the
/// gap is visible and ordered.
#[derive(Clone, Debug)]
pub struct ViewerStatus {
    pub command_sequence: u64,
    pub applied_sequence: u64,
    pub time: Ticks,
    pub rate: PlaybackRate,
    pub playing: bool,
    pub starting: bool,
    pub audio_fallback: bool,
    pub effective_quality: f64,
    /// Frames accepted for presentation by this runtime.
    pub presented: u64,
    pub error: Option<String>,
}

impl Default for ViewerStatus {
    fn default() -> Self {
        Self {
            command_sequence: 0,
            applied_sequence: 0,
            time: Ticks::ZERO,
            rate: PlaybackRate::STOPPED,
            playing: false,
            starting: false,
            audio_fallback: false,
            effective_quality: 1.,
            presented: 0,
            error: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewerCapabilities {
    pub atomic_replace: bool,
    pub scopes: bool,
    pub hdr_output: bool,
    pub studio_navigation: bool,
    pub display_link_pacing: bool,
    pub popout_retargeting: bool,
    pub settled_frame_capture: bool,
    pub caller_driven_frames: bool,
}

/// One viewer scope tap: what to count and where results go. The runtime owns
/// throttling and readback; `None` removes every analysis cost.
pub type ScopeTap = (
    pm_render::scopes::ScopeConfig,
    async_channel::Sender<crate::ScopeResult>,
);

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub type ExportActivity = crate::jobs::Activity;

/// Minimal activity flag on platforms whose export scheduler has not yet
/// converged. It has the same ownership rule as the macOS activity: clones
/// share one busy/epoch state.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
#[derive(Clone, Default)]
pub struct ExportActivity {
    busy: Arc<std::sync::atomic::AtomicBool>,
    epoch: Arc<std::sync::atomic::AtomicU64>,
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
impl ExportActivity {
    pub fn set(&self, busy: bool) {
        self.busy.store(busy, std::sync::atomic::Ordering::Release);
        if busy {
            self.epoch.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
    }
    pub fn touch(&self) {
        self.epoch.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
    pub fn busy(&self) -> bool {
        self.busy.load(std::sync::atomic::Ordering::Acquire)
    }
    pub fn epoch(&self) -> u64 {
        self.epoch.load(std::sync::atomic::Ordering::Acquire)
    }
    pub fn flag(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.busy.clone()
    }
}

pub trait EngineHost: Send + Sync {
    fn notifications(&self) -> async_channel::Receiver<()>;
    fn open_viewer_fed(
        &self,
        request: ViewerRequest,
        feed: crate::resources::ResourceFeed,
    ) -> Result<(ViewerId, Arc<dyn ViewerRuntime>)>;
    /// Replace an existing viewer while preserving the already-attached feed.
    /// The successor is attached before the predecessor is retired.
    fn replace_viewer_fed(
        &self,
        old: ViewerId,
        request: ViewerRequest,
        feed: crate::resources::ResourceFeed,
    ) -> Result<(ViewerId, Arc<dyn ViewerRuntime>)>;
    fn memory_usage(&self) -> crate::memory::CacheUsage;
    fn export_activity(&self) -> ExportActivity;
    /// The host's disk render cache. Export/render commands and viewer frame
    /// reuse must share one cache identity per app.
    fn render_cache(&self) -> crate::render_cache::DiskFrames;
}

/// The scene and projection belonging to a displayed Linux Studio tile.
/// Picking replays this exact frame even while transport is advancing.
#[cfg(all(target_os = "linux", feature = "kernel"))]
#[derive(Clone)]
pub struct StudioFrame {
    pub snapshot: Snapshot,
    pub pane: crate::studio::Pane,
    pub time: Ticks,
    pub size: pm_protocol::common::Size,
}

pub trait ViewerRuntime: Send + Sync {
    #[cfg(all(target_os = "linux", feature = "kernel"))]
    fn estimate_studio_export(
        &self,
        _size: pm_protocol::common::Size,
        _frames: u64,
        _scale: f32,
        _cancel: &std::sync::atomic::AtomicU64,
        _epoch: u64,
    ) -> Result<crate::ExportEstimate> {
        bail!("this viewer does not support Studio calibration")
    }

    #[cfg(all(target_os = "linux", feature = "kernel"))]
    fn studio_pane(&self, _pane: crate::studio::Pane) -> Result<bool> {
        bail!("this viewer does not support Studio cameras")
    }

    #[cfg(all(target_os = "linux", feature = "kernel"))]
    fn studio_frame(&self) -> Option<StudioFrame> {
        None
    }

    /// Worker-only. Extra panes share the main renderer's GPU and media, but
    /// never enqueue into its presentation surface or touch its audio clock.
    #[cfg(all(target_os = "linux", feature = "kernel"))]
    fn draw_studio(&self, _frame: &StudioFrame) -> Result<ViewerTexture> {
        bail!("this viewer does not support Studio tiles")
    }

    #[cfg(all(target_os = "linux", feature = "kernel"))]
    fn pick_studio(&self, _frame: &StudioFrame, _uv: [f32; 2]) -> Result<crate::SurfaceReply> {
        bail!("this viewer does not support Studio picking")
    }

    fn id(&self) -> ViewerId;
    /// Explicitly retire the engine-owned view. Dropping this handle alone is
    /// not lifetime management, matching the existing macOS Viewer::retire.
    fn retire(&self) -> Result<()>;
    #[cfg(feature = "kernel")]
    fn publish(&self, published: &pm_kernel::Published) -> Result<()>;
    fn snapshot(&self, snapshot: Snapshot) -> Result<()>;
    fn media(&self, media: MediaCatalog) -> Result<()>;
    /// Which file each clip plays from (View › Media). Audio follows it.
    /// Runtimes without user-selectable media modes truthfully refuse.
    fn media_mode(&self, _mode: MediaMode) -> Result<()> {
        bail!("viewer media mode selection is unsupported by this viewer runtime")
    }
    fn command(&self, command: TransportCommand) -> Result<()>;
    /// Apply a disposable gain-only mix preview. Runtimes without an audio
    /// mirror truthfully refuse rather than reporting the edit as heard.
    #[cfg(feature = "kernel")]
    fn audio_gain_preview(&self, _message: crate::audio::GainPreview) -> Result<()> {
        bail!("gain previews are unsupported by this viewer runtime")
    }
    fn skim(&self, time: Option<Ticks>, input: f64) -> Result<()>;
    fn scrub(&self, time: Ticks) -> Result<()>;
    /// Scrub with the input event's timestamp. Runtimes whose scrub path does
    /// not measure input latency use the same ordered scrub; the timestamp is
    /// diagnostic/policy input, not a correctness requirement.
    fn scrub_at(&self, time: Ticks, _input: f64) -> Result<()> {
        self.scrub(time)
    }
    /// Whether interactive edits may lower preview resolution. Runtimes with
    /// no separate drag policy already apply their quality policy, so accepting
    /// the hint is truthful.
    fn published_revision(&self) -> Option<(u64, u64)> {
        None
    }

    #[cfg(target_os = "macos")]
    fn present_sync(&self, _sync: Option<crate::PresentSync>) -> Result<()> {
        Ok(())
    }

    fn adapt_drags(&self, _on: bool) -> Result<()> {
        Ok(())
    }
    /// Enable or disable scrub audio through the transport command stream.
    fn skim_audio(&self, on: bool) -> Result<()> {
        self.command(TransportCommand::AudioScrub { enabled: on })
    }
    /// One shuttle keypress. The neutral implementation is the shared shuttle
    /// state machine over the runtime's reported rate and ordered transport
    /// commands; platform runtimes may override it for lower-latency pausing.
    fn shuttle(&self, key: crate::transport::ShuttleKey, from_pause: bool) -> Result<bool> {
        let Some(command) = crate::transport::shuttle(key, self.status().rate, from_pause) else {
            return Ok(false);
        };
        self.command(command)?;
        Ok(true)
    }
    /// Stamp an input time in the platform viewer trace. Runtimes without a
    /// trace clock treat it as diagnostic only.
    fn input_event(&self, _input: f64) {}

    fn quality(&self, quality: policy::Quality) -> Result<()>;
    /// Apply the viewer's explicit output mastering. Runtimes whose
    /// presentation cannot encode it truthfully refuse; callers keep SDR.
    fn output_mastering(&self, _mastering: crate::color::Mastering) -> Result<()> {
        bail!("output mastering is unsupported by this viewer runtime")
    }
    fn set_shown(&self, shown: bool) -> Result<()>;
    fn overlays(&self, stamp: policy::Stamp, time: Ticks, geometry: OverlayGeometry) -> Result<()>;
    fn status(&self) -> ViewerStatus;
    fn capabilities(&self) -> ViewerCapabilities;

    /// Sends this viewer's scope analysis while `tap` is set. The default
    /// truthfully refuses; `ViewerCapabilities::scopes` is true only where
    /// implemented.
    fn scopes(&self, _tap: Option<ScopeTap>) -> Result<()> {
        bail!("scope analysis is unsupported by this viewer runtime")
    }

    /// Tells a caller-driven runtime the editor accepted the drawn frame for
    /// this time and size, so scope analysis may read it back. Frames the
    /// editor discards never reach analysis. The default is a truthful no-op:
    /// runtimes without deferred scope analysis have nothing to submit.
    fn scopes_presented(&self, _time: Ticks, _size: (u32, u32)) -> Result<()> {
        Ok(())
    }

    /// Read back one settled composition frame. The default truthfully
    /// refuses; `ViewerCapabilities::settled_frame_capture` is true only on
    /// runtimes implementing this contract.
    fn capture_settled_frame(&self, _request: SettledFrameRequest) -> Result<SettledFrame> {
        bail!("settled frame capture is unsupported by this viewer runtime")
    }

    /// Legacy presentation-loop compatibility. The default truthfully refuses;
    /// only adapters whose shell still requests frames implement it.
    fn draw(&self, _request: ViewerDrawRequest) -> Result<ViewerDraw> {
        bail!("viewer runtime does not accept caller-driven frame requests")
    }
}

/// Validate a request once, before either platform adapter commits state.
pub(crate) fn validate_request(request: &ViewerRequest) -> Result<()> {
    request.output.validate()?;
    ensure!(
        request.snapshot.revision == request.snapshot.document.revision(),
        "snapshot revision mismatch"
    );
    ensure!(
        !request.composition.is_empty(),
        "viewer composition is empty"
    );
    if let Some(end) = request.end {
        ensure!(end >= 0, "viewer end precedes the composition");
    }
    Ok(())
}

pub(crate) fn unsupported(what: &str) -> anyhow::Error {
    anyhow::anyhow!("{what} is unsupported by this viewer runtime")
}

/// macOS adapter over the existing service. It keeps a handle registry only
/// so the neutral replacement API can address the predecessor by id; opening,
/// placement, feed attachment, replacement and cache ownership remain the
/// existing `EngineService` operations.
#[cfg(target_os = "macos")]
pub mod macos_adapter {
    use super::*;
    use crate::{EngineService, Viewer, ViewerConfig};
    use std::sync::Mutex;

    /// Direct Metal presentation token. The existing macOS engine presents
    /// into this layer itself, so frame sinking is intentionally unused; the
    /// token only carries surface ownership across the neutral boundary.
    pub struct MetalSurfaceToken {
        layer: metal::MetalLayer,
    }

    impl MetalSurfaceToken {
        pub fn new(layer: metal::MetalLayer) -> ViewerSurfaceHandle {
            Arc::new(Self { layer })
        }
        pub fn layer(&self) -> metal::MetalLayer {
            self.layer.clone()
        }
    }

    impl ViewerFrameSink for MetalSurfaceToken {
        fn enqueue_present(&self, _: ViewerFrame) {}
        fn set_overlay(&self, _: Vec<OverlayLine>, _: OverlayGeometry) {}
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    pub struct MacEngineHost {
        service: EngineService,
        viewers: Mutex<BTreeMap<ViewerId, Viewer>>,
    }

    impl MacEngineHost {
        pub fn new(service: EngineService) -> Self {
            Self {
                service,
                viewers: Mutex::new(BTreeMap::new()),
            }
        }

        pub fn service(&self) -> &EngineService {
            &self.service
        }

        fn config(request: ViewerRequest) -> ViewerConfig {
            let layer = request.surface.as_ref().and_then(|surface| {
                surface
                    .as_any()
                    .downcast_ref::<MetalSurfaceToken>()
                    .map(MetalSurfaceToken::layer)
            });
            ViewerConfig {
                snapshot: request.snapshot,
                composition: request.composition,
                media: request.media,
                output: request.output,
                layer,
                rate: request.rate,
                end: request.end,
                audio: request.audio,
            }
        }

        fn place(
            &self,
            request: ViewerRequest,
            feed: crate::resources::ResourceFeed,
            replace: Option<ViewerId>,
        ) -> Result<(ViewerId, Arc<dyn ViewerRuntime>)> {
            validate_request(&request)?;
            let config = Self::config(request);
            let viewer = if let Some(old) = replace {
                let old = self
                    .viewers
                    .lock()
                    .unwrap()
                    .get(&old)
                    .cloned()
                    .context("viewer runtime is unknown")?;
                self.service.replace_viewer_fed(&old, config, &feed)?
            } else {
                self.service.viewer_fed(config, &feed)?
            };
            let id = ViewerId(viewer.identity());
            self.viewers.lock().unwrap().insert(id, viewer.clone());
            Ok((id, Arc::new(MacViewerRuntime { viewer })))
        }
    }

    impl EngineHost for MacEngineHost {
        fn notifications(&self) -> async_channel::Receiver<()> {
            self.service.notifications()
        }

        fn open_viewer_fed(
            &self,
            request: ViewerRequest,
            feed: crate::resources::ResourceFeed,
        ) -> Result<(ViewerId, Arc<dyn ViewerRuntime>)> {
            self.place(request, feed, None)
        }

        fn replace_viewer_fed(
            &self,
            old: ViewerId,
            request: ViewerRequest,
            feed: crate::resources::ResourceFeed,
        ) -> Result<(ViewerId, Arc<dyn ViewerRuntime>)> {
            self.place(request, feed, Some(old))
        }

        fn memory_usage(&self) -> crate::memory::CacheUsage {
            self.service.memory_usage()
        }

        fn export_activity(&self) -> ExportActivity {
            self.service.export_activity()
        }

        fn render_cache(&self) -> crate::render_cache::DiskFrames {
            self.service.render_cache()
        }
    }

    struct MacViewerRuntime {
        viewer: Viewer,
    }

    impl ViewerRuntime for MacViewerRuntime {
        fn id(&self) -> ViewerId {
            ViewerId(self.viewer.identity())
        }

        fn retire(&self) -> Result<()> {
            self.viewer.retire();
            Ok(())
        }

        #[cfg(feature = "kernel")]
        fn publish(&self, published: &pm_kernel::Published) -> Result<()> {
            self.viewer.publish(published)
        }

        fn snapshot(&self, snapshot: Snapshot) -> Result<()> {
            self.viewer.snapshot(snapshot)
        }

        fn media(&self, media: MediaCatalog) -> Result<()> {
            self.viewer.media(media)
        }

        fn media_mode(&self, mode: MediaMode) -> Result<()> {
            self.viewer.media_mode(mode)
        }

        fn command(&self, command: TransportCommand) -> Result<()> {
            self.viewer.command(command)
        }

        #[cfg(feature = "kernel")]
        fn audio_gain_preview(&self, message: crate::audio::GainPreview) -> Result<()> {
            self.viewer.audio_gain_preview(message);
            Ok(())
        }

        fn skim(&self, time: Option<Ticks>, input: f64) -> Result<()> {
            self.viewer.skim(time, input)
        }

        fn scrub(&self, time: Ticks) -> Result<()> {
            self.viewer.scrub(time)
        }

        fn scrub_at(&self, time: Ticks, input: f64) -> Result<()> {
            self.viewer.scrub_at(time, input)
        }

        fn published_revision(&self) -> Option<(u64, u64)> {
            self.viewer.stamp().map(|stamp| (stamp.doc_id, stamp.revision))
        }

        fn present_sync(&self, sync: Option<crate::PresentSync>) -> Result<()> {
            self.viewer.present_sync(sync)
        }

        fn adapt_drags(&self, on: bool) -> Result<()> {
            self.viewer.adapt_drags(on)
        }

        fn skim_audio(&self, on: bool) -> Result<()> {
            self.viewer.skim_audio(on)
        }

        fn shuttle(&self, key: crate::transport::ShuttleKey, from_pause: bool) -> Result<bool> {
            self.viewer.shuttle(key, from_pause)
        }

        fn input_event(&self, input: f64) {
            self.viewer.input_event(input);
        }

        fn quality(&self, quality: policy::Quality) -> Result<()> {
            self.viewer.quality(quality)
        }

        fn set_shown(&self, shown: bool) -> Result<()> {
            self.viewer.set_shown(shown)
        }

        fn scopes(&self, tap: Option<ScopeTap>) -> Result<()> {
            self.viewer.scopes(tap)
        }

        fn overlays(
            &self,
            stamp: policy::Stamp,
            time: Ticks,
            geometry: OverlayGeometry,
        ) -> Result<()> {
            self.viewer.overlays(stamp, time, geometry)
        }

        fn status(&self) -> ViewerStatus {
            let status = self.viewer.status();
            let now = pm_protocol::common::HostMicros::new(pm_audio::clock::host_now_us())
                .unwrap_or(pm_protocol::common::HostMicros::MAX);
            let (time, rate, playing) = status.clock.as_ref().map_or_else(
                || (Ticks::ZERO, PlaybackRate::STOPPED, false),
                |clock| (clock.media_time_at(now), clock.rate, clock.rate.num != 0),
            );
            ViewerStatus {
                command_sequence: status.command_sequence,
                applied_sequence: status.applied_sequence,
                time,
                rate,
                playing: playing || self.viewer.desired_playing(),
                starting: self.viewer.running() && !playing,
                audio_fallback: status.audio_fallback,
                effective_quality: status.effective_quality,
                presented: status.presented,
                error: status.error,
                ..Default::default()
            }
        }

        fn capabilities(&self) -> ViewerCapabilities {
            ViewerCapabilities {
                atomic_replace: true,
                scopes: true,
                hdr_output: true,
                studio_navigation: true,
                display_link_pacing: true,
                popout_retargeting: true,
                settled_frame_capture: true,
                caller_driven_frames: false,
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub use macos_adapter::{MacEngineHost, MetalSurfaceToken};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opaque_textures_downcast_only_to_their_platform_type() {
        let texture = ViewerTexture::new(7u32);
        assert_eq!(texture.get::<u32>().as_deref(), Some(&7));
        assert!(texture.get::<String>().is_none());
    }

    #[test]
    fn draw_refusal_is_truthful_by_default() {
        struct NoDraw;
        impl ViewerRuntime for NoDraw {
            fn id(&self) -> ViewerId {
                ViewerId(1)
            }
            fn retire(&self) -> Result<()> {
                Ok(())
            }
            #[cfg(feature = "kernel")]
            fn publish(&self, _: &pm_kernel::Published) -> Result<()> {
                Ok(())
            }
            fn snapshot(&self, _: Snapshot) -> Result<()> {
                Ok(())
            }
            fn media(&self, _: MediaCatalog) -> Result<()> {
                Ok(())
            }
            fn command(&self, _: TransportCommand) -> Result<()> {
                Ok(())
            }
            fn skim(&self, _: Option<Ticks>, _: f64) -> Result<()> {
                Ok(())
            }
            fn scrub(&self, _: Ticks) -> Result<()> {
                Ok(())
            }
            fn quality(&self, _: policy::Quality) -> Result<()> {
                Ok(())
            }
            fn set_shown(&self, _: bool) -> Result<()> {
                Ok(())
            }
            fn overlays(&self, _: policy::Stamp, _: Ticks, _: OverlayGeometry) -> Result<()> {
                Ok(())
            }
            fn status(&self) -> ViewerStatus {
                ViewerStatus::default()
            }
            fn capabilities(&self) -> ViewerCapabilities {
                ViewerCapabilities::default()
            }
        }
        let error = NoDraw
            .draw(ViewerDrawRequest {
                snapshot: None,
                presentation_size: [2, 2],
                channels: crate::Channels::Rgb,
                scrubbing: false,
            })
            .unwrap_err();
        assert!(error.to_string().contains("does not accept"));
        let error = NoDraw
            .capture_settled_frame(SettledFrameRequest {
                time: Ticks::ZERO,
                size: [2, 2],
                timeout: Duration::from_millis(1),
            })
            .unwrap_err();
        assert!(error.to_string().contains("unsupported"));
    }
}

/// Linux adapter over `linux_viewer` and `linux_audio`. It is deliberately
/// free of GPUI and window types: the shell owns presentation and calls the
/// compatibility `draw` operation from a background worker. Playback time,
/// skimming time, quality measurement and media ownership live here.
#[cfg(all(target_os = "linux", feature = "kernel"))]
pub mod linux_adapter {
    use super::*;
    use crate::{linux_audio, linux_viewer};
    use anyhow::Context as _;
    use pm_protocol::clock::SeekMode;
    use pm_render::text::host::RenderFonts;
    use std::sync::{
        Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    };
    use std::time::{Duration, Instant};

    const TICKS: f64 = pm_protocol::common::TICKS_PER_SECOND as f64;
    /// Media file versions can change without a project edit; look again no
    /// more often than the macOS viewer's media observation interval.
    const SCOPE_HDR_RECHECK: Duration = Duration::from_secs(2);

    pub struct LinuxEngineHost {
        gpu: Arc<Mutex<(u64, Option<(wgpu::Device, wgpu::Queue)>)>>,
        fonts: RenderFonts,
        audio: linux_audio::Audio,
        notifications_send: async_channel::Sender<()>,
        notifications: async_channel::Receiver<()>,
        next: AtomicU64,
        viewers: Mutex<BTreeMap<ViewerId, Weak<Inner>>>,
        activity: Arc<ViewerActivity>,
        disk: crate::render_cache::DiskFrames,
    }

    impl LinuxEngineHost {
        pub fn new(device: wgpu::Device, queue: wgpu::Queue, fonts: RenderFonts) -> Result<Self> {
            Self::with_audio(device, queue, fonts, linux_audio::Audio::new()?)
        }

        /// A transport-capable host before a window GPU exists. Drawing is
        /// refused until `attach_gpu` gives the host the window device.
        pub fn transport_with_audio(fonts: RenderFonts, audio: linux_audio::Audio) -> Result<Self> {
            Self::host(None, fonts, audio)
        }

        pub fn with_audio(
            device: wgpu::Device,
            queue: wgpu::Queue,
            fonts: RenderFonts,
            audio: linux_audio::Audio,
        ) -> Result<Self> {
            Self::host(Some((device, queue)), fonts, audio)
        }

        fn host(
            gpu: Option<(wgpu::Device, wgpu::Queue)>,
            fonts: RenderFonts,
            audio: linux_audio::Audio,
        ) -> Result<Self> {
            let (notifications_send, notifications) = async_channel::bounded(1);
            Ok(Self {
                gpu: Arc::new(Mutex::new((0, gpu))),
                fonts,
                audio,
                notifications_send,
                notifications,
                next: AtomicU64::new(1),
                viewers: Mutex::new(BTreeMap::new()),
                activity: Arc::new(ViewerActivity::default()),
                disk: crate::render_cache::DiskFrames::default(),
            })
        }

        /// Use the shell's shared activity object instead of this host's
        /// default. Call before opening the host's first viewer.
        pub fn share_activity(&mut self, activity: ExportActivity) {
            crate::jobs::watch_activity(&activity);
            self.disk.set_activity(activity.clone());
            self.activity = shared_viewer_activity(activity);
        }

        /// Use the shell's render cache instead of this host's empty default.
        /// Call before opening the host's first viewer; playback observations,
        /// fills and the app's commands must share one identity space.
        pub fn share_render_cache(&mut self, disk: crate::render_cache::DiskFrames) {
            disk.set_activity(self.activity.activity.clone());
            self.disk = disk;
        }

        pub fn render_cache(&self) -> crate::render_cache::DiskFrames {
            self.disk.clone()
        }

        pub fn attach_gpu(&self, device: wgpu::Device, queue: wgpu::Queue) {
            let mut gpu = self.gpu.lock().unwrap();
            gpu.0 += 1;
            gpu.1 = Some((device, queue));
        }

        pub(crate) fn open(
            &self,
            request: ViewerRequest,
            feed: &crate::resources::ResourceFeed,
        ) -> Result<(ViewerId, Arc<LinuxViewerRuntime>)> {
            validate_request(&request)?;
            let id = ViewerId(self.next.fetch_add(1, Ordering::Relaxed));
            let runtime = LinuxViewerRuntime::new(
                id,
                request,
                self.gpu.clone(),
                self.fonts.sibling(),
                self.audio.clone(),
                self.notifications_send.clone(),
                self.activity.clone(),
                self.disk.clone(),
            )?;
            feed.attach_consumer(runtime.inner.consumer())?;
            self.viewers
                .lock()
                .unwrap()
                .insert(id, Arc::downgrade(&runtime.inner));
            Ok((id, Arc::new(runtime)))
        }

        #[cfg(test)]
        pub(crate) fn replace(
            &self,
            old: ViewerId,
            request: ViewerRequest,
            feed: &crate::resources::ResourceFeed,
        ) -> Result<(ViewerId, Arc<LinuxViewerRuntime>)> {
            let old = self.lookup(old)?;
            let (id, runtime) = self.open(request, feed)?;
            old.retire();
            Ok((id, runtime))
        }

        fn lookup(&self, id: ViewerId) -> Result<Arc<Inner>> {
            let inner = self
                .viewers
                .lock()
                .unwrap()
                .get(&id)
                .and_then(Weak::upgrade)
                .context("viewer runtime is unknown or retired")?;
            inner.live()?;
            Ok(inner)
        }
    }

    impl EngineHost for LinuxEngineHost {
        fn notifications(&self) -> async_channel::Receiver<()> {
            self.notifications.clone()
        }

        fn open_viewer_fed(
            &self,
            request: ViewerRequest,
            feed: crate::resources::ResourceFeed,
        ) -> Result<(ViewerId, Arc<dyn ViewerRuntime>)> {
            let (id, runtime) = self.open(request, &feed)?;
            Ok((id, runtime))
        }

        fn replace_viewer_fed(
            &self,
            old: ViewerId,
            request: ViewerRequest,
            feed: crate::resources::ResourceFeed,
        ) -> Result<(ViewerId, Arc<dyn ViewerRuntime>)> {
            let old = self.lookup(old)?;
            // The successor is constructed, attached to the feed and registered
            // before the predecessor retires. A publication in between reaches both.
            let (id, runtime) = self.open(request, &feed)?;
            old.retire();
            Ok((id, runtime))
        }

        fn memory_usage(&self) -> crate::memory::CacheUsage {
            crate::memory::CacheUsage {
                disk_read_ahead_bytes: self.disk.ready_bytes(),
                ..Default::default()
            }
        }

        fn export_activity(&self) -> ExportActivity {
            self.activity.activity.clone()
        }

        fn render_cache(&self) -> crate::render_cache::DiskFrames {
            self.disk.clone()
        }
    }

    struct Consumer {
        live: AtomicBool,
        latest: Mutex<Arc<crate::resources::ResourceSnapshot>>,
    }

    impl Consumer {
        fn latest(&self) -> Arc<crate::resources::ResourceSnapshot> {
            self.latest.lock().unwrap().clone()
        }
    }

    impl crate::resources::ResourceConsumer for Consumer {
        fn resources(&self, snapshot: Arc<crate::resources::ResourceSnapshot>) -> Result<()> {
            ensure!(
                self.live.load(Ordering::Acquire),
                "viewer runtime is retired"
            );
            snapshot.validate()?;
            let mut latest = self.latest.lock().unwrap();
            ensure!(
                snapshot.generation >= latest.generation,
                "stale resource generation"
            );
            *latest = snapshot;
            Ok(())
        }
        fn live(&self) -> bool {
            self.live.load(Ordering::Acquire)
        }
    }

    #[derive(Clone)]
    struct Playback {
        run: u64,
        rate: PlaybackRate,
        started_ticks: i64,
        /// The media files the audio run reads: a rendition change that
        /// re-resolves them restarts the run instead of drifting from video.
        paths: Arc<pm_export::render::MediaPaths>,
        /// Wall-clock fallback anchor: the last position the audio clock
        /// reported (or the held pre-roll position) and when silence began.
        fallback: Option<(i64, Instant)>,
    }

    struct State {
        pane: crate::studio::Pane,
        studio_frame: Option<StudioFrame>,
        snapshot: Snapshot,
        composition: String,
        catalog: MediaCatalog,
        table: pm_kernel::project_io::MediaTable,
        media_mode: MediaMode,
        output: policy::Output,
        quality: policy::Quality,
        mastering: crate::color::Mastering,
        rate: pm_time::Rate,
        end: Option<i64>,
        surface: Option<ViewerSurfaceHandle>,
        media: Option<ResolvedMedia>,
        /// The last extraction, kept across catalog invalidations: embedded
        /// media keeps one stable path while its table is the same, so
        /// pro-media identification does not chase a new copy every resolve.
        extraction: Option<Arc<linux_viewer::Media>>,
        time_ticks: i64,
        skim: Option<Ticks>,
        playback: Option<Playback>,
        loop_range: Option<pm_protocol::common::TickRange>,
        audio_scrub: bool,
        gain: Option<crate::audio::ActiveGain>,
        shown: bool,
        retired: bool,
        command_sequence: u64,
        applied_sequence: u64,
        presented: u64,
        error: Option<String>,
    }

    #[derive(Clone)]
    struct ResolvedMedia {
        viewer: Option<Arc<linux_viewer::Media>>,
        paths: Arc<pm_export::render::MediaPaths>,
        /// What rendered frames are drawn from: `paths` without Automatic's
        /// high-resolution proxies, matching the paused frame's rendition.
        rendered: Arc<pm_export::render::MediaPaths>,
        audio: linux_audio::AudioMedia,
        owner: Arc<dyn Any + Send + Sync>,
        stamp: (u64, u64),
    }

    struct ScopeHdr {
        stamp: (u64, u64),
        composition: String,
        media: Arc<pm_export::render::MediaPaths>,
        at: Instant,
        view: Option<crate::color::HdrView>,
    }

    /// A drawn composition frame held for scope analysis until the editor
    /// accepts it. Draws the editor discards (a seek or edit racing the draw)
    /// are never read back: only acceptance submits analysis.
    struct PendingScopeFrame {
        time: Ticks,
        size: (u32, u32),
        texture: Arc<wgpu::Texture>,
        config: pm_render::scopes::ScopeConfig,
        frames: async_channel::Sender<crate::ScopeResult>,
    }

    /// The scope request, its analysis tap and the frame awaiting acceptance
    /// move together under one lock: a settings change or a scheduled flush
    /// can never observe a tap state the request has already left behind.
    struct ScopeState {
        request: Option<ScopeTap>,
        tap: Option<(u64, crate::scopes::Tap)>,
        pending: Option<PendingScopeFrame>,
    }

    /// Viewer playback activity shared by every Linux runtime on one host.
    /// One activity object shared by several hosts keeps one playback count:
    /// a pause in one window must not release another window's playback.
    fn shared_viewer_activity(activity: ExportActivity) -> Arc<ViewerActivity> {
        static SHARED: Mutex<BTreeMap<usize, Weak<ViewerActivity>>> = Mutex::new(BTreeMap::new());
        let key = Arc::as_ptr(&activity.flag()) as usize;
        let mut shared = SHARED.lock().unwrap();
        if let Some(activity) = shared.get(&key).and_then(Weak::upgrade) {
            return activity;
        }
        let activity = Arc::new(ViewerActivity {
            activity,
            playing: AtomicUsize::new(0),
        });
        shared.insert(key, Arc::downgrade(&activity));
        activity
    }

    /// The pro-media workers read the busy flag: reference counting keeps one
    /// viewer's Pause from releasing another viewer's playback.
    #[derive(Default)]
    struct ViewerActivity {
        activity: ExportActivity,
        playing: AtomicUsize,
    }

    impl ViewerActivity {
        fn start(&self) {
            if self.playing.fetch_add(1, Ordering::AcqRel) == 0 {
                self.activity.set(true);
            }
        }

        fn stop(&self) {
            if self.playing.fetch_sub(1, Ordering::AcqRel) == 1 {
                self.activity.set(false);
            }
        }
    }

    struct Inner {
        id: ViewerId,
        state: Mutex<State>,
        preview: Mutex<Option<(u64, linux_viewer::Preview)>>,
        capture: Mutex<Option<(u64, linux_viewer::Preview)>>,
        quality_measure: Mutex<linux_viewer::PlaybackQuality>,
        scope: Mutex<ScopeState>,
        scope_hdr: Mutex<Option<ScopeHdr>>,
        scope_flush_scheduled: AtomicBool,
        gpu: Arc<Mutex<(u64, Option<(wgpu::Device, wgpu::Queue)>)>>,
        fonts: RenderFonts,
        audio: linux_audio::Audio,
        activity: Arc<ViewerActivity>,
        notifications: async_channel::Sender<()>,
        consumer: Arc<Consumer>,
        disk: crate::render_cache::DiskFrames,
        cache_played: Mutex<Option<i64>>,
        cache_hits: AtomicU64,
    }

    impl Inner {
        fn consumer(self: &Arc<Self>) -> Arc<dyn crate::resources::ResourceConsumer> {
            self.consumer.clone()
        }

        fn notify(&self) {
            let _ = self.notifications.try_send(());
        }

        fn live(&self) -> Result<()> {
            let state = self.state.lock().unwrap();
            ensure!(!state.retired, "viewer runtime is retired");
            Ok(())
        }

        /// Capture acceptance requires both liveness and visibility in one
        /// state-lock read, before and after the GPU work.
        fn capture_visible(&self) -> Result<()> {
            let state = self.state.lock().unwrap();
            ensure!(!state.retired, "viewer runtime is retired");
            ensure!(
                state.shown,
                "viewer runtime is hidden; settled frame capture refused"
            );
            Ok(())
        }

        fn bump(state: &mut State) {
            state.command_sequence += 1;
            state.applied_sequence = state.command_sequence;
        }

        fn quantize(state: &State, ticks: i64) -> i64 {
            let frame = state.rate.frame_of(ticks);
            let mut ticks = state.rate.frame_start(frame).unwrap_or(ticks);
            if let Some(end) = state.end {
                ticks = ticks.min(end);
            }
            ticks.max(0)
        }

        /// The start of the composition frame shown at `ticks`. Transport
        /// status stays continuous, but a presented frame is the discrete
        /// output frame containing that instant; a disk-cache key exists only
        /// at those starts.
        fn frame_time(state: &State, ticks: i64) -> i64 {
            let frame = state.rate.frame_of(ticks);
            state.rate.frame_start(frame).unwrap_or(ticks).max(0)
        }

        fn wrap(
            mut ticks: i64,
            range: Option<pm_protocol::common::TickRange>,
            forward: bool,
        ) -> i64 {
            if let Some(range) = range {
                let start = range.start.get();
                let end = range.end.get();
                let length = end - start;
                let past = if forward { ticks >= end } else { ticks < start };
                if length > 0 && past {
                    ticks = start + (ticks - start).rem_euclid(length);
                }
            }
            ticks
        }

        fn refresh_time(state: &mut State, audio: &linux_audio::Audio, activity: &ViewerActivity) {
            let Some(mut play) = state.playback.clone() else {
                return;
            };
            if audio.owner() != Some(play.run) {
                // Another editor owns the shared output now. That is not a
                // device failure: this run is superseded and stops rather
                // than continuing silently on a wall clock.
                state.playback = None;
                activity.stop();
                return;
            }
            let raw = match audio.time(play.run) {
                linux_audio::AudioTime::Playing(seconds) => {
                    play.fallback = None;
                    (seconds * TICKS) as i64
                }
                linux_audio::AudioTime::Starting => play.started_ticks,
                linux_audio::AudioTime::Unavailable => {
                    let (from, since) = *play
                        .fallback
                        .get_or_insert((state.time_ticks, Instant::now()));
                    let elapsed = since.elapsed().as_secs_f64();
                    from + (elapsed * TICKS * f64::from(play.rate.num) / f64::from(play.rate.den))
                        as i64
                }
            };
            let wrapped = Self::wrap(raw, state.loop_range, play.rate.num > 0);
            // Playing time is continuous; only seeks and steps quantize to a frame.
            state.time_ticks = wrapped;
            state.playback = Some(play);
        }

        fn catalog_paths(
            catalog: &MediaCatalog,
            mode: MediaMode,
        ) -> Arc<pm_export::render::MediaPaths> {
            let paths = catalog.viewer_paths(mode);
            Arc::new(pm_export::render::MediaPaths {
                originals: catalog.copied(&paths),
                resolving: catalog.resolving.clone(),
                paths,
            })
        }

        /// A paused/rendered frame does not read Automatic's performance
        /// proxies: the disk cache would otherwise fill with proxy pixels and
        /// be orphaned at every pause/play rendition change.
        fn rendered_catalog_paths(
            catalog: &MediaCatalog,
            mode: MediaMode,
        ) -> Arc<pm_export::render::MediaPaths> {
            if mode == MediaMode::Automatic && !catalog.automatic_proxies.is_empty() {
                return Self::catalog_paths(
                    &MediaCatalog {
                        automatic_proxies: Default::default(),
                        ..catalog.clone()
                    },
                    mode,
                );
            }
            Self::catalog_paths(catalog, mode)
        }

        /// Kernel project media is authoritative where both seams name an
        /// asset; the rendition catalog is authoritative when it chooses a
        /// proxy/optimized copy or intentionally leaves an asset out in
        /// Proxy Only. Catalog-only entries (standalone or relinked media)
        /// survive unchanged.
        fn merge_media_paths(
            catalog: &MediaCatalog,
            catalog_paths: &pm_export::render::MediaPaths,
            viewer: &pm_export::render::MediaPaths,
        ) -> pm_export::render::MediaPaths {
            let mut merged = catalog_paths.clone();
            merged.resolving.extend(viewer.resolving.iter().cloned());
            for (asset, path) in &viewer.paths {
                let chosen = merged.paths.get(asset).cloned();
                let catalog_original = catalog.originals.get(asset);
                let original = catalog_original.unwrap_or(path);
                let rendition = chosen.as_ref().is_some_and(|chosen| *chosen != *original);
                merged.originals.insert(asset.clone(), path.clone());
                match chosen {
                    Some(_) if rendition => {}
                    Some(_) => {
                        merged.paths.insert(asset.clone(), path.clone());
                    }
                    None if catalog_original.is_none() => {
                        merged.paths.insert(asset.clone(), path.clone());
                    }
                    None => {}
                }
            }
            merged
        }

        /// The local content identity of one document's pinned resources and
        /// rendition paths. Resource generations are per feed, so the document
        /// id is mixed in; the document's own revision and pointer remain
        /// separate identity parts, and a generation that changes without pin
        /// changes only re-proves the same fingerprint.
        fn scene_content(
            doc_id: u64,
            paths: &pm_export::render::MediaPaths,
            resources: &crate::resources::ResourceSnapshot,
        ) -> u64 {
            let mut hash = blake3::Hasher::new();
            let bytes = |hash: &mut blake3::Hasher, bytes: &[u8]| {
                hash.update(&(bytes.len() as u64).to_le_bytes());
                hash.update(bytes);
            };
            hash.update(&doc_id.to_le_bytes());
            hash.update(&resources.generation.to_le_bytes());
            for (asset, path) in &paths.paths {
                bytes(&mut hash, b"path");
                bytes(&mut hash, asset.as_bytes());
                bytes(&mut hash, path.as_os_str().as_encoded_bytes());
            }
            for asset in &paths.resolving {
                bytes(&mut hash, b"resolving");
                bytes(&mut hash, asset.as_bytes());
            }
            for (asset, path) in &paths.originals {
                bytes(&mut hash, b"original");
                bytes(&mut hash, asset.as_bytes());
                bytes(&mut hash, path.as_os_str().as_encoded_bytes());
            }
            u64::from_le_bytes(
                hash.finalize().as_bytes()[..8]
                    .try_into()
                    .expect("eight bytes"),
            )
        }

        fn rendered_scene(
            snapshot: &Snapshot,
            composition: &str,
            paths: &pm_export::render::MediaPaths,
            resources: &crate::resources::ResourceSnapshot,
        ) -> crate::render::Scene {
            crate::render::Scene {
                doc: snapshot.document.clone(),
                comp: composition.to_owned(),
                media: Arc::new(paths.clone()),
                content: Self::scene_content(snapshot.doc_id, paths, resources),
            }
        }

        fn cached_media(state: &State) -> Option<ResolvedMedia> {
            state
                .media
                .as_ref()
                .filter(|media| {
                    media.stamp == (state.snapshot.doc_id, state.snapshot.revision)
                        && media
                            .viewer
                            .as_ref()
                            .is_some_and(|viewer| viewer.matches(&state.table))
                })
                .cloned()
        }

        fn resolve_media(&self) -> Result<ResolvedMedia> {
            loop {
                let (snapshot, table, catalog, mode, cached, extraction) = {
                    let state = self.state.lock().unwrap();
                    (
                        state.snapshot.clone(),
                        state.table.clone(),
                        state.catalog.clone(),
                        state.media_mode,
                        Self::cached_media(&state),
                        state.extraction.clone(),
                    )
                };
                if let Some(media) = cached {
                    return Ok(media);
                }

                // Extraction and relinking can copy large embedded media. Do it
                // outside the state lock so status, seeks and replacement stay
                // responsive, then install the result only for the publication
                // it was resolved from. The extraction itself depends only on
                // the media table: a catalog change reuses it, keeping every
                // extracted file at the path identification already hashed.
                let viewer = match extraction.filter(|media| media.matches(&table)) {
                    Some(media) => media,
                    None => Arc::new(linux_viewer::Media::resolve(&snapshot, table)?),
                };
                let catalog_paths = Self::catalog_paths(&catalog, mode);
                let merged = Self::merge_media_paths(&catalog, &catalog_paths, &viewer.paths);
                let paths = Arc::new(merged);
                let rendered_catalog = Self::rendered_catalog_paths(&catalog, mode);
                let rendered = Arc::new(Self::merge_media_paths(
                    &catalog,
                    &rendered_catalog,
                    &viewer.paths,
                ));
                let resolved = ResolvedMedia {
                    audio: linux_audio::AudioMedia::owned(viewer.clone(), paths.clone()),
                    owner: viewer.clone(),
                    paths,
                    rendered,
                    viewer: Some(viewer),
                    stamp: (snapshot.doc_id, snapshot.revision),
                };
                let mut state = self.state.lock().unwrap();
                if state.snapshot.doc_id == snapshot.doc_id
                    && state.snapshot.revision == snapshot.revision
                    && state.catalog == catalog
                    && state.media_mode == mode
                    && resolved
                        .viewer
                        .as_ref()
                        .is_some_and(|viewer| viewer.matches(&state.table))
                {
                    state.extraction = resolved.viewer.clone();
                    state.media = Some(resolved.clone());
                    return Ok(resolved);
                }
            }
        }

        fn apply_gain_preview(&self, state: &State) {
            let document = state
                .gain
                .as_ref()
                .and_then(|gain| gain.preview_document(&state.snapshot.document))
                .unwrap_or_else(|| state.snapshot.document.clone());
            self.audio
                .preview_levels(document, linux_audio::AudioScope::new(&state.snapshot));
        }

        fn finish_gain_if_committed(state: &mut State) {
            if state.gain.as_ref().is_some_and(|gain| {
                gain.commit
                    .is_some_and(|revision| revision <= state.snapshot.document.revision())
            }) {
                state.gain = None;
            }
        }

        fn pause_locked(&self, state: &mut State) {
            if let Some(play) = state.playback.take() {
                self.audio.pause(play.run);
                self.activity.stop();
            }
        }

        fn scope_request(&self) -> Option<ScopeTap> {
            self.scope.lock().unwrap().request.clone()
        }

        /// The project's HDR view for output and Output scopes. Probing every
        /// presented frame would make the analysis cost part of playback even
        /// though its answer only changes with the document or a media file
        /// version; file versions are re-probed after the recheck interval.
        fn scope_hdr_view(
            &self,
            snapshot: &Snapshot,
            composition: &str,
            media: &Arc<pm_export::render::MediaPaths>,
        ) -> Option<crate::color::HdrView> {
            let stamp = (snapshot.doc_id, snapshot.revision);
            {
                let cached = self.scope_hdr.lock().unwrap();
                if let Some(cached) = cached.as_ref().filter(|cached| {
                    cached.stamp == stamp
                        && cached.composition == composition
                        && Arc::ptr_eq(&cached.media, media)
                        && cached.at.elapsed() < SCOPE_HDR_RECHECK
                }) {
                    return cached.view;
                }
            }
            let view = crate::color::HdrView::of(&snapshot.document, composition, media.as_ref());
            *self.scope_hdr.lock().unwrap() = Some(ScopeHdr {
                stamp,
                composition: composition.to_owned(),
                media: media.clone(),
                at: Instant::now(),
                view,
            });
            view
        }

        fn set_scopes(&self, tap: Option<ScopeTap>) {
            let mut scope = self.scope.lock().unwrap();
            scope.request = tap;
            scope.pending = None;
            let current = scope.request.clone();
            if let Some((_, tap)) = scope.tap.as_mut() {
                tap.retain(current.as_ref());
                tap.reset();
            }
        }

        /// Holds the floating-point frame a draw composited for analysis. The
        /// readback itself waits for the editor to accept the frame: a draw a
        /// seek or edit discards never reaches the scopes. Holds are validated
        /// under the scope lock, so a pending frame always matches the request
        /// that `set_scopes` atomically clears with it.
        fn hold_scope_frame(
            &self,
            time: Ticks,
            size: (u32, u32),
            texture: Arc<wgpu::Texture>,
            config: pm_render::scopes::ScopeConfig,
            frames: async_channel::Sender<crate::ScopeResult>,
        ) {
            let mut scope = self.scope.lock().unwrap();
            let wanted = scope
                .request
                .as_ref()
                .is_some_and(|(current_config, current_frames)| {
                    crate::scopes::same_settings(*current_config, config)
                        && current_frames.same_channel(&frames)
                });
            if wanted {
                scope.pending = Some(PendingScopeFrame {
                    time,
                    size,
                    texture,
                    config,
                    frames,
                });
            }
        }

        /// Records analysis for the frame the editor accepted. Encoding
        /// happens here, before later frames can be submitted on the same
        /// queue; only the map wait moves to the scope worker. A newer draw
        /// replaces the pending frame, so a late acceptance for a stale frame
        /// analyzes nothing.
        fn present_scope_frame(
            self: &Arc<Self>,
            generation: u64,
            device: &wgpu::Device,
            queue: &wgpu::Queue,
            time: Ticks,
            size: (u32, u32),
        ) {
            let wait = {
                let mut scope = self.scope.lock().unwrap();
                let accepted = scope
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.time == time && pending.size == size);
                if !accepted {
                    return;
                }
                let Some(pending) = scope.pending.take() else {
                    return;
                };
                if scope
                    .tap
                    .as_ref()
                    .is_none_or(|(used, _)| *used != generation)
                {
                    scope.tap = Some((generation, crate::scopes::Tap::new(device.clone())));
                }
                let Some((_, tap)) = scope.tap.as_mut() else {
                    return;
                };
                tap.frame_texture(
                    device,
                    queue,
                    &pending.texture,
                    pending.config,
                    &pending.frames,
                )
            };
            if let Some(wait) = wait {
                self.schedule_scope_flush(wait);
            }
        }

        /// Gives a frame that arrived inside the throttle interval its turn on
        /// a caller-driven runtime, where a paused viewer may draw no next frame.
        fn flush_scopes(self: &Arc<Self>) {
            let (generation, device, queue) = {
                let gpu = self.gpu.lock().unwrap();
                let Some((device, queue)) = gpu.1.clone() else {
                    return;
                };
                (gpu.0, device, queue)
            };
            let wait = {
                let mut scope = self.scope.lock().unwrap();
                if scope
                    .tap
                    .as_ref()
                    .is_some_and(|(used, _)| *used != generation)
                {
                    scope.tap = None;
                    return;
                }
                let current = scope.request.clone();
                let Some((_, tap)) = scope.tap.as_mut() else {
                    return;
                };
                tap.retain(current.as_ref());
                tap.flush(&device, &queue)
            };
            if let Some(wait) = wait {
                self.schedule_scope_flush(wait);
            }
        }

        fn schedule_scope_flush(self: &Arc<Self>, wait: Duration) {
            if self.scope_flush_scheduled.swap(true, Ordering::AcqRel) {
                return;
            }
            let inner = Arc::clone(self);
            std::thread::spawn(move || {
                std::thread::sleep(wait);
                inner.scope_flush_scheduled.store(false, Ordering::Release);
                inner.flush_scopes();
            });
        }

        fn retire(&self) {
            let mut state = self.state.lock().unwrap();
            if state.retired {
                return;
            }
            Self::refresh_time(&mut state, &self.audio, &self.activity);
            self.pause_locked(&mut state);
            state.retired = true;
            self.consumer.live.store(false, Ordering::Release);
            self.notify();
        }

        fn command(&self, command: TransportCommand) -> Result<()> {
            // Media extraction never happens under the state lock. When a
            // transport command needs media and the cache is cold, retry the
            // command after resolving it; a publication in between is simply
            // observed on the next pass.
            for _ in 0..8 {
                let mut state = self.state.lock().unwrap();
                ensure!(!state.retired, "viewer runtime is retired");
                Self::refresh_time(&mut state, &self.audio, &self.activity);
                let needs_media = matches!(
                    command,
                    TransportCommand::Play { .. } | TransportCommand::Grain { .. }
                );
                if needs_media && Self::cached_media(&state).is_none() {
                    drop(state);
                    self.resolve_media()?;
                    continue;
                }
                match command {
                    TransportCommand::Play { rate } => {
                        ensure!(rate.is_valid(), "invalid playback rate");
                        ensure!(rate.num != 0, "a zero-rate Play is Pause");
                        self.pause_locked(&mut state);
                        let media =
                            Self::cached_media(&state).context("viewer media is unavailable")?;
                        let time = Ticks::new(state.time_ticks).unwrap_or(Ticks::ZERO);
                        let run = self.audio.play(
                            state.snapshot.clone(),
                            media.audio,
                            time,
                            rate,
                            state.loop_range.map(|range| (range.start, range.end)),
                        );
                        state.playback = Some(Playback {
                            run,
                            rate,
                            started_ticks: state.time_ticks,
                            paths: media.paths.clone(),
                            fallback: None,
                        });
                        self.activity.start();
                    }
                    TransportCommand::Pause => self.pause_locked(&mut state),
                    TransportCommand::Seek { time, .. } => {
                        self.pause_locked(&mut state);
                        state.time_ticks = Self::quantize(&state, time.get());
                    }
                    TransportCommand::Step { frames } => {
                        self.pause_locked(&mut state);
                        let frame = state
                            .rate
                            .frame_of(state.time_ticks)
                            .saturating_add(i64::from(frames));
                        state.time_ticks = Self::quantize(
                            &state,
                            state.rate.frame_start(frame).unwrap_or(state.time_ticks),
                        );
                    }
                    TransportCommand::SetLoop { range } => {
                        state.loop_range = range.filter(|range| range.is_valid());
                        if let Some(play) = &state.playback {
                            self.audio.set_loop(
                                play.run,
                                state.loop_range.map(|range| (range.start, range.end)),
                            );
                        }
                    }
                    TransportCommand::AudioScrub { enabled } => {
                        state.audio_scrub = enabled;
                        self.audio.audio_scrub(enabled);
                    }
                    TransportCommand::Grain { time, .. } => {
                        if state.playback.is_none() && state.audio_scrub {
                            let media = Self::cached_media(&state)
                                .context("viewer media is unavailable")?;
                            self.audio.scrub(state.snapshot.clone(), media.audio, time);
                        }
                    }
                    TransportCommand::PlayAround { .. } => {
                        bail!("PlayAround is unsupported by the Linux runtime adapter")
                    }
                }
                Self::bump(&mut state);
                drop(state);
                self.notify();
                return Ok(());
            }
            bail!("viewer media changed while applying a transport command")
        }

        fn status(&self) -> ViewerStatus {
            let mut state = self.state.lock().unwrap();
            Self::refresh_time(&mut state, &self.audio, &self.activity);
            let playing = state.playback.is_some();
            let audio_time = state
                .playback
                .as_ref()
                .map(|play| self.audio.time(play.run));
            let starting = matches!(audio_time, Some(linux_audio::AudioTime::Starting));
            let effective_quality = self.quality_measure.lock().unwrap().scale(if playing {
                policy::Moment::Playing
            } else if state.skim.is_some() {
                policy::Moment::Scrub
            } else {
                policy::Moment::Paused
            });
            ViewerStatus {
                command_sequence: state.command_sequence,
                applied_sequence: state.applied_sequence,
                time: Ticks::new(state.time_ticks).unwrap_or(Ticks::ZERO),
                rate: state
                    .playback
                    .as_ref()
                    .map_or(PlaybackRate::STOPPED, |p| p.rate),
                playing,
                starting,
                audio_fallback: playing
                    && matches!(audio_time, Some(linux_audio::AudioTime::Unavailable)),
                effective_quality,
                presented: state.presented,
                error: state.error.clone(),
            }
        }
    }

    #[derive(Clone)]
    pub struct LinuxViewerRuntime {
        inner: Arc<Inner>,
    }

    impl LinuxViewerRuntime {
        fn new(
            id: ViewerId,
            request: ViewerRequest,
            gpu: Arc<Mutex<(u64, Option<(wgpu::Device, wgpu::Queue)>)>>,
            fonts: RenderFonts,
            audio: linux_audio::Audio,
            notifications: async_channel::Sender<()>,
            activity: Arc<ViewerActivity>,
            disk: crate::render_cache::DiskFrames,
        ) -> Result<Self> {
            let state = State {
                pane: crate::studio::Pane {
                    camera: Default::default(),
                    tier: crate::studio::Preview::Fast,
                },
                studio_frame: None,
                snapshot: request.snapshot,
                composition: request.composition,
                catalog: request.media,
                table: pm_kernel::project_io::MediaTable::default(),
                media_mode: MediaMode::Automatic,
                output: request.output,
                quality: policy::Quality::Auto,
                mastering: crate::color::Mastering::LinearP3,
                rate: request.rate,
                end: request.end,
                surface: request.surface,
                media: None,
                extraction: None,
                time_ticks: 0,
                skim: None,
                playback: None,
                loop_range: None,
                audio_scrub: false,
                gain: None,
                shown: true,
                retired: false,
                command_sequence: 0,
                applied_sequence: 0,
                presented: 0,
                error: None,
            };
            let inner = Arc::new(Inner {
                id,
                state: Mutex::new(state),
                preview: Mutex::new(None),
                capture: Mutex::new(None),
                quality_measure: Mutex::new(linux_viewer::PlaybackQuality::new(
                    policy::Quality::Auto,
                )),
                scope: Mutex::new(ScopeState {
                    request: None,
                    tap: None,
                    pending: None,
                }),
                scope_hdr: Mutex::new(None),
                scope_flush_scheduled: AtomicBool::new(false),
                gpu,
                fonts,
                audio,
                activity,
                notifications,
                consumer: Arc::new(Consumer {
                    live: AtomicBool::new(true),
                    latest: Mutex::new(Arc::new(crate::resources::ResourceSnapshot::default())),
                }),
                disk,
                cache_played: Mutex::new(None),
                cache_hits: AtomicU64::new(0),
            });
            Ok(Self { inner })
        }

        #[cfg(test)]
        pub(crate) fn consumer_resource_generation(&self) -> u64 {
            self.inner.consumer.latest().generation
        }

        #[cfg(test)]
        pub(crate) fn consumer_resource_definitions(&self) -> usize {
            self.inner.consumer.latest().definitions.len()
        }

        #[cfg(test)]
        pub(crate) fn cache_hits(&self) -> u64 {
            self.inner.cache_hits.load(Ordering::Relaxed)
        }
    }

    impl ViewerRuntime for LinuxViewerRuntime {
        fn published_revision(&self) -> Option<(u64, u64)> {
            let state = self.inner.state.lock().unwrap();
            (!state.retired).then_some((state.snapshot.doc_id, state.snapshot.revision))
        }

        fn id(&self) -> ViewerId {
            self.inner.id
        }

        fn retire(&self) -> Result<()> {
            self.inner.retire();
            Ok(())
        }

        fn publish(&self, published: &pm_kernel::Published) -> Result<()> {
            let mut state = self.inner.state.lock().unwrap();
            ensure!(!state.retired, "viewer runtime is retired");
            let changed = !published.media.shares_entries_with(&state.table);
            state.snapshot = published.snapshot.clone();
            state.table = published.media.clone();
            if changed {
                state.media = None;
            }
            let audio_update = if state.playback.is_some() && !changed {
                let snapshot = state.snapshot.clone();
                if let Some(media) = state.media.as_ref() {
                    Some((snapshot, media.audio.clone()))
                } else {
                    None
                }
            } else {
                None
            };
            Inner::bump(&mut state);
            Inner::finish_gain_if_committed(&mut state);
            self.inner.apply_gain_preview(&state);
            drop(state);
            if let Some((snapshot, media)) = audio_update {
                self.inner.audio.set_project(snapshot, media);
            }
            self.inner.notify();
            Ok(())
        }

        fn snapshot(&self, snapshot: Snapshot) -> Result<()> {
            let mut state = self.inner.state.lock().unwrap();
            ensure!(!state.retired, "viewer runtime is retired");
            state.snapshot = snapshot;
            Inner::bump(&mut state);
            drop(state);
            self.inner.notify();
            Ok(())
        }

        fn media(&self, media: MediaCatalog) -> Result<()> {
            for _ in 0..8 {
                let (snapshot, playback, loop_range) = {
                    let mut state = self.inner.state.lock().unwrap();
                    ensure!(!state.retired, "viewer runtime is retired");
                    if state.catalog == media {
                        return Ok(());
                    }
                    state.catalog = media.clone();
                    state.media = None;
                    Inner::bump(&mut state);
                    (
                        state.snapshot.clone(),
                        state.playback.clone(),
                        state.loop_range,
                    )
                };
                self.inner.notify();
                let Some(playback) = playback else {
                    return Ok(());
                };
                // The frame path re-resolves from the new catalog on its own;
                // the audio run does not. When the rendition change picks
                // different files it is restarted at the run's position, as a
                // media mode change is. Files that did not change keep their
                // run: a finished proxy of another clip is never audible.
                let resolved = self.inner.resolve_media()?;
                if resolved.paths.paths == playback.paths.paths {
                    return Ok(());
                }
                let mut state = self.inner.state.lock().unwrap();
                if state.catalog != media
                    || state.snapshot.doc_id != snapshot.doc_id
                    || state.snapshot.revision != snapshot.revision
                {
                    drop(state);
                    continue;
                }
                if state
                    .playback
                    .as_ref()
                    .is_some_and(|now| now.run == playback.run)
                {
                    Inner::refresh_time(&mut state, &self.inner.audio, &self.inner.activity);
                    if let Some(now) = state.playback.clone() {
                        self.inner.pause_locked(&mut state);
                        let time = Ticks::new(state.time_ticks).unwrap_or(Ticks::ZERO);
                        let run = self.inner.audio.play(
                            state.snapshot.clone(),
                            resolved.audio,
                            time,
                            now.rate,
                            loop_range.map(|range| (range.start, range.end)),
                        );
                        state.playback = Some(Playback {
                            run,
                            rate: now.rate,
                            started_ticks: state.time_ticks,
                            paths: resolved.paths.clone(),
                            fallback: None,
                        });
                        self.inner.activity.start();
                        Inner::bump(&mut state);
                    }
                }
                drop(state);
                self.inner.notify();
                return Ok(());
            }
            bail!("viewer media changed while applying its catalog")
        }

        fn media_mode(&self, mode: MediaMode) -> Result<()> {
            for _ in 0..8 {
                let (snapshot, playback, loop_range) = {
                    let mut state = self.inner.state.lock().unwrap();
                    ensure!(!state.retired, "viewer runtime is retired");
                    if state.media_mode == mode {
                        return Ok(());
                    }
                    Inner::refresh_time(&mut state, &self.inner.audio, &self.inner.activity);
                    state.media_mode = mode;
                    state.media = None;
                    let playback = state.playback.clone();
                    if playback.is_some() {
                        self.inner.pause_locked(&mut state);
                    }
                    Inner::bump(&mut state);
                    (state.snapshot.clone(), playback, state.loop_range)
                };
                self.inner.notify();
                let Some(playback) = playback else {
                    return Ok(());
                };
                let media = self.inner.resolve_media()?;
                let mut state = self.inner.state.lock().unwrap();
                if state.media_mode != mode
                    || state.snapshot.doc_id != snapshot.doc_id
                    || state.snapshot.revision != snapshot.revision
                {
                    drop(state);
                    continue;
                }
                // A command racing the mode change owns playback now; never
                // restart over it. Ordinarily the pause above leaves the run
                // free, so audio follows the newly selected files at the same
                // media time.
                if state.playback.is_none() {
                    let time = Ticks::new(state.time_ticks).unwrap_or(Ticks::ZERO);
                    let run = self.inner.audio.play(
                        state.snapshot.clone(),
                        media.audio,
                        time,
                        playback.rate,
                        loop_range.map(|range| (range.start, range.end)),
                    );
                    state.playback = Some(Playback {
                        run,
                        rate: playback.rate,
                        started_ticks: state.time_ticks,
                        paths: media.paths.clone(),
                        fallback: None,
                    });
                    self.inner.activity.start();
                    Inner::bump(&mut state);
                }
                drop(state);
                self.inner.notify();
                return Ok(());
            }
            bail!("viewer media changed while applying its media mode")
        }

        fn command(&self, command: TransportCommand) -> Result<()> {
            self.inner.command(command)
        }

        fn audio_gain_preview(&self, message: crate::audio::GainPreview) -> Result<()> {
            let mut state = self.inner.state.lock().unwrap();
            ensure!(!state.retired, "viewer runtime is retired");
            match message {
                crate::audio::GainPreview::Sample {
                    gesture,
                    base_revision,
                    commands,
                } => {
                    state.gain = Some(crate::audio::ActiveGain {
                        gesture,
                        base_revision,
                        commands,
                        commit: None,
                    });
                }
                crate::audio::GainPreview::Finish { gesture, revision } => {
                    if !state
                        .gain
                        .as_ref()
                        .is_some_and(|gain| gain.gesture == gesture)
                    {
                        return Ok(());
                    }
                    if revision.is_none() {
                        state.gain = None;
                    } else if let Some(gain) = state.gain.as_mut() {
                        gain.commit = revision;
                    }
                }
            }
            Inner::finish_gain_if_committed(&mut state);
            self.inner.apply_gain_preview(&state);
            Ok(())
        }

        fn skim(&self, time: Option<Ticks>, _input: f64) -> Result<()> {
            for _ in 0..8 {
                let mut state = self.inner.state.lock().unwrap();
                ensure!(!state.retired, "viewer runtime is retired");
                let needs_media = state.playback.is_none() && state.audio_scrub && time.is_some();
                if needs_media && Inner::cached_media(&state).is_none() {
                    drop(state);
                    self.inner.resolve_media()?;
                    continue;
                }
                state.skim = time.map(|time| {
                    Ticks::new(Inner::quantize(&state, time.get())).unwrap_or(Ticks::ZERO)
                });
                if needs_media {
                    if let Some(time) = state.skim {
                        let media =
                            Inner::cached_media(&state).context("viewer media is unavailable")?;
                        self.inner
                            .audio
                            .scrub(state.snapshot.clone(), media.audio, time);
                    }
                }
                Inner::bump(&mut state);
                drop(state);
                self.inner.notify();
                return Ok(());
            }
            bail!("viewer media changed while applying a skim")
        }

        fn scrub(&self, time: Ticks) -> Result<()> {
            self.inner.command(TransportCommand::Seek {
                time,
                mode: SeekMode::Exact,
            })
        }

        fn quality(&self, quality: policy::Quality) -> Result<()> {
            let mut state = self.inner.state.lock().unwrap();
            ensure!(!state.retired, "viewer runtime is retired");
            state.quality = quality;
            self.inner.quality_measure.lock().unwrap().set(quality);
            Inner::bump(&mut state);
            drop(state);
            self.inner.notify();
            Ok(())
        }

        fn output_mastering(&self, mastering: crate::color::Mastering) -> Result<()> {
            mastering.params()?;
            ensure!(
                !matches!(mastering, crate::color::Mastering::Edr),
                "EDR output is unsupported by the Linux viewer runtime"
            );
            let mut state = self.inner.state.lock().unwrap();
            ensure!(!state.retired, "viewer runtime is retired");
            // An attached surface presents through GPUI's 8-bit sRGB
            // swapchain: BT.2100-encoded pixels there are wrong output, not
            // HDR. Offscreen runtimes keep the seam for capture and tests
            // until a presenter can label the signal.
            ensure!(
                state.surface.is_none() || matches!(mastering, crate::color::Mastering::LinearP3),
                "encoded HDR mastering needs a presenter the attached Linux surface is not"
            );
            state.mastering = mastering;
            Inner::bump(&mut state);
            drop(state);
            self.inner.notify();
            Ok(())
        }

        fn set_shown(&self, shown: bool) -> Result<()> {
            let mut state = self.inner.state.lock().unwrap();
            ensure!(!state.retired, "viewer runtime is retired");
            state.shown = shown;
            Inner::bump(&mut state);
            Ok(())
        }

        fn overlays(
            &self,
            _stamp: policy::Stamp,
            _time: Ticks,
            geometry: OverlayGeometry,
        ) -> Result<()> {
            self.inner.live()?;
            if let Some(surface) = &self.inner.state.lock().unwrap().surface {
                surface.set_overlay(geometry.lines.clone(), geometry);
            }
            Ok(())
        }

        fn status(&self) -> ViewerStatus {
            self.inner.status()
        }

        fn capabilities(&self) -> ViewerCapabilities {
            ViewerCapabilities {
                atomic_replace: true,
                scopes: true,
                studio_navigation: true,
                caller_driven_frames: true,
                popout_retargeting: true,
                settled_frame_capture: true,
                ..ViewerCapabilities::default()
            }
        }

        fn scopes(&self, tap: Option<ScopeTap>) -> Result<()> {
            self.inner.live()?;
            self.inner.set_scopes(tap);
            Ok(())
        }

        fn scopes_presented(&self, time: Ticks, size: (u32, u32)) -> Result<()> {
            self.inner.live()?;
            let (generation, device, queue) = {
                let gpu = self.inner.gpu.lock().unwrap();
                let (device, queue) = gpu
                    .1
                    .clone()
                    .context("viewer runtime has no GPU surface device")?;
                (gpu.0, device, queue)
            };
            self.inner
                .present_scope_frame(generation, &device, &queue, time, size);
            Ok(())
        }

        fn capture_settled_frame(&self, request: SettledFrameRequest) -> Result<SettledFrame> {
            let deadline = Instant::now()
                .checked_add(request.timeout)
                .unwrap_or_else(Instant::now);
            request.validate()?;
            let time_left = |reason: &str| -> Result<Duration> {
                let left = deadline
                    .checked_duration_since(Instant::now())
                    .filter(|left| !left.is_zero());
                ensure!(
                    left.is_some(),
                    "timed out waiting for a settled frame: {reason}"
                );
                Ok(left.unwrap())
            };
            self.inner.capture_visible()?;
            let mut resolved = None;
            let (snapshot, mut media) = loop {
                time_left("media resolution did not finish")?;
                if resolved.is_none() {
                    resolved = Some(self.inner.resolve_media()?);
                    time_left("media resolution finished after the capture deadline")?;
                }
                let state = self.inner.state.lock().unwrap();
                let current = Inner::cached_media(&state);
                if current.as_ref().is_none_or(|cached| {
                    cached.stamp != resolved.as_ref().unwrap().stamp
                        || !Arc::ptr_eq(&cached.paths, &resolved.as_ref().unwrap().paths)
                }) {
                    resolved = None;
                    drop(state);
                    continue;
                }
                break (state.snapshot.clone(), resolved.clone().unwrap());
            };
            let (generation, device, queue) = {
                let gpu = self.inner.gpu.lock().unwrap();
                let (device, queue) = gpu
                    .1
                    .clone()
                    .context("viewer runtime has no GPU surface device")?;
                (gpu.0, device, queue)
            };
            let mut capture = self
                .inner
                .capture
                .try_lock()
                .map_err(|_| anyhow::anyhow!("another settled frame capture is in progress"))?;
            if capture.as_ref().is_none_or(|(used, _)| *used != generation) {
                *capture = Some((
                    generation,
                    linux_viewer::Preview::capture(device, queue, self.inner.fonts.sibling()),
                ));
                time_left("capture renderer setup finished after the capture deadline")?;
            }
            let preview = &mut capture.as_mut().unwrap().1;
            let mut pending = None;
            loop {
                self.inner.capture_visible()?;
                if let Some(reason) = pending.as_deref() {
                    time_left(reason)?;
                }
                if !media.paths.resolving.is_empty() {
                    let same_document = {
                        let state = self.inner.state.lock().unwrap();
                        (state.snapshot.doc_id, state.snapshot.revision)
                            == (snapshot.doc_id, snapshot.revision)
                    };
                    if same_document {
                        let refreshed = self.inner.resolve_media()?;
                        if refreshed.stamp == (snapshot.doc_id, snapshot.revision) {
                            media = refreshed;
                        }
                    }
                }
                let resources = self.inner.consumer.latest();
                let attempt = if media.paths.resolving.is_empty() {
                    preview.capture_frame_once(
                        &snapshot,
                        &media.paths,
                        &resources,
                        request.time,
                        request.size,
                        deadline,
                    )?
                } else {
                    linux_viewer::CaptureAttempt::Pending(format!(
                        "{} media paths are still resolving",
                        media.paths.resolving.len()
                    ))
                };
                match attempt {
                    linux_viewer::CaptureAttempt::Ready(image) => {
                        self.inner.capture_visible()?;
                        time_left("the frame arrived after the capture deadline")?;
                        let frame = SettledFrame {
                            time: request.time,
                            size: [image.width, image.height],
                            format: SettledPixelFormat::Srgb8RgbaPremultiplied,
                            pixels: image.rgba8,
                        };
                        frame.validate()?;
                        return Ok(frame);
                    }
                    linux_viewer::CaptureAttempt::Pending(reason) => {
                        let left = time_left(&reason)?;
                        pending = Some(reason);
                        std::thread::sleep(left.min(Duration::from_millis(10)));
                    }
                }
            }
        }

        fn studio_pane(&self, pane: crate::studio::Pane) -> Result<bool> {
            pane.camera.validate().map_err(anyhow::Error::msg)?;
            let mut state = self.inner.state.lock().unwrap();
            ensure!(!state.retired, "viewer runtime is retired");
            if state.pane == pane {
                return Ok(false);
            }
            state.pane = pane;
            Inner::bump(&mut state);
            drop(state);
            self.inner.notify();
            Ok(true)
        }

        fn studio_frame(&self) -> Option<StudioFrame> {
            let state = self.inner.state.lock().unwrap();
            state.studio_frame.clone().filter(|frame| {
                !state.retired
                    && frame.snapshot.doc_id == state.snapshot.doc_id
                    && frame.snapshot.document.edition() == state.snapshot.document.edition()
            })
        }

        fn estimate_studio_export(
            &self,
            size: pm_protocol::common::Size,
            frames: u64,
            scale: f32,
            cancel: &AtomicU64,
            epoch: u64,
        ) -> Result<crate::ExportEstimate> {
            // Keep one calibration across project windows. The interactive
            // preview lock is held only while copying its effect definitions.
            static CALIBRATION: Mutex<()> = Mutex::new(());
            let _slot = CALIBRATION.lock().unwrap();
            self.inner.live()?;
            ensure!(
                cancel.load(Ordering::Acquire) == epoch,
                "calibration cancelled"
            );
            let media = self.inner.resolve_media()?;
            let resources = self.inner.consumer.latest();
            let (snapshot, time) = {
                let state = self.inner.state.lock().unwrap();
                (
                    state.snapshot.clone(),
                    state
                        .studio_frame
                        .as_ref()
                        .map_or(Ticks::ZERO, |frame| frame.time),
                )
            };
            let scene = Inner::rendered_scene(
                &snapshot,
                &snapshot.render_comp(),
                &media.rendered,
                &resources,
            );
            let (device, queue) = self
                .inner
                .gpu
                .lock()
                .unwrap()
                .1
                .clone()
                .context("viewer has no GPU")?;
            let definitions = {
                let mut guard = self.inner.preview.lock().unwrap();
                let (_, preview) = guard.as_mut().context("waiting for a preview")?;
                preview.prewarm(&snapshot, &resources)?;
                preview.definitions()
            };
            let (wake, ready) = std::sync::mpsc::sync_channel(1);
            let mut calibration = crate::export_estimate::Calibration::new(
                device,
                queue,
                &scene,
                time,
                size,
                frames,
                scale,
                definitions,
                Some(&self.inner.fonts),
                wake,
            )
            .map_err(anyhow::Error::msg)?;
            loop {
                {
                    let state = self.inner.state.lock().unwrap();
                    ensure!(
                        !state.retired
                            && state.playback.is_none()
                            && state.snapshot.document.edition() == snapshot.document.edition()
                            && cancel.load(Ordering::Acquire) == epoch,
                        "calibration cancelled"
                    );
                }
                if !calibration.runnable() {
                    let _ = ready.recv_timeout(Duration::from_millis(50));
                    continue;
                }
                if let Some(estimate) = calibration
                    .advance(cancel, epoch)
                    .map_err(anyhow::Error::msg)?
                {
                    return Ok(estimate);
                }
            }
        }

        fn draw_studio(&self, frame: &StudioFrame) -> Result<ViewerTexture> {
            self.inner.live()?;
            let media = self.inner.resolve_media()?;
            let mut guard = self.inner.preview.lock().unwrap();
            let (_, preview) = guard.as_mut().context("waiting for the main viewer")?;
            let resources = self.inner.consumer.latest();
            let hdr = self.inner.scope_hdr_view(
                &frame.snapshot,
                &frame.snapshot.render_comp(),
                &media.paths,
            );
            let mastering = crate::color::Mastering::LinearP3;
            preview.pane = frame.pane.clone();
            let drawn = preview.frame(
                &frame.snapshot,
                &media.paths,
                &resources,
                frame.time,
                false,
                1.,
                crate::Channels::Rgb,
                hdr.map_or(mastering, |view| view.mastering(mastering)),
                hdr.and_then(|view| view.tone(mastering)),
                false,
                [frame.size.width, frame.size.height],
            )?;
            Ok(ViewerTexture::from_arc(drawn.texture))
        }

        fn pick_studio(&self, frame: &StudioFrame, uv: [f32; 2]) -> Result<crate::SurfaceReply> {
            self.inner.live()?;
            let media = self.inner.resolve_media()?;
            let mut guard = self.inner.preview.lock().unwrap();
            let (generation, preview) = guard.as_mut().context("no presented viewer frame")?;
            let hit = preview.pick(frame, &media.paths, &self.inner.consumer.latest(), uv)?;
            let state = self.inner.state.lock().unwrap();
            ensure!(
                !state.retired
                    && state.snapshot.doc_id == frame.snapshot.doc_id
                    && state.snapshot.revision == frame.snapshot.revision
                    && state.composition == frame.snapshot.render_comp(),
                "Studio scene changed while picking"
            );
            Ok(crate::SurfaceReply {
                stamp: policy::Stamp {
                    generation: *generation,
                    doc_id: frame.snapshot.doc_id,
                    revision: frame.snapshot.revision,
                    sequence: state.applied_sequence,
                },
                time: frame.time,
                hit,
            })
        }

        fn draw(&self, request: ViewerDrawRequest) -> Result<ViewerDraw> {
            self.inner.live()?;
            ensure!(
                self.inner.state.lock().unwrap().shown,
                "viewer runtime is hidden"
            );
            // Even a caller-driven still draw is GPU activity: a background
            // fill gives up its next band and starts its idle delay again.
            self.inner.activity.activity.touch();
            let mut media = None;
            let (
                snapshot,
                media,
                composition,
                time,
                playing,
                playing_rate,
                quality_scale,
                run,
                requested_mastering,
                pane,
            ) = loop {
                if media.is_none() {
                    media = Some(self.inner.resolve_media()?);
                }
                let mut state = self.inner.state.lock().unwrap();
                Inner::refresh_time(&mut state, &self.inner.audio, &self.inner.activity);
                let current = Inner::cached_media(&state);
                if current.as_ref().is_none_or(|cached| {
                    cached.stamp != media.as_ref().unwrap().stamp
                        || !Arc::ptr_eq(&cached.paths, &media.as_ref().unwrap().paths)
                }) {
                    media = None;
                    drop(state);
                    continue;
                }
                let media = media.clone().unwrap();
                let playing = state.playback.is_some();
                let moment = if playing {
                    policy::Moment::Playing
                } else if request.scrubbing || state.skim.is_some() {
                    policy::Moment::Scrub
                } else {
                    policy::Moment::Paused
                };
                let quality_scale = self.inner.quality_measure.lock().unwrap().scale(moment);
                let time = if playing {
                    state.time_ticks
                } else {
                    state.skim.map_or(state.time_ticks, |time| time.get())
                };
                let time = Inner::frame_time(&state, time);
                break (
                    request
                        .snapshot
                        .clone()
                        .unwrap_or_else(|| state.snapshot.clone()),
                    media,
                    state.composition.clone(),
                    time,
                    playing,
                    state.playback.as_ref().map(|play| play.rate),
                    quality_scale,
                    state.playback.as_ref().map(|play| play.run),
                    state.mastering,
                    state.pane.clone(),
                );
            };
            let frame_ms = {
                let state = self.inner.state.lock().unwrap();
                state.rate.den() as f64 * 1000. / state.rate.num() as f64
            };
            let (generation, device, queue) = {
                let gpu = self.inner.gpu.lock().unwrap();
                let (device, queue) = gpu
                    .1
                    .clone()
                    .context("viewer runtime has no GPU surface device")?;
                (gpu.0, device, queue)
            };
            let mut preview = self.inner.preview.lock().unwrap();
            if preview.as_ref().is_none_or(|(used, _)| *used != generation) {
                *preview = Some((
                    generation,
                    linux_viewer::Preview::new(
                        device.clone(),
                        queue.clone(),
                        self.inner.fonts.sibling(),
                    ),
                ));
            }
            let preview = &mut preview.as_mut().unwrap().1;
            let resources = self.inner.consumer.latest();
            let frame_time = Ticks::new(time).unwrap_or(Ticks::ZERO);
            let scene = Inner::rendered_scene(&snapshot, &composition, &media.rendered, &resources);
            let hdr_view = self
                .inner
                .scope_hdr_view(&snapshot, &composition, &media.paths);
            let output_mastering = hdr_view.map_or(requested_mastering, |view| {
                view.mastering(requested_mastering)
            });
            let output_tone = hdr_view.and_then(|view| view.tone(requested_mastering));
            let disk = &self.inner.disk;
            if let Ok((width, height)) =
                pm_export::render::composition_size(&snapshot.document, &composition)
            {
                disk.viewing(linux_viewer::preview_size(
                    width,
                    height,
                    request.presentation_size[0],
                    request.presentation_size[1],
                    quality_scale,
                ));
            }
            // Extensions that have not finished loading are not a fill's
            // source: their frames would miss effects. Font installation is
            // observed before the cache identity is compared, as on macOS.
            if !resources.pending {
                disk.observe(
                    &scene,
                    &resources.definitions,
                    None,
                    output_tone.map(|tone| format!("{tone:?}")),
                    Some(self.inner.fonts.generation()),
                    snapshot.doc_id,
                    frame_time,
                );
            }
            let patience = if playing {
                crate::render_cache::PATIENCE
            } else if request.scrubbing {
                Duration::ZERO
            } else {
                crate::render_cache::PAUSED_PATIENCE
            };
            let scope_request = self.inner.scope_request();
            // A disk-cache frame already carries `output_tone`; scopes must
            // read the pre-tone frame instead of applying or omitting tone
            // around an already-toned source. Fresh renders write both.
            // Render-cache frames are from the authored shot. A transient
            // camera or viewer preview tier must never inherit that picture.
            preview.pane = pane.clone();
            let cached = if pane.camera != crate::studio::ViewCamera::Active
                || disk.draws_studio(&scene)
                || resources.pending
                || (scope_request.is_some() && output_tone.is_some())
            {
                None
            } else {
                match disk.read_within(&scene, frame_time, patience) {
                    crate::render_cache::Read::Frame(size, pixels, _) => Some((size, pixels)),
                    _ => None,
                }
            };
            let preview_frame = match cached {
                Some((size, pixels)) => {
                    let frame = preview.cached_frame(
                        &pixels,
                        size.width,
                        size.height,
                        request.channels,
                        output_mastering,
                        request.presentation_size,
                    )?;
                    self.inner.cache_hits.fetch_add(1, Ordering::Relaxed);
                    frame
                }
                None => preview.frame(
                    &snapshot,
                    &media.paths,
                    &resources,
                    frame_time,
                    playing,
                    quality_scale,
                    request.channels,
                    output_mastering,
                    output_tone,
                    scope_request.is_some(),
                    request.presentation_size,
                )?,
            };
            if let Some((config, frames)) = scope_request {
                // The scope reads the same floating-point composition frame the
                // presentation pass composited. Output analysis applies the
                // project's delivery tone exactly as the macOS tap does.
                let mut config = config;
                if config.stage == pm_render::scopes::ScopeStage::Output && config.tone.is_none() {
                    config.tone = self
                        .inner
                        .scope_hdr_view(&snapshot, &snapshot.render_comp(), &media.paths)
                        .and_then(|view| {
                            pm_render::OutputTone::for_target(
                                view.source_peak,
                                view.mastering_peak,
                                config.signal == pm_render::scopes::ScopeSignal::Pq,
                            )
                        });
                }
                self.inner.hold_scope_frame(
                    frame_time,
                    request.presentation_size.into(),
                    preview_frame.source.clone(),
                    config,
                    frames,
                );
            }
            let cost = preview_frame.cost;
            let failure = preview_frame.failure.clone();
            let content_ms = frame_ms;
            let refresh_ms = 1000. / 60.;
            let quality_changed = {
                let mut measure = self.inner.quality_measure.lock().unwrap();
                if playing {
                    measure.measure_play_gpu(
                        cost.total_ms,
                        cost.gpu_ms,
                        content_ms,
                        run.unwrap_or(0),
                    )
                } else {
                    measure.measure_still(cost.total_ms, refresh_ms, quality_scale)
                }
            };
            // Frames skipped between two played frames at normal speed did
            // not play in real time. Background rendering uses those marks;
            // seeks and irregular rates are not drops.
            {
                let mut last = self.inner.cache_played.lock().unwrap();
                if playing && playing_rate == Some(PlaybackRate::NORMAL) {
                    if let Some((n, id)) = disk.frame_id(&scene, frame_time) {
                        if let Some(before) = last.replace(n)
                            && n > before + 1
                            && n - before <= 48
                        {
                            disk.dropped(before, (n, id));
                        }
                    } else {
                        *last = None;
                    }
                } else {
                    *last = None;
                }
            }
            let frame = ViewerFrame {
                time: frame_time,
                size: request.presentation_size.into(),
                texture: ViewerTexture::from_arc(
                    preview_frame.texture as Arc<dyn Any + Send + Sync>,
                ),
                mastering: output_mastering,
                cost_ms: cost.total_ms,
                gpu_ms: cost.gpu_ms,
                quality_scale,
                failure,
            };
            let mut state = self.inner.state.lock().unwrap();
            ensure!(!state.retired, "viewer runtime is retired");
            state.studio_frame = Some(StudioFrame {
                snapshot,
                pane,
                time: frame_time,
                size: pm_protocol::common::Size::new(
                    preview_frame.source.width(),
                    preview_frame.source.height(),
                ),
            });
            if let Some(surface) = &state.surface {
                surface.enqueue_present(frame.clone());
                state.presented = state.presented.saturating_add(1);
            }
            drop(state);
            Ok(ViewerDraw {
                frame,
                media: Some(ViewerMedia::owned(media.owner, media.paths)),
                quality_changed,
            })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::resources::{ResourceFeed, ResourceSnapshot};

        fn snapshot() -> Snapshot {
            let root = pm_model::json::parse(
                r#"{"id":"P","compId":"C","w":32,"h":32,"fps":30,"dur":1,"layers":[],"comps":{},"assets":{},"params":{}}"#,
            )
            .unwrap();
            Snapshot {
                #[cfg(feature = "kernel")]
                extension_bundle: Default::default(),
                doc_id: 1,
                revision: 1,
                document: Arc::new(pm_model::Document::new(Some(root), 1)),
            }
        }

        fn solid_snapshot() -> Snapshot {
            let root = pm_model::json::parse(
                r##"{"id":"P","name":"P","compId":"C","compName":"C","w":16,"h":16,"fps":30,"dur":1,"bg":"#000000",
                "layers":[{"id":"red","type":"solid","name":"red","from":0,"dur":1,"on":true,"solo":false,"mblur":false,
                "p":{"position.x":{"v":0,"kf":[]},"position.y":{"v":0,"kf":[]},"anchor.x":{"v":0,"kf":[]},"anchor.y":{"v":0,"kf":[]},"scale.x":{"v":100,"kf":[]},"scale.y":{"v":100,"kf":[]},"rotation":{"v":0,"kf":[]},"opacity":{"v":100,"kf":[]}},
                "fx":[],"masks":[],"d":{"color":"#FF0000","w":16,"h":16}}],
                "comps":{},"assets":{},"markers":[],"work":[0,1],"params":{}}"##,
            )
            .unwrap();
            Snapshot {
                #[cfg(feature = "kernel")]
                extension_bundle: Default::default(),
                doc_id: 1,
                revision: 1,
                document: Arc::new(pm_model::Document::new(
                    Some(pm_model::canonical::canonical_project(root)),
                    1,
                )),
            }
        }

        fn blue_solid_snapshot_revision_two() -> Snapshot {
            let root = pm_model::json::parse(
                r##"{"id":"P","name":"P","compId":"C","compName":"C","w":16,"h":16,"fps":30,"dur":1,"bg":"#000000",
                "layers":[{"id":"blue","type":"solid","name":"blue","from":0,"dur":1,"on":true,"solo":false,"mblur":false,
                "p":{"position.x":{"v":0,"kf":[]},"position.y":{"v":0,"kf":[]},"anchor.x":{"v":0,"kf":[]},"anchor.y":{"v":0,"kf":[]},"scale.x":{"v":100,"kf":[]},"scale.y":{"v":100,"kf":[]},"rotation":{"v":0,"kf":[]},"opacity":{"v":100,"kf":[]}},
                "fx":[],"masks":[],"d":{"color":"#0000FF","w":16,"h":16}}],
                "comps":{},"assets":{},"markers":[],"work":[0,1],"params":{}}"##,
            )
            .unwrap();
            Snapshot {
                #[cfg(feature = "kernel")]
                extension_bundle: Default::default(),
                doc_id: 1,
                revision: 2,
                document: Arc::new(pm_model::Document::new(
                    Some(pm_model::canonical::canonical_project(root)),
                    2,
                )),
            }
        }

        fn hdr_solid_snapshot() -> Snapshot {
            let root = pm_model::json::parse(
                r##"{"id":"P","name":"P","color":{"mode":"hdr","masteringPeak":1000},"colorDepth":32,"compId":"C","compName":"C","w":16,"h":16,"fps":30,"dur":1,"bg":"#000000",
                "layers":[{"id":"white","type":"solid","name":"white","from":0,"dur":1,"on":true,"solo":false,"mblur":false,
                "p":{"position.x":{"v":0,"kf":[],"expr":null},"position.y":{"v":0,"kf":[],"expr":null},"anchor.x":{"v":0,"kf":[],"expr":null},"anchor.y":{"v":0,"kf":[],"expr":null},"scale.x":{"v":100,"kf":[],"expr":null},"scale.y":{"v":100,"kf":[],"expr":null},"rotation":{"v":0,"kf":[],"expr":null},"opacity":{"v":100,"kf":[],"expr":null}},
                "fx":[],"masks":[],"d":{"color":"#FFFFFF","w":16,"h":16}}],
                "comps":{},"assets":{},"markers":[],"work":[0,1],"params":{}}"##,
            )
            .unwrap();
            Snapshot {
                #[cfg(feature = "kernel")]
                extension_bundle: Default::default(),
                doc_id: 1,
                revision: 1,
                document: Arc::new(pm_model::Document::new(
                    Some(pm_model::canonical::canonical_project(root)),
                    1,
                )),
            }
        }

        fn image_snapshot() -> Snapshot {
            let root = pm_model::json::parse(
                r##"{"id":"P","name":"P","compId":"C","compName":"C","w":16,"h":16,"fps":30,"dur":1,"bg":"#000000",
                "layers":[{"id":"i","type":"image","name":"image","from":0,"dur":1,"on":true,"solo":false,"mblur":false,
                "p":{"position.x":{"v":8,"kf":[]},"position.y":{"v":8,"kf":[]},"anchor.x":{"v":0,"kf":[]},"anchor.y":{"v":0,"kf":[]},"scale.x":{"v":100,"kf":[]},"scale.y":{"v":100,"kf":[]},"rotation":{"v":0,"kf":[]},"opacity":{"v":100,"kf":[]}},
                "fx":[],"masks":[],"d":{"asset":"pic","fit":"stretch","w":16,"h":16}}],
                "comps":{},"assets":{"pic":{"id":"pic","type":"image","name":"image","w":16,"h":16,"dur":0}},"markers":[],"work":[0,1],"params":{}}"##,
            )
            .unwrap();
            Snapshot {
                #[cfg(feature = "kernel")]
                extension_bundle: Default::default(),
                doc_id: 1,
                revision: 1,
                document: Arc::new(pm_model::Document::new(
                    Some(pm_model::canonical::canonical_project(root)),
                    1,
                )),
            }
        }

        fn capture(
            runtime: &dyn ViewerRuntime,
            size: [u32; 2],
            timeout: Duration,
        ) -> Result<SettledFrame> {
            runtime.capture_settled_frame(SettledFrameRequest {
                time: Ticks::ZERO,
                size,
                timeout,
            })
        }

        fn request(snapshot: Snapshot) -> ViewerRequest {
            ViewerRequest {
                composition: snapshot.render_comp(),
                snapshot,
                media: MediaCatalog::default(),
                output: policy::Output {
                    width: 16,
                    height: 16,
                    display: 60,
                    headroom: 1.,
                    crop: None,
                },
                surface: None,
                rate: pm_time::Rate::FPS_30,
                end: Some(pm_protocol::common::TICKS_PER_SECOND),
                audio: true,
            }
        }

        fn host() -> (pm_gpu::test_admission::Guard, LinuxEngineHost) {
            let gpu_slot = pm_gpu::test_admission::acquire();
            let gpu = pm_gpu::Gpu::new("pm-engine-service runtime test").unwrap();
            let host = LinuxEngineHost::new(
                gpu.device.clone(),
                gpu.queue.clone(),
                RenderFonts::new(pm_text::host::FontBroker::new()),
            )
            .unwrap();
            (gpu_slot, host)
        }

        fn assert_send_sync<T: Send + Sync>() {}

        fn media_paths(
            paths: &[(&str, &str)],
            originals: &[(&str, &str)],
        ) -> pm_export::render::MediaPaths {
            pm_export::render::MediaPaths {
                paths: paths
                    .iter()
                    .map(|(asset, path)| ((*asset).to_owned(), std::path::PathBuf::from(path)))
                    .collect(),
                originals: originals
                    .iter()
                    .map(|(asset, path)| ((*asset).to_owned(), std::path::PathBuf::from(path)))
                    .collect(),
                ..Default::default()
            }
        }

        #[test]
        fn viewer_media_modes_select_renditions_originals_and_proxy_only() {
            let mut catalog = MediaCatalog::default();
            catalog
                .originals
                .insert("a".into(), std::path::PathBuf::from("original.mov"));
            catalog
                .proxies
                .insert("a".into(), std::path::PathBuf::from("proxy.mov"));
            catalog
                .optimized
                .insert("a".into(), std::path::PathBuf::from("optimized.mov"));

            assert_eq!(
                catalog.viewer_paths(MediaMode::Automatic)["a"],
                std::path::PathBuf::from("optimized.mov")
            );
            catalog.automatic_proxies.insert("a".into());
            assert_eq!(
                catalog.viewer_paths(MediaMode::Automatic)["a"],
                std::path::PathBuf::from("proxy.mov")
            );
            assert_eq!(
                catalog.viewer_paths(MediaMode::ProxyPreferred)["a"],
                std::path::PathBuf::from("proxy.mov")
            );
            assert_eq!(
                catalog.viewer_paths(MediaMode::Originals)["a"],
                std::path::PathBuf::from("original.mov")
            );
            assert_eq!(
                catalog.viewer_paths(MediaMode::ProxyOnly)["a"],
                std::path::PathBuf::from("proxy.mov")
            );

            catalog.play_original.insert("a".into());
            for mode in [
                MediaMode::Automatic,
                MediaMode::Originals,
                MediaMode::ProxyPreferred,
                MediaMode::ProxyOnly,
            ] {
                assert_eq!(
                    catalog.viewer_paths(mode)["a"],
                    std::path::PathBuf::from("original.mov"),
                    "Always Play Original wins in {mode:?}"
                );
            }

            catalog.play_original.clear();
            catalog.proxies.clear();
            assert!(
                !catalog.viewer_paths(MediaMode::ProxyOnly).contains_key("a"),
                "Proxy Only never falls back to the original"
            );
            assert_eq!(
                catalog.viewer_paths(MediaMode::ProxyPreferred)["a"],
                std::path::PathBuf::from("optimized.mov"),
                "Proxy Preferred falls back through optimized media to the original"
            );
        }

        #[test]
        fn embedded_extraction_reuse_follows_media_entry_identity() {
            // resolve_media reuses its extraction only while the media table
            // shares entry storage, so identification always hashes a stable
            // path instead of looping on fresh temporary files.
            use pm_kernel::project_io::{MediaEntry, MediaSource, MediaTable};
            let entry = |length: u64| MediaEntry {
                id: "e".into(),
                media_type: "video/mp4".into(),
                revision: "r".into(),
                source: MediaSource::File {
                    path: "media.mov".into(),
                    length,
                    sha256: None,
                },
            };
            let table = MediaTable::default();
            let mut with_media = table.clone();
            with_media.insert(entry(10));
            let cloned = with_media.clone();
            assert!(
                with_media.shares_entries_with(&cloned),
                "a clone shares entry storage: the extraction is reused"
            );
            let mut edited = with_media.clone();
            edited.insert(entry(11));
            assert!(
                !with_media.shares_entries_with(&edited),
                "any entry change replaces the storage: the extraction is redone"
            );
        }

        #[test]
        fn kernel_media_merge_keeps_rendition_choice_and_proxy_only_offline() {
            let mut catalog = MediaCatalog::default();
            catalog
                .originals
                .insert("a".into(), std::path::PathBuf::from("original.mov"));
            catalog
                .proxies
                .insert("a".into(), std::path::PathBuf::from("proxy.mov"));
            let viewer = media_paths(&[("a", "kernel-original.mov")], &[]);

            let chosen = catalog.viewer_paths(MediaMode::ProxyPreferred);
            let catalog_paths = pm_export::render::MediaPaths {
                originals: catalog.copied(&chosen),
                paths: chosen,
                ..Default::default()
            };
            let merged = Inner::merge_media_paths(&catalog, &catalog_paths, &viewer);
            assert_eq!(merged.paths["a"], std::path::PathBuf::from("proxy.mov"));
            assert_eq!(
                merged.originals["a"],
                std::path::PathBuf::from("kernel-original.mov"),
                "the kernel's materialized original remains the copy's original"
            );

            catalog.proxies.clear();
            let chosen = catalog.viewer_paths(MediaMode::ProxyOnly);
            let catalog_paths = pm_export::render::MediaPaths {
                originals: catalog.copied(&chosen),
                paths: chosen,
                ..Default::default()
            };
            let merged = Inner::merge_media_paths(&catalog, &catalog_paths, &viewer);
            assert!(
                !merged.paths.contains_key("a"),
                "Proxy Only does not re-add the kernel original"
            );
            assert_eq!(
                merged.originals["a"],
                std::path::PathBuf::from("kernel-original.mov")
            );

            catalog.originals.clear();
            catalog
                .proxies
                .insert("a".into(), std::path::PathBuf::from("proxy.mov"));
            let chosen = catalog.viewer_paths(MediaMode::ProxyPreferred);
            let catalog_paths = pm_export::render::MediaPaths {
                originals: catalog.copied(&chosen),
                paths: chosen,
                ..Default::default()
            };
            let merged = Inner::merge_media_paths(&catalog, &catalog_paths, &viewer);
            assert_eq!(
                merged.paths["a"],
                std::path::PathBuf::from("proxy.mov"),
                "an embedded asset's proxy is not overwritten by its extracted original"
            );
            assert_eq!(
                merged.originals["a"],
                std::path::PathBuf::from("kernel-original.mov")
            );
        }

        fn receive_scope(
            receiver: &async_channel::Receiver<crate::ScopeResult>,
        ) -> pm_render::scopes::ScopeFrame {
            for _ in 0..200 {
                if let Ok(result) = receiver.try_recv() {
                    return result.unwrap();
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("scope analysis did not arrive");
        }

        fn scope_draw(runtime: &Arc<LinuxViewerRuntime>) -> ViewerFrame {
            runtime
                .draw(ViewerDrawRequest {
                    snapshot: None,
                    presentation_size: [16, 16],
                    channels: crate::Channels::Rgb,
                    scrubbing: false,
                })
                .unwrap()
                .frame
        }

        /// The editor's half of the scope contract: analysis is submitted only
        /// for a frame presentation accepted.
        fn accept_scope_draw(runtime: &Arc<LinuxViewerRuntime>, frame: &ViewerFrame) {
            runtime.scopes_presented(frame.time, frame.size).unwrap();
        }

        fn write_png(path: &std::path::Path, width: u32, height: u32, pixels: &[[u8; 4]]) {
            let mut png = vec![];
            {
                let mut encoder = png::Encoder::new(&mut png, width, height);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                let mut writer = encoder.write_header().unwrap();
                let bytes = pixels.iter().flatten().copied().collect::<Vec<_>>();
                writer.write_image_data(&bytes).unwrap();
            }
            std::fs::write(path, png).unwrap();
        }

        fn image_scope_frame(pixels: &[[u8; 4]]) -> pm_render::scopes::ScopeFrame {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("fixture.png");
            write_png(&path, 16, 16, pixels);
            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let mut initial = request(image_snapshot());
            initial.media.originals.insert("pic".into(), path);
            let (_id, runtime) = host.open(initial, &feed).unwrap();
            let config = pm_render::scopes::ScopeConfig {
                columns: 16,
                levels: 16,
                vector_bins: 15,
                ..pm_render::scopes::ScopeConfig::PANEL
            };
            let (frames, inbox) = async_channel::bounded(1);
            runtime.scopes(Some((config, frames))).unwrap();
            accept_scope_draw(&runtime, &scope_draw(&runtime));
            receive_scope(&inbox)
        }

        fn assert_reference_scopes(
            frame: &pm_render::scopes::ScopeFrame,
            pixels: &[[u8; 4]],
            fixture: &str,
        ) {
            let rgb = pixels
                .iter()
                .map(|pixel| {
                    [
                        f64::from(pixel[0]) / 255.,
                        f64::from(pixel[1]) / 255.,
                        f64::from(pixel[2]) / 255.,
                    ]
                })
                .collect::<Vec<_>>();
            let reference = pm_color::scopes::compute(
                &rgb,
                16,
                16,
                pm_color::scopes::ScopeConfig {
                    columns: 16,
                    levels: 16,
                    vector_bins: 15,
                    ..pm_color::scopes::ScopeConfig::default()
                },
            )
            .unwrap();
            let bins = |actual: &[u32], expected: &[u64], name: &str| {
                assert_eq!(
                    actual,
                    expected
                        .iter()
                        .map(|count| *count as u32)
                        .collect::<Vec<_>>(),
                    "{fixture} {name}"
                );
            };
            assert_eq!(frame.pixels, 256, "{fixture} pixels");
            assert_eq!(frame.invalid, 0, "{fixture} invalid");
            assert_eq!(frame.under, 0, "{fixture} under");
            assert_eq!(frame.over, 0, "{fixture} over");
            assert_eq!(
                frame.outside, reference.vector_outside as u32,
                "{fixture} vectorscope outside"
            );
            bins(
                &frame.luma_histogram,
                &reference.luma_histogram.bins,
                "luma",
            );
            for channel in 0..3 {
                bins(
                    &frame.histogram[channel],
                    &reference.histogram[channel].bins,
                    &format!("histogram channel {channel}"),
                );
                bins(
                    &frame.parade[channel],
                    &reference.parade[channel],
                    &format!("parade channel {channel}"),
                );
            }
            bins(&frame.waveform, &reference.waveform, "waveform");
            bins(&frame.vectorscope, &reference.vectorscope, "vectorscope");
        }

        fn gray_ramp_pixels() -> Vec<[u8; 4]> {
            (0..16)
                .flat_map(|_| {
                    (0..16).map(|x| {
                        let value = x * 17;
                        [value, value, value, 255]
                    })
                })
                .collect()
        }

        fn colour_bars_pixels() -> Vec<[u8; 4]> {
            let bars = [
                [255, 255, 255, 255],
                [191, 191, 0, 255],
                [0, 191, 191, 255],
                [0, 191, 0, 255],
                [191, 0, 191, 255],
                [191, 0, 0, 255],
                [0, 0, 191, 255],
                [0, 0, 0, 255],
            ];
            (0..16).flat_map(|_| (0..16).map(|x| bars[x / 2])).collect()
        }

        #[test]
        fn linux_runtime_state_machine_orders_commands_and_draws_offscreen() {
            assert_send_sync::<LinuxViewerRuntime>();
            assert_send_sync::<ViewerTexture>();
            assert_send_sync::<ViewerFrame>();

            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let mut opening = request(snapshot());
            opening.surface = Some(Arc::new(NullViewerSurface));
            let (_id, runtime) = host.open(opening, &feed).unwrap();
            let initial = runtime.status();
            assert_eq!(initial.presented, 0);
            assert_eq!(initial.command_sequence, initial.applied_sequence);

            runtime
                .command(TransportCommand::Step { frames: 1 })
                .unwrap();
            let stepped = runtime.status();
            assert_eq!(stepped.command_sequence, initial.command_sequence + 1);
            assert_eq!(stepped.applied_sequence, stepped.command_sequence);
            assert_eq!(
                stepped.time.get(),
                pm_time::Rate::FPS_30.exact_frame_ticks().unwrap()
            );

            runtime
                .command(TransportCommand::Play {
                    rate: PlaybackRate::NORMAL,
                })
                .unwrap();
            let playing = runtime.status();
            assert!(playing.playing);
            assert_eq!(playing.rate, PlaybackRate::NORMAL);
            assert_eq!(playing.applied_sequence, playing.command_sequence);
            assert!(
                host.export_activity().busy(),
                "viewer playback holds the shared activity pro-media reads"
            );
            runtime.command(TransportCommand::Pause).unwrap();
            let paused = runtime.status();
            assert!(!paused.playing);
            assert!(!host.export_activity().busy());
            assert_eq!(paused.rate, PlaybackRate::STOPPED);
            assert_eq!(paused.applied_sequence, paused.command_sequence);

            // The compatibility draw is run on an engine worker in the shell.
            // Running it on a plain thread here is the compile-time and runtime
            // assertion that no GPUI/main-thread object is part of the path.
            let drawn = runtime
                .draw(ViewerDrawRequest {
                    snapshot: None,
                    presentation_size: [16, 16],
                    channels: crate::Channels::Rgb,
                    scrubbing: false,
                })
                .unwrap();
            assert!(drawn.frame.texture.get::<wgpu::Texture>().is_some());
            assert_eq!(drawn.frame.size, (16, 16));
            assert!(drawn.frame.failure.is_none());
            assert_eq!(runtime.status().presented, 1);
            // NVIDIA's Vulkan driver compiles pipelines on its own worker even
            // after the queue is idle; tearing the device down while that worker
            // is still finishing crashes the driver, not the runtime. Let the
            // small offscreen compilation drain before testing teardown too.
            std::thread::sleep(std::time::Duration::from_secs(2));
        }

        #[test]
        fn the_cache_scene_uses_the_viewers_current_rendition_and_resource_pins() {
            let snapshot = solid_snapshot();
            let composition = snapshot.render_comp();
            let original = std::path::PathBuf::from("original.mov");
            let proxy = std::path::PathBuf::from("proxy.mov");
            let mut paths = pm_export::render::MediaPaths::default();
            paths.insert("asset", proxy.clone());
            paths.originals.insert("asset".into(), original.clone());
            let resources = ResourceSnapshot::default();
            let scene = Inner::rendered_scene(&snapshot, &composition, &paths, &resources);
            assert_eq!(scene.media.paths["asset"], proxy);
            assert_eq!(scene.media.originals["asset"], original);
            let changed = ResourceSnapshot {
                generation: 2,
                ..resources
            };
            assert_ne!(
                Inner::rendered_scene(&snapshot, &composition, &paths, &changed).content,
                scene.content,
                "a resource-pin change reobserves the cache identity"
            );
            let mut original_paths = paths.clone();
            original_paths.insert("asset", original);
            assert_ne!(
                Inner::rendered_scene(
                    &snapshot,
                    &composition,
                    &original_paths,
                    &ResourceSnapshot::default(),
                )
                .content,
                scene.content,
                "a rendition change reobserves the cache identity"
            );
        }

        #[test]
        fn playback_reads_the_disk_cache_only_for_current_inputs() {
            let (_gpu, mut host) = host();
            let disk = crate::render_cache::DiskFrames::default();
            let dir = tempfile::tempdir().unwrap();
            disk.set_storage(Some((dir.path().join("frames"), 1 << 30)))
                .unwrap();
            host.share_render_cache(disk.clone());
            let snapshot = solid_snapshot();
            let composition = snapshot.render_comp();
            let scene = Inner::rendered_scene(
                &snapshot,
                &composition,
                &pm_export::render::MediaPaths::default(),
                &ResourceSnapshot::default(),
            );
            disk.observe(
                &scene,
                &[],
                None,
                None,
                Some(host.fonts.generation()),
                snapshot.doc_id,
                Ticks::ZERO,
            );
            disk.test_ready();
            for frame in 0..30 {
                disk.test_put(frame, 0.25);
            }
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let (_id, runtime) = host.open(request(snapshot.clone()), &feed).unwrap();
            scope_draw(&runtime);
            assert_eq!(runtime.cache_hits(), 1, "a paused frame reads the cache");
            feed.publish(Arc::new(ResourceSnapshot {
                pending: true,
                ..ResourceSnapshot::default()
            }))
            .unwrap();
            scope_draw(&runtime);
            assert_eq!(
                runtime.cache_hits(),
                1,
                "extensions still loading never validate a rendered frame"
            );
            feed.publish(Arc::new(ResourceSnapshot::default())).unwrap();
            scope_draw(&runtime);
            assert_eq!(runtime.cache_hits(), 2, "the settled frame reads the cache");

            runtime
                .command(TransportCommand::Play {
                    rate: PlaybackRate::NORMAL,
                })
                .unwrap();
            let frame_ticks = pm_time::Rate::FPS_30.exact_frame_ticks().unwrap();
            let start = Instant::now();
            let continuous = loop {
                let time = runtime.status().time.get();
                if time > 0 && time % frame_ticks != 0 {
                    break time;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(2),
                    "playback never ran on a continuous clock"
                );
                std::thread::sleep(Duration::from_millis(1));
            };
            assert!(
                continuous < frame_ticks * 30,
                "the test playback ran past its cached frames"
            );
            scope_draw(&runtime);
            assert_eq!(
                runtime.cache_hits(),
                3,
                "playback reads the frame containing its continuous transport time"
            );
            runtime.command(TransportCommand::Pause).unwrap();

            let edited = blue_solid_snapshot_revision_two();
            let edited_scene = Inner::rendered_scene(
                &edited,
                &composition,
                &pm_export::render::MediaPaths::default(),
                &ResourceSnapshot::default(),
            );
            runtime.snapshot(edited.clone()).unwrap();
            scope_draw(&runtime);
            assert_eq!(
                runtime.cache_hits(),
                3,
                "a new revision never reads the prior revision's frame"
            );
            let comp = edited.render_comp();
            let start = Instant::now();
            while !disk.observed(crate::render_cache::Observation {
                doc_id: edited.doc_id,
                revision: edited.revision,
                comp: &comp,
                definitions: &[],
            }) {
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "the edited composition was never fingerprinted"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                disk.stored_frame(&edited_scene, Ticks::ZERO).is_none(),
                "the prior frame is not current after the edit"
            );
            scope_draw(&runtime);
            assert_eq!(runtime.cache_hits(), 3);
            std::thread::sleep(std::time::Duration::from_secs(2));
        }

        #[test]
        fn cancelling_a_gain_preview_clears_it_instead_of_reapplying_it() {
            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let (_id, runtime) = host.open(request(snapshot()), &feed).unwrap();
            let gesture = crate::audio::GainPreview::gesture();
            runtime
                .audio_gain_preview(crate::audio::GainPreview::Sample {
                    gesture,
                    base_revision: None,
                    commands: Vec::new(),
                })
                .unwrap();
            assert!(runtime.inner.state.lock().unwrap().gain.is_some());

            runtime
                .audio_gain_preview(crate::audio::GainPreview::Finish {
                    gesture,
                    revision: None,
                })
                .unwrap();
            assert!(
                runtime.inner.state.lock().unwrap().gain.is_none(),
                "a cancelled gesture must not keep its sampled gain preview active"
            );
        }

        #[test]
        fn hidden_linux_runtime_refuses_caller_driven_frames_until_shown() {
            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let (_id, runtime) = host.open(request(snapshot()), &feed).unwrap();
            let draw = || {
                runtime.draw(ViewerDrawRequest {
                    snapshot: None,
                    presentation_size: [16, 16],
                    channels: crate::Channels::Rgb,
                    scrubbing: false,
                })
            };
            runtime.set_shown(false).unwrap();
            assert!(
                draw()
                    .unwrap_err()
                    .to_string()
                    .contains("viewer runtime is hidden")
            );
            assert!(
                capture(runtime.as_ref(), [16, 16], Duration::from_millis(20))
                    .unwrap_err()
                    .to_string()
                    .contains("hidden")
            );
            runtime.set_shown(true).unwrap();
            assert!(
                draw().is_ok(),
                "showing the runtime resumes the caller-driven frame path"
            );
            std::thread::sleep(std::time::Duration::from_secs(2));
        }

        #[test]
        fn linux_scopes_count_reference_values_from_the_presented_frame() {
            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let (_id, runtime) = host.open(request(solid_snapshot()), &feed).unwrap();
            assert!(runtime.capabilities().scopes);
            let config = pm_render::scopes::ScopeConfig {
                columns: 16,
                levels: 64,
                vector_bins: 64,
                ..pm_render::scopes::ScopeConfig::PANEL
            };
            let (frames, inbox) = async_channel::bounded(1);
            runtime.scopes(Some((config, frames))).unwrap();
            accept_scope_draw(&runtime, &scope_draw(&runtime));
            let frame = receive_scope(&inbox);

            assert_eq!(frame.pixels, 256);
            assert_eq!(frame.invalid, 0);
            assert_eq!(frame.under, 0);
            assert_eq!(frame.over, 0);
            assert_eq!(frame.outside, 0);
            // The solid fixture is display-encoded red. Rec. 709 luma is
            // 0.2126, which lands in bin 13 of the 64 display levels.
            assert_eq!(frame.luma_histogram[13], 256);
            assert_eq!(
                frame
                    .luma_histogram
                    .iter()
                    .filter(|count| **count != 0)
                    .count(),
                1
            );
            assert_eq!(frame.histogram[0][63], 256);
            assert_eq!(frame.histogram[1][0], 256);
            assert_eq!(frame.histogram[2][0], 256);
            for column in 0..16 {
                assert_eq!(frame.waveform[13 * 16 + column], 16, "column {column}");
                assert_eq!(frame.parade[0][63 * 16 + column], 16, "red column {column}");
                assert_eq!(frame.parade[1][column], 16, "green column {column}");
                assert_eq!(frame.parade[2][column], 16, "blue column {column}");
            }
            // Pure red is Cb -0.1146 / Cr +0.5 in analog units. At 64 bins
            // that is row 24 in the green axis and the last blue-red bin.
            assert_eq!(frame.vectorscope[63 * 64 + 24], 256);
            std::thread::sleep(Duration::from_secs(2));
        }

        #[test]
        fn linux_scopes_count_reference_values_from_gray_ramp_and_colour_bars() {
            for (fixture, pixels) in [
                ("gray ramp", gray_ramp_pixels()),
                ("colour bars", colour_bars_pixels()),
            ] {
                let frame = image_scope_frame(&pixels);
                assert_reference_scopes(&frame, &pixels, fixture);
            }
            // See the teardown note in the caller-driven frame test: NVIDIA's
            // pipeline worker must drain before the device is dropped.
            std::thread::sleep(Duration::from_secs(2));
        }

        #[test]
        fn linux_output_mastering_is_validated_and_carried_to_frames() {
            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let (_id, runtime) = host.open(request(hdr_solid_snapshot()), &feed).unwrap();

            assert_eq!(
                scope_draw(&runtime).mastering,
                crate::color::Mastering::LinearP3
            );
            assert!(
                runtime
                    .output_mastering(crate::color::Mastering::Edr)
                    .is_err(),
                "Linux has no extended-linear P3 presenter"
            );
            assert!(
                runtime
                    .output_mastering(crate::color::Mastering::Pq {
                        source_peak: 100.,
                        target_peak: 1000.,
                    })
                    .is_err(),
                "invalid mastering peaks are rejected before presentation"
            );

            runtime
                .output_mastering(crate::color::Mastering::Pq {
                    source_peak: 1000.,
                    target_peak: 1000.,
                })
                .unwrap();
            assert_eq!(
                scope_draw(&runtime).mastering,
                crate::color::Mastering::Pq {
                    source_peak: 1000.,
                    target_peak: 1000.,
                }
            );
            runtime
                .output_mastering(crate::color::Mastering::LinearP3)
                .unwrap();
            assert_eq!(
                scope_draw(&runtime).mastering,
                crate::color::Mastering::LinearP3
            );
            // See the teardown note in the caller-driven frame test.
            std::thread::sleep(Duration::from_secs(2));
        }

        #[test]
        fn linux_attached_surfaces_refuse_encoded_mastering() {
            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let mut attached = request(hdr_solid_snapshot());
            attached.surface = Some(Arc::new(NullViewerSurface));
            let (_id, runtime) = host.open(attached, &feed).unwrap();

            assert!(
                runtime
                    .output_mastering(crate::color::Mastering::Pq {
                        source_peak: 1000.,
                        target_peak: 1000.,
                    })
                    .is_err(),
                "GPUI's 8-bit sRGB swapchain cannot carry BT.2100-encoded pixels"
            );
            assert!(
                runtime
                    .output_mastering(crate::color::Mastering::Hlg {
                        source_peak: 1000.,
                        target_peak: 1000.,
                    })
                    .is_err(),
                "the same refusal covers HLG mastering"
            );
            runtime
                .output_mastering(crate::color::Mastering::LinearP3)
                .unwrap();
            // See the teardown note in the caller-driven frame test.
            std::thread::sleep(Duration::from_secs(2));
        }

        #[test]
        fn linux_output_scopes_apply_the_projects_output_tone() {
            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let (_id, runtime) = host.open(request(hdr_solid_snapshot()), &feed).unwrap();
            let config = pm_render::scopes::ScopeConfig {
                columns: 16,
                levels: 64,
                vector_bins: 64,
                stage: pm_render::scopes::ScopeStage::Output,
                ..pm_render::scopes::ScopeConfig::PANEL
            };
            let (frames, inbox) = async_channel::bounded(1);
            runtime.scopes(Some((config, frames))).unwrap();
            accept_scope_draw(&runtime, &scope_draw(&runtime));
            let frame = receive_scope(&inbox);

            assert_eq!(
                frame.config.tone,
                Some(pm_render::OutputTone {
                    source_peak: 1000.,
                    target_peak: 203.,
                })
            );
            assert_eq!(frame.pixels, 256);
            assert_eq!(frame.invalid, 0);
            assert_eq!(frame.under, 0);
            assert_eq!(frame.over, 0);
            let occupied = frame
                .luma_histogram
                .iter()
                .enumerate()
                .filter(|(_, count)| **count != 0)
                .collect::<Vec<_>>();
            assert_eq!(occupied.len(), 1, "a uniform solid: {occupied:?}");
            assert_eq!(occupied[0].1, &256);
            // The shared f64 tone curve takes the frame's linear white to
            // 0.9011 and back to E code 0.9552: bin 60 of 0..=63. If scopes
            // analyzed the already-toned presentation instead of the pre-tone
            // frame, the same roll-off ran twice and landed in bin 59.
            assert_eq!(
                occupied[0].0, 60,
                "the output tone rolls HDR white exactly once: {occupied:?}"
            );
            std::thread::sleep(Duration::from_secs(2));
        }

        #[test]
        fn linux_scopes_ignore_drawn_frames_the_editor_never_accepted() {
            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let (_id, runtime) = host.open(request(solid_snapshot()), &feed).unwrap();
            let config = pm_render::scopes::ScopeConfig {
                columns: 16,
                levels: 64,
                vector_bins: 64,
                ..pm_render::scopes::ScopeConfig::PANEL
            };
            let (frames, inbox) = async_channel::bounded(1);
            runtime.scopes(Some((config, frames))).unwrap();

            // A seek or edit can discard a finished draw. Without acceptance
            // no readback happens, however long the scope worker is given.
            scope_draw(&runtime);
            std::thread::sleep(Duration::from_millis(300));
            assert!(
                inbox.try_recv().is_err(),
                "a scope result arrived for a frame the editor never accepted"
            );

            // A late acceptance naming a stale frame analyzes nothing either:
            // the newer draw has already replaced what the runtime holds.
            let stale = scope_draw(&runtime);
            runtime
                .command(TransportCommand::Step { frames: 1 })
                .unwrap();
            scope_draw(&runtime);
            runtime.scopes_presented(stale.time, stale.size).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            assert!(
                inbox.try_recv().is_err(),
                "a scope result arrived for a stale frame a newer draw replaced"
            );

            // Accepting the frame presentation actually accepted analyzes it.
            let frame = scope_draw(&runtime);
            accept_scope_draw(&runtime, &frame);
            assert_eq!(receive_scope(&inbox).pixels, 256);
            std::thread::sleep(Duration::from_secs(2));
        }

        #[test]
        fn removing_the_linux_scope_tap_stops_analysis_and_readback() {
            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let (_id, runtime) = host.open(request(solid_snapshot()), &feed).unwrap();
            let config = pm_render::scopes::ScopeConfig {
                columns: 16,
                levels: 64,
                vector_bins: 64,
                ..pm_render::scopes::ScopeConfig::PANEL
            };
            let (frames, inbox) = async_channel::bounded(1);
            runtime.scopes(Some((config, frames))).unwrap();
            accept_scope_draw(&runtime, &scope_draw(&runtime));
            receive_scope(&inbox);

            runtime.scopes(None).unwrap();
            // Move past the analysis throttle first: any frame now would be a
            // fresh readback rather than merely the previous frame's flush.
            std::thread::sleep(Duration::from_millis(200));
            accept_scope_draw(&runtime, &scope_draw(&runtime));
            for _ in 0..20 {
                assert!(
                    inbox.try_recv().is_err(),
                    "a scope result arrived after the panel removed its tap"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            std::thread::sleep(Duration::from_secs(2));
        }

        #[test]
        fn a_retired_linux_runtime_rejects_caller_driven_frames() {
            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let (_id, runtime) = host.open(request(snapshot()), &feed).unwrap();
            runtime.retire().unwrap();
            let error = runtime
                .draw(ViewerDrawRequest {
                    snapshot: None,
                    presentation_size: [16, 16],
                    channels: crate::Channels::Rgb,
                    scrubbing: false,
                })
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("viewer runtime is retired"),
                "unexpected error: {error}"
            );
        }

        #[test]
        fn capability_bits_exactly_match_the_implemented_runtime_operations() {
            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let (id, runtime) = host.open(request(snapshot()), &feed).unwrap();
            let expected = ViewerCapabilities {
                atomic_replace: true,
                scopes: true,
                studio_navigation: true,
                caller_driven_frames: true,
                popout_retargeting: true,
                settled_frame_capture: true,
                ..ViewerCapabilities::default()
            };
            assert_eq!(runtime.capabilities(), expected);

            // Every asserted bit names an operation this adapter really accepts:
            // replacement attaches the successor before retiring the predecessor,
            // caller-driven frames come back from `draw`, and the shell can fan
            // one caller-driven frame out to a popout surface. Every gap bit stays
            // false because the operation truthfully does not exist here.
            let (_new, successor) = host.replace(id, request(snapshot()), &feed).unwrap();
            assert!(successor.capabilities().atomic_replace);
            assert!(successor.capabilities().caller_driven_frames);
            assert!(successor.capabilities().scopes);
            assert!(!successor.capabilities().hdr_output);
            assert!(successor.capabilities().studio_navigation);
            assert!(!successor.capabilities().display_link_pacing);
            assert!(successor.capabilities().popout_retargeting);
            assert!(successor.capabilities().settled_frame_capture);
        }

        #[test]
        fn settled_frame_readback_returns_the_compositions_expected_pixels() {
            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let (_id, runtime) = host.open(request(solid_snapshot()), &feed).unwrap();
            assert!(runtime.capabilities().settled_frame_capture);
            let frame = capture(runtime.as_ref(), [16, 16], Duration::from_secs(5)).unwrap();
            frame.validate().unwrap();
            assert_eq!(frame.format, SettledPixelFormat::Srgb8RgbaPremultiplied);
            assert_eq!(frame.size, [16, 16]);
            let close = |actual: u8, expected: u8| actual.abs_diff(expected) <= 3;
            for pixel in frame.pixels.chunks_exact(4) {
                assert!(
                    close(pixel[0], 255) && close(pixel[1], 0) && close(pixel[2], 0),
                    "unexpected settled pixel {pixel:?}"
                );
                assert_eq!(pixel[3], 255);
            }
            // A composition-space crop of the tightly packed readback keeps
            // row order and pixel format; the attachment seam crops this way.
            let mut crop = vec![];
            for row in 4..12 {
                let start = (row * 16 + 4) * 4;
                crop.extend_from_slice(&frame.pixels[start..start + 8 * 4]);
            }
            assert_eq!(crop.len(), 8 * 8 * 4);
            assert!(crop.chunks_exact(4).all(|pixel| close(pixel[0], 255)));
            // See the teardown note in the caller-driven frame test: NVIDIA's
            // pipeline worker must drain before the device is dropped.
            std::thread::sleep(std::time::Duration::from_secs(2));
        }

        #[test]
        fn settled_frame_capture_refuses_offline_media_instead_of_a_placeholder_card() {
            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let (_id, runtime) = host.open(request(image_snapshot()), &feed).unwrap();
            let error = capture(runtime.as_ref(), [16, 16], Duration::from_secs(5)).unwrap_err();
            let message = error.to_string();
            assert!(message.contains("would omit layers"), "{message}");
            assert!(
                message.contains("media for asset pic is offline"),
                "{message}"
            );
            std::thread::sleep(Duration::from_secs(2));
        }

        #[test]
        fn settling_media_paths_are_refreshed_within_one_capture() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("red.png");
            let mut png = vec![];
            {
                let mut encoder = png::Encoder::new(&mut png, 4, 4);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                let mut writer = encoder.write_header().unwrap();
                writer
                    .write_image_data(&[255, 0, 0, 255].repeat(16))
                    .unwrap();
            }
            std::fs::write(&path, png).unwrap();

            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let mut initial = request(image_snapshot());
            initial.media.resolving.insert("pic".into());
            let (_id, runtime) = host.open(initial, &feed).unwrap();
            let capturing = runtime.clone();
            let capture_thread = std::thread::spawn(move || {
                // Cold Vulkan shader compilation on a software device can take
                // seconds. This test exercises path refresh, not a latency target.
                capture(capturing.as_ref(), [16, 16], Duration::from_secs(60))
            });
            std::thread::sleep(Duration::from_millis(20));
            let mut ready = MediaCatalog::default();
            ready.originals.insert("pic".into(), path);
            runtime.media(ready).unwrap();
            let frame = capture_thread.join().unwrap().unwrap();
            assert!(
                frame
                    .pixels
                    .chunks_exact(4)
                    .all(|pixel| pixel[0] > 250 && pixel[1] < 4 && pixel[2] < 4),
                "the refreshed media path did not produce the red image"
            );
            std::thread::sleep(Duration::from_secs(2));
        }

        #[test]
        fn settled_frame_readback_times_out_instead_of_using_unsettled_resources() {
            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let (_id, runtime) = host.open(request(solid_snapshot()), &feed).unwrap();
            // Build the capture renderer outside the short timeout below; the
            // overall deadline truthfully includes that setup on a cold runtime.
            capture(runtime.as_ref(), [16, 16], Duration::from_secs(5)).unwrap();
            feed.publish(Arc::new(ResourceSnapshot {
                generation: 1,
                pending: true,
                loading: vec![("extension".into(), "Extension".into())],
                ..ResourceSnapshot::default()
            }))
            .unwrap();
            let error = capture(runtime.as_ref(), [16, 16], Duration::from_millis(25)).unwrap_err();
            let message = error.to_string();
            assert!(message.contains("timed out"), "{message}");
            assert!(message.contains("extensions"), "{message}");
            std::thread::sleep(Duration::from_secs(2));
        }

        #[test]
        fn public_replacement_uses_a_live_predecessor_only_once() {
            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let (old_id, _old) = host.open(request(snapshot()), &feed).unwrap();
            let (_new_id, _successor) =
                EngineHost::replace_viewer_fed(&host, old_id, request(snapshot()), feed.clone())
                    .unwrap();

            // The caller still holds the retired predecessor, so its weak registry
            // entry can still upgrade; replacement must check the runtime's own
            // retired state rather than object liveness.
            let error = EngineHost::replace_viewer_fed(&host, old_id, request(snapshot()), feed)
                .err()
                .unwrap();
            assert!(
                error.to_string().contains("viewer runtime is retired"),
                "{error:#}"
            );
        }

        #[test]
        fn replace_attaches_the_successor_to_the_same_feed_before_retiring() {
            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let (old_id, old) = host.open(request(snapshot()), &feed).unwrap();
            assert_eq!(old.consumer_resource_generation(), 0);
            let definition = pm_render::all_builtin_definitions()
                .definitions
                .into_iter()
                .find(|definition| definition.id.as_str() == "invert")
                .unwrap();
            feed.publish(Arc::new(ResourceSnapshot {
                generation: 1,
                definitions: vec![definition],
                ..ResourceSnapshot::default()
            }))
            .unwrap();
            assert_eq!(old.consumer_resource_generation(), 1);
            assert_eq!(old.consumer_resource_definitions(), 1);

            let (_new_id, new) = host.replace(old_id, request(snapshot()), &feed).unwrap();
            // Attachment itself delivers the feed's current pins to the
            // successor before the predecessor retires.
            assert_eq!(new.consumer_resource_generation(), 1);
            assert_eq!(new.consumer_resource_definitions(), 1);
            feed.publish(Arc::new(ResourceSnapshot {
                generation: 2,
                ..ResourceSnapshot::default()
            }))
            .unwrap();
            assert_eq!(new.consumer_resource_generation(), 2);
            assert_eq!(new.consumer_resource_definitions(), 0);
            assert_eq!(old.consumer_resource_generation(), 1);
            assert!(!old.inner.consumer.live.load(Ordering::Acquire));
        }

        #[test]
        fn fractional_rates_open_and_step_on_exact_frame_boundaries() {
            let (_gpu, host) = host();
            let feed = ResourceFeed::new(Arc::new(ResourceSnapshot::default()));
            let mut request = request(snapshot());
            request.rate = pm_time::Rate::FPS_29_97;
            let (_id, runtime) = host.open(request, &feed).unwrap();
            runtime
                .command(TransportCommand::Step { frames: 1 })
                .unwrap();
            assert_eq!(
                runtime.status().time.get(),
                pm_time::Rate::FPS_29_97.frame_start(1).unwrap()
            );
        }

        #[test]
        fn loops_wrap_only_after_crossing_their_boundary() {
            let tick =
                |seconds: f64| (seconds * pm_protocol::common::TICKS_PER_SECOND as f64) as i64;
            let range = pm_protocol::common::TickRange {
                start: Ticks::new(tick(1.)).unwrap(),
                end: Ticks::new(tick(3.)).unwrap(),
            };
            assert_eq!(Inner::wrap(tick(0.5), Some(range), true), tick(0.5));
            assert_eq!(Inner::wrap(tick(3.5), Some(range), true), tick(1.5));
            assert_eq!(Inner::wrap(tick(3.5), Some(range), false), tick(3.5));
            assert_eq!(Inner::wrap(tick(0.5), Some(range), false), tick(2.5));
        }
    }
}

#[cfg(all(target_os = "linux", feature = "kernel"))]
pub use linux_adapter::{LinuxEngineHost, LinuxViewerRuntime};
