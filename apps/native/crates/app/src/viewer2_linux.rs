//! Linux viewer presentation. The controller owns output policy and transport.
//! GPUI paints the main and popout surfaces from the same frame.
use crate::session::Controller;
use crate::viewer_model::LINUX_OUTPUT_MODES;
pub use crate::viewer_model::{Action, CHANNELS, OutputMode, engine_quality};
use gpui::{prelude::*, *};
use pm_engine_service::{Channels, runtime::ViewerSurface};

fn draw_with_scopes(
    viewer: std::sync::Arc<dyn pm_engine_service::runtime::ViewerRuntime>,
    request: pm_engine_service::runtime::ViewerDrawRequest,
) -> anyhow::Result<pm_engine_service::runtime::ViewerDraw> {
    let draw = viewer.draw(request)?;
    // The attached surface has accepted this frame. Submit analysis on the
    // same background executor before the next draw can replace its source.
    let _ = viewer.scopes_presented(draw.frame.time, draw.frame.size);
    Ok(draw)
}

/// Both windows consume one runtime frame. A draw started by either canvas
/// satisfies the other one too, so always size it for the larger canvas.
fn request_frame(
    controller: &Entity<Controller>,
    surface: &crate::linux::viewer::LinuxViewerSurface,
    requested: [u32; 2],
    cx: &mut App,
) {
    use std::sync::atomic::Ordering;
    let view = controller.read(cx);
    let Some(viewer) = view.viewer.clone() else { return };
    if surface.requested_size() != Some(requested) {
        surface.set_requested_size(requested);
        surface.invalidate();
    }
    // A seek or resize during a draw stays pending until its completion
    // wakes both windows. Nobody else writes this flag outside the UI thread.
    let in_flight = view.viewer_draw_in_flight.clone();
    if in_flight.load(Ordering::Acquire) {
        return;
    }
    let mut dirty = view.viewer_surface.take_invalidated();
    let mut size = view.viewer_surface.requested_size().unwrap_or(requested);
    if let Some(popout) = &view.popout {
        dirty |= popout.surface.take_invalidated();
        if let Some(other) = popout.surface.requested_size() {
            size = [size[0].max(other[0]), size[1].max(other[1])];
        }
    }
    if !dirty {
        return;
    }
    // Zoom can make the logical frame hundreds of times larger than the
    // window. A display pass above 4K only upscales the preview texture.
    let size = pm_export::render::still_size(size[0], size[1], 4096);
    let request = pm_engine_service::runtime::ViewerDrawRequest {
        // A trim or slip preview belongs only to this draw. The main and
        // popout canvases share it without changing the published viewer.
        snapshot: view.builtins.timing_preview.clone(),
        presentation_size: [size.width, size.height],
        channels: view.channels,
        scrubbing: view.builtins.scrubbing || view.builtins.timing_preview.is_some(),
    };
    let revision = view.published.as_ref().map(|p| p.revision());
    let id = viewer.id();
    let owner = controller.downgrade();
    in_flight.store(true, Ordering::Release);
    let draw = cx.background_executor().spawn(async move { draw_with_scopes(viewer, request) });
    cx.spawn(async move |cx| {
        let drawn = draw.await;
        in_flight.store(false, Ordering::Release);
        let _ = owner.update(cx, |v, cx| {
            if v.viewer.as_ref().is_some_and(|current| current.id() == id) {
                if let (Some(revision), Ok(draw)) = (revision, &drawn)
                    && draw.frame.failure.is_none()
                {
                    v.gizmo_lock.retired(revision);
                } else {
                    v.gizmo_lock.flush();
                }
                v.preview_error = match drawn {
                    Ok(draw) => {
                        if draw.quality_changed {
                            v.invalidate_viewer_frames();
                            v.update_view_builtins(cx);
                        }
                        draw.frame.failure
                    }
                    Err(error) => Some(format!("{error:#}")),
                };
            }
            cx.notify();
        });
    }).detach();
}

pub struct Popout {
    pub surface: crate::linux::viewer::LinuxViewerSurface,
    pub window: AnyWindowHandle,
}

impl Controller {
    pub fn viewer_action(&mut self, action: Action, cx: &mut Context<Self>) {
        match action {
            Action::Output(mode) => {
                self.output_mode = mode;
                self.apply_viewer_options();
                self.update_builtins(cx);
            }
            Action::Channels(mode) => {
                self.channels = if self.channels == mode {
                    Channels::Rgb
                } else {
                    mode
                };
                self.apply_viewer_options();
                self.update_builtins(cx);
            }
            Action::Rulers => {
                self.rulers = !self.rulers;
                self.apply_viewer_options();
                if let Some(gizmos) = &self.builtins.gizmos {
                    let (rulers, grid) = (self.rulers, self.grid);
                    gizmos.update(cx, |gizmos, cx| gizmos.set_rulers(rulers, grid, cx));
                }
            }
            Action::Grid => {
                self.grid = !self.grid;
                self.apply_viewer_options();
                if let Some(gizmos) = &self.builtins.gizmos {
                    let (rulers, grid) = (self.rulers, self.grid);
                    gizmos.update(cx, |gizmos, cx| gizmos.set_rulers(rulers, grid, cx));
                }
            }
            Action::SafeAreas => self.set_overlays(!self.safe_areas, self.guides, cx),
            Action::Guides => self.set_overlays(self.safe_areas, !self.guides, cx),
            Action::Media(mode) => self.set_media_mode(mode, cx),
            Action::ToggleProxies => {
                let mode = if crate::viewer_model::proxies_checked(self.media_mode) {
                    pm_engine_service::MediaMode::Originals
                } else {
                    pm_engine_service::MediaMode::ProxyPreferred
                };
                self.set_media_mode(mode, cx);
            }
            Action::Popout => {
                self.toggle_popout(cx);
            }
            Action::RenderSelection => self.render_selection(cx),
            Action::KeepRendered => self.keep_rendered(cx),
            Action::DeleteRendered => self.delete_rendered(cx),
            Action::ApplyLut => self.colour_file("viewer.applyLut", None, cx),
            Action::Interpret(_) | Action::InterpretFootage | Action::CleanAperture => self.interpret_selected(action, cx),
            Action::Skimming => self.toggle_skimming(cx),
            Action::AudioSkimming => self.toggle_audio_skimming(cx),
            Action::Snapping | Action::LockGuides | Action::ClearGuides => {
                if let Some(gizmos) = &self.builtins.gizmos {
                    gizmos.update(cx, |g, cx| match action {
                        Action::Snapping => g.toggle_snapping(cx),
                        Action::LockGuides => g.toggle_guides_locked(cx),
                        _ => g.clear_guides(cx),
                    });
                    self.apply_viewer_options();
                }
            }
        }
        cx.notify();
    }

    fn set_media_mode(&mut self, mode: pm_engine_service::MediaMode, cx: &mut Context<Self>) {
        if let Some(viewer) = &self.viewer
            && let Err(error) = viewer.media_mode(mode)
        {
            self.message = format!("Viewer media: {error}");
            return;
        }
        self.media_mode = mode;
        self.publish_offline_media(cx);
        self.invalidate_viewer_frames();
        self.update_builtins(cx);
    }

    /// Forces one replacement frame on every surface while keeping the last
    /// texture up as its cover. Caller-driven Linux runtimes only learn that
    /// their inputs changed; painting remains shell-owned.
    pub(crate) fn invalidate_viewer_frames(&self) {
        self.viewer_surface.invalidate();
        if let Some(popout) = &self.popout {
            popout.surface.invalidate();
        }
    }

    pub fn set_overlays(&mut self, safe: bool, guides: bool, cx: &mut Context<Self>) {
        self.safe_areas = safe;
        self.guides = guides;
        self.apply_viewer_options();
        cx.notify();
    }

    /// A look changed the viewer's guides: both viewers draw them again.
    pub fn follow_guide_look(&mut self, t: &pm_design::Tokens) {
        let look = t.look.styles.materials.guides;
        if self.guide_look != look {
            self.guide_look = look;
            self.apply_viewer_options();
        }
    }
    /// Applies controller-owned output, overlay, grid and quality policy to
    /// the real Linux surface/runtime. Channel choice is carried in controller
    /// state and consumed by the Linux draw request path; it is not a render
    /// or export setting.
    pub fn apply_viewer_options(&mut self) {
        let previous_output = self.viewer_surface.output_mode();
        let requested = self.output_mode;
        if matches!(requested, OutputMode::Pq | OutputMode::Hlg) {
            let probe = crate::linux_output::probe_wayland();
            let support = crate::viewer_model::linux_output_support(
                &probe,
                LINUX_OUTPUT_MODES.contains(&OutputMode::Pq),
                LINUX_OUTPUT_MODES.contains(&OutputMode::Hlg),
            );
            if !support.supports(requested) {
                self.output_mode = OutputMode::Sdr;
                let system = crate::viewer_model::linux_gate_detail(&probe, requested);
                self.message = format!(
                    "{}. The viewer uses SDR on this sRGB surface.{system}",
                    crate::viewer_model::OutputUnsupported(requested)
                );
            }
        }
        match self.viewer_surface.set_output_mode(self.output_mode) {
            Ok(_) => {
                // A replacement runtime starts in SDR even when the surface
                // kept its previous HDR mode. Reapply mastering in that case.
                if (self.output_mode != OutputMode::Sdr || previous_output != OutputMode::Sdr)
                    && let Some(viewer) = &self.viewer
                    && let Err(error) = viewer.output_mastering(self.output_mode.mastering())
                {
                    let _ = self.viewer_surface.set_output_mode(previous_output);
                    self.message = format!("Viewer output did not change: {error:#}");
                }
            }
            Err(unsupported) => {
                self.message = format!(
                    "{unsupported}. The viewer uses {}.",
                    previous_output.label()
                );
            }
        }
        // Both the menu and the popout must reflect the accepted mode even
        // when the surface or the runtime refused a request.
        self.output_mode = self.viewer_surface.output_mode();
        self.viewer_surface.set_grid(self.grid);
        self.viewer_surface
            .set_static_overlay(self.safe_areas, self.guides, &self.guide_look);
        if let Some(popout) = &self.popout {
            let _ = popout.surface.set_output_mode(self.output_mode);
            popout.surface.set_grid(self.grid);
            popout
                .surface
                .set_static_overlay(self.safe_areas, self.guides, &self.guide_look);
        }
        if let Some(viewer) = &self.viewer {
            if let Err(error) = viewer.quality(self.quality) {
                self.message = error.to_string();
            }
        }
        self.invalidate_viewer_frames();
    }

    /// Reattaches popout presentation state after a viewer replacement. The
    /// fanout itself already points at the replacement runtime; this reapplies
    /// controller-owned policy to every popout surface.
    pub fn rebuild_popout_viewer(&mut self) {
        if self.popout.is_some() {
            self.apply_viewer_options();
        }
    }

    /// Toggles the controller-owned popout. Opening is deferred because GPUI
    /// synchronously draws a new window inside `open_window`, which cannot
    /// happen inside this controller entity update.
    pub(crate) fn toggle_popout(&mut self, cx: &mut Context<Self>) {
        if self.popout.is_some() {
            self.close_popout(true, cx);
            return;
        }
        if self.viewer.is_none() {
            self.message = "Open a project before opening the popout viewer".into();
            return;
        }
        let entity = cx.entity();
        let parent = crate::entry::editor_windows(cx)
            .into_iter()
            .find(|(editor, _)| *editor == entity)
            .map(|(_, window)| window);
        cx.defer(move |cx| open_popout_deferred(entity, parent, cx));
    }

    /// Close ordering is explicit: detach the surface from fanout and close it
    /// before the GPUI window can disappear. `remove` is false when the window
    /// manager is already closing that window.
    pub(crate) fn close_popout(&mut self, remove: bool, cx: &mut Context<Self>) {
        let Some(popout) = self.popout.take() else {
            return;
        };
        self.viewer_surface_fanout.set_popout(None);
        popout.surface.close_surface();
        if remove {
            cx.defer(move |cx| {
                let _ = popout
                    .window
                    .update(cx, |_, window, _| window.remove_window());
            });
        }
        cx.notify();
    }
}

fn overlay_color(color: [f32; 4]) -> Rgba {
    let channel = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
    rgba(
        (channel(color[0]) << 24)
            | (channel(color[1]) << 16)
            | (channel(color[2]) << 8)
            | channel(color[3]),
    )
}

fn overlay_point(frame: Bounds<Pixels>, at: [f32; 2]) -> Point<Pixels> {
    point(
        frame.origin.x + px(at[0] * f32::from(frame.size.width)),
        frame.origin.y + px(at[1] * f32::from(frame.size.height)),
    )
}

fn snap_coord(value: Pixels, scale: f32) -> Pixels {
    px((f32::from(value) * scale).round() / scale)
}

fn paint_overlay_line(
    window: &mut Window,
    frame: Bounds<Pixels>,
    from: [f32; 2],
    to: [f32; 2],
    color: [f32; 4],
    width: f32,
) {
    let scale = window.scale_factor().max(1.);
    let thickness = (width.max(1. / scale) * scale).round().max(1.) / scale;
    let a = overlay_point(frame, from);
    let b = overlay_point(frame, to);
    if (f32::from(a.y) - f32::from(b.y)).abs() <= 0.5 / scale {
        let y = snap_coord(a.y, scale) - px(thickness * 0.5);
        let x0 = snap_coord(a.x.min(b.x), scale);
        let x1 = snap_coord(a.x.max(b.x), scale);
        window.paint_quad(
            PaintQuad::new(Bounds::new(point(x0, y), size((x1 - x0).max(px(thickness)), px(thickness))))
                .background(overlay_color(color)),
        );
        return;
    }
    if (f32::from(a.x) - f32::from(b.x)).abs() <= 0.5 / scale {
        let x = snap_coord(a.x, scale) - px(thickness * 0.5);
        let y0 = snap_coord(a.y.min(b.y), scale);
        let y1 = snap_coord(a.y.max(b.y), scale);
        window.paint_quad(
            PaintQuad::new(Bounds::new(point(x, y0), size(px(thickness), (y1 - y0).max(px(thickness)))))
                .background(overlay_color(color)),
        );
        return;
    }
    let mut path = PathBuilder::stroke(px(thickness));
    path.move_to(a);
    path.line_to(b);
    if let Ok(path) = path.build() {
        window.paint_path(path, overlay_color(color));
    }
}

fn paint_overlay_mark(window: &mut Window, frame: Bounds<Pixels>, mark: crate::gizmo_layer::Mark) {
    use crate::gizmo_layer::Shape;
    let scale = window.scale_factor().max(1.);
    let raw_center = overlay_point(frame, mark.at);
    let center = point(snap_coord(raw_center.x, scale), snap_coord(raw_center.y, scale));
    let hairline = 1. / scale;
    if let Some(halo) = mark.halo {
        let mut shadow = mark;
        shadow.halo = None;
        shadow.fill = None;
        let mut shadow_frame = frame;
        shadow_frame.origin.y += px(halo.offset);
        for blur in [1., 0.5] {
            shadow.stroke = Some([0., 0., 0., halo.opacity * 0.5]);
            shadow.width = mark.width.max(hairline) + blur * halo.radius;
            paint_overlay_mark(window, shadow_frame, shadow);
        }
    }
    match mark.shape {
        Shape::To(to) | Shape::InvertTo(to) => paint_overlay_line(
            window,
            frame,
            mark.at,
            to,
            mark.stroke.or(mark.fill).unwrap_or([1., 1., 1., 1.]),
            mark.width.max(hairline),
        ),
        Shape::Turned(turn, corner) => {
            let (sin, cos) = turn.sin_cos();
            let half = mark.size.max(1.) * 0.5;
            let inner = half - corner.clamp(0., half);
            let at = |x: f32, y: f32| center + point(px(x * cos - y * sin), px(x * sin + y * cos));
            let mut draw = |mut path: PathBuilder, color| {
                path.move_to(at(-inner, -half));
                for (x,y) in [(1., -1.), (1., 1.), (-1., 1.), (-1., -1.)] {
                    let side = at(x * half, y * inner);
                    let edge = at(x * inner, y * half);
                    let (from, to) = if x == y { (side, edge) } else { (edge, side) };
                    path.line_to(from);
                    path.curve_to(to, at(x * half, y * half));
                }
                path.close();
                if let Ok(path) = path.build() {
                    window.paint_path(path, overlay_color(color));
                }
            };
            if let Some(fill) = mark.fill {
                draw(PathBuilder::fill(), fill);
            }
            if let Some(stroke) = mark.stroke {
                draw(PathBuilder::stroke(px(mark.width.max(hairline))), stroke);
            }
        }
        Shape::Square | Shape::Circle => {
            let radius = px(mark.size.max(1.) / 2.);
            let bounds = Bounds::new(
                center - point(radius, radius),
                size(radius * 2., radius * 2.),
            );
            let mut quad = PaintQuad::new(bounds);
            if mark.shape == Shape::Circle {
                quad = quad.corner_radii(radius);
            }
            if let Some(fill) = mark.fill {
                quad = quad.background(overlay_color(fill));
            }
            if let Some(stroke) = mark.stroke {
                quad = quad
                    .border_widths(mark.width.max(0.5))
                    .border_color(overlay_color(stroke));
            }
            window.paint_quad(quad);
        }
        Shape::Arrow(direction) => {
            let length = mark.size.max(1.);
            let magnitude = (direction[0] * direction[0] + direction[1] * direction[1]).sqrt();
            let direction = if magnitude > 0. {
                [direction[0] / magnitude, direction[1] / magnitude]
            } else {
                [0., -1.]
            };
            let tip = center;
            let base = point(
                tip.x - px(direction[0] * length),
                tip.y - px(direction[1] * length),
            );
            let normal = [-direction[1], direction[0]];
            let half = length * 0.35;
            let mut path = PathBuilder::fill();
            path.move_to(tip);
            path.line_to(point(
                base.x + px(normal[0] * half),
                base.y + px(normal[1] * half),
            ));
            path.line_to(point(
                base.x - px(normal[0] * half),
                base.y - px(normal[1] * half),
            ));
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(
                    path,
                    overlay_color(mark.fill.or(mark.stroke).unwrap_or([1., 1., 1., 1.])),
                );
            }
        }
    }
}

fn paint_viewer_overlay(
    window: &mut Window,
    frame: Bounds<Pixels>,
    static_lines: &[pm_engine_service::OverlayLine],
    lines: &[pm_engine_service::OverlayLine],
    marks: &[crate::gizmo_layer::Mark],
) {
    for mark in marks.iter().filter(|mark| mark.under) {
        paint_overlay_mark(window, frame, *mark);
    }
    for line in static_lines.iter().chain(lines) {
        paint_overlay_line(
            window,
            frame,
            [line.ends[0], line.ends[1]],
            [line.ends[2], line.ends[3]],
            line.color,
            1.,
        );
    }
    for mark in marks.iter().filter(|mark| !mark.under) {
        paint_overlay_mark(window, frame, *mark);
    }
}

fn fitted_frame(
    bounds: Bounds<Pixels>,
    composition: [f64; 2],
) -> Option<(Point<Pixels>, [f64; 2], f64)> {
    let [width, height] = composition;
    let view_width = f64::from(f32::from(bounds.size.width));
    let view_height = f64::from(f32::from(bounds.size.height));
    if width <= 0. || height <= 0. || view_width <= 0. || view_height <= 0. {
        return None;
    }
    let scale = (view_width / width).min(view_height / height);
    let origin = point(
        bounds.origin.x + px(((view_width - width * scale) / 2.) as f32),
        bounds.origin.y + px(((view_height - height * scale) / 2.) as f32),
    );
    Some((origin, [width, height], scale))
}

fn open_popout_deferred(
    controller: Entity<Controller>,
    parent: Option<AnyWindowHandle>,
    cx: &mut App,
) {
    let Some((surface, title)) = controller.update(cx, |controller, _| {
        if controller.popout.is_some() || controller.viewer.is_none() {
            return None;
        }
        let surface = crate::linux::viewer::LinuxViewerSurface::default();
        surface
            .set_output_mode(controller.viewer_surface.output_mode())
            .expect("the popout starts in Linux's implemented SDR mode");
        surface.set_grid(controller.grid);
        surface.set_static_overlay(controller.safe_areas, controller.guides, &controller.guide_look);
        controller
            .viewer_surface_fanout
            .set_popout(Some(surface.clone()));
        let project = controller
            .published
            .as_ref()
            .and_then(|published| published.session.as_ref())
            .map(|session| match &session.destination {
                pm_kernel::session::SessionDestination::File(path) => path
                    .file_stem()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Project".into()),
                pm_kernel::session::SessionDestination::Library(id) => id.clone(),
            })
            .unwrap_or_else(|| "Project".into());
        Some((surface, format!("{project} — Viewer")))
    }) else {
        return;
    };
    let weak = controller.downgrade();
    let open_surface = surface.clone();
    let open_title = title.clone();
    let observed = controller.clone();
    let close_owner = controller.downgrade();
    let result = cx.open_window(
        WindowOptions {
            window_bounds: Some(crate::entry::popout_bounds(controller.read(cx), cx)),
            kind: WindowKind::Normal,
            parent,
            app_id: Some(pm_shell::linux::APP_ID.into()),
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title(&open_title);
            let close_owner = close_owner.clone();
            window.on_window_should_close(cx, move |_, cx| {
                let _ = close_owner.update(cx, |controller, cx| controller.close_popout(false, cx));
                true
            });
            cx.new(|cx| {
                cx.observe(&observed, |_, _, cx| cx.notify()).detach();
                PopoutView {
                    owner: weak.clone(),
                    surface: open_surface,
                }
            })
        },
    );
    let _ = controller.update(cx, |controller, cx| match result {
        Ok(handle) => {
            controller.popout = Some(Popout {
                surface,
                window: (*handle).into(),
            });
            cx.notify();
        }
        Err(error) => {
            controller.viewer_surface_fanout.set_popout(None);
            surface.close_surface();
            controller.message = format!("The popout viewer could not open: {error:#}");
            cx.notify();
        }
    });
}

/// Paint outside the render texture so the notice is never part of a frame.
pub(crate) fn extension_warning(controller: &Controller) -> Option<AnyElement> {
    controller.published.as_ref()?;
    let message = controller.extensions.preview_warning.clone()?;
    let tokens = pm_shell::scale();
    Some(
        div()
            .absolute()
            .top(px(40.))
            .left(px(tokens.space.sm))
            .right(px(tokens.space.sm))
            .px(px(tokens.space.sm))
            .py(px(tokens.space.xs))
            .rounded(px(tokens.radius.sm))
            .bg(rgb(tokens.colors.floating))
            .text_size(px(tokens.typography.minimum))
            .text_color(rgb(tokens.colors.warning))
            .child(message)
            .into_any_element(),
    )
}

struct PopoutView {
    owner: WeakEntity<Controller>,
    surface: crate::linux::viewer::LinuxViewerSurface,
}

impl Render for PopoutView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let warning = self
            .owner
            .upgrade()
            .and_then(|owner| extension_warning(owner.read(_cx)));
        let owner = self.owner.clone();
        let surface = self.surface.clone();
        div()
            .relative()
            .size_full()
            .bg(rgb(pm_shell::scale().colors.viewer))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let controller = owner.upgrade()?;
                        let view = controller.read(cx);
                        let (origin, composition, scale) = fitted_frame(bounds, view.dimensions)?;
                        let factor = f64::from(window.scale_factor());
                        let requested = [
                            ((composition[0] * scale) * factor).ceil().max(1.) as u32,
                            ((composition[1] * scale) * factor).ceil().max(1.) as u32,
                        ];
                        request_frame(&controller, &surface, requested, cx);
                        let (texture, _) = surface.latest_texture::<gpui_wgpu::wgpu::Texture>()?;
                        Some((origin, composition, scale, texture, surface.static_lines()))
                    },
                    move |bounds, picture, window, _cx| {
                        window.paint_quad(
                            PaintQuad::new(bounds).background(rgb(pm_shell::scale().colors.viewer)),
                        );
                        let Some((origin, composition, scale, texture, static_lines)) = picture
                        else {
                            return;
                        };
                        let frame = Bounds::new(
                            origin,
                            size(
                                px((composition[0] * scale) as f32),
                                px((composition[1] * scale) as f32),
                            ),
                        );
                        let texture_size = size(
                            DevicePixels(texture.width() as i32),
                            DevicePixels(texture.height() as i32),
                        );
                        window.paint_surface(
                            frame,
                            SurfaceSource::Texture {
                                texture,
                                size: texture_size,
                            },
                        );
                        paint_viewer_overlay(window, frame, &static_lines, &[], &[]);
                    },
                )
                .size_full(),
            )
            .children(warning)
    }
}

/// Paints the texture accepted by the shared viewer surface.
pub(crate) fn panel(
    controller: &mut Controller,
    id: &str,
    _bounds: pm_shell::layout::Rect,
    _cx: &mut Context<Controller>,
) -> Option<AnyElement> {
    if id != "viewer" {
        return None;
    }
    let surface = controller.viewer_surface.clone();
    let controller_entity = _cx.weak_entity();
    Some(
        canvas(
            move |_, window, cx| {
                let controller = controller_entity.upgrade()?;
                let (frame, lines, marks) = {
                    let view = controller.read(cx);
                    let frame = view.composition_frame()?;
                    if view.gizmo_lock.waiting_since().is_some_and(|since|
                        since.elapsed() >= std::time::Duration::from_secs(1)
                    ) {
                        view.gizmo_lock.flush();
                    }
                    let (lines, marks) = view.gizmo_lock.overlay();
                    (frame, lines, marks)
                };
                let scale = frame.scale;
                let shown = [frame.size[0] * scale, frame.size[1] * scale];
                if shown[0] <= 0. || shown[1] <= 0. {
                    return None;
                }
                let factor = f64::from(window.scale_factor());
                let requested = [
                    (shown[0] * factor).ceil().max(1.) as u32,
                    (shown[1] * factor).ceil().max(1.) as u32,
                ];
                request_frame(&controller, &surface, requested, cx);
                let (texture, _presented) = surface.latest_texture::<gpui_wgpu::wgpu::Texture>()?;
                Some((
                    Bounds::new(frame.origin, size(px(shown[0] as f32), px(shown[1] as f32))),
                    texture,
                    surface.static_lines(),
                    lines,
                    marks,
                ))
            },
            move |bounds, picture, window, _cx| {
                window.paint_quad(
                    PaintQuad::new(bounds).background(rgb(pm_shell::scale().colors.viewer)),
                );
                let Some((frame, texture, static_lines, lines, marks)) = picture else {
                    return;
                };
                let texture_size = size(
                    DevicePixels(texture.width() as i32),
                    DevicePixels(texture.height() as i32),
                );
                window.with_content_mask(Some(ContentMask { bounds, ..Default::default() }), |window| {
                    window.paint_surface(
                        frame,
                        SurfaceSource::Texture {
                            texture,
                            size: texture_size,
                        },
                    );
                    paint_viewer_overlay(window, frame, &static_lines, &lines, &marks);
                });
            },
        )
        .size_full()
        .into_any_element(),
    )
}

/// Paints the live playback timecode into the Viewer header's `viewer.time`
/// slot while the panel clears its text during playback. Reads the controller's
/// playback clock directly without re-rendering the panel.
pub(crate) fn live_timecode_overlay(
    controller: &Controller,
    view: Entity<crate::v4_view::SurfaceView>,
    cx: &Context<Controller>,
) -> AnyElement {
    let tokens = controller.host.borrow().tokens().panel("viewer");
    let controller_entity = cx.weak_entity();
    let viewer_view = view.downgrade();
    canvas(
        move |_, _, cx| {
            let controller = controller_entity.upgrade()?;
            let view = viewer_view.upgrade()?;
            let slot = view.read(cx).empty_viewer_time_bounds()?;
            let c = controller.read(cx);
            let time = c.time().clamp(0., c.duration().max(0.));
            let fps = c.rate.to_f64().max(1.);
            Some((slot, crate::timecode::timecode(time, fps)))
        },
        move |bounds, data, window, cx| {
            let Some((slot, tc)) = data else { return };
            let mut style = window.text_style();
            style.font_family = pm_design::TEXT_FONT.into();
            style.font_size = px(tokens.typography.timecode).into();
            style.font_weight = FontWeight(tokens.typography.medium_weight);
            style.font_features = FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)]));
            style.color = rgb_to_hsla(rgb(tokens.colors.text));
            let font_size = style.font_size.to_pixels(window.rem_size());
            let run = style.to_run(tc.len());
            let line = window.text_system().shape_line(tc.into(), font_size, &[run]);
            let line_h = style.line_height_in_pixels(window.rem_size());
            let y = slot.origin.y + (slot.size.height - line_h) * 0.5;
            let mut paint = |window: &mut Window| {
                let _ = line.paint(
                    point(slot.origin.x, y),
                    line_h,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            };
            if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                window.with_content_mask(
                    Some(ContentMask {
                        bounds,
                        ..Default::default()
                    }),
                    paint,
                );
            } else {
                paint(window);
            }
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

/// Compile-time use of the neutral surface contract the fanout implements.
pub(crate) fn surface_contract(
    surface: &crate::linux::viewer::ViewerSurfaceFanout,
) -> pm_engine_service::runtime::ViewerSurfaceHandle {
    surface.engine_handle()
}
