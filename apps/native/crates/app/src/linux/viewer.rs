//! Linux presentation for the authored viewer chrome and shared canvas tools.
use pm_engine_service::{
    OverlayGeometry, OverlayLine,
    runtime::{ViewerFrame, ViewerFrameSink, ViewerSurfaceHandle, ViewerTexture},
};
use std::{cell::Cell, rc::Rc, sync::{Arc, Mutex}};
/// The Linux viewer's app-owned presentation surface. The runtime receives
/// only the thread-safe sink handle; output policy, static overlays and the
/// latest presented frame's metadata stay behind the surface contract.
#[derive(Clone, Default)]
pub(crate) struct LinuxViewerSurface {
    state: Arc<Mutex<LinuxSurfaceState>>,
}

struct LinuxSurfaceState {
    output_mode: crate::viewer_model::OutputMode,
    grid: bool,
    static_lines: Vec<OverlayLine>,
    engine_overlay: Option<(Vec<OverlayLine>, OverlayGeometry)>,
    presented: Option<Presented>,
    open: bool,
    visible: bool,
    requested_size: Option<[u32; 2]>,
    invalidated: bool,
    invalidation_epoch: u64,
}

impl Default for LinuxSurfaceState {
    fn default() -> Self {
        Self {
            output_mode: crate::viewer_model::OutputMode::default(),
            grid: false,
            static_lines: Vec::new(),
            engine_overlay: None,
            presented: None,
            open: true,
            visible: true,
            requested_size: None,
            invalidated: true,
            invalidation_epoch: 1,
        }
    }
}

#[derive(Clone)]
struct Presented {
    frame: PresentedFrame,
    texture: ViewerTexture,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PresentedFrame {
    pub time: pm_protocol::common::Ticks,
    pub size: (u32, u32),
    pub mastering: pm_engine_service::color::Mastering,
    pub quality_scale: f64,
    pub failure: Option<String>,
}

impl ViewerFrameSink for LinuxViewerSurface {
    fn enqueue_present(&self, frame: ViewerFrame) {
        let mut state = self.state.lock().unwrap();
        if !state.open || !state.visible {
            return;
        }
        state.presented = Some(Presented {
            frame: PresentedFrame {
                time: frame.time,
                size: frame.size,
                mastering: frame.mastering,
                quality_scale: frame.quality_scale,
                failure: frame.failure,
            },
            texture: frame.texture,
        });
    }

    fn set_overlay(&self, lines: Vec<OverlayLine>, geometry: OverlayGeometry) {
        self.state.lock().unwrap().engine_overlay = Some((lines, geometry));
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl pm_engine_service::runtime::ViewerSurface for LinuxViewerSurface {
    fn engine_handle(&self) -> ViewerSurfaceHandle {
        Arc::new(self.clone())
    }
}

impl LinuxViewerSurface {
    pub(crate) fn output_mode(&self) -> crate::viewer_model::OutputMode {
        self.state.lock().unwrap().output_mode
    }

    pub(crate) fn grid(&self) -> bool {
        self.state.lock().unwrap().grid
    }

    pub(crate) fn set_grid(&self, grid: bool) {
        self.state.lock().unwrap().grid = grid;
    }

    /// Returns whether the mode changed. HDR modes are explicit capability
    /// gaps on Linux's SDR wgpu presentation, never silent no-ops.
    pub(crate) fn set_output_mode(
        &self,
        mode: crate::viewer_model::OutputMode,
    ) -> Result<bool, crate::viewer_model::OutputUnsupported> {
        if !crate::viewer_model::LINUX_OUTPUT_MODES.contains(&mode) {
            return Err(crate::viewer_model::OutputUnsupported(mode));
        }
        let mut state = self.state.lock().unwrap();
        if state.output_mode == mode {
            return Ok(false);
        }
        state.output_mode = mode;
        Ok(true)
    }

    pub(crate) fn set_static_overlay(&self, safe: bool, guides: bool) {
        self.state.lock().unwrap().static_lines = crate::viewer_model::overlay_lines(safe, guides);
    }

    pub(crate) fn static_lines(&self) -> Vec<OverlayLine> {
        self.state.lock().unwrap().static_lines.clone()
    }

    /// The texture and metadata the surface most recently accepted for this
    /// exact frame. Presentation reads the surface rather than trusting the
    /// compatibility draw return, so the engine-facing sink is a real path.
    pub(crate) fn presented_texture<T: std::any::Any + Send + Sync>(
        &self,
        time: pm_protocol::common::Ticks,
        size: (u32, u32),
    ) -> Option<(Arc<T>, PresentedFrame)> {
        let presented = self.state.lock().unwrap().presented.clone()?;
        if presented.frame.time != time || presented.frame.size != size {
            return None;
        }
        presented
            .texture
            .get::<T>()
            .map(|texture| (texture, presented.frame))
    }

    /// Latest accepted texture, regardless of the compatibility draw return's
    /// frame key. Popout windows have no independent frame clock; they mirror
    /// the runtime output the sink most recently accepted.
    pub(crate) fn latest_texture<T: std::any::Any + Send + Sync>(
        &self,
    ) -> Option<(Arc<T>, PresentedFrame)> {
        let presented = self.state.lock().unwrap().presented.clone()?;
        presented
            .texture
            .get::<T>()
            .map(|texture| (texture, presented.frame))
    }

    pub(crate) fn set_visible(&self, visible: bool) {
        self.state.lock().unwrap().visible = visible;
    }

    pub(crate) fn close_surface(&self) {
        let mut state = self.state.lock().unwrap();
        state.open = false;
        state.presented = None;
    }

    pub(crate) fn set_requested_size(&self, size: [u32; 2]) {
        self.state.lock().unwrap().requested_size = Some(size);
    }

    /// Marks the current still unusable for the next paint. The texture is
    /// kept as a cover until the replacement arrives; the flag only forces the
    /// caller-driven runtime to render once while paused.
    pub(crate) fn invalidate(&self) {
        let mut state = self.state.lock().unwrap();
        state.invalidated = true;
        state.invalidation_epoch = state.invalidation_epoch.saturating_add(1);
    }

    pub(crate) fn invalidation_epoch(&self) -> u64 {
        self.state.lock().unwrap().invalidation_epoch
    }

    pub(crate) fn take_invalidated(&self) -> bool {
        std::mem::take(&mut self.state.lock().unwrap().invalidated)
    }

    pub(crate) fn requested_size(&self) -> Option<[u32; 2]> {
        self.state.lock().unwrap().requested_size
    }

    #[cfg(test)]
    pub(super) fn presented(&self) -> Option<PresentedFrame> {
        self.state
            .lock()
            .unwrap()
            .presented
            .clone()
            .map(|presented| presented.frame)
    }

    #[cfg(test)]
    pub(super) fn engine_overlay(&self) -> Option<(Vec<OverlayLine>, OverlayGeometry)> {
        self.state.lock().unwrap().engine_overlay.clone()
    }
}

/// One runtime output distributed to every open viewer surface. The runtime
/// decodes and renders once; cloning the type-erased texture fans out the same
/// frame without a second decode or render pass.
#[derive(Clone)]
pub(crate) struct ViewerSurfaceFanout {
    state: Arc<ViewerSurfaceFanoutState>,
}

struct ViewerSurfaceFanoutState {
    main: LinuxViewerSurface,
    popout: Mutex<Option<LinuxViewerSurface>>,
}

impl ViewerSurfaceFanout {
    pub(crate) fn new(main: LinuxViewerSurface) -> Self {
        Self {
            state: Arc::new(ViewerSurfaceFanoutState {
                main,
                popout: Mutex::new(None),
            }),
        }
    }

    pub(crate) fn set_popout(&self, surface: Option<LinuxViewerSurface>) {
        *self.state.popout.lock().unwrap() = surface;
    }

    #[cfg(test)]
    pub(super) fn popout(&self) -> Option<LinuxViewerSurface> {
        self.state.popout.lock().unwrap().clone()
    }
}

impl ViewerFrameSink for ViewerSurfaceFanout {
    fn enqueue_present(&self, frame: ViewerFrame) {
        self.state.main.enqueue_present(frame.clone());
        if let Some(popout) = self.state.popout.lock().unwrap().clone() {
            popout.enqueue_present(frame);
        }
    }

    fn set_overlay(&self, lines: Vec<OverlayLine>, geometry: OverlayGeometry) {
        self.state.main.set_overlay(lines.clone(), geometry.clone());
        if let Some(popout) = self.state.popout.lock().unwrap().clone() {
            popout.set_overlay(lines, geometry);
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl pm_engine_service::runtime::ViewerSurface for ViewerSurfaceFanout {
    fn engine_handle(&self) -> ViewerSurfaceHandle {
        Arc::new(self.clone())
    }
}

/// Paint-tick visibility reducer. GPUI exposes reliable frame callbacks but
/// not a cross-backend minimized/occluded bit, so visibility is inferred from
/// whether a surface keeps painting while playback advances. Hidden windows
/// therefore stop requesting frames; the first paint after becoming visible
/// resumes them without any platform event.
pub(super) const VIEWER_HIDE_AFTER_TICKS: u64 = 24;

#[derive(Default)]
pub(super) struct ViewerVisibility {
    tick: u64,
    main_paint: Cell<u64>,
    popout_paint: Cell<u64>,
}

impl ViewerVisibility {
    pub(super) fn playback_tick(&mut self) {
        self.tick = self.tick.saturating_add(1);
    }

    pub(super) fn note_main_paint(&self) {
        self.main_paint.set(self.tick);
    }

    pub(super) fn note_popout_paint(&self) {
        self.popout_paint.set(self.tick);
    }

    fn visible_since(&self, paint: u64) -> bool {
        self.tick.saturating_sub(paint) < VIEWER_HIDE_AFTER_TICKS
    }

    pub(super) fn main_visible(&self) -> bool {
        self.visible_since(self.main_paint.get())
    }

    pub(super) fn popout_visible(&self, open: bool) -> bool {
        open && self.visible_since(self.popout_paint.get())
    }

    pub(super) fn requests_frames(&self, popout_open: bool) -> bool {
        self.main_visible() || self.popout_visible(popout_open)
    }
}

#[cfg(test)]
mod tests {
    /// The app-owned surface is the only object the runtime sees: it accepts
    /// immutable frame metadata and engine overlay geometry through the neutral
    /// sink contract while keeping output policy in the shell.
    #[test]
    fn linux_viewer_surface_accepts_frames_and_overlay_through_the_sink_contract() {
        use pm_engine_service::runtime::{
            ViewerFrame, ViewerFrameSink, ViewerSurface, ViewerTexture,
        };
        let surface = super::LinuxViewerSurface::default();
        let handle = surface.engine_handle();
        let line = pm_engine_service::OverlayLine {
            ends: [0.25, 0.25, 0.75, 0.25],
            color: [1., 0., 0., 0.5],
        };
        let geometry = pm_engine_service::OverlayGeometry::new(vec![line]).unwrap();
        handle.set_overlay(vec![line], geometry.clone());
        assert_eq!(surface.engine_overlay(), Some((vec![line], geometry)));

        let frame = ViewerFrame {
            time: pm_protocol::common::Ticks::new(30).unwrap(),
            size: (16, 9),
            texture: ViewerTexture::new(7_u32),
            mastering: pm_engine_service::color::Mastering::LinearP3,
            cost_ms: 4.,
            gpu_ms: 2.,
            quality_scale: 0.5,
            failure: Some("fixture failure".into()),
        };
        handle.enqueue_present(frame);
        assert_eq!(
            surface.presented(),
            Some(super::PresentedFrame {
                time: pm_protocol::common::Ticks::new(30).unwrap(),
                size: (16, 9),
                mastering: pm_engine_service::color::Mastering::LinearP3,
                quality_scale: 0.5,
                failure: Some("fixture failure".into()),
            })
        );
        let (texture, presented) = surface
            .presented_texture::<u32>(pm_protocol::common::Ticks::new(30).unwrap(), (16, 9))
            .expect("the surface kept the frame's opaque texture");
        assert_eq!(*texture, 7);
        assert_eq!(presented.size, (16, 9));
        assert!(
            surface
                .presented_texture::<u32>(pm_protocol::common::Ticks::ZERO, (16, 9))
                .is_none(),
            "a newer or older frame never masquerades as the presented one"
        );
    }

    use std::sync::Arc;

    fn fixture_frame(value: u32) -> pm_engine_service::runtime::ViewerFrame {
        pm_engine_service::runtime::ViewerFrame {
            time: pm_protocol::common::Ticks::new(30).unwrap(),
            size: (16, 9),
            texture: pm_engine_service::runtime::ViewerTexture::new(value),
            mastering: pm_engine_service::color::Mastering::LinearP3,
            cost_ms: 4.,
            gpu_ms: 2.,
            quality_scale: 1.,
            failure: None,
        }
    }

    /// Main and popout surfaces receive the same immutable runtime frame and
    /// the same opaque texture allocation. Equality here is object identity,
    /// stronger than pixel tolerance: fanout never renders or decodes twice.
    #[test]
    fn viewer_surface_fanout_shows_the_identical_frame_in_main_and_popout() {
        use pm_engine_service::runtime::{ViewerFrameSink, ViewerSurface};
        let main = super::LinuxViewerSurface::default();
        let popout = super::LinuxViewerSurface::default();
        let fanout = super::ViewerSurfaceFanout::new(main.clone());
        fanout.set_popout(Some(popout.clone()));
        let handle = fanout.engine_handle();

        handle.enqueue_present(fixture_frame(11));
        let time = pm_protocol::common::Ticks::new(30).unwrap();
        let (main_texture, main_frame) = main.presented_texture::<u32>(time, (16, 9)).unwrap();
        let (popout_texture, popout_frame) =
            popout.presented_texture::<u32>(time, (16, 9)).unwrap();
        assert!(Arc::ptr_eq(&main_texture, &popout_texture));
        assert_eq!(main_frame, popout_frame);
    }

    /// Hidden and closed surfaces refuse delivery at the ViewerSurface seam.
    /// Re-showing the same surface accepts new frames again; close is final.
    #[test]
    fn viewer_surface_visibility_stops_and_resumes_frame_delivery() {
        use pm_engine_service::runtime::ViewerFrameSink;
        let surface = super::LinuxViewerSurface::default();
        surface.set_visible(false);
        surface.enqueue_present(fixture_frame(1));
        assert!(surface.presented().is_none());

        surface.set_visible(true);
        surface.enqueue_present(fixture_frame(2));
        assert!(surface.presented().is_some());

        surface.close_surface();
        assert!(surface.presented().is_none());
        surface.enqueue_present(fixture_frame(3));
        assert!(surface.presented().is_none());
    }

    /// Close ordering removes the popout from fanout before its window drops.
    /// A frame already in flight after that point can still reach main but can
    /// never be enqueued into the closed popout surface.
    #[test]
    fn viewer_surface_fanout_close_ordering_never_enqueues_into_a_closed_popout() {
        use pm_engine_service::runtime::{ViewerFrameSink, ViewerSurface};
        let main = super::LinuxViewerSurface::default();
        let popout = super::LinuxViewerSurface::default();
        let fanout = super::ViewerSurfaceFanout::new(main.clone());
        fanout.set_popout(Some(popout.clone()));
        let handle = fanout.engine_handle();

        popout.close_surface();
        fanout.set_popout(None);
        handle.enqueue_present(fixture_frame(9));
        assert!(main.presented().is_some());
        assert!(popout.presented().is_none());
    }

    /// The reducer models Linux's only truthful visibility signal: paint
    /// activity while playback advances. Hidden viewers stop frame requests;
    /// a visible popout keeps presentation alive and the first paint resumes.
    #[test]
    fn viewer_visibility_reducer_stops_and_resumes_frame_requests() {
        let mut visibility = super::ViewerVisibility::default();
        assert!(visibility.requests_frames(false));
        for _ in 0..super::VIEWER_HIDE_AFTER_TICKS {
            visibility.playback_tick();
        }
        assert!(!visibility.requests_frames(false));
        visibility.note_main_paint();
        assert!(visibility.requests_frames(false));

        for _ in 0..super::VIEWER_HIDE_AFTER_TICKS {
            visibility.playback_tick();
        }
        visibility.note_popout_paint();
        assert!(visibility.requests_frames(true));
        assert!(!visibility.main_visible());
        assert!(visibility.popout_visible(true));
        assert!(
            !visibility.requests_frames(false),
            "a closed popout does not count"
        );
        for _ in 0..super::VIEWER_HIDE_AFTER_TICKS {
            visibility.playback_tick();
        }
        assert!(!visibility.requests_frames(true));
        visibility.note_popout_paint();
        assert!(visibility.requests_frames(true));
    }

    #[test]
    fn linux_viewer_surface_accepts_only_sdr_output() {
        let surface = super::LinuxViewerSurface::default();
        assert_eq!(surface.output_mode(), crate::viewer_model::OutputMode::Sdr);
        assert_eq!(
            surface.set_output_mode(crate::viewer_model::OutputMode::Sdr),
            Ok(false),
            "Linux's one implemented output mode is already selected"
        );
        for hdr in [
            crate::viewer_model::OutputMode::Edr,
            crate::viewer_model::OutputMode::Pq,
            crate::viewer_model::OutputMode::Hlg,
        ] {
            assert!(surface.set_output_mode(hdr).is_err());
            assert_eq!(surface.output_mode(), crate::viewer_model::OutputMode::Sdr);
        }
    }

    #[test]
    fn linux_static_overlays_match_the_macos_normalized_geometry() {
        assert!(crate::viewer_model::overlay_lines(false, false).is_empty());
        let safe = crate::viewer_model::overlay_lines(true, false);
        assert_eq!(safe.len(), 8);
        for (actual, expected) in [
            (safe[0].ends, [0.035, 0.035, 0.965, 0.035]),
            (safe[4].ends, [0.05, 0.05, 0.95, 0.05]),
        ] {
            for (actual, expected) in actual.into_iter().zip(expected) {
                assert!((actual - expected).abs() < 1e-6);
            }
        }
        let guides = crate::viewer_model::overlay_lines(false, true);
        assert_eq!(guides.len(), 6);
        assert_eq!(guides[0].ends, [1. / 3., 0., 1. / 3., 1.]);
        assert_eq!(guides[4].ends, [0.48, 0.5, 0.52, 0.5]);
        assert_eq!(guides[5].ends, [0.5, 0.48, 0.5, 0.52]);
    }
}
