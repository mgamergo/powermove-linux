//! Linux compile-closure builtins host. This runs the real pm-builtins panel
//! runtime for the controller; extension hosting remains capability-gated off.
use crate::seams::modal::{ModalHost, ModalId, ModalPlacement};
use crate::session::Controller;
use gpui::{App, Context, Entity, WeakEntity, Window, prelude::*};
use pm_builtins::Publication;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    sync::Arc,
};

pub struct Host {
    pub export_job: Option<Arc<crate::export_coordinator::Run>>,
    pub export_retry: Option<crate::export_coordinator::Frozen>,
    pub export_destination: Option<crate::export_coordinator::Destination>,
    pub export_without_offline: std::collections::BTreeSet<String>,
    #[cfg(test)]
    pub export_engine_executable: Option<std::path::PathBuf>,
    pub export_tasks: std::sync::Arc<std::sync::Mutex<pm_promedia::tasks::BackgroundTasks>>,
    pub media_observed: bool,
    /// A ruler scrub is in progress; its final time writes once it ends.
    pub scrubbing: bool,
    pub scrub_time: Option<f64>,
    pub runtime: Option<Arc<pm_builtins::Builtins>>,
    pub publications: usize,
    pub platform_requests: usize,
    /// Platform requests not yet answered by the controller.
    pub requests: std::collections::VecDeque<pm_builtins::PlatformRequest>,
    pub fact_updates: usize,
    /// First publications whose SurfaceView has not been laid out yet.
    pub pending: BTreeMap<String, Publication>,
    pub views: BTreeMap<String, Entity<crate::v4_view::SurfaceView>>,
    pub natives: crate::v4_view::Natives,
    pub timeline: Option<Entity<crate::timeline_surface::TimelineSurface>>,
    pub gizmos: Option<Entity<crate::gizmo::GizmoSurface>>,
    pub ready: BTreeSet<String>,
    /// The timeline's open row menu answer while its shell menu is up.
    pub timeline_menu: Option<crate::timeline_surface::Choose>,
    pub timeline_place: Option<(pm_shell::layout::Rect, f32)>,
    pub viewer_place: Option<pm_shell::layout::Rect>,
    pub export_modal: Option<ModalId>,
}

impl Default for Host {
    fn default() -> Self {
        Self {
            export_job: None,
            export_retry: None,
            export_destination: None,
            export_without_offline: Default::default(),
            #[cfg(test)]
            export_engine_executable: None,
            export_tasks: Default::default(),
            media_observed: false,
            scrubbing: false,
            scrub_time: None,
            runtime: None,
            publications: 0,
            platform_requests: 0,
            requests: Default::default(),
            fact_updates: 0,
            pending: BTreeMap::new(),
            views: BTreeMap::new(),
            natives: crate::v4_view::Natives::default(),
            timeline: None,
            gizmos: None,
            ready: BTreeSet::new(),
            timeline_menu: None,
            timeline_place: None,
            viewer_place: None,
            export_modal: None,
        }
    }
}

/// Timeline actions backed by the compile-shell controller. Editing gestures
/// themselves are already planned by the shared timeline surface; this adapter
/// owns only transport, status, menus and the few shell effects that have a
/// real Linux implementation.
struct CompileTimelineDelegate(WeakEntity<Controller>);

impl CompileTimelineDelegate {
    fn report_text(&self, text: String, cx: &mut App) {
        let _ = self.0.update(cx, |controller, cx| {
            controller.message = text;
            cx.notify();
        });
    }
}

impl crate::timeline_surface::Delegate for CompileTimelineDelegate {
    fn time(&self, cx: &App) -> f64 {
        self.0.upgrade().map_or(0., |entity| entity.read(cx).time())
    }

    fn seek(&self, seconds: f64, cx: &mut App) {
        let _ = self.0.update(cx, |controller, cx| {
            controller.seek(seconds);
            controller.tick_builtins(cx);
        });
    }

    fn effect(&self, effect: pm_panel_timeline::HostEffect, cx: &mut App) {
        use pm_panel_timeline::HostEffect;
        match effect {
            HostEffect::Seek(time) => self.seek(time, cx),
            HostEffect::Status(message) => self.report(message, cx),
            HostEffect::LockedStrip { message, .. } => {
                self.report(message.unwrap_or_else(|| "Layer is locked".into()), cx);
            }
            HostEffect::Run(name) => self.command(&name, cx),
            HostEffect::TogglePlayback => self.command("play", cx),
            HostEffect::FrameComposition => {
                let _ = self.0.update(cx, |controller, cx| {
                    controller.view.zoom = None;
                    controller.view.pan = [0., 0.];
                    controller.view.scale.set(1.);
                    controller.write_view(None, cx);
                    cx.notify();
                });
            }
            HostEffect::FocusGroup(group) => {
                let _ = self.0.update(cx, |controller, cx| {
                    controller.focus_group = group;
                    controller.bind_composition();
                    controller.update_builtins(cx);
                    cx.notify();
                });
            }
            HostEffect::FitCurves(_, _)
            | HostEffect::OpenComposition(_)
            | HostEffect::ShowLayerMenu(_)
            | HostEffect::EditKeyValues(_)
            | HostEffect::EditVelocity(_)
            | HostEffect::ScaleKeys(_)
            | HostEffect::CopyKeys(_)
            | HostEffect::Import { .. }
            | HostEffect::GatherMenu { .. } => {
                self.report_text(
                    "This timeline action is outside the Linux compile closure".into(),
                    cx,
                );
            }
        }
    }

    fn report(&self, message: String, cx: &mut App) {
        self.report_text(message, cx);
    }

    fn command(&self, name: &str, cx: &mut App) {
        self.run(name, vec![], cx);
    }

    fn run(&self, name: &str, args: Vec<serde_json::Value>, cx: &mut App) {
        let controller = self.0.clone();
        let name = name.to_owned();
        cx.defer(move |cx| {
            if let Some(controller) = controller.upgrade() {
                controller.read(cx).host.borrow().send_command(&name, args);
            }
        });
    }

    fn tracks_view(&self, view: Arc<pm_panel_timeline::TimelineModel>, cx: &mut App) {
        if let Some(runtime) = self
            .0
            .upgrade()
            .and_then(|entity| entity.read(cx).builtins.runtime.clone())
        {
            runtime.update_timeline_view(view);
        }
    }

    fn timeline_outline(
        &self,
        view: Arc<pm_panel_timeline::TimelineModel>,
        refresh: bool,
        cx: &mut App,
    ) {
        if let Some(runtime) = self
            .0
            .upgrade()
            .and_then(|entity| entity.read(cx).builtins.runtime.clone())
        {
            runtime.update_timeline_outline(view, refresh);
        }
    }

    fn audio_gain_preview(&self, message: pm_engine_service::audio::GainPreview, cx: &mut App) {
        if let Some(controller) = self.0.upgrade() {
            controller.read(cx).audio_gain_preview(message);
        }
    }

    fn scrubbing(&self, on: bool, cx: &mut App) {
        let _ = self.0.update(cx, |controller, cx| {
            controller.builtins.scrubbing = on;
            if !on {
                controller.finish_scrub();
            }
            controller.tick_builtins(cx);
        });
    }

    fn skim(&self, seconds: Option<f64>, cx: &mut App) {
        let _ = self.0.update(cx, |controller, _| {
            if let Some(viewer) = &controller.viewer {
                let time = seconds
                    .and_then(|seconds| crate::session::frame_start_at(controller.rate, seconds));
                let _ = viewer.skim(
                    time.and_then(|ticks| pm_protocol::common::Ticks::new(ticks).ok()),
                    crate::session::Controller::event_time(),
                );
            }
        });
    }

    fn menu(
        &self,
        items: Vec<serde_json::Value>,
        window: &mut Window,
        cx: &mut App,
        choose: crate::timeline_surface::Choose,
    ) {
        let at = window.mouse_position();
        let _ = self.0.update(cx, |controller, cx| {
            let mut index = 0;
            let entries = timeline_menu_rows(&items, &mut index);
            if entries.is_empty() {
                return;
            }
            controller.builtins.timeline_menu = Some(choose);
            controller
                .host
                .borrow()
                .context_menu(&entries, f32::from(at.x), f32::from(at.y));
            cx.notify();
        });
    }
}

fn timeline_menu_rows(values: &[serde_json::Value], index: &mut usize) -> Vec<pm_shell::MenuEntry> {
    values
        .iter()
        .filter_map(|row| {
            let current = *index;
            *index += 1;
            if row.is_null() {
                return Some(pm_shell::MenuEntry::separator());
            }
            let label = row["label"].as_str()?;
            if let Some(children) = row["children"].as_array() {
                return Some(pm_shell::MenuEntry::submenu(
                    label,
                    timeline_menu_rows(children, index),
                ));
            }
            if row["header"] == true {
                return Some(pm_shell::MenuEntry::header(label));
            }
            let mut item =
                pm_shell::MenuEntry::item(label, format!("linux.compile.timeline.menu.{current}"))
                    .checked(row["checked"] == true);
            item.enabled = row["disabled"] != true;
            Some(item)
        })
        .collect()
}

/// Viewer-gizmo actions backed by the compile-shell controller. The shared
/// gizmo surface owns hit testing and gesture planning; unavailable import and
/// extension-tool side effects are reported rather than silently succeeding.
struct CompileGizmoHost(WeakEntity<Controller>);

impl crate::gizmo::Host for CompileGizmoHost {
    fn sample_color(&self, _: &App) -> Option<crate::colour_picker::SampleSource> {
        crate::colour_picker::portal_sample_source()
    }

    fn time(&self, cx: &App) -> f64 {
        self.0.upgrade().map_or(0., |entity| entity.read(cx).time())
    }

    fn playing(&self, cx: &App) -> bool {
        self.0
            .upgrade()
            .is_some_and(|entity| entity.read(cx).playing())
    }

    fn viewer_grid(&self, cx: &App) -> Option<bool> {
        self.0
            .upgrade()
            .map(|entity| entity.read(cx).viewer_surface.grid())
    }

    fn frame(
        &self,
        _bounds: gpui::Bounds<gpui::Pixels>,
        cx: &App,
    ) -> Option<crate::gizmo::ViewFrame> {
        self.0.upgrade()?.read(cx).composition_frame()
    }

    fn tool(&self, cx: &App) -> crate::gizmo::Tool {
        use crate::gizmo::Tool;
        let Some(controller) = self.0.upgrade() else {
            return Tool::Other;
        };
        match controller.read(cx).tool.as_str() {
            "toolSelect" => Tool::Select,
            "toolHand" => Tool::Hand,
            "toolZoom" => Tool::Zoom,
            "toolRotate" => Tool::Rotate,
            "toolAnchor" => Tool::Anchor,
            "toolShape" => Tool::Shape,
            "toolText" => Tool::Text,
            "toolPen" => Tool::Pen,
            "toolEditPoints" => Tool::EditPoints,
            "toolBend" => Tool::Bend,
            "toolCut" => Tool::Cut,
            _ => Tool::Other,
        }
    }

    fn shape_variant(&self, cx: &App) -> String {
        self.0.upgrade().map_or_else(
            || "rect".into(),
            |entity| entity.read(cx).shape_variant.clone(),
        )
    }

    fn overlay(
        &self,
        lines: Vec<pm_engine_service::OverlayLine>,
        _at: Option<crate::gizmo_layer::Placement>,
        cx: &mut App,
    ) {
        let _ = self.0.update(cx, |controller, cx| {
            controller.gizmo_lines = lines;
            cx.notify();
        });
    }

    fn marks(&self, marks: Vec<crate::gizmo_layer::Mark>, cx: &mut App) {
        let _ = self.0.update(cx, |controller, cx| {
            controller.gizmo_marks = marks;
            cx.notify();
        });
    }

    fn navigate(&self, change: crate::gizmo::Navigate, cx: &mut App) {
        let _ = self.0.update(cx, |controller, cx| {
            let center = controller.viewer_center();
            controller.view.navigate(change, center, 64.);
            controller.write_view(Some(crate::gizmo::NAVIGATION_IDLE), cx);
            cx.notify();
        });
    }

    fn focus_canvas(&self, window: &mut Window, cx: &mut App) {
        let shell = self
            .0
            .upgrade()
            .and_then(|entity| entity.read(cx).shell.clone());
        if let Some(shell) = shell.and_then(|shell| shell.upgrade()) {
            let _ = shell.update(cx, |shell, cx| shell.focus_canvas(window, cx));
        }
    }

    fn layer_menu(&self, layer: Option<String>, window: &mut Window, cx: &mut App) {
        let at = window.mouse_position();
        let _ = self.0.update(cx, |controller, cx| {
            let entries = vec![pm_shell::MenuEntry::item("Fit Composition", "viewer.fit")];
            let _ = layer;
            controller
                .host
                .borrow()
                .context_menu(&entries, f32::from(at.x), f32::from(at.y));
            cx.notify();
        });
    }

    fn report(&self, message: String, cx: &mut App) {
        let _ = self.0.update(cx, |controller, cx| {
            controller.message = message;
            cx.notify();
        });
    }

    fn pause(&self, cx: &mut App) {
        let _ = self.0.update(cx, |controller, cx| {
            controller.transport(pm_protocol::clock::TransportCommand::Pause);
            controller.tick_builtins(cx);
        });
    }

    fn command(&self, name: &str, cx: &mut App) {
        if let Some(controller) = self.0.upgrade() {
            controller.read(cx).host.borrow().send_command(name, vec![]);
        }
    }

    fn drop_project_items(&self, cx: &mut App) {
        self.report(
            "Project-item drops are outside the Linux compile closure".into(),
            cx,
        );
    }

    fn drop_files(&self, _paths: Vec<std::path::PathBuf>, _alt: bool, cx: &mut App) {
        self.report(
            "Viewer file drops are outside the Linux compile closure".into(),
            cx,
        );
    }

    fn drop_effect(&self, _drop: crate::timeline_surface::EffectDrop, cx: &mut App) {
        self.report(
            "Effect drops are outside the Linux compile closure".into(),
            cx,
        );
    }

    fn reveal_in_timeline(&self, layer: &str, cx: &mut App) {
        let timeline = self
            .0
            .upgrade()
            .and_then(|entity| entity.read(cx).builtins.timeline.clone());
        if let Some(timeline) = timeline {
            let layer = layer.to_owned();
            timeline.update(cx, |timeline, cx| timeline.scroll_to_layer(layer, cx));
        }
    }

    fn effect_visible(&self, layer: &str, effect: &str, cx: &App) -> Option<bool> {
        self.0.upgrade().and_then(|entity| {
            entity
                .read(cx)
                .builtins
                .runtime
                .as_ref()?
                .viewer_effect_visible(layer, effect)
        })
    }
}

impl Controller {
    /// Sends a disposable mixer gain edit to the real Linux audio mirror.
    /// The main viewer owns the composition's playback; popout surfaces are
    /// presentation fanout, not independent audio runtimes.
    pub(crate) fn audio_gain_preview(&self, message: pm_engine_service::audio::GainPreview) {
        if let Some(viewer) = &self.viewer
            && let Err(error) = viewer.audio_gain_preview(message)
        {
            eprintln!("gain preview refused: {error}");
        }
    }

    fn viewer_center(&self) -> gpui::Point<gpui::Pixels> {
        if let Some(slot) = self
            .host
            .borrow()
            .viewer_rect
            .get()
            .or(self.builtins.viewer_place)
        {
            return gpui::point(
                gpui::px(slot.x + slot.w / 2.),
                gpui::px(slot.y + slot.h / 2.),
            );
        }
        gpui::point(
            gpui::px((self.view.stage[0] / 2.) as f32),
            gpui::px((self.view.stage[1] / 2.) as f32),
        )
    }

    /// Where the composition is drawn in the window, at what scale. The
    /// shell's viewer slot wins; while the builtin chrome owns the slot the
    /// panel rect recorded by `builtin_panel` is the same geometry.
    pub(crate) fn composition_frame(&self) -> Option<crate::gizmo::ViewFrame> {
        let slot = self
            .host
            .borrow()
            .viewer_rect
            .get()
            .or(self.builtins.viewer_place)?;
        let scale = self.view.scale.get();
        let (w, h) = (self.dimensions[0] * scale, self.dimensions[1] * scale);
        Some(crate::gizmo::ViewFrame {
            origin: gpui::point(
                gpui::px(slot.x + (slot.w - w as f32) / 2. + self.view.shown_pan()[0] as f32),
                gpui::px(slot.y + (slot.h - h as f32) / 2. + self.view.shown_pan()[1] as f32),
            ),
            scale,
            size: self.dimensions,
        })
    }

    fn ensure_builtins_runtime(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Arc<pm_builtins::Builtins>> {
        if let Some(runtime) = &self.builtins.runtime {
            return Some(runtime.clone());
        }
        let project = self.session.as_ref()?.project.clone();
        // A V8 owner thread must never wake GPUI's scheduler directly: tests
        // rightly reject that cross-thread wake and a closing window can race
        // it. Initial mounting is polled below; later controller gestures drain
        // the runtime when they publish facts or answer platform requests.
        let mut runtime = match pm_builtins::Builtins::new(self.kernel.clone(), &project, || {}) {
            Ok(runtime) => runtime,
            Err(error) => {
                self.message = format!("Could not start panels: {error}");
                return None;
            }
        };
        runtime.refuse_extension_hosting(crate::seams::extensions::LINUX_UNAVAILABLE);
        let mut tickets = Vec::new();
        for panel in ["timeline", "viewer", "inspector", "export"] {
            tickets.push((panel, runtime.mount(panel)));
        }

        // The builtins' native leases are real GPUI entities owned by this
        // controller: the timeline surface and the viewer's transparent gizmo
        // surface. The JSX surface mounts them through `Natives::views` when a
        // publication names their native lease.
        let tokens = self.host.borrow().tokens().clone();
        let delegate = Rc::new(CompileTimelineDelegate(cx.entity().downgrade()));
        let timeline = cx.new(|cx| {
            crate::timeline_surface::TimelineSurface::new(
                self.kernel.clone(),
                project.clone(),
                tokens.clone(),
                delegate,
                Default::default(),
                cx,
            )
        });
        self.builtins
            .natives
            .views
            .borrow_mut()
            .insert("timeline".into(), timeline.clone().into());
        self.builtins.timeline = Some(timeline);
        let gizmo_host = Rc::new(CompileGizmoHost(cx.entity().downgrade()));
        let gizmos = cx.new(|_| {
            crate::gizmo::GizmoSurface::new(
                self.kernel.clone(),
                project.clone(),
                tokens,
                gizmo_host,
            )
        });
        self.builtins
            .natives
            .views
            .borrow_mut()
            .insert("viewer.gizmos".into(), gizmos.clone().into());
        self.builtins.gizmos = Some(gizmos);
        *self.builtins.natives.gain_preview.borrow_mut() = Some(cx.entity().downgrade());
        *self.builtins.natives.sample_color.borrow_mut() =
            crate::colour_picker::portal_sample_source();

        let runtime = Arc::new(runtime);
        if let Some(timeline) = &self.builtins.timeline {
            timeline.update(cx, |timeline, _| timeline.set_outline_runtime(&runtime));
        }
        self.builtins.runtime = Some(runtime.clone());
        cx.background_executor()
            .spawn(async move {
                for (_, ticket) in tickets {
                    if let Ok(ticket) = ticket {
                        let _ = pollster::block_on(ticket);
                    }
                }
            })
            .detach();
        // Drain from GPUI's own timer, never from the runtime worker. The
        // runtime has no safe foreground wake callback in the compile shell,
        // so this light poll lasts as long as the controller keeps this runtime.
        let runtime_weak = Arc::downgrade(&runtime);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(50))
                    .await;
                let polling = this
                    .update(cx, |controller, cx| {
                        if !controller.builtins.runtime.as_ref().is_some_and(|current| {
                            runtime_weak
                                .upgrade()
                                .is_some_and(|runtime| Arc::ptr_eq(current, &runtime))
                        }) {
                            return false;
                        }
                        controller.drain_builtins(cx);
                        true
                    })
                    .unwrap_or(false);
                if !polling {
                    break;
                }
            }
        })
        .detach();
        Some(runtime)
    }

    fn builtins_facts(&self) -> serde_json::Value {
        let status = self.viewer.as_ref().map(|viewer| viewer.status());
        let channels = crate::viewer2::CHANNELS
            .iter()
            .find(|(mode, _, _)| *mode == self.channels)
            .map_or("viewer.showRGB", |(_, _, command)| command);
        let effective = status
            .as_ref()
            .map(|status| status.effective_quality)
            .filter(|quality| *quality > 0.)
            .unwrap_or(1.);
        json!({
            "time": self.time(),
            "playing": self.playing(),
            "looping": self.playback.looping,
            "channels": channels,
            "effectiveQuality": effective,
            "stage": self.view.stage,
            "timelineShown": self.timeline_shown,
        })
    }

    /// One transport/view tick into the real builtins runtime. The compile
    /// shell mounts Inspector as its minimal coherent panel set; richer panel
    /// mounting belongs with the product workspace handoff.
    pub fn tick_builtins(&mut self, cx: &mut Context<Self>) {
        let Some(runtime) = self.ensure_builtins_runtime(cx) else {
            return;
        };
        let facts = self.builtins_facts();
        let time = facts["time"].as_f64().unwrap_or(0.);
        let playing = facts["playing"].as_bool().unwrap_or(false);
        // Wait with a thread-local waker rather than a GPUI task waker: the
        // runtime worker can close after this window's scheduler, and waking a
        // stale scheduler then is both useless and nondeterministic.
        cx.background_executor()
            .spawn(async move {
                runtime.update_facts(facts);
                if let Some(Ok(ticket)) = runtime.follow_time("inspector", time, playing) {
                    let _ = pollster::block_on(ticket);
                }
            })
            .detach();
        self.builtins.fact_updates += 1;
    }

    /// Publishes current project facts to every mounted builtin panel.
    pub fn update_builtins(&mut self, cx: &mut Context<Self>) {
        let Some(runtime) = self.ensure_builtins_runtime(cx) else {
            return;
        };
        let facts = self.builtins_facts();
        cx.background_executor()
            .spawn(async move {
                runtime.update_facts(facts);
                for (_, ticket) in runtime.publish() {
                    if let Ok(ticket) = ticket {
                        let _ = pollster::block_on(ticket);
                    }
                }
            })
            .detach();
        self.builtins.fact_updates += 1;
    }

    /// Drains panel publications and platform requests produced by the real
    /// runtime. UI mounting of those publications joins with the workspace
    /// panel surface; requests are counted rather than executed here so
    /// capability-gated extension behavior cannot escape through this host.
    pub fn drain_builtins(&mut self, cx: &mut Context<Self>) {
        let Some(runtime) = self.builtins.runtime.clone() else {
            return;
        };
        let mut mounted = false;
        for publication in runtime.take_publications() {
            self.builtins.ready.insert(publication.panel.clone());
            if let Some(view) = self.builtins.views.get(&publication.panel) {
                view.update(cx, |view, cx| view.publish(publication, cx));
            } else {
                self.builtins
                    .pending
                    .insert(publication.panel.clone(), publication);
                mounted = true;
            }
            self.builtins.publications += 1;
        }
        for error in runtime.take_errors() {
            eprintln!("v4: {error}");
        }
        let requests = runtime.take_platform_requests();
        self.builtins.platform_requests += requests.len();
        let had_requests = !requests.is_empty();
        self.builtins.requests.extend(requests);
        if had_requests {
            self.host.borrow().send_command("v4.platform", vec![]);
        }
        // Existing surfaces notify themselves; only a first mount needs the shell.
        if mounted {
            cx.notify();
        }
    }

    /// Mounts one published builtin as the real shared `SurfaceView`. The
    /// viewer's video canvas remains controller-owned; the caller layers this
    /// chrome over it. Timeline and viewer.gizmos leases resolve through the
    /// native view registry created with the runtime.
    pub(crate) fn builtin_view(
        &mut self,
        id: &str,
        bounds: pm_shell::layout::Rect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<crate::v4_view::SurfaceView>> {
        let runtime = self.ensure_builtins_runtime(cx)?;
        if !self.builtins.ready.contains(id) {
            return None;
        }
        let tokens = self.host.borrow().tokens().clone();
        if let Some(publication) = self.builtins.pending.remove(id) {
            let natives = self.builtins.natives.clone();
            let view = cx.new(|cx| {
                crate::v4_view::SurfaceView::new(
                    runtime,
                    publication,
                    tokens.clone(),
                    natives,
                    window,
                    cx,
                )
            });
            if id == "timeline" {
                self.builtins.natives.outline.bind(view.downgrade());
            }
            self.builtins.views.insert(id.into(), view);
        }
        let view = self.builtins.views.get(id).cloned()?;
        view.update(cx, |view, cx| {
            view.attach(window, cx);
            if *view.tokens() != tokens {
                view.retheme(tokens.clone(), cx);
            }
        });
        if id == "timeline" {
            self.builtins.timeline_place = Some((bounds, tokens.metrics.header));
            if let Some(timeline) = &self.builtins.timeline {
                timeline.update(cx, |timeline, cx| timeline.set_tokens(tokens.clone(), cx));
            }
        }
        if id == "viewer" {
            self.builtins.viewer_place = Some(bounds);
            let body = [
                bounds.w as f64,
                (bounds.h - tokens.metrics.header).max(1.) as f64,
            ];
            if self.view.stage != body {
                self.view.stage = body;
                cx.defer_in(window, |controller, _, cx| controller.update_builtins(cx));
            }
            let fit = crate::panels::fit_scale(
                body[0] as f32,
                body[1] as f32,
                self.dimensions,
                tokens.metrics.inset
                    + if self.rulers {
                        tokens.metrics.viewer_ruler
                    } else {
                        0.
                    },
            );
            let scale = self.view.zoom.unwrap_or(fit);
            self.view.scale.set(scale);
        }
        Some(view)
    }

    /// Shows the Export sheet inside the compile shell's embedded modal slot.
    /// The panel realm, model, surface view, platform requests and publication
    /// drain are the shared v4 implementation; only the sheet presenter is the
    /// Linux compile closure's modal seam.
    pub fn show_builtin(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if id != "export" || self.session.is_none() || self.home_visible {
            return;
        }
        if self.builtins.export_modal.is_some() {
            return;
        }
        let Some(runtime) = self.ensure_builtins_runtime(cx) else {
            return;
        };
        let tokens = self.host.borrow().tokens().clone();
        if !self.builtins.views.contains_key(id) {
            let publication = Publication {
                panel: id.into(),
                generation: 0,
                surface: Arc::new(pm_surface::Surface::default()),
            };
            let natives = self.builtins.natives.clone();
            let view = cx.new(|cx| {
                crate::v4_view::SurfaceView::new(
                    runtime.clone(),
                    publication,
                    tokens.clone(),
                    natives,
                    window,
                    cx,
                )
            });
            self.builtins.views.insert(id.into(), view);
        }
        if self.builtins.export_modal.is_none()
            && let Some(view) = self.builtins.views.get(id).cloned()
        {
            let owner = crate::seams::window::WindowRef::new(cx.entity().entity_id().as_u64());
            let mut modal = self.compile_sheet_host.borrow().modal();
            let modal_id = modal.reserve(ModalPlacement::Sheet(owner));
            let fill = tokens.colors.panel;
            let width = tokens.metrics.sheet_width_wide;
            let height = tokens.metrics.settings_height;
            let radius = tokens.radius.xl;
            let view = view.downgrade();
            modal.present(
                modal_id,
                Rc::new(move || {
                    let content = view.upgrade().map_or_else(
                        || gpui::div().into_any_element(),
                        |view| view.into_any_element(),
                    );
                    gpui::div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            gpui::div()
                                .w(gpui::px(width))
                                .h(gpui::px(height))
                                .rounded(gpui::px(radius))
                                .overflow_hidden()
                                .bg(gpui::rgb(fill))
                                .child(content),
                        )
                        .into_any_element()
                }),
                cx,
            );
            self.builtins.export_modal = Some(modal_id);
        }
        let facts = self.builtins_facts();
        let panel = id.to_owned();
        cx.background_executor()
            .spawn(async move {
                runtime.update_facts(facts);
                // Extension execution is capability-gated off in this closure,
                // so the sheet truthfully sees no installed export producers.
                runtime.set_export_extensions(json!([]));
                if let Ok(ticket) = runtime.show(&panel) {
                    let _ = pollster::block_on(ticket);
                }
            })
            .detach();
        cx.notify();
    }

    /// Closes the embedded Export sheet without retiring its panel view.
    pub fn close_export_sheet(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.builtins.export_modal.take() {
            self.compile_sheet_host.borrow().modal().dismiss(id, cx);
            cx.notify();
        }
    }

    /// Retires panel state bound to the project being replaced. The next use
    /// lazily builds a fresh runtime, native leases and surface views for the
    /// newly adopted project.
    pub fn retire_project_builtins(&mut self, cx: &mut Context<Self>) {
        self.close_export_sheet(cx);
        if let Some(runtime) = self.builtins.runtime.take() {
            runtime.close();
        }
        if let Some(job) = self.builtins.export_job.take() {
            job.cancel.store(true, std::sync::atomic::Ordering::Release);
        }
        self.builtins.pending.clear();
        self.builtins.views.clear();
        self.builtins.natives.views.borrow_mut().clear();
        self.builtins.natives.published.replace(None);
        self.builtins.timeline = None;
        self.builtins.gizmos = None;
        self.builtins.ready.clear();
        self.builtins.requests.clear();
        self.builtins.media_observed = false;
        self.builtins.publications = 0;
        self.builtins.platform_requests = 0;
        self.builtins.fact_updates = 0;
    }

    /// Mounts one published builtin as the real shared `SurfaceView` element.
    pub fn builtin_panel(
        &mut self,
        id: &str,
        bounds: pm_shell::layout::Rect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        self.builtin_view(id, bounds, window, cx)
            .map(|view| view.into_any_element())
    }

    /// Writes the viewer placement now or after `after`, replacing any write
    /// not yet made. Deferred writes coalesce hot zoom/pan gestures into one
    /// kernel state transaction, as the product controller does.
    pub(crate) fn write_view(
        &mut self,
        after: Option<std::time::Duration>,
        cx: &mut Context<Self>,
    ) {
        self.view_write = Some(cx.spawn(async move |this, cx| {
            if let Some(after) = after {
                cx.background_executor().timer(after).await;
            }
            let Ok(pending) = this.update(cx, |controller, cx| {
                cx.notify();
                controller.write_ui()
            }) else {
                return;
            };
            if let Some(pending) = pending {
                // Poll the one-shot rather than registering GPUI's waker in
                // the kernel thread. That keeps the write host-deterministic;
                // the idle delay already coalesces the hot gesture.
                loop {
                    if pending.try_take().is_some() {
                        break;
                    }
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(5))
                        .await;
                }
            }
            let _ = this.update(cx, |controller, cx| {
                controller.view.written();
                controller.update_builtins(cx);
                cx.notify();
            });
        }));
    }

    /// Answers builtin platform requests that belong to the mounted compile
    /// closure. Extension/file-dialog/media services remain capability-gated
    /// and receive an explicit unavailable error rather than a silent success.
    pub fn builtin_platform(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use serde_json::Value;
        let Some(runtime) = self.builtins.runtime.clone() else {
            return;
        };
        while let Some(request) = self.builtins.requests.pop_front() {
            if !self.builtins.ready.contains(&request.panel) {
                runtime.platform_reply(request.id, Err("Panel is not ready".into()));
                continue;
            }
            let result = match request.operation.as_str() {
                "timeline.effect" | "viewer.action" => {
                    match request.input["kind"].as_str() {
                        Some("seek") => {
                            if let Some(time) = request.input["time"].as_f64() {
                                self.seek(time);
                            }
                        }
                        Some("status") => {
                            if let Some(message) = request.input["message"].as_str() {
                                self.note(message.to_owned(), cx);
                            }
                        }
                        Some("pause") => {
                            self.transport(pm_protocol::clock::TransportCommand::Pause);
                        }
                        Some("command") => {
                            let name = request.input["name"].as_str().unwrap_or("");
                            let args = request.input["args"]
                                .as_array()
                                .cloned()
                                .unwrap_or_default();
                            self.host.borrow().send_command(name, args);
                        }
                        Some("focusGroup") => {
                            self.focus_group = request.input["id"]
                                .as_str()
                                .filter(|id| !id.is_empty())
                                .map(str::to_owned);
                            self.bind_composition();
                        }
                        Some("openComposition") => {
                            let id = request.input["id"].as_str().unwrap_or("");
                            let valid = self
                                .published
                                .as_ref()
                                .and_then(|published| published.snapshot.root())
                                .is_some_and(|root| {
                                    pm_kernel::model::comp_node(root, Some(id)).is_some()
                                });
                            if valid {
                                let document = self
                                    .published
                                    .as_ref()
                                    .map(|published| published.snapshot.doc_id)
                                    .unwrap_or_default();
                                self.compile_kernel_call(
                                    pm_kernel::Call::OpenComposition {
                                        comp_id: id.into(),
                                        document,
                                    },
                                    cx,
                                );
                            }
                        }
                        Some("compositionSettings") => {
                            self.message =
                                "Composition settings are outside the Linux compile closure".into();
                        }
                        _ => {
                            self.message = format!(
                                "Native action unavailable: {}",
                                request.input["action"].as_str().unwrap_or("unknown")
                            );
                        }
                    }
                    Ok(Value::Null)
                }
                "export.destination.choose" => {
                    self.choose_builtin_export_destination(request.input.clone(), cx);
                    Ok(Value::Null)
                }
                "export.begin" | "export.retry" | "export.without" => {
                    self.begin_builtin_export(
                        request.input.clone(),
                        request.operation != "export.begin",
                        request.operation == "export.without",
                        cx,
                    );
                    Ok(Value::Null)
                }
                "export.queue.add" => {
                    self.begin_export_mode(
                        request.input["options"].clone(),
                        false,
                        false,
                        true,
                        cx,
                    );
                    Ok(Value::Null)
                }
                "export.cancel" => {
                    if let Some(job) = &self.builtins.export_job {
                        job.cancel.store(true, std::sync::atomic::Ordering::Release);
                    } else {
                        let _ = runtime.observe_export(json!({"phase":"cancelled"}));
                        self.close_export_sheet(cx);
                    }
                    Ok(Value::Null)
                }
                "export.showInFinder" => {
                    if let Some(path) = request.input["path"].as_str() {
                        crate::platform::reveal(std::path::Path::new(path));
                    }
                    Ok(Value::Null)
                }
                "export.reveal" => {
                    self.show_builtin("export", window, cx);
                    Ok(Value::Null)
                }
                "export.dismiss" => {
                    self.close_export_sheet(cx);
                    Ok(Value::Null)
                }
                "export.queue.list" => {
                    self.publish_render_queue();
                    Ok(Value::Null)
                }
                "export.queue.render" => {
                    self.render_pending(cx);
                    Ok(Value::Null)
                }
                "export.queue.action" => {
                    let id = request.input["id"].as_u64().unwrap_or(0);
                    let action = request.input["action"].as_str().unwrap_or("").to_owned();
                    let retry = action == "retry";
                    let store = crate::render_queue::store(&self.profile);
                    let queue_runtime = runtime.clone();
                    let reply = store.submit(move |queue| {
                        let result = queue.action(id, &action);
                        let _ = queue_runtime.observe_render_queue(queue.projection());
                        result
                    });
                    let reply_runtime = runtime.clone();
                    let request_id = request.id;
                    cx.spawn(async move |this, cx| {
                        // The queue worker answers from its own thread; waiting
                        // on the background executor keeps a foreign thread
                        // from waking this foreground task.
                        let result = cx
                            .background_executor()
                            .spawn(async move {
                                pollster::block_on(reply.recv())
                                    .unwrap_or_else(|_| Err("Render queue worker stopped".into()))
                            })
                            .await;
                        if retry && result.is_ok() {
                            let _ = this.update(cx, |v, cx| v.render_pending(cx));
                        }
                        reply_runtime.platform_reply(request_id, result.map(|_| Value::Null));
                    })
                    .detach();
                    continue;
                }
                "export.queue.finder" => {
                    let id = request.input["id"].as_u64().unwrap_or(0);
                    let store = crate::render_queue::store(&self.profile);
                    cx.background_executor()
                        .spawn(async move {
                            if let Ok(Some(path)) = pollster::block_on(
                                store.run(move |queue| Ok(queue.completed_path(id))),
                            ) {
                                crate::platform::reveal(&path);
                            }
                        })
                        .detach();
                    Ok(Value::Null)
                }
                operation => Err(format!("Native service unavailable: {operation}")),
            };
            runtime.platform_reply(request.id, result);
        }
    }

    /// Zooms the portable viewer placement and coalesces its persistence
    /// through the same deferred viewer write used by gesture navigation.
    pub(crate) fn step_zoom(
        &mut self,
        factor: f64,
        to: Option<f64>,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let center = self.viewer_center();
        let current = self.view.scale.get();
        let factor = to.map_or(factor, |to| to / current.max(f64::MIN_POSITIVE));
        let limit = 64.;
        let at = window.mouse_position();
        self.view
            .navigate(crate::gizmo::Navigate::Zoom { factor, at }, center, limit);
        self.write_view(Some(crate::gizmo::NAVIGATION_IDLE), cx);
        cx.notify();
    }
}

impl Controller {
    /// The open project's asset names, by id (what the Project shows).
    pub(crate) fn asset_names(&self) -> std::collections::HashMap<String, String> {
        self.published
            .as_ref()
            .map(|published| crate::project_actions::asset_names(published))
            .unwrap_or_default()
    }

    /// View-only builtin updates use the same Linux compile-shell runtime
    /// update; scoped deferral beyond that remains product work.
    pub(crate) fn update_view_builtins(&mut self, cx: &mut Context<Self>) {
        self.update_builtins(cx);
    }

    /// The Agent launcher sheet is outside the compile closure.
    pub(crate) fn open_agent_from_launcher(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.note(crate::seams::extensions::LINUX_UNAVAILABLE.into(), cx);
    }
}
