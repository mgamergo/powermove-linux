//! Linux compile-closure viewer implementation for the real controller. It
//! reuses the shipping Linux presentation surface and fanout; the controller
//! owns policy and transport while GPUI owns only painting.
use crate::session::Controller;
pub use crate::viewer_model::{Action, CHANNELS, OutputMode, engine_quality};
use gpui::{prelude::*, *};
use pm_engine_service::{Channels, runtime::ViewerSurface};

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
            Action::SafeAreas => {
                self.safe_areas = !self.safe_areas;
                self.apply_viewer_options();
            }
            Action::Guides => {
                self.guides = !self.guides;
                self.apply_viewer_options();
            }
            Action::Media(mode) => {
                self.media_mode = mode;
                self.apply_viewer_options();
            }
            Action::ToggleProxies => {
                self.media_mode = match self.media_mode {
                    pm_engine_service::MediaMode::ProxyOnly => {
                        pm_engine_service::MediaMode::Automatic
                    }
                    _ => pm_engine_service::MediaMode::ProxyOnly,
                };
                self.apply_viewer_options();
            }
            Action::Popout => {
                self.toggle_popout(cx);
            }
            Action::RenderSelection => self.render_selection(cx),
            Action::KeepRendered => self.keep_rendered(cx),
            Action::DeleteRendered => self.delete_rendered(cx),
            _ => {
                self.message = format!("Viewer action {action:?} is outside this Linux closure");
            }
        }
        cx.notify();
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

    /// Applies controller-owned output, overlay, grid and quality policy to
    /// the real Linux surface/runtime. Channel choice is carried in controller
    /// state and consumed by the Linux draw request path; it is not a render
    /// or export setting.
    pub fn apply_viewer_options(&mut self) {
        let previous_output = self.viewer_surface.output_mode();
        if matches!(self.output_mode, OutputMode::Pq | OutputMode::Hlg) {
            let requested_output = self.output_mode;
            let probe = crate::linux_output::probe_wayland();
            // No vendored GPUI/wgpu surface color-space policy exists yet.
            // Keeping presenter support explicit here makes the missing seam
            // visible instead of treating compositor support as end-to-end HDR.
            let support = crate::viewer_model::linux_output_support(&probe, false, false);
            if !support.supports(self.output_mode) {
                self.output_mode = OutputMode::Sdr;
                let system = if let Some(error) = &probe.unavailable {
                    format!(" Wayland probe unavailable: {error}.")
                } else {
                    let missing = probe.missing(requested_output == OutputMode::Pq);
                    if missing.is_empty() {
                        String::new()
                    } else {
                        format!(" System gates missing: {}.", missing.join(", "))
                    }
                };
                self.message = format!(
                    "{}. Linux viewer output remains SDR because GPUI/wgpu HDR presentation wiring is missing.{system}",
                    crate::viewer_model::OutputUnsupported(requested_output)
                );
            }
        }
        match self.viewer_surface.set_output_mode(self.output_mode) {
            Ok(_) => {
                // LinearP3 is the runtime's existing output state; only HDR
                // mastering, or returning from it, needs the runtime seam.
                if (self.output_mode != OutputMode::Sdr || previous_output != OutputMode::Sdr)
                    && let Some(viewer) = &self.viewer
                    && let Err(error) = viewer.output_mastering(self.output_mode.mastering())
                {
                    let _ = self.viewer_surface.set_output_mode(previous_output);
                    self.output_mode = previous_output;
                    self.message = format!("Viewer output did not change: {error:#}");
                }
            }
            Err(unsupported) => {
                self.output_mode = self.viewer_surface.output_mode();
                let system = match unsupported.0 {
                    OutputMode::Pq | OutputMode::Hlg => {
                        let probe = crate::linux_output::probe_wayland();
                        if let Some(error) = &probe.unavailable {
                            format!(" Wayland probe unavailable: {error}.")
                        } else {
                            let missing = probe.missing(unsupported.0 == OutputMode::Pq);
                            if missing.is_empty() {
                                String::new()
                            } else {
                                format!(" System gates missing: {}.", missing.join(", "))
                            }
                        }
                    }
                    _ => String::new(),
                };
                self.message = format!(
                    "{unsupported}. Linux viewer output is SDR; GPUI/wgpu HDR presentation wiring is missing.{system}"
                );
            }
        }
        self.viewer_surface.set_grid(self.grid);
        self.viewer_surface
            .set_static_overlay(self.safe_areas, self.guides);
        if let Some(popout) = &self.popout {
            let _ = popout.surface.set_output_mode(self.output_mode);
            popout.surface.set_grid(self.grid);
            popout
                .surface
                .set_static_overlay(self.safe_areas, self.guides);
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

fn paint_overlay_line(
    window: &mut Window,
    frame: Bounds<Pixels>,
    from: [f32; 2],
    to: [f32; 2],
    color: [f32; 4],
    width: f32,
) {
    let mut path = PathBuilder::stroke(px(width.max(0.5)));
    path.move_to(overlay_point(frame, from));
    path.line_to(overlay_point(frame, to));
    if let Ok(path) = path.build() {
        window.paint_path(path, overlay_color(color));
    }
}

fn paint_overlay_mark(window: &mut Window, frame: Bounds<Pixels>, mark: crate::gizmo_layer::Mark) {
    use crate::gizmo_layer::Shape;
    let center = overlay_point(frame, mark.at);
    match mark.shape {
        Shape::To(to) => paint_overlay_line(
            window,
            frame,
            mark.at,
            to,
            mark.stroke.or(mark.fill).unwrap_or([1., 1., 1., 1.]),
            mark.width,
        ),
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
        surface.set_static_overlay(controller.safe_areas, controller.guides);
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
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(640.), px(360.)),
                cx,
            ))),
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

struct PopoutView {
    owner: WeakEntity<Controller>,
    surface: crate::linux::viewer::LinuxViewerSurface,
}

impl Render for PopoutView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let owner = self.owner.clone();
        let surface = self.surface.clone();
        div()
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
                        let size_changed = surface.requested_size() != Some(requested);
                        surface.set_requested_size(requested);
                        let runtime = view.viewer.clone();
                        let channels = view.channels;
                        let draw_in_flight = view.viewer_draw_in_flight.clone();
                        let invalidated = surface.take_invalidated();
                        let should_draw = invalidated
                            || size_changed
                            || runtime.as_ref().is_some_and(|viewer| {
                                viewer.status().playing
                                    || surface
                                        .latest_texture::<gpui_wgpu::wgpu::Texture>()
                                        .is_none()
                            });
                        if should_draw && let Some(viewer) = runtime {
                            if draw_in_flight
                                .compare_exchange(
                                    false,
                                    true,
                                    std::sync::atomic::Ordering::AcqRel,
                                    std::sync::atomic::Ordering::Acquire,
                                )
                                .is_ok()
                            {
                                let request = pm_engine_service::runtime::ViewerDrawRequest {
                                    snapshot: None,
                                    presentation_size: requested,
                                    channels,
                                    scrubbing: false,
                                };
                                let draw = cx
                                    .background_executor()
                                    .spawn(async move { viewer.draw(request) });
                                let in_flight = draw_in_flight.clone();
                                let owner = owner.clone();
                                let completion_surface = surface.clone();
                                let completion_epoch = surface.invalidation_epoch();
                                cx.spawn(async move |cx| {
                                    let drawn = draw.await;
                                    in_flight.store(false, std::sync::atomic::Ordering::Release);
                                    if drawn.is_ok()
                                        || completion_surface.invalidation_epoch()
                                            != completion_epoch
                                    {
                                        let _ = owner.update(cx, |_, cx| cx.notify());
                                    }
                                })
                                .detach();
                            } else if invalidated || size_changed {
                                // The frame in flight can predate this input or size. Keep the
                                // invalidation pending; its completion repaint starts another.
                                surface.invalidate();
                            }
                        }
                        let (texture, _) = surface.latest_texture::<gpui_wgpu::wgpu::Texture>()?;
                        Some((origin, composition, scale, texture, surface.static_lines()))
                    },
                    move |bounds, picture, window, _cx| {
                        window.paint_quad(PaintQuad::new(bounds).background(black()));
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
    }
}

/// The real viewer surface mounted in the compile-shell bridge. The canvas
/// paints exactly the texture accepted by the Linux surface sink; no test or
/// compatibility bitmap is substituted for it.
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
    let draw_in_flight = controller.viewer_draw_in_flight.clone();
    let controller_entity = _cx.weak_entity();
    Some(
        canvas(
            move |bounds, window, cx| {
                let controller = controller_entity.upgrade()?;
                let (frame, runtime, channels, lines, marks) = {
                    let view = controller.read(cx);
                    let frame = view.composition_frame()?;
                    (
                        frame,
                        view.viewer.clone(),
                        view.channels,
                        view.gizmo_lines.clone(),
                        view.gizmo_marks.clone(),
                    )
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
                let size_changed = surface.requested_size() != Some(requested);
                surface.set_requested_size(requested);
                let invalidated = surface.take_invalidated();
                let should_draw = invalidated
                    || size_changed
                    || runtime.as_ref().is_some_and(|viewer| {
                        viewer.status().playing
                            || surface
                                .latest_texture::<gpui_wgpu::wgpu::Texture>()
                                .is_none()
                    });
                if should_draw && let Some(viewer) = runtime.clone() {
                    if draw_in_flight
                        .compare_exchange(
                            false,
                            true,
                            std::sync::atomic::Ordering::AcqRel,
                            std::sync::atomic::Ordering::Acquire,
                        )
                        .is_ok()
                    {
                        let request = pm_engine_service::runtime::ViewerDrawRequest {
                            snapshot: None,
                            presentation_size: requested,
                            channels,
                            scrubbing: false,
                        };
                        let draw = cx
                            .background_executor()
                            .spawn(async move { viewer.draw(request) });
                        let in_flight = draw_in_flight.clone();
                        let controller_entity = controller_entity.clone();
                        let completion_surface = surface.clone();
                        let completion_epoch = surface.invalidation_epoch();
                        cx.spawn(async move |cx| {
                            let drawn = draw.await;
                            in_flight.store(false, std::sync::atomic::Ordering::Release);
                            if drawn.is_ok()
                                || completion_surface.invalidation_epoch() != completion_epoch
                            {
                                let _ = controller_entity.update(cx, |_, cx| cx.notify());
                            }
                        })
                        .detach();
                    } else if invalidated || size_changed {
                        // The frame in flight can predate this input or size. Keep the
                        // invalidation pending; its completion repaint starts another.
                        surface.invalidate();
                    }
                }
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
                window.paint_quad(PaintQuad::new(bounds).background(black()));
                let Some((frame, texture, static_lines, lines, marks)) = picture else {
                    return;
                };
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
                paint_viewer_overlay(window, frame, &static_lines, &lines, &marks);
            },
        )
        .size_full()
        .into_any_element(),
    )
}

/// Compile-time use of the neutral surface contract the fanout implements.
pub(crate) fn surface_contract(
    surface: &crate::linux::viewer::ViewerSurfaceFanout,
) -> pm_engine_service::runtime::ViewerSurfaceHandle {
    surface.engine_handle()
}
