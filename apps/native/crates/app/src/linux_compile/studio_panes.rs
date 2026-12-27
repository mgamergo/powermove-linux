//! Linux Studio panes draw through the main viewer's serialized preview worker.
//! Only the first tile owns the transport, tools, scopes and output surfaces.
use crate::session::Controller;
use gpui::{
    AnyElement, Bounds, Context, DevicePixels, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, ScrollWheelEvent, SurfaceSource, Window, black, canvas, div,
    point, prelude::*, px, rgb, size,
};
use pm_engine_service::{
    runtime::{StudioFrame, ViewerTexture},
    studio::{Axis, Pane as EnginePane, Preview, ViewCamera},
};
use pm_scene3d::navigation::Vec3;
use pm_shell::{MenuEntry, layout::Rect};
use std::rc::Rc;

include!("../studio_geometry.rs");

pub struct Pane {
    look: Look,
    tier: Preview,
    pan: [f64; 2],
    zoom: f64,
    press: Option<([f32; 2], bool)>,
    frame: Option<(StudioFrame, ViewerTexture)>,
    pending: Option<Rc<()>>,
    failed: Option<StudioFrame>,
}

pub(crate) fn part_menu_rows(input: &serde_json::Value) -> Vec<serde_json::Value> {
    use serde_json::{Value, json};
    let current = input["current"].as_str();
    let mut rows = vec![json!({
        "id":"__whole__", "label":"Whole Model", "checked":current.is_none(),
    })];
    let mut materials: std::collections::BTreeMap<&str, Vec<Value>> = Default::default();
    let mut modified = Vec::new();
    let mut parts = Vec::new();
    for part in input["parts"].as_array().into_iter().flatten() {
        let Some(key) = part["v"].as_str() else {
            continue;
        };
        let label = part["label"]
            .as_str()
            .or_else(|| part["rawName"].as_str())
            .unwrap_or(key);
        let mut row = json!({"id":key, "label":label, "checked":current == Some(key)});
        if let Some(material) = part["material"].as_str().filter(|name| !name.is_empty()) {
            materials.entry(material).or_default().push(row.clone());
        }
        if part["modified"] == true {
            modified.push(row.clone());
        }
        let depth = part["depth"].as_u64().unwrap_or(0).min(6) as usize;
        row["label"] = json!(format!("{}{label}", "  ".repeat(depth)));
        parts.push(row);
    }
    if !modified.is_empty() {
        rows.push(json!({"label":"Modified Parts", "children":modified}));
    }
    if materials.len() > 1 {
        let groups = materials
            .into_iter()
            .map(|(name, children)| json!({"label":name, "children":children}))
            .collect::<Vec<_>>();
        rows.push(json!({"label":"By Material", "children":groups}));
    }
    if !parts.is_empty() {
        rows.push(Value::Null);
        rows.extend(parts);
    }
    rows
}

fn same_frame(a: &StudioFrame, b: &StudioFrame) -> bool {
    a.snapshot.document.edition() == b.snapshot.document.edition()
        && a.time == b.time
        && a.size == b.size
        && a.pane == b.pane
}

fn fit(tile: Rect, dimensions: [f64; 2]) -> Rect {
    let [w, h] = dimensions.map(|v| v.max(1.) as f32);
    let scale = (tile.w / w).min(tile.h / h).max(0.);
    Rect {
        x: tile.x + (tile.w - w * scale) / 2.,
        y: tile.y + (tile.h - h * scale) / 2.,
        w: w * scale,
        h: h * scale,
    }
}

fn normalized(frame: Rect, point: Point<Pixels>) -> [f32; 2] {
    [
        (f32::from(point.x) - frame.x) / frame.w.max(1.),
        (f32::from(point.y) - frame.y) / frame.h.max(1.),
    ]
}

impl Controller {
    pub(crate) fn apply_studio_camera(&mut self) {
        let Some(viewer) = &self.viewer else { return };
        if !viewer.capabilities().studio_navigation {
            return;
        }
        let tier = self
            .published
            .as_ref()
            .and_then(|p| p.ui_state.viewer.get("studioTier"))
            .and_then(pm_model::Value::as_str)
            .and_then(|tier| Preview::parse(tier).ok())
            .unwrap_or(Preview::Fast);
        match viewer.studio_pane(EnginePane {
            camera: self.builtins.studio_view.into(),
            tier,
        }) {
            Ok(true) => self.invalidate_viewer_frames(),
            Ok(false) => {}
            Err(error) => self.message = error.to_string(),
        }
    }

    pub(crate) fn sync_studio_panes(&mut self, cx: &mut Context<Self>) {
        self.apply_studio_camera();
        let mut count = 1;
        if let Some(p) = self.published.clone() {
            let requested = match p
                .ui_state
                .viewer
                .get("studioViews")
                .and_then(pm_model::Value::as_str)
            {
                Some("2") => 2,
                Some("4") => 4,
                _ => 1,
            };
            let previous = self.studio_pane_scenes.owner.clone();
            if self.cached_studio_scene(&p, requested, cx).is_some() {
                count = requested;
            }
            if previous != self.studio_pane_scenes.owner {
                self.studio_panes.clear();
            }
        }
        self.studio_panes.resize_with(count - 1, || Pane {
            look: Look::Shot,
            tier: Preview::Fast,
            pan: [0.; 2],
            zoom: 1.,
            press: None,
            frame: None,
            pending: None,
            failed: None,
        });
        let old = self.host.borrow().viewer_split.replace(count as u8);
        if old != count as u8 {
            for (index, pane) in self
                .studio_panes
                .iter_mut()
                .enumerate()
                .skip(old.saturating_sub(1) as usize)
            {
                pane.look = default_look(index, count);
            }
            cx.notify();
        }
    }

    pub(crate) fn open_studio_add_menu(&mut self) {
        let host = self.host.borrow();
        let (x, y) = host.mouse_position();
        host.context_menu(&Self::studio_add_rows(), x, y);
    }

    pub(crate) fn studio_add_rows() -> Vec<MenuEntry> {
        pm_shell::menu::new3d()
            .into_iter()
            .map(|item| {
                if let Some(kind) = item.args.first().and_then(|v| v.as_str()) {
                    MenuEntry::item(item.label, format!("new3d:{kind}"))
                } else {
                    MenuEntry::separator()
                }
            })
            .collect()
    }

    pub(crate) fn studio_pane_command(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        let Some((index, choice)) = name
            .strip_prefix("studio.pane:")
            .and_then(|s| s.split_once(':'))
        else {
            return false;
        };
        let Some(pane) = index
            .parse::<usize>()
            .ok()
            .and_then(|i| self.studio_panes.get_mut(i))
        else {
            return false;
        };
        if let Some((look, _)) = choice.parse::<usize>().ok().and_then(|i| LOOKS.get(i)) {
            pane.look = *look;
            pane.pan = [0.; 2];
            pane.zoom = 1.;
        } else if let Ok(tier) = Preview::parse(choice) {
            pane.tier = tier;
        } else {
            return false;
        }
        pane.failed = None;
        cx.notify();
        true
    }

    fn studio_pane_menu(&self, index: usize, point: Point<Pixels>) {
        let Some(pane) = self.studio_panes.get(index) else {
            return;
        };
        let mut entries: Vec<_> = LOOKS
            .iter()
            .enumerate()
            .map(|(i, (look, name))| {
                MenuEntry::item(*name, format!("studio.pane:{index}:{i}"))
                    .checked(pane.look == *look)
            })
            .collect();
        entries.push(MenuEntry::separator());
        for (tier, key, label) in [
            (Preview::Fast, "fast", "Fast"),
            (Preview::Live, "live", "Rendered"),
            (Preview::Refine, "refine", "Quality"),
        ] {
            entries.push(
                MenuEntry::item(label, format!("studio.pane:{index}:{key}"))
                    .checked(pane.tier == tier),
            );
        }
        self.host
            .borrow()
            .context_menu(&entries, point.x.into(), point.y.into());
    }

    fn pick_tile(&mut self, index: usize, uv: [f32; 2], cx: &mut Context<Self>) {
        if !uv.iter().all(|v| (0. ..=1.).contains(v)) {
            return;
        }
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        let Some((frame, _)) = self.studio_panes.get(index).and_then(|p| p.frame.as_ref()) else {
            return;
        };
        let frame = frame.clone();
        cx.spawn(async move |this, cx| {
            let pick = frame.clone();
            let Ok(reply) = cx
                .background_executor()
                .spawn(async move { viewer.pick_studio(&pick, uv) })
                .await
            else {
                return;
            };
            let _ = this.update(cx, |v, cx| {
                if !v
                    .studio_panes
                    .get(index)
                    .and_then(|p| p.frame.as_ref())
                    .is_some_and(|(shown, _)| same_frame(shown, &frame))
                {
                    return;
                }
                let ids = reply.hit.map(|h| vec![h.layer]).unwrap_or_default();
                v.call(
                    pm_kernel::SelectionCall::Layers { ids, add: false }
                        .user()
                        .into(),
                    cx,
                );
            });
        })
        .detach();
    }

    pub(crate) fn studio_tiles(
        &mut self,
        bounds: Rect,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut result = Vec::new();
        let Some(scene) = self
            .studio_pane_scenes
            .ready
            .as_ref()
            .and_then(|(_, s)| s.as_ref())
        else {
            return result;
        };
        let Some(viewer) = self.viewer.clone() else {
            return result;
        };
        let Some(main) = viewer.studio_frame() else {
            return result;
        };
        let tiles = self.host.borrow().viewer_tiles.borrow().clone();
        let t = pm_shell::scale();
        for (index, (pane, tile)) in self
            .studio_panes
            .iter_mut()
            .zip(tiles.into_iter().skip(1))
            .enumerate()
        {
            let picture = fit(tile, self.dimensions);
            let camera = match pane.look {
                Look::Shot => ViewCamera::Active,
                Look::Axis(axis) => framed(ortho(axis, scene.bounds), axis, pane.pan, pane.zoom),
            };
            let frame = StudioFrame {
                snapshot: if pane.look == Look::Shot {
                    main.snapshot.clone()
                } else {
                    scene.flat.clone()
                },
                pane: EnginePane {
                    camera,
                    tier: pane.tier,
                },
                time: main.time,
                size: pm_protocol::common::Size::new(
                    (picture.w * window.scale_factor()).ceil().max(1.) as u32,
                    (picture.h * window.scale_factor()).ceil().max(1.) as u32,
                ),
            };
            let span = match frame.pane.camera {
                ViewCamera::Orthographic { span, .. } => span,
                _ => 0.,
            };
            if pane.pending.is_none()
                && !pane
                    .frame
                    .as_ref()
                    .is_some_and(|(shown, _)| same_frame(shown, &frame))
                && !pane
                    .failed
                    .as_ref()
                    .is_some_and(|failed| same_frame(failed, &frame))
            {
                let token = Rc::new(());
                pane.pending = Some(token.clone());
                let viewer = viewer.clone();
                cx.spawn(async move |this, cx| {
                    let request = frame.clone();
                    let drawn = cx
                        .background_executor()
                        .spawn(async move { viewer.draw_studio(&request) })
                        .await;
                    let _ = this.update(cx, |v, cx| {
                        let Some(pane) = v.studio_panes.get_mut(index) else {
                            return;
                        };
                        if !pane
                            .pending
                            .as_ref()
                            .is_some_and(|pending| Rc::ptr_eq(pending, &token))
                        {
                            return;
                        }
                        pane.pending = None;
                        match drawn {
                            Ok(texture) => {
                                pane.frame = Some((frame, texture));
                                pane.failed = None;
                            }
                            Err(error) => {
                                pane.failed = Some(frame);
                                v.message = format!("3D view: {error}");
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            let texture = pane
                .frame
                .as_ref()
                .and_then(|(_, texture)| texture.get::<gpui_wgpu::wgpu::Texture>());
            let look = LOOKS
                .iter()
                .find(|(look, _)| *look == pane.look)
                .map_or("", |(_, name)| *name);
            let tier = match pane.tier {
                Preview::Fast => "Fast",
                Preview::Live => "Rendered",
                _ => "Quality",
            };
            let child = div()
                .absolute()
                .left(px(tile.x - bounds.x))
                .top(px(tile.y - bounds.y))
                .w(px(tile.w))
                .h(px(tile.h))
                .overflow_hidden()
                .bg(black())
                .occlude()
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |v, e: &MouseDownEvent, _, _| {
                                if let Some(pane) = v.studio_panes.get_mut(index) {
                                    pane.press = Some((normalized(picture, e.position), false));
                                }
                            }),
                        )
                        .on_mouse_move(cx.listener(move |v, e: &MouseMoveEvent, _, cx| {
                            if e.pressed_button != Some(MouseButton::Left) {
                                return;
                            }
                            let Some(pane) = v.studio_panes.get_mut(index) else {
                                return;
                            };
                            if let Some((last, moved)) = &mut pane.press {
                                let uv = normalized(picture, e.position);
                                let dx = uv[0] - last[0];
                                let dy = uv[1] - last[1];
                                if !*moved && (dx * picture.w).hypot(dy * picture.h) < 3. {
                                    return;
                                }
                                *last = uv;
                                *moved = true;
                                pane.pan[0] -= (dx * picture.w / picture.h.max(1.)) as f64 * span;
                                pane.pan[1] += dy as f64 * span;
                                cx.notify();
                            }
                        }))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(move |v, e: &MouseUpEvent, _, cx| {
                                if v.studio_panes
                                    .get_mut(index)
                                    .and_then(|p| p.press.take())
                                    .is_some_and(|(_, moved)| !moved)
                                {
                                    v.pick_tile(index, normalized(picture, e.position), cx);
                                }
                            }),
                        )
                        .on_scroll_wheel(cx.listener(move |v, e: &ScrollWheelEvent, _, cx| {
                            if let Some(pane) = v.studio_panes.get_mut(index)
                                && pane.look != Look::Shot
                            {
                                let dy = f32::from(e.delta.pixel_delta(px(16.)).y) as f64;
                                pane.zoom =
                                    (pane.zoom * (1. - dy * 0.01).clamp(0.5, 1.5)).clamp(0.02, 50.);
                                cx.stop_propagation();
                                cx.notify();
                            }
                        }))
                        .child(
                            canvas(
                                |_, _, _| (),
                                move |_, _, window, _| {
                                    if let Some(texture) = texture {
                                        let size_px = size(
                                            DevicePixels(texture.width() as i32),
                                            DevicePixels(texture.height() as i32),
                                        );
                                        window.paint_surface(
                                            Bounds::new(
                                                point(px(picture.x), px(picture.y)),
                                                size(px(picture.w), px(picture.h)),
                                            ),
                                            SurfaceSource::Texture {
                                                texture,
                                                size: size_px,
                                            },
                                        );
                                    }
                                },
                            )
                            .size_full(),
                        ),
                )
                .child({
                    let hover = t.colors.hover;
                    div()
                        .absolute()
                        .top(px(t.space.md))
                        .left(px(t.space.md))
                        .id(("studio-pane", index))
                        .role(gpui::Role::Button)
                        .aria_label(format!("{look}, {tier}"))
                        .cursor_pointer()
                        .min_h(px(t.metrics.hit))
                        .flex()
                        .items_center()
                        .bg(rgb(t.colors.floating))
                        .border_1()
                        .border_color(rgb(t.colors.separator))
                        .hover_style(move |s| s.bg(rgb(hover)))
                        .rounded(px(t.radius.sm))
                        .px(px(t.space.md))
                        .text_color(rgb(t.colors.text))
                        .text_size(px(t.typography.minimum))
                        .font_weight(gpui::FontWeight(t.typography.medium_weight))
                        .child(format!("{look} · {tier} ▾"))
                        .on_click(cx.listener(move |v, _, window, cx| {
                            v.studio_pane_menu(index, window.mouse_position());
                            cx.notify();
                        }))
                });
            result.push(child.into_any_element());
        }
        result
    }
}

#[cfg(test)]
mod linux_tests {
    use super::*;
    #[test]
    fn part_menu_keeps_stable_keys_when_nested_names_repeat() {
        use serde_json::json;
        let rows = part_menu_rows(&json!({
            "current":"right",
            "parts":[
                {"label":"Wheel","v":"left","material":"Blue"},
                {"label":"Wheel","v":"right","material":"Red","modified":true,"depth":1}
            ]
        }));
        assert_eq!(rows[0]["id"], "__whole__");
        assert_eq!(rows[0]["checked"], false);
        assert_eq!(rows[1]["children"][0]["id"], "right");
        assert_eq!(rows[2]["children"][0]["children"][0]["id"], "left");
        assert_eq!(rows.last().unwrap()["checked"], true);
        assert_eq!(rows.last().unwrap()["id"], "right");
    }

    #[test]
    fn tile_picking_uses_the_letterboxed_picture_in_window_coordinates() {
        let tile = Rect {
            x: 100.,
            y: 40.,
            w: 200.,
            h: 200.,
        };
        let picture = fit(tile, [1920., 1080.]);
        assert_eq!(normalized(picture, point(px(200.), px(140.))), [0.5, 0.5]);
        assert!(normalized(picture, point(px(200.), px(50.)))[1] < 0.);
    }
}
