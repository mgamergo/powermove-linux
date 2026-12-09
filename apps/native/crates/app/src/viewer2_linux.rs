//! Linux compile-closure viewer implementation for the real controller. It
//! reuses the shipping Linux presentation surface and fanout; the controller
//! owns policy and transport while GPUI owns only painting.
use crate::session::Controller;
pub use crate::viewer_model::{Action, CHANNELS, OutputMode};
use gpui::{prelude::*, *};
use pm_engine_service::{Channels, runtime::ViewerSurface};

pub struct Popout {
    pub surface: crate::linux::viewer::LinuxViewerSurface,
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
            }
            Action::Grid => {
                self.grid = !self.grid;
                self.apply_viewer_options();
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
                self.message =
                    "The popout viewer window is not mounted in the Linux compile shell".into();
            }
            _ => {
                self.message = format!("Viewer action {action:?} is outside this Linux closure");
            }
        }
        cx.notify();
    }

    /// Applies controller-owned output, overlay, grid and quality policy to
    /// the real Linux surface/runtime. Channel choice is carried in controller
    /// state and consumed by the Linux draw request path; it is not a render
    /// or export setting.
    pub fn apply_viewer_options(&mut self) {
        match self.viewer_surface.set_output_mode(self.output_mode) {
            Ok(_) => {}
            Err(unsupported) => {
                self.output_mode = self.viewer_surface.output_mode();
                self.message = format!(
                    "{unsupported}. Linux viewer output is SDR; HDR output is a known capability gap."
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
    }

    /// Reattaches popout presentation state after a viewer replacement. The
    /// fanout itself already points at the replacement runtime; this reapplies
    /// controller-owned policy to every popout surface.
    pub fn rebuild_popout_viewer(&mut self) {
        if self.popout.is_some() {
            self.apply_viewer_options();
        }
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
    let composition = controller.dimensions;
    let runtime = controller.viewer.clone();
    let channels = controller.channels;
    let draw_in_flight = controller.viewer_draw_in_flight.clone();
    let controller_entity = _cx.weak_entity();
    Some(
        canvas(
            move |bounds, window, cx| {
                let width = f64::from(bounds.size.width);
                let height = f64::from(bounds.size.height);
                if width <= 0. || height <= 0. {
                    return None;
                }
                let scale = (width / composition[0].max(1.))
                    .min(height / composition[1].max(1.))
                    .max(0.001);
                let shown = [composition[0] * scale, composition[1] * scale];
                let origin = gpui::point(
                    bounds.origin.x + px(((width - shown[0]) / 2.) as f32),
                    bounds.origin.y + px(((height - shown[1]) / 2.) as f32),
                );
                let factor = f64::from(window.scale_factor());
                let requested = [
                    (shown[0] * factor).ceil().max(1.) as u32,
                    (shown[1] * factor).ceil().max(1.) as u32,
                ];
                surface.set_requested_size(requested);
                let should_draw = runtime.as_ref().is_some_and(|viewer| {
                    viewer.status().playing
                        || surface
                            .latest_texture::<gpui_wgpu::wgpu::Texture>()
                            .is_none()
                });
                if should_draw
                    && let Some(viewer) = runtime.clone()
                    && draw_in_flight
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
                    cx.spawn(async move |cx| {
                        let _ = draw.await;
                        in_flight.store(false, std::sync::atomic::Ordering::Release);
                        let _ = controller_entity.update(cx, |_, cx| cx.notify());
                    })
                    .detach();
                }
                let (texture, _presented) = surface.latest_texture::<gpui_wgpu::wgpu::Texture>()?;
                Some((
                    Bounds::new(origin, size(px(shown[0] as f32), px(shown[1] as f32))),
                    texture,
                ))
            },
            move |bounds, picture, window, _cx| {
                window.paint_quad(PaintQuad::new(bounds).background(black()));
                let Some((frame, texture)) = picture else {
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
