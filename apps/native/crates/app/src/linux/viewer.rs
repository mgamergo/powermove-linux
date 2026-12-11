//! Linux presentation for the authored viewer chrome and shared canvas tools.
use super::Editor;
use crate::{
    gizmo::{GizmoSurface, Host, Navigate, PointKey, Tool, ViewFrame},
    gizmo_layer::{Mark, Placement, Shape},
    timeline_surface::EffectDrop,
};
use gpui::{prelude::*, *};
use gpui_wgpu::{WgpuContextHandle, wgpu};
use pm_engine_service::{
    Channels, OverlayGeometry, OverlayLine,
    linux_viewer::overlay::{Primitive, Renderer},
    policy,
    runtime::{ViewerFrame, ViewerFrameSink, ViewerSurfaceHandle, ViewerTexture},
};
use pm_kernel::{Caller, state::StateTransaction};
use pm_panel_viewerchrome::{
    Action, Effect, Navigation, Point as Pan, Size as Extent, ViewModel, Viewport,
};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{Arc, Mutex},
};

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

pub(super) struct Viewer {
    pub canvas: Option<Entity<Canvas>>,
    pub clock: Option<Entity<Timecode>>,
    pub model: Option<ViewModel>,
    pub stage: Bounds<Pixels>,
    pub tool: String,
    shape_variant: String,
    pub(super) rulers: bool,
    pub(super) safe_areas: bool,
    pub(super) guides: bool,
    pub channels: Channels,
    pub media_mode: pm_engine_service::MediaMode,
    pub requested_presentation: Cell<Option<[u32; 2]>>,
    pub presented_scale: f64,
    presentation_scale: Cell<f32>,
    navigation: Option<Navigation>,
    save_navigation: Option<Task<()>>,
    /// The chrome's render-resolution choice; Auto's measurement is runtime-owned.
    quality: policy::Quality,
    pub surface: LinuxViewerSurface,
    pub surface_fanout: Arc<ViewerSurfaceFanout>,
    pub visibility: ViewerVisibility,
    pub validated_frame: Option<PresentedFrame>,
    pub popout: Option<super::popout::Popout>,
}

impl Default for Viewer {
    fn default() -> Self {
        let surface = LinuxViewerSurface::default();
        Self {
            canvas: None,
            clock: None,
            model: None,
            stage: Bounds::default(),
            tool: String::new(),
            shape_variant: "rect".into(),
            rulers: false,
            safe_areas: false,
            guides: false,
            channels: Channels::default(),
            media_mode: pm_engine_service::MediaMode::default(),
            requested_presentation: Cell::new(None),
            presented_scale: 1.,
            presentation_scale: Cell::new(1.0),
            navigation: None,
            save_navigation: None,
            quality: policy::Quality::Auto,
            surface: surface.clone(),
            surface_fanout: Arc::new(ViewerSurfaceFanout::new(surface)),
            visibility: ViewerVisibility::default(),
            validated_frame: None,
            popout: None,
        }
    }
}

impl Viewer {
    /// The chrome's quality choice. Auto's measurement itself lives in the
    /// viewer runtime, which owns frame cost and playback state.
    pub(super) fn sync_quality(&mut self) {
        self.quality = self
            .model
            .as_ref()
            .map(|model| crate::viewer_model::engine_quality(model.chrome.quality))
            .unwrap_or(policy::Quality::Auto);
    }

    pub(super) fn quality(&self) -> policy::Quality {
        self.quality
    }
}

fn mount_with_tokens(editor: &mut Editor, tokens: pm_design::Tokens, cx: &mut Context<Editor>) {
    let Some(published) = &editor.published else {
        return;
    };
    let owner = cx.entity().downgrade();
    let kernel = editor.kernel.clone();
    let project = published.project.clone();
    let overlays = Rc::new(RefCell::new(Overlay::default()));
    let canvas = cx.new(|cx| {
        let canvas = cx.entity().downgrade();
        let host = Rc::new(GizmoHost {
            owner: owner.clone(),
            canvas,
            overlays: overlays.clone(),
        });
        let gizmo = cx.new(|_| GizmoSurface::new(kernel, project, tokens, host));
        if let Some(owner) = owner.upgrade() {
            cx.observe(&owner, |_, _, cx| cx.notify()).detach();
        }
        Canvas {
            owner: owner.clone(),
            gizmo,
            overlays,
        }
    });
    let clock = cx.new(|cx| {
        if let Some(owner) = owner.upgrade() {
            cx.observe(&owner, |_, _, cx| cx.notify()).detach();
        }
        Timecode(owner.clone())
    });
    editor.viewer.canvas = Some(canvas);
    editor.viewer.clock = Some(clock);
    editor.refresh_gizmo(cx);
}

pub(super) fn mount(editor: &mut Editor, cx: &mut Context<Editor>) {
    let Some(host) = &editor.panels.host else {
        return;
    };
    let tokens = host.borrow().tokens().clone();
    mount_with_tokens(editor, tokens, cx);
}

#[cfg(test)]
pub(super) fn mount_test_real_canvas(
    editor: &mut Editor,
    cx: &mut Context<Editor>,
) -> Entity<GizmoSurface> {
    mount_with_tokens(editor, pm_shell::scale().clone(), cx);
    editor
        .viewer
        .canvas
        .as_ref()
        .expect("the real viewer canvas mounted")
        .read(cx)
        .gizmo
        .clone()
}

#[cfg(test)]
pub(super) fn mount_test_canvas(
    editor: &mut Editor,
    gizmo: Entity<GizmoSurface>,
    cx: &mut Context<Editor>,
) {
    let owner = cx.entity().downgrade();
    let canvas = cx.new(|_| Canvas {
        owner,
        gizmo,
        overlays: Rc::new(RefCell::new(Overlay::default())),
    });
    editor.viewer.canvas = Some(canvas);
}

pub(super) struct Timecode(WeakEntity<Editor>);

impl Render for Timecode {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let timecode = self
            .0
            .upgrade()
            .map(|owner| {
                let editor = owner.read(cx);
                crate::timecode::timecode(editor.time, editor.timeline.index.fps)
            })
            .unwrap_or_default();
        div().child(timecode)
    }
}

pub(super) struct Canvas {
    owner: WeakEntity<Editor>,
    pub(super) gizmo: Entity<GizmoSurface>,
    overlays: Rc<RefCell<Overlay>>,
}

fn mouse_at(position: Point<Pixels>) -> [f64; 2] {
    [f32::from(position.x) as f64, f32::from(position.y) as f64]
}

impl Render for Canvas {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = self.owner.clone();
        let overlays = self.overlays.clone();
        let picking = owner.upgrade().and_then(|entity| {
            let editor = entity.read(cx);
            editor
                .region_pick
                .clone()
                .map(|pick| (pick, editor.viewer.stage))
        });
        let region_overlay = picking.and_then(|(pick, stage)| {
            let owner_for_down = owner.clone();
            let owner_for_cancel = owner.clone();
            let mut overlay = div()
                .absolute()
                .inset_0()
                .cursor_crosshair()
                .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, _, cx| {
                    let at = mouse_at(event.position);
                    let _ = owner_for_down.update(cx, |editor, cx| {
                        editor.region_pick_down(at, cx);
                    });
                    cx.stop_propagation();
                })
                .on_mouse_down(MouseButton::Right, move |_, _, cx| {
                    let _ = owner_for_cancel.update(cx, |editor, cx| {
                        editor.region_pick_cancel(cx);
                    });
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .absolute()
                        .top(px(pm_shell::scale().space.md))
                        .left_1_2()
                        .px(px(pm_shell::scale().space.sm))
                        .py(px(pm_shell::scale().space.xs))
                        .rounded(px(pm_shell::scale().radius.md))
                        .bg(rgba(0x0000_00aa))
                        .text_color(rgb(0xffff_ffff))
                        .text_size(px(pm_shell::scale().typography.label))
                        .child("Drag to select a viewer region"),
                );
            if let Some((x, y, w, h)) = pick.rect()
                && w >= 1.
                && h >= 1.
            {
                let (ox, oy) = (
                    f32::from(stage.origin.x) as f64,
                    f32::from(stage.origin.y) as f64,
                );
                overlay = overlay.child(
                    div()
                        .absolute()
                        .left(px((x - ox) as f32))
                        .top(px((y - oy) as f32))
                        .w(px(w as f32))
                        .h(px(h as f32))
                        .border_1()
                        .border_color(rgb(0xffff_ffff))
                        .bg(rgba(0x007a_ff33)),
                );
            }
            Some(overlay)
        });
        let event_owner = owner.clone();
        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(rgb(pm_shell::scale().colors.viewer))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let Some(editor) = owner.upgrade() else {
                            return None;
                        };
                        let view = editor.read(cx);
                        let was_visible = view.viewer.visibility.main_visible();
                        view.viewer.visibility.note_main_paint();
                        let needs_stage = view.viewer.stage != bounds;

                        let scale = window.scale_factor();
                        let scale_changed = view.viewer.presentation_scale.get() != scale;
                        view.viewer.presentation_scale.set(scale);
                        let presentation_size = view
                            .viewer
                            .model
                            .as_ref()
                            .and_then(|model| view.viewer.presentation_size_in(model, bounds));
                        let geometry_changed = presentation_size
                            .is_some_and(|size| view.viewer.surface.requested_size() != Some(size));
                        let picture = view.viewer.model.as_ref().and_then(|model| {
                            let frame = view.viewer.frame(model, bounds)?;
                            Some((frame, view.picture.clone(), view.preview_gpu.clone()))
                        });
                        if !was_visible || needs_stage || scale_changed || geometry_changed {
                            cx.defer(move |cx| {
                                editor.update(cx, |editor, cx| {
                                    editor.sync_viewer_visibility(cx);
                                    if editor.viewer.stage != bounds {
                                        editor.viewer.stage = bounds;
                                        editor.publish_panels();
                                    }
                                    if !was_visible
                                        || scale_changed
                                        || needs_stage
                                        || geometry_changed
                                    {
                                        editor.request_preview(cx);
                                    }
                                })
                            });
                        }
                        picture
                    },
                    move |bounds, picture, window, _cx| {
                        let moved = event_owner.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase != DispatchPhase::Capture {
                                return;
                            }
                            let handled = moved
                                .update(cx, |editor, cx| {
                                    if editor
                                        .region_pick
                                        .as_ref()
                                        .is_some_and(|pick| pick.start.is_some())
                                    {
                                        editor.region_pick_move(mouse_at(event.position), cx);
                                        true
                                    } else {
                                        false
                                    }
                                })
                                .unwrap_or(false);
                            if handled {
                                cx.stop_propagation();
                            }
                        });
                        let released = event_owner.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                            if phase != DispatchPhase::Capture || event.button != MouseButton::Left
                            {
                                return;
                            }
                            let handled = released
                                .update(cx, |editor, cx| {
                                    if editor
                                        .region_pick
                                        .as_ref()
                                        .is_some_and(|pick| pick.start.is_some())
                                    {
                                        editor.region_pick_up(mouse_at(event.position), cx);
                                        true
                                    } else {
                                        false
                                    }
                                })
                                .unwrap_or(false);
                            if handled {
                                cx.stop_propagation();
                            }
                        });
                        let Some((frame, texture, gpu)) = picture else {
                            return;
                        };
                        let rect = Bounds::new(
                            frame.origin,
                            size(
                                px((frame.size[0] * frame.scale) as f32),
                                px((frame.size[1] * frame.scale) as f32),
                            ),
                        );
                        window.paint_quad(PaintQuad::new(rect).background(black()));
                        if let Some(texture) = texture {
                            let size = size(
                                DevicePixels(texture.width() as i32),
                                DevicePixels(texture.height() as i32),
                            );
                            window.paint_surface(rect, SurfaceSource::Texture { texture, size });
                        }
                        // Artifacts exported by the engine never see this pass.
                        if let Some(gpu) = gpu
                            && let Some(texture) = overlays.borrow_mut().texture(
                                &gpu,
                                frame,
                                bounds,
                                window.scale_factor(),
                            )
                        {
                            let size = size(
                                DevicePixels(texture.width() as i32),
                                DevicePixels(texture.height() as i32),
                            );
                            window.paint_surface(bounds, SurfaceSource::Texture { texture, size });
                        }
                    },
                )
                .size_full(),
            )
            .child(div().absolute().inset_0().child(self.gizmo.clone()))
            .when_some(region_overlay, |root, overlay| root.child(overlay))
    }
}

#[derive(Default)]
pub(super) struct Overlay {
    lines: Vec<OverlayLine>,
    static_lines: Vec<OverlayLine>,
    marks: Vec<Mark>,
    selection: bool,
    rendered_placement: Option<Placement>,
    cached: Option<Arc<wgpu::Texture>>,
    gpu: Option<WgpuContextHandle>,
    renderer: Option<Renderer>,
    size: [u32; 2],
    scale: f32,
    dirty: bool,
}

fn frame_placement(frame: ViewFrame, bounds: Bounds<Pixels>) -> Placement {
    Placement {
        origin: [
            f64::from(f32::from(frame.origin.x - bounds.origin.x)),
            f64::from(f32::from(frame.origin.y - bounds.origin.y)),
        ],
        size: [frame.size[0] * frame.scale, frame.size[1] * frame.scale],
        view: [
            f64::from(f32::from(bounds.size.width)),
            f64::from(f32::from(bounds.size.height)),
        ],
    }
}

impl Overlay {
    pub(super) fn set_overlay(
        &mut self,
        lines: Vec<OverlayLine>,
        static_lines: Vec<OverlayLine>,
        selection: bool,
    ) {
        if self.lines != lines || self.static_lines != static_lines || self.selection != selection {
            self.lines = lines;
            self.static_lines = static_lines;
            self.selection = selection;
            self.dirty = true;
        }
    }

    /// The static chrome lines and the live selection geometry, placed by the
    /// frame being painted now rather than by one retained from an earlier refresh.
    fn plan(
        &self,
        frame: ViewFrame,
        bounds: Bounds<Pixels>,
    ) -> Option<(Placement, Vec<OverlayLine>, Vec<Mark>)> {
        let mut lines = self.static_lines.clone();
        let marks = if self.selection {
            lines.extend(self.lines.iter().copied());
            self.marks.clone()
        } else {
            Vec::new()
        };
        if lines.is_empty() && marks.is_empty() {
            return None;
        }
        Some((frame_placement(frame, bounds), lines, marks))
    }

    pub(super) fn texture(
        &mut self,
        gpu: &WgpuContextHandle,
        frame: ViewFrame,
        bounds: Bounds<Pixels>,
        scale: f32,
    ) -> Option<Arc<wgpu::Texture>> {
        let Some((at, lines, marks)) = self.plan(frame, bounds) else {
            self.cached = None;
            self.rendered_placement = None;
            return None;
        };
        let size = [f32::from(bounds.size.width), f32::from(bounds.size.height)]
            .map(|points| (points * scale).round() as u32);
        if self.gpu.as_ref().is_none_or(|old| !old.is_same_device(gpu)) {
            self.gpu = Some(gpu.clone());
            self.renderer = Some(Renderer::new(gpu.device()));
            self.dirty = true;
        }
        if self.dirty
            || self.size != size
            || self.scale != scale
            || self.rendered_placement != Some(at)
        {
            self.dirty = false;
            self.size = size;
            self.scale = scale;
            self.rendered_placement = Some(at);
            let place = |[x, y]: [f32; 2]| {
                [
                    (at.origin[0] as f32 + x * at.size[0] as f32) * scale,
                    (at.origin[1] as f32 + y * at.size[1] as f32) * scale,
                ]
            };
            let mark_primitives = |under| {
                marks.iter().filter(move |m| m.under == under).map(|mark| {
                    let center = place(mark.at);
                    let stroke = mark.stroke.unwrap_or_default();
                    let fill = mark.fill.unwrap_or_default();
                    let width = mark.width * scale;
                    match mark.shape {
                        Shape::Square | Shape::Circle => Primitive::Mark {
                            center,
                            radius: mark.size * scale / 2.,
                            circle: mark.shape == Shape::Circle,
                            fill,
                            stroke,
                            width,
                        },
                        Shape::To(to) => Primitive::Line {
                            from: center,
                            to: place(to),
                            width,
                            color: stroke,
                        },
                        Shape::Arrow(direction) => Primitive::Arrow {
                            tip: center,
                            direction,
                            length: mark.size * scale,
                            color: fill,
                        },
                    }
                })
            };
            let lines = lines.iter().map(|line| {
                let [x1, y1, x2, y2] = line.ends;
                Primitive::Line {
                    from: place([x1, y1]),
                    to: place([x2, y2]),
                    width: scale,
                    color: line.color,
                }
            });
            self.cached = self.renderer.as_mut()?.render(
                gpu.device(),
                gpu.queue(),
                size,
                mark_primitives(true)
                    .chain(lines)
                    .chain(mark_primitives(false)),
            );
        }
        self.cached.clone()
    }
}

struct GizmoHost {
    owner: WeakEntity<Editor>,
    canvas: WeakEntity<Canvas>,
    overlays: Rc<RefCell<Overlay>>,
}

impl Host for GizmoHost {
    fn sample_color(&self, _: &App) -> Option<crate::colour_picker::SampleSource> {
        crate::colour_picker::portal_sample_source()
    }
    fn time(&self, cx: &App) -> f64 {
        self.owner.upgrade().map_or(0., |e| e.read(cx).time)
    }
    fn playing(&self, cx: &App) -> bool {
        self.owner
            .upgrade()
            .is_some_and(|e| e.read(cx).playing.is_some())
    }
    fn viewer_grid(&self, cx: &App) -> Option<bool> {
        self.owner
            .upgrade()
            .map(|e| e.read(cx).viewer.surface.grid())
    }
    fn frame(&self, bounds: Bounds<Pixels>, cx: &App) -> Option<ViewFrame> {
        let owner = self.owner.upgrade()?;
        let editor = owner.read(cx);
        editor.viewer.frame(editor.viewer.model.as_ref()?, bounds)
    }
    fn tool(&self, cx: &App) -> Tool {
        self.owner
            .upgrade()
            .and_then(|e| tool(&e.read(cx).viewer.tool))
            .unwrap_or(Tool::Select)
    }
    fn shape_variant(&self, cx: &App) -> String {
        self.owner.upgrade().map_or_else(
            || "rect".into(),
            |e| e.read(cx).viewer.shape_variant.clone(),
        )
    }
    fn overlay(&self, lines: Vec<OverlayLine>, at: Option<Placement>, cx: &mut App) {
        let static_lines = self.static_lines(cx);
        let mut overlay = self.overlays.borrow_mut();
        overlay.set_overlay(lines, static_lines, at.is_some());
        if overlay.dirty {
            let canvas = self.canvas.clone();
            cx.defer(move |cx| {
                let _ = canvas.update(cx, |_, cx| cx.notify());
            });
        }
    }
    fn marks(&self, marks: Vec<Mark>, _: &mut App) {
        let mut overlay = self.overlays.borrow_mut();
        if overlay.marks != marks {
            overlay.marks = marks;
            overlay.dirty = true;
        }
    }
    fn navigate(&self, change: Navigate, cx: &mut App) {
        let _ = self
            .owner
            .update(cx, |editor, cx| editor.navigate_viewer(change, cx));
    }
    fn focus_canvas(&self, window: &mut Window, cx: &mut App) {
        Self::focus_owner_editor(&self.owner, window, cx);
    }
    fn text_start_allowed(&self, cx: &App) -> bool {
        !super::routing::quitting(cx)
    }
    fn layer_menu(&self, layer: Option<String>, window: &mut Window, cx: &mut App) {
        use pm_shell::MenuEntry;
        let at = window.mouse_position();
        let _ = self.owner.update(cx, |editor, cx| {
            let Some(host) = &editor.panels.host else {
                return;
            };
            let mut entries = vec![MenuEntry::item("Fit Composition", "fitComposition")];
            if layer.is_some() {
                entries.push(MenuEntry::item("Delete Layer", "delete"));
            }
            host.borrow()
                .context_menu(&entries, f32::from(at.x), f32::from(at.y));
            cx.notify();
        });
    }
    fn report(&self, message: String, cx: &mut App) {
        let _ = self
            .owner
            .update(cx, |editor, cx| editor.message(message, cx));
    }
    fn pause(&self, cx: &mut App) {
        let _ = self.owner.update(cx, |editor, cx| {
            if editor.playing.is_some() {
                editor.seek(editor.time, cx);
            }
        });
    }
    fn command(&self, name: &str, cx: &mut App) {
        let _ = self.owner.update(cx, |editor, cx| {
            if matches!(name, "undo" | "contextUndo") {
                editor.history(false, cx);
            } else if matches!(name, "redo" | "contextRedo") {
                editor.history(true, cx);
            } else {
                editor.viewer_command(name, &[], false, cx);
            }
        });
    }
    fn drop_project_svg(&self, alt: bool, _: Option<[f64; 2]>, cx: &mut App) {
        let _ = self.owner.update(cx, |editor, cx| {
            editor.place_project_drag(editor.time, Some(0), alt, cx)
        });
    }
    fn drop_files(&self, paths: Vec<std::path::PathBuf>, _: bool, cx: &mut App) {
        let _ = self.owner.update(cx, |editor, cx| {
            if let Some(path) = paths.first() {
                editor.drop_file(path, cx);
            }
        });
    }
    fn drop_effect(&self, drop: EffectDrop, cx: &mut App) {
        let _ = self
            .owner
            .update(cx, |editor, cx| editor.drop_timeline_effect(drop, cx));
    }
    fn open_composition(&self, id: String, cx: &mut App) {
        let _ = self
            .owner
            .update(cx, |editor, cx| editor.open_composition(id, cx));
    }
    fn reveal_in_timeline(&self, layer: &str, cx: &mut App) {
        if let Some(editor) = self.owner.upgrade()
            && let Some(timeline) = editor.read(cx).timeline_surface.clone()
        {
            timeline.update(cx, |timeline, cx| {
                timeline.scroll_to_layer(layer.to_owned(), cx)
            });
        }
    }
    fn effect_visible(&self, layer: &str, effect: &str, cx: &App) -> Option<bool> {
        let editor = self.owner.upgrade()?;
        editor.read(cx).effect_visible(layer, effect)
    }
    fn text_input(
        &self,
        initial: &str,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Rc<dyn crate::gizmo::text::TextInput>> {
        let owner = self.owner.clone();
        let restore_focus = Rc::new(move |window: &mut Window, cx: &mut App| {
            GizmoHost::focus_owner_editor(&owner, window, cx);
        });
        Some(Rc::new(crate::linux::canvas_text::CanvasTextInput::new(
            initial,
            window,
            cx,
            Some(restore_focus),
        )))
    }
}

fn tool(id: &str) -> Option<Tool> {
    Some(match id {
        "toolSelect" => Tool::Select,
        "toolHand" => Tool::Hand,
        "toolZoom" => Tool::Zoom,
        "toolRotate" => Tool::Rotate,
        "toolAnchor" => Tool::Anchor,
        "toolShape" => Tool::Shape,
        "toolPen" => Tool::Pen,
        "toolEditPoints" => Tool::EditPoints,
        "toolBend" => Tool::Bend,
        "toolCut" => Tool::Cut,
        "toolText" => Tool::Text,
        _ => return None,
    })
}

impl GizmoHost {
    fn focus_owner_editor(owner: &WeakEntity<Editor>, window: &mut Window, cx: &mut App) {
        let Some(entity) = owner.upgrade() else {
            window.blur(cx);
            return;
        };
        let (shell, focus, host) = {
            let editor = entity.read(cx);
            (
                editor.shell.clone(),
                editor.focus.clone(),
                editor.panels.host.clone(),
            )
        };
        if let Some(shell) = shell.and_then(|shell| shell.upgrade()) {
            let _ = shell.update(cx, |shell, cx| shell.focus_canvas(window, cx));
        } else {
            window.focus(&focus, cx);
            if let Some(host) = host {
                host.borrow_mut().focus_canvas();
            }
        }
    }

    /// Static composition overlays owned by the viewer chrome. They use the
    /// same normalized geometry and colours as the macOS viewer.
    fn static_lines(&self, cx: &App) -> Vec<OverlayLine> {
        let Some(owner) = self.owner.upgrade() else {
            return Vec::new();
        };
        let editor = owner.read(cx);
        editor.viewer.surface.static_lines()
    }
}

pub(super) fn channel_command_name(channels: Channels) -> &'static str {
    match channels {
        Channels::Rgb => "viewer.showRGB",
        Channels::Red => "viewer.showRed",
        Channels::Green => "viewer.showGreen",
        Channels::Blue => "viewer.showBlue",
        Channels::Alpha => "viewer.showAlpha",
        Channels::AlphaOverlay => "viewer.showAlphaOverlay",
        Channels::RangeOverlay => "viewer.showRangeOverlay",
    }
}

impl Viewer {
    fn viewport(&self, model: &ViewModel, bounds: Bounds<Pixels>) -> Option<Viewport> {
        let ruler = if self.rulers {
            f64::from(pm_shell::scale().metrics.viewer_ruler)
        } else {
            0.
        };
        let stage = Extent {
            width: (f64::from(bounds.size.width) - ruler).max(1.),
            height: (f64::from(bounds.size.height) - ruler).max(1.),
        };
        let inset = f64::from(pm_shell::scale().metrics.inset);
        model
            .viewport(
                stage,
                if stage.width.min(stage.height) > 2. * inset {
                    inset
                } else {
                    0.
                },
            )
            .ok()
    }

    pub(super) fn presentation_size(&self, model: &ViewModel) -> Option<[u32; 2]> {
        self.presentation_size_in(model, self.stage)
    }

    fn presentation_size_in(&self, model: &ViewModel, bounds: Bounds<Pixels>) -> Option<[u32; 2]> {
        let frame = self.frame(model, bounds)?;
        let scale = self.presentation_scale.get().max(0.1);
        Some([
            (frame.size[0] * frame.scale * f64::from(scale))
                .round()
                .max(1.0) as u32,
            (frame.size[1] * frame.scale * f64::from(scale))
                .round()
                .max(1.0) as u32,
        ])
    }

    pub(super) fn frame(&self, model: &ViewModel, bounds: Bounds<Pixels>) -> Option<ViewFrame> {
        let viewport = self.viewport(model, bounds)?;
        let navigation = self.navigation.unwrap_or(model.chrome.navigation);
        let origin = navigation.origin(viewport).ok()?;
        let ruler = if self.rulers {
            px(pm_shell::scale().metrics.viewer_ruler)
        } else {
            px(0.)
        };
        Some(ViewFrame {
            origin: bounds.origin + point(px(origin.x as f32) + ruler, px(origin.y as f32) + ruler),
            scale: navigation.shown(viewport).ok()?,
            size: [model.size.width, model.size.height],
        })
    }
}

impl Editor {
    pub(super) fn vector_command(
        &mut self,
        name: &str,
        args: &[Value],
        cx: &mut Context<Self>,
    ) -> bool {
        let pen = self.viewer.tool == "toolPen";
        let points = matches!(
            self.viewer.tool.as_str(),
            "toolEditPoints" | "toolBend" | "toolCut"
        );
        if !pen && !points {
            return false;
        }
        let Some(canvas) = &self.viewer.canvas else {
            return false;
        };
        let gizmo = canvas.read(cx).gizmo.clone();
        let step = || args.first().and_then(Value::as_i64).unwrap_or(1).signum();
        let action = match name {
            "vector.stepPoint" if points => Some(PointKey::Step(step())),
            "vector.keyPath" if points => Some(PointKey::Key),
            "vector.jumpKey" if points => Some(PointKey::Jump(step())),
            "vector.ghosts" if points => Some(PointKey::Ghosts),
            "undo" | "contextUndo" if pen && gizmo.read(cx).pen_drawing() => Some(PointKey::Undo),
            _ => None,
        };
        if let Some(action) = action {
            cx.defer(move |cx| gizmo.update(cx, |gizmo, cx| gizmo.point_key(action, cx)));
            return true;
        }
        match name {
            "vector.enter" | "vector.escape" if pen => {
                let edit = name == "vector.enter";
                cx.defer(move |cx| gizmo.update(cx, |gizmo, cx| gizmo.finish_pen(edit, cx)));
                true
            }
            "vector.escape" if points => {
                cx.defer(move |cx| {
                    gizmo.update(cx, |gizmo, cx| {
                        gizmo.cancel(cx);
                    })
                });
                self.viewer_command("toolSelect", &[], false, cx)
            }
            _ => false,
        }
    }

    pub(super) fn edit_selected_text(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(canvas) = &self.viewer.canvas else {
            return false;
        };
        let gizmo = canvas.read(cx).gizmo.clone();
        crate::gizmo::text::edit_selected_text_after(gizmo, window, cx)
    }

    pub(super) fn refresh_gizmo(&self, cx: &mut Context<Self>) {
        let (Some(canvas), Some(model)) = (&self.viewer.canvas, &self.viewer.model) else {
            return;
        };
        let gizmo = canvas.read(cx).gizmo.clone();
        let controls = model.chrome.show_controls;
        cx.defer(move |cx| {
            gizmo.update(cx, |gizmo, cx| {
                if gizmo.controls() != controls {
                    gizmo.toggle_controls(cx);
                }
                gizmo.refresh(cx);
            })
        });
    }

    pub(super) fn viewer_available(&self, name: &str) -> bool {
        if name == "viewer.popout" {
            return self.viewer.canvas.is_some() && self.viewer.model.is_some();
        }
        self.viewer.canvas.is_some()
            && (tool(name).is_some()
                || matches!(
                    name,
                    "viewer.fit"
                        | "fitComposition"
                        | "fitView"
                        | "actualSize"
                        | "viewer.zoom200"
                        | "zoomIn"
                        | "zoomOut"
                        | "viewer.zoom.in"
                        | "viewer.zoom.out"
                        | "toggleLayerControls"
                        | "viewer.output"
                        | "viewer.output.sdr"
                        | "viewer.safeAreas"
                        | "viewer.rulers"
                        | "viewer.grid"
                        | "viewer.popout"
                        | "viewer.toggleProxies"
                        | "viewer.clearGuides"
                        | "viewer.lockGuides"
                        | "viewer.snapping"
                        | "viewer.guides"
                        | "viewer.showRGB"
                        | "viewer.showRed"
                        | "viewer.showGreen"
                        | "viewer.showBlue"
                        | "viewer.showAlpha"
                        | "viewer.showAlphaOverlay"
                        | "viewer.showRangeOverlay"
                ))
    }

    pub(super) fn viewer_command(
        &mut self,
        name: &str,
        args: &[Value],
        shortcut: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        // Recognized viewer actions reach their handler even when the menu row
        // is truthfully unavailable: unsupported macOS operations answer with
        // their explicit Linux capability-gap refusal rather than disappearing
        // at the availability gate. `viewer_action` still refuses supported
        // canvas actions while no canvas exists.
        if let Some(action) = crate::viewer_model::command_action(name)
            .or_else(|| crate::viewer_model::output_command_action(name, args))
        {
            return self.viewer_action(action, shortcut, cx);
        }
        if name == "viewer.output" || name.starts_with("viewer.output.") {
            return false;
        }
        if !self.viewer_available(name) {
            return false;
        }
        if tool(name).is_some() {
            const VARIANTS: [&str; 5] = ["rect", "rounded", "ellipse", "polygon", "star"];
            if name == "toolShape" {
                // The segment menu names a variant; Q again on the Shape tool
                // cycles them; a toolbar click keeps the current one.
                if let Some(variant) = args.first().and_then(Value::as_str)
                    && VARIANTS.contains(&variant)
                {
                    self.viewer.shape_variant = variant.into();
                } else if shortcut && self.viewer.tool == name {
                    let index = VARIANTS
                        .iter()
                        .position(|v| *v == self.viewer.shape_variant)
                        .unwrap_or(0);
                    self.viewer.shape_variant = VARIANTS[(index + 1) % VARIANTS.len()].into();
                }
            }
            self.viewer.tool = name.to_owned();
            self.refresh_gizmo(cx);
            cx.notify();
            return true;
        }
        let Some(model) = self.viewer.model.as_ref() else {
            return false;
        };
        let action = match name {
            "viewer.fit" | "fitComposition" | "fitView" => Action::Fit,
            "actualSize" => Action::SetZoom(1.),
            "viewer.zoom200" => Action::SetZoom(2.),
            "toggleLayerControls" => Action::ToggleControls,
            _ => {
                let Some(viewport) = self.viewer.viewport(model, self.viewer.stage) else {
                    return false;
                };
                let factor = if matches!(name, "zoomIn" | "viewer.zoom.in") {
                    1.25
                } else {
                    0.8
                };
                Action::ZoomBy(factor, viewport)
            }
        };
        if name == "fitView"
            && let Some(timeline) = self.timeline_surface.clone()
        {
            cx.defer(move |cx| timeline.update(cx, |timeline, cx| timeline.fit_time(cx)));
        }
        self.apply_viewer(action, cx);
        true
    }

    /// View › Toggle Proxies (and the chrome's explicit media choices where
    /// they reach Linux): the runtime, not the shell, chooses the files each
    /// clip plays so video and audio move together.
    fn set_viewer_media_mode(
        &mut self,
        mode: pm_engine_service::MediaMode,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.viewer.media_mode == mode {
            return true;
        }
        let Some(runtime) = self.viewer_runtime.clone() else {
            self.viewer.media_mode = mode;
            return true;
        };
        match runtime.media_mode(mode) {
            Ok(()) => {
                self.viewer.media_mode = mode;
                let label = crate::viewer_model::MEDIA_MODES
                    .iter()
                    .find(|(candidate, _)| *candidate == mode)
                    .map(|(_, label)| *label)
                    .unwrap_or("Automatic");
                self.message(format!("Viewer media: {label}"), cx);
                self.request_preview(cx);
                cx.notify();
                true
            }
            Err(error) => {
                self.message(format!("Viewer media mode did not change: {error:#}"), cx);
                true
            }
        }
    }

    /// One portable viewer action, as the command matrix and the View menu
    /// name it. Unsupported macOS viewer operations answer with an explicit
    /// capability-gap refusal instead of falling through as a dead command.
    pub(super) fn viewer_action(
        &mut self,
        action: crate::viewer_model::Action,
        _shortcut: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::viewer_model::Action as ViewerAction;
        let needs_canvas = match action {
            ViewerAction::Output(mode) => crate::viewer_model::LINUX_OUTPUT_MODES.contains(&mode),
            ViewerAction::Channels(_)
            | ViewerAction::Rulers
            | ViewerAction::Grid
            | ViewerAction::ClearGuides
            | ViewerAction::LockGuides
            | ViewerAction::Snapping
            | ViewerAction::SafeAreas
            | ViewerAction::Guides => true,
            _ => false,
        };
        if needs_canvas && self.viewer.canvas.is_none() {
            return false;
        }
        match action {
            ViewerAction::Output(mode) => match self.viewer.surface.set_output_mode(mode) {
                Ok(changed) => {
                    if let Some(popout) = &self.viewer.popout {
                        let _ = popout.surface.set_output_mode(mode);
                    }
                    if changed {
                        self.request_preview(cx);
                    }
                    self.publish_panels();
                    self.message(format!("Viewer output: {}", mode.label()), cx);
                    true
                }
                Err(unsupported) => {
                    self.message(format!(
                        "{unsupported}. Linux viewer output is SDR; HDR output is a known capability gap."
                    ), cx);
                    true
                }
            },
            ViewerAction::Channels(mode) => {
                // Asking for the channel already shown goes back to the picture,
                // as the macOS viewer's Channels menu does.
                self.viewer.channels = if self.viewer.channels == mode {
                    Channels::Rgb
                } else {
                    mode
                };
                self.request_preview(cx);
                self.publish_panels();
                cx.notify();
                true
            }
            ViewerAction::SafeAreas | ViewerAction::Guides => {
                if action == ViewerAction::SafeAreas {
                    self.viewer.safe_areas = !self.viewer.safe_areas;
                } else {
                    self.viewer.guides = !self.viewer.guides;
                }
                self.viewer
                    .surface
                    .set_static_overlay(self.viewer.safe_areas, self.viewer.guides);
                if let Some(popout) = &self.viewer.popout {
                    popout
                        .surface
                        .set_static_overlay(self.viewer.safe_areas, self.viewer.guides);
                }
                self.refresh_gizmo(cx);
                cx.notify();
                true
            }
            ViewerAction::Rulers | ViewerAction::Grid => {
                if action == ViewerAction::Rulers {
                    self.viewer.rulers = !self.viewer.rulers;
                } else {
                    self.viewer.surface.set_grid(!self.viewer.surface.grid());
                }
                let (rulers, grid) = (self.viewer.rulers, self.viewer.surface.grid());
                if let Some(canvas) = &self.viewer.canvas {
                    let gizmo = canvas.read(cx).gizmo.clone();
                    cx.defer(move |cx| {
                        gizmo.update(cx, |gizmo, cx| gizmo.set_rulers(rulers, grid, cx))
                    });
                }
                cx.notify();
                true
            }
            ViewerAction::Snapping | ViewerAction::LockGuides | ViewerAction::ClearGuides => {
                let Some(canvas) = &self.viewer.canvas else {
                    return false;
                };
                let gizmo = canvas.read(cx).gizmo.clone();
                cx.defer(move |cx| {
                    gizmo.update(cx, |gizmo, cx| match action {
                        ViewerAction::ClearGuides => gizmo.clear_guides(cx),
                        ViewerAction::LockGuides => gizmo.toggle_guides_locked(cx),
                        _ => gizmo.toggle_snapping(cx),
                    })
                });
                true
            }
            ViewerAction::ApplyLut => {
                self.apply_lut(cx);
                true
            }
            ViewerAction::Popout => {
                self.toggle_popout_detached(cx);
                true
            }
            ViewerAction::Media(mode) => self.set_viewer_media_mode(mode, cx),
            ViewerAction::ToggleProxies => self.set_viewer_media_mode(
                if crate::viewer_model::proxies_checked(self.viewer.media_mode) {
                    pm_engine_service::MediaMode::Originals
                } else {
                    pm_engine_service::MediaMode::ProxyPreferred
                },
                cx,
            ),
            ViewerAction::RenderSelection => {
                self.render_selection(cx);
                true
            }
            ViewerAction::KeepRendered => {
                self.keep_rendered(cx);
                true
            }
            ViewerAction::DeleteRendered => {
                self.delete_rendered(cx);
                true
            }
            ViewerAction::Interpret(_)
            | ViewerAction::InterpretFootage
            | ViewerAction::CleanAperture => {
                self.message(
                    "Viewer footage interpretation is not available on Linux yet.",
                    cx,
                );
                true
            }
            ViewerAction::Skimming | ViewerAction::AudioSkimming => {
                self.skimming_command(
                    if action == ViewerAction::Skimming {
                        "toggleSkimming"
                    } else {
                        "toggleAudioSkimming"
                    },
                    cx,
                );
                self.refresh_settings_facts(cx);
                true
            }
        }
    }

    fn navigate_viewer(&mut self, change: Navigate, cx: &mut Context<Self>) {
        let Some(model) = &self.viewer.model else {
            return;
        };
        let stage = self.viewer.stage;
        let Some(viewport) = self.viewer.viewport(model, stage) else {
            return;
        };
        let nav = self.viewer.navigation.unwrap_or(model.chrome.navigation);
        let next = match change {
            Navigate::Pan(delta) => nav.pan_by(
                viewport,
                Pan {
                    x: delta.x.into(),
                    y: delta.y.into(),
                },
            ),
            Navigate::Zoom { factor, at } => {
                let ruler = if self.viewer.rulers {
                    pm_shell::scale().metrics.viewer_ruler
                } else {
                    0.
                };
                let at = at - stage.origin - point(px(ruler), px(ruler));
                nav.zoom_at(
                    viewport,
                    Pan {
                        x: at.x.into(),
                        y: at.y.into(),
                    },
                    factor,
                )
            }
        };
        let Ok(next) = next else { return };
        self.viewer.navigation = Some(next);
        self.viewer.save_navigation = Some(cx.spawn(async move |editor, cx| {
            cx.background_executor()
                .timer(crate::gizmo::NAVIGATION_IDLE)
                .await;
            let _ = editor.update(cx, |editor, cx| {
                editor.apply_viewer(Action::Navigate(next), cx)
            });
        }));
        cx.notify();
    }

    fn apply_viewer(&mut self, action: Action, cx: &mut Context<Self>) {
        let Some(model) = &self.viewer.model else {
            return;
        };
        let Ok(plan) = model.plan(action, Caller::native()) else {
            return;
        };
        if let Effect::State(transaction) = plan.effect {
            self.commit_viewer_state(transaction, cx);
        }
    }

    fn commit_viewer_state(&mut self, transaction: StateTransaction, cx: &mut Context<Self>) {
        let pending = self.kernel.state_transaction(transaction);
        let document = self.published.as_ref().map(|p| p.snapshot.doc_id);
        let navigation = self.viewer.navigation;
        cx.spawn(async move |this, cx| {
            let result = pending.await;
            let _ = this.update(cx, |editor, cx| {
                if editor.published.as_ref().map(|p| p.snapshot.doc_id) != document {
                    return;
                }
                if editor.viewer.navigation == navigation {
                    editor.viewer.navigation = None;
                }
                if let Some(Err(error)) = result {
                    editor.message(error.to_string(), cx);
                }
                editor.refresh(cx);
                editor.refresh_gizmo(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{Overlay, channel_command_name};
    use crate::gizmo::ViewFrame;
    use gpui::{Bounds, point, px, size};
    use pm_engine_service::Channels;

    #[test]
    fn channel_commands_round_trip_in_menu_order() {
        for (mode, name) in [
            (Channels::Rgb, "viewer.showRGB"),
            (Channels::Red, "viewer.showRed"),
            (Channels::Green, "viewer.showGreen"),
            (Channels::Blue, "viewer.showBlue"),
            (Channels::Alpha, "viewer.showAlpha"),
            (Channels::AlphaOverlay, "viewer.showAlphaOverlay"),
            (Channels::RangeOverlay, "viewer.showRangeOverlay"),
        ] {
            assert_eq!(
                crate::viewer_model::command_action(name),
                Some(crate::viewer_model::Action::Channels(mode))
            );
            assert_eq!(channel_command_name(mode), name);
        }
        assert_eq!(crate::viewer_model::command_action("viewer.showCMYK"), None);
    }

    #[test]
    fn guides_enabled_during_playback_draw_from_the_current_frame() {
        let mut overlay = Overlay::default();
        overlay.set_overlay(
            vec![],
            crate::viewer_model::overlay_lines(false, true),
            false,
        );
        assert_eq!(overlay.rendered_placement, None);
        let frame = ViewFrame {
            origin: point(px(30.), px(40.)),
            scale: 2.,
            size: [640., 360.],
        };
        let bounds = Bounds::new(point(px(10.), px(20.)), size(px(800.), px(600.)));
        let (placement, lines, marks) = overlay.plan(frame, bounds).unwrap();
        assert_eq!(placement.origin, [20., 20.]);
        assert_eq!(placement.size, [1280., 720.]);
        assert_eq!(placement.view, [800., 600.]);
        assert_eq!(lines.len(), 6);
        assert_eq!(lines[0].ends, [1. / 3., 0., 1. / 3., 1.]);
        assert!(marks.is_empty());
    }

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
