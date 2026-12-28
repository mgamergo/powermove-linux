//! In-app source preview. Its cursor and decoded frames belong to the Project
//! panel and never move the composition's transport.
use crate::{
    media_thumbs::{self, Item},
    session::Controller,
};
use gpui::{prelude::*, *};
use pm_design::{Elevation, Text};
use pm_panel_media::Stamp;
use pm_shell::kit::{Recipes, ink};
use pm_shell::symbol::{Weight, rasterize};
use std::{
    cell::Cell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub(crate) struct ProjectPreview {
    owner: Stamp,
    item: Item,
    name: String,
    duration: Option<f64>,
    pub(crate) seconds: f64,
    picture: Option<Arc<RenderImage>>,
    loading: bool,
    position: (usize, usize),
    cancel: Arc<AtomicBool>,
}

impl Drop for ProjectPreview {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl ProjectPreview {
    fn current(&self, controller: &Controller) -> bool {
        controller.published.as_ref().is_some_and(|p| {
            p.project == self.owner.project
                && p.snapshot.doc_id == self.owner.document
                && p.revision() == self.owner.revision
        }) && controller.media_base.originals.get(&self.item.asset) == Some(&self.item.path)
    }
}

impl Controller {
    pub(crate) fn clear_project_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(mut preview) = self.builtins.project_preview.take() {
            self.ghost_retired.extend(preview.picture.take());
            cx.notify();
        }
    }

    pub(crate) fn seek_project_preview(&mut self, id: &str, seconds: f64, cx: &mut Context<Self>) {
        let Some(preview) = self.builtins.project_preview.as_ref() else {
            return;
        };
        if !preview.current(self)
            || preview.item.asset != id
            || !seconds.is_finite()
            || preview.item.kind == "image"
        {
            return;
        }
        let Some(duration) = preview.duration else {
            return;
        };
        let seconds = seconds.clamp(0., duration);
        if preview.item.kind == "audio" {
            // The waveform covers the entire source and can stay in flight.
            self.builtins.project_preview.as_mut().unwrap().seconds = seconds;
            cx.notify();
        } else {
            self.show_project_preview(preview.owner.clone(), id.to_owned(), seconds, cx);
        }
    }

    pub(crate) fn show_project_preview(
        &mut self,
        owner: Stamp,
        id: String,
        seconds: f64,
        cx: &mut Context<Self>,
    ) {
        self.clear_project_preview(cx);
        let Some(record) = self
            .published
            .as_ref()
            .and_then(|p| p.snapshot.root())
            .and_then(|r| r.get("assets"))
            .and_then(|a| a.get(&id))
        else {
            return;
        };
        let Some(item) = self
            .media_base
            .originals
            .get(&id)
            .and_then(|path| media_thumbs::item_of(&id, record, path.clone()))
        else {
            return;
        };
        let number = |key: &str| {
            record
                .get(key)
                .and_then(pm_model::Node::as_f64)
                .filter(|n| n.is_finite() && *n > 0.)
        };
        let duration = number("dur").or_else(|| number("duration"));
        let at = duration.map_or(seconds, |end| {
            // A seek to the exclusive end must show a frame, not EOF.
            seconds.min((end - 1. / number("fps").unwrap_or(30.)).max(0.))
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let name = record
            .get("name")
            .and_then(pm_model::Node::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| id.clone());
        self.builtins.project_preview = Some(ProjectPreview {
            owner,
            item: item.clone(),
            name,
            duration,
            seconds,
            picture: None,
            loading: true,
            position: (1, 1),
            cancel: cancel.clone(),
        });
        cx.notify();
        let runtime = self.builtins.runtime.clone();
        cx.spawn(async move |this, cx| {
            let worker_cancel = cancel.clone();
            let (selection, picture) = cx
                .background_executor()
                .spawn(async move {
                    let selection = runtime.map(|r| r.project_selection()).unwrap_or_default();
                    let picture = media_thumbs::source_picture(&item, at, &worker_cancel);
                    (selection, picture)
                })
                .await;
            let _ = this.update(cx, |controller, cx| {
                let Some(preview) = controller.builtins.project_preview.as_ref() else {
                    return;
                };
                if !Arc::ptr_eq(&preview.cancel, &cancel) || !preview.current(controller) {
                    return;
                }
                let preview = controller.builtins.project_preview.as_mut().unwrap();
                let selected: Vec<_> = selection
                    .iter()
                    .filter(|asset| controller.media_base.originals.contains_key(*asset))
                    .collect();
                if let Some(index) = selected.iter().position(|asset| **asset == id) {
                    preview.position = (index + 1, selected.len());
                }
                preview.picture = picture.map(Arc::new);
                preview.loading = false;
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn project_preview_element(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let preview = self.builtins.project_preview.as_ref()?;
        if !preview.current(self) {
            self.clear_project_preview(cx);
            return None;
        }
        let tokens = pm_shell::scale();
        let image = preview.picture.clone().map(|picture| {
            img(ImageSource::Render(picture))
                .size_full()
                .object_fit(ObjectFit::Contain)
        });
        let missing = if preview.loading {
            "Loading preview…"
        } else {
            "Preview unavailable"
        };
        let seek = preview
            .duration
            .filter(|_| preview.item.kind != "image")
            .map(|duration| {
                let bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
                let drawn = bounds.clone();
                let id = preview.item.asset.clone();
                div()
                    .id("project-preview-seek")
                    .relative()
                    .h(px(6.))
                    .w_full()
                    .rounded_full()
                    .overflow_hidden()
                    .cursor_pointer()
                    .bg(ink(tokens.colors.text, 0.14))
                    .child(
                        canvas(move |rect, _, _| drawn.set(rect), |_, _, _, _| {})
                            .absolute()
                            .inset_0()
                            .size_full(),
                    )
                    .child(
                        div()
                            .h_full()
                            .w(relative((preview.seconds / duration) as f32))
                            .rounded_full()
                            .bg(rgb(tokens.colors.accent)),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, e: &MouseDownEvent, _, cx| {
                            let rect = bounds.get();
                            if rect.size.width > px(0.) {
                                let fraction = (e.position.x - rect.origin.x) / rect.size.width;
                                v.seek_project_preview(&id, duration * f64::from(fraction), cx);
                            }
                            cx.stop_propagation();
                        }),
                    )
            });
        let time = if seek.is_some() {
            format!(" · {:.2} s", preview.seconds)
        } else {
            String::new()
        };
        let close_glyph = rasterize(
            "xmark",
            tokens.metrics.symbol_inline,
            Weight::Medium,
            tokens.colors.secondary,
            2.,
        );
        let close = div()
            .id("project-preview-close")
            .role(Role::Button)
            .aria_label("Close Preview")
            .size(px(tokens.metrics.hit))
            .rounded(px(tokens.radius.sm))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover_style(|s| s.bg(ink(tokens.colors.text, tokens.translucency.hover)))
            .children(close_glyph.map(|g| img(ImageSource::Render(g)).size(px(tokens.metrics.symbol_inline))))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| {
                    v.clear_project_preview(cx);
                    cx.stop_propagation();
                }),
            );
        let outer_radius = tokens.radius.xl;
        let pad = tokens.space.lg;
        Some(
            div()
                .id("project-preview")
                .absolute()
                .right(px(tokens.space.xl))
                .bottom(px(56.))
                .w(px(460.))
                .max_w_full()
                .p(px(pad))
                .corner(tokens, outer_radius)
                .bg(rgb(tokens.colors.floating))
                .elevated(tokens, Elevation::Menu)
                .flex()
                .flex_col()
                .gap(px(tokens.space.md))
                .occlude()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(tokens.space.md))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_role(tokens, Text::Title)
                                .text_color(rgb(tokens.colors.text))
                                .child(preview.name.clone()),
                        )
                        .child(close),
                )
                .child(
                    div()
                        .h(px(270.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(tokens.radius.nested(outer_radius, pad)))
                        .overflow_hidden()
                        .bg(rgb(tokens.colors.viewer))
                        .children(image)
                        .when(preview.picture.is_none(), |d| {
                            d.child(
                                div()
                                    .text_role(tokens, Text::Caption)
                                    .text_color(rgb(tokens.colors.muted))
                                    .child(missing),
                            )
                        }),
                )
                .children(seek)
                .child(
                    div()
                        .text_role(tokens, Text::Caption)
                        .text_color(rgb(tokens.colors.muted))
                        .child(format!(
                            "{} · item {} of {}{time}",
                            preview.item.kind, preview.position.0, preview.position.1
                        )),
                )
                .into_any_element(),
        )
    }
}
