//! Linux compile-closure builtins host. This runs the real pm-builtins panel
//! runtime for the controller; extension hosting remains capability-gated off.
use crate::platform::PlatformIo;
use crate::seams::modal::{ModalHost, ModalId, ModalPlacement};
use crate::session::Controller;
use gpui::{prelude::*, *};
use crate::v4_view::SurfaceView;
use pm_builtins::Publication;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    sync::Arc,
};

include!("builtin_media.rs");
include!("builtin_playback.rs");

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PanelMenuAnswer {
    Index,
    Id,
}

pub(crate) struct CompilePanelMenu {
    pub runtime: Arc<pm_builtins::Builtins>,
    pub request: u64,
    pub options: Vec<Value>,
    pub panel: String,
    pub answer: PanelMenuAnswer,
}

pub(crate) const AGENT_FULL_ROW: f32 = 340.;

pub struct Host {
    /// Cached copy of `Editor::controls` synced from the shell so render-time
    /// panel/slot mounting never re-entrantly reads `Editor` while it updates.
    pub(crate) controls: pm_design::ControlStyleRegistry,
    /// Cached copy of `Editor::chrome.timeline` synced from the shell.
    pub(crate) timeline_chrome: pm_shell::control_plane::TimelineChromeOverride,
    pub(crate) clip_styles: Arc<pm_panel_timeline::render::ClipStyles>,
    pub(crate) timecode_style: pm_panel_timeline::render::TimecodeStyle,
    pub(crate) timeline_style_scope: Option<(u64, Option<String>)>,
    /// Cached copy of `Editor::interface_mods_fact()` synced from the shell for Settings.
    pub(crate) interface_mods: Value,
    /// Cached copy of `Editor::hidden_panel_headers()` synced from the shell so render-time
    /// panel mounting never re-entrantly reads `Editor` while it is already being updated.
    pub(crate) hidden_panel_headers: std::collections::BTreeSet<String>,
    generations: BTreeMap<String, u64>,
    pub studio_view: Option<pm_engine_service::studio::FreeView>,
    studio_estimate: pm_engine_service::ExportEstimateState,
    estimate_epoch: Arc<std::sync::atomic::AtomicU64>,
    pub export_job: Option<Arc<crate::export_coordinator::Run>>,
    pub export_retry: Option<crate::export_coordinator::Frozen>,
    pub export_destination: Option<crate::export_coordinator::Destination>,
    pub export_without_offline: std::collections::BTreeSet<String>,
    #[cfg(test)]
    pub export_engine_executable: Option<std::path::PathBuf>,
    pub export_tasks: std::sync::Arc<std::sync::Mutex<pm_promedia::tasks::BackgroundTasks>>,
    pub media_runtime: pm_panel_media::readiness::ObservedRuntime,
    media_probes: Arc<pm_builtins::delivery::MediaProbes>,
    media_probe_refresh: MediaProbeRefresh,
    pub(crate) media_observation_current: bool,
    pub media_observed: u64,
    pub(crate) show_missing: bool,
    /// A ruler scrub is in progress; its final time writes once it ends.
    pub scrubbing: bool,
    scrubbed: bool,
    clock: PanelClock,
    followed: Option<i64>,
    followed_at: Option<std::time::Instant>,
    updating: bool,
    again: Option<bool>,
    timeline_expanded_properties: Option<Rc<std::cell::Cell<bool>>>,
    pub(crate) timeline_edit_tool: Option<Rc<std::cell::Cell<pm_panel_timeline::EditTool>>>,
    pub(crate) timing_preview: Option<pm_kernel::Snapshot>,
    // Commands may publish while the gizmo entity is already leased.
    vector_facts: (Value, Value),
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
    pub headers: BTreeMap<String, Entity<crate::v4_view::HeaderView>>,
    pub natives: crate::v4_view::Natives,
    pub timeline: Option<Entity<crate::timeline_surface::TimelineSurface>>,
    pub gizmos: Option<Entity<crate::gizmo::GizmoSurface>>,
    pub comments: Option<Entity<crate::comments::CommentsSurface>>,
    pub ready: BTreeSet<String>,
    /// Whether this window's first transport panels have reached the shell.
    pub panels_ready: bool,
    pub open: BTreeSet<String>,
    pub agent_shown: bool,
    pub agent_at_minimum_width: bool,
    pub undoing_turn: Option<u64>,
    pub agent_previews: Arc<std::sync::Mutex<Option<tempfile::TempDir>>>,
    pub region_pick: Option<crate::compile_agent_ops::RegionPick>,
    pub mounts: BTreeSet<String>,
    pub parking: BTreeSet<String>,
    pub unparking: BTreeSet<String>,
    /// Application-owned Settings/Agent panels. Linux legacy presented them
    /// as floating windows even while a project runtime owned the docked
    /// project panels, so they keep their own runtime, views and requests.
    pub application_runtime: Option<Arc<pm_builtins::Builtins>>,
    pub application_ready: BTreeSet<String>,
    pub application_mounts: BTreeSet<String>,
    pub application_requests: std::collections::VecDeque<pm_builtins::PlatformRequest>,
    pub application_pending: BTreeMap<String, Publication>,
    pub application_views: BTreeMap<String, Entity<crate::v4_view::SurfaceView>>,
    pub application_unparking: BTreeSet<String>,
    pub agent_carry: Option<pm_builtins::AgentCarry>,
    pub settings_sidebar: Value,
    pub settings_page: Option<String>,
    pub settings_modal: Option<ModalId>,
    pub settings_sheet_focus: Option<gpui::FocusHandle>,
    pub settings_page_focus: Option<gpui::FocusHandle>,
    pub settings_sheet_application: bool,
    pub settings_host: crate::seams::settings::LinuxSettingsHost,
    pub panel_menus: BTreeMap<String, CompilePanelMenu>,
    pub agent_menu: Option<Entity<crate::compile_agent_view::AgentMenuView>>,
    pub native_menu: Option<crate::v4_native::PendingMenu>,
    /// The timeline's open row menu answer while its shell menu is up.
    pub timeline_menu: Option<crate::timeline_surface::Choose>,
    pub timeline_place: Option<(pm_shell::layout::Rect, f32)>,
    pub viewer_place: Option<pm_shell::layout::Rect>,
    pub(crate) project_preview: Option<crate::linux::project_preview::ProjectPreview>,
    pub export_modal: Option<ModalId>,
    pub(crate) settings_chrome: Option<Entity<crate::settings_form::SettingsSheet>>,
    pub scrolls: BTreeMap<String, gpui::ScrollHandle>,
}

impl Default for Host {
    fn default() -> Self {
        Self {
            settings_chrome: None,
            scrolls: Default::default(),
            controls: Default::default(),
            timeline_chrome: Default::default(),
            clip_styles: Default::default(),
            timecode_style: Default::default(),
            timeline_style_scope: Default::default(),
            interface_mods: Default::default(),
            hidden_panel_headers: Default::default(),
            generations: Default::default(),
            studio_view: None,
            studio_estimate: Default::default(),
            estimate_epoch: Default::default(),
            export_job: None,
            export_retry: None,
            export_destination: None,
            export_without_offline: Default::default(),
            #[cfg(test)]
            export_engine_executable: None,
            export_tasks: Default::default(),
            media_runtime: Default::default(),
            media_probes: Default::default(),
            media_probe_refresh: Default::default(),
            media_observation_current: false,
            media_observed: 0,
            show_missing: false,
            scrubbing: false,
            scrubbed: false,
            clock: Default::default(),
            followed: None,
            followed_at: None,
            updating: false,
            again: None,
            timeline_expanded_properties: None,
            timeline_edit_tool: None,
            timing_preview: None,
            vector_facts: Default::default(),
            scrub_time: None,
            runtime: None,
            publications: 0,
            platform_requests: 0,
            requests: Default::default(),
            fact_updates: 0,
            pending: BTreeMap::new(),
            views: BTreeMap::new(),
            headers: BTreeMap::new(),
            natives: crate::v4_view::Natives::default(),
            timeline: None,
            gizmos: None,
            comments: None,
            ready: BTreeSet::new(),
            panels_ready: false,
            open: BTreeSet::new(),
            agent_shown: false,
            agent_at_minimum_width: false,
            undoing_turn: None,
            agent_previews: Default::default(),
            region_pick: None,
            mounts: BTreeSet::new(),
            parking: BTreeSet::new(),
            unparking: BTreeSet::new(),
            application_runtime: None,
            application_ready: BTreeSet::new(),
            application_mounts: BTreeSet::new(),
            application_requests: Default::default(),
            application_pending: BTreeMap::new(),
            application_views: BTreeMap::new(),
            application_unparking: BTreeSet::new(),
            agent_carry: None,
            settings_sidebar: Value::Null,
            settings_page: None,
            settings_modal: None,
            settings_sheet_focus: None,
            settings_page_focus: None,
            settings_sheet_application: false,
            settings_host: Default::default(),
            panel_menus: BTreeMap::new(),
            agent_menu: None,
            native_menu: None,
            timeline_menu: None,
            timeline_place: None,
            viewer_place: None,
            project_preview: None,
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
    fn gather_menu(&self, kind: &'static str, layer: Option<String>, time: f64, cx: &mut App) {
        let Some(controller) = self.0.upgrade() else { return };
        let controller = controller.read(cx);
        let Some(window) = controller.host.borrow().window_handle() else { return };
        let Some(timeline) = controller.builtins.timeline.as_ref().map(Entity::downgrade) else {
            return;
        };
        // The timeline can be delivering this effect from its own entity update.
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                let _ = timeline.update(cx, |surface, cx| {
                    surface.gather_menu(kind, layer, time, window, cx);
                });
            });
        });
    }

    fn report_text(&self, text: String, cx: &mut App) {
        let _ = self.0.update(cx, |controller, cx| {
            if is_locked_status(&text) {
                controller.show_locked_status_toast(text, cx);
            } else {
                controller.note(text, cx);
            }
        });
    }
}

impl crate::timeline_surface::Delegate for CompileTimelineDelegate {
    fn review_action(&self, action: Value, cx: &mut App) {
        let _ = self.0.update(cx, |v, cx| v.review_action(&action, cx));
    }

    fn timing_preview(&self, snapshot: Option<pm_kernel::Snapshot>, cx: &mut App) {
        let _ = self.0.update(cx, |v, cx| {
            v.builtins.timing_preview = snapshot;
            v.invalidate_viewer_frames();
            cx.notify();
        });
    }

    fn audio_peaks(&self, cx: &App) -> Option<([f64; 2], i64, bool)> {
        let controller = self.0.upgrade()?;
        let v = controller.read(cx);
        let meters = v.linux_audio.as_ref()?.meters()?;
        let peaks = std::array::from_fn(|channel| {
            meters.master.get(channel).or(meters.master.first())
                .map_or(0., |level| f64::from(level.peak))
        });
        Some((peaks, meters.position, v.playing()))
    }

    fn hover_layer(&self, layer: Option<String>, cx: &mut App) {
        if let Some(gizmos) = self.0.upgrade().and_then(|v| v.read(cx).builtins.gizmos.clone()) {
            gizmos.update(cx, |g, cx| g.timeline_hover(layer, cx));
        }
    }

    fn edit_tool_changed(&self, _: pm_panel_timeline::EditTool, cx: &mut App) {
        // The shell reads the edit-tool cell when rebuilding menu checkmarks.
        let _ = self.0.update(cx, |_, cx| cx.notify());
    }

    fn view_moved(&self, cx: &mut App) {
        if let Some(v) = self.0.upgrade() && let Some(wake) = &v.read(cx).playback_wake {
            let _ = wake.try_send(());
        }
    }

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
        use crate::dialogs::keyframe_sheet_model::Kind;
        use pm_panel_timeline::HostEffect;
        match effect {
            HostEffect::Seek(time) => self.seek(time, cx),
            HostEffect::Status(message) => self.report(message, cx),
            HostEffect::LockedStrip { layer, document, composition, trim, message } => {
                let message = message.unwrap_or_else(|| {
                    if trim { "1 locked layer didn't trim" } else { "1 locked layer didn't move" }.into()
                });
                let _ = self.0.update(cx, |v, cx| {
                    v.show_locked_toast(vec![layer], document, composition, message, cx);
                });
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
                    controller.focus_builtin_group(group, true, cx);
                });
            }
            HostEffect::Import { .. } => self.command("import", cx),
            HostEffect::FitCurves(first, last) => {
                if let Some(timeline) = self.0.upgrade().and_then(|controller| {
                    controller.read(cx).builtins.timeline.as_ref().map(Entity::downgrade)
                }) {
                    cx.defer(move |cx| {
                        let _ = timeline.update(cx, |surface, cx| surface.fit_span(first, last, cx));
                    });
                }
            }
            HostEffect::OpenComposition(id) => {
                let _ = self.0.update(cx, |v, cx| v.open_builtin_composition(&id, cx));
            }
            HostEffect::ShowLayerMenu(id) => self.gather_menu("layer", Some(id), self.time(cx), cx),
            HostEffect::GatherMenu { kind, layer_id, time } => {
                self.gather_menu(kind, layer_id, time, cx);
            }
            HostEffect::CopyKeys(tracks) => crate::compile_clipboard::copy_key_tracks(tracks, cx),
            HostEffect::EditKeyValues(keys) => {
                let _ = self.0.update(cx, |v, cx| v.keyframe_sheet_for(Kind::Value, keys, cx));
            }
            HostEffect::EditVelocity(keys) => {
                let _ = self.0.update(cx, |v, cx| v.keyframe_sheet_for(Kind::Velocity, keys, cx));
            }
            HostEffect::ScaleKeys(keys) => {
                let _ = self.0.update(cx, |v, cx| v.keyframe_sheet_for(Kind::Scale, keys, cx));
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

    fn can_paste_layers(&self) -> bool {
        crate::compile_clipboard::cached_paste_available()
    }

    fn layer_menu_rows(&self, layer: &str, cx: &App) -> Vec<Value> {
        let Some(controller) = self.0.upgrade() else { return vec![] };
        let controller = controller.read(cx);
        let Some(published) = &controller.published else { return vec![] };
        crate::layer_commands::layer_menu(
            published,
            layer,
            controller.time(),
            controller.compile_paste_available(cx),
        )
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
                controller.wake_linux_viewer();
            }
            controller.tick_builtins(cx);
        });
    }

    fn skim(&self, seconds: Option<f64>, cx: &mut App) {
        let _ = self.0.update(cx, |controller, _| {
            controller.skim(seconds, crate::session::Controller::event_time());
        });
    }

    fn skimming(&self, cx: &App) -> bool {
        self.0
            .upgrade()
            .is_some_and(|controller| controller.read(cx).skimming.on)
    }

    fn skimmer_shown(&self, cx: &App) -> bool {
        self.0
            .upgrade()
            .is_some_and(|controller| controller.read(cx).skimming.at.is_some())
    }

    fn drop_media(&self, drop: crate::timeline_surface::MediaDrop, cx: &mut App) {
        let _ = self
            .0
            .update(cx, |controller, cx| controller.drop_media(drop, cx));
    }

    fn drop_effect(&self, drop: crate::timeline_surface::EffectDrop, cx: &mut App) {
        let _ = self
            .0
            .update(cx, |controller, cx| controller.drop_effect(drop, cx));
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
            if row.is_null() || row["separator"] == true {
                return Some(pm_shell::MenuEntry::separator());
            }
            let label = row["label"].as_str()?;
            if let Some(children) = row["children"].as_array() {
                let mut submenu =
                    pm_shell::MenuEntry::submenu(label, timeline_menu_rows(children, index));
                submenu.enabled &= row["disabled"] != true;
                return Some(submenu);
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
    fn scene3d_assets(&self, cx: &App) -> Option<Arc<dyn pm_scene3d::geometry::AssetGeometry>> {
        let controller = self.0.upgrade()?;
        let originals = controller.read(cx).media.originals.clone();
        Some(Arc::new(pm_scene3d::geometry::FileAssets::new(originals.into_iter().collect())))
    }

    fn focus_part(&self, layer: &str, slot: Option<u64>, cx: &mut App) {
        let _ = self.0.update(cx, |v, cx| {
            let seq = v.part_focus.as_ref().map_or(0, |f| f.2) + 1;
            v.part_focus = slot.map(|slot| (layer.to_owned(), slot, seq));
            v.update_builtins(cx);
            if let Some(slot) = slot && let Some(view) = v.builtins.views.get("inspector").cloned() {
                view.update(cx, |v, cx| v.reveal_semantic(format!("section:3d.part.{slot}"), cx));
            }
        });
    }

    fn studio_view(&self, view: Option<pm_engine_service::studio::FreeView>, cx: &mut App) {
        let _ = self.0.update(cx, |v, cx| {
            v.builtins.studio_view = view;
            v.apply_studio_camera();
            cx.notify();
        });
    }

    fn pick_surface(
        &self,
        at: [f32; 2],
        _kind: pm_engine_service::SurfaceQueryKind,
        cx: &App,
    ) -> Option<async_channel::Receiver<Result<pm_engine_service::SurfaceReply, String>>> {
        let controller = self.0.upgrade()?;
        let viewer = controller.read(cx).viewer.clone()?;
        let frame = viewer.studio_frame()?;
        let (tx, rx) = async_channel::bounded(1);
        cx.background_executor().spawn(async move {
            let _ = tx.try_send(viewer.pick_studio(&frame, at).map_err(|e| e.to_string()));
        }).detach();
        Some(rx)
    }

    fn vector_changed(&self, cx: &mut App) {
        let controller = self.0.clone();
        cx.defer(move |cx| {
            let _ = controller.update(cx, |v, cx| {
                v.builtins.vector_facts = v.builtins.gizmos.as_ref()
                    .map(|gizmo| gizmo.read(cx).vector_facts(true))
                    .unwrap_or_default();
                v.update_view_builtins(cx);
            });
        });
    }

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
            "toolComment" => Tool::Comment,
            _ => Tool::Other,
        }
    }

    fn comment_area(&self, area: Option<[f64; 4]>, cx: &mut App) {
        let comments = self
            .0
            .upgrade()
            .and_then(|c| c.read(cx).builtins.comments.clone());
        if let Some(comments) = comments {
            cx.defer(move |cx| comments.update(cx, |c, cx| c.mark(area, cx)));
        }
    }

    fn comment(&self, area: [f64; 4], cx: &mut App) {
        let comments = self
            .0
            .upgrade()
            .and_then(|c| c.read(cx).builtins.comments.clone());
        if let Some(comments) = comments {
            cx.defer(move |cx| comments.update(cx, |c, cx| c.begin(area, cx)));
        }
    }

    fn comment_folder(&self, id: &str, cx: &App) -> Option<std::path::PathBuf> {
        let c = self.0.upgrade()?;
        let c = c.read(cx);
        let name = |id: &str| -> String {
            id.chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
                .collect()
        };
        let project = name(&c.session.as_ref()?.project);
        Some(c.profile.join("comment-files").join(project).join(name(id)))
    }

    fn comment_posted(&self, cx: &mut App) {
        let _ = self.0.update(cx, |v, cx| {
            v.message = "Comment added".into();
            cx.notify();
        });
    }

    fn shape_variant(&self, cx: &App) -> String {
        self.0.upgrade().map_or_else(
            || "rect".into(),
            |entity| entity.read(cx).shape_variant.clone(),
        )
    }

    fn depicts(&self, depicts: crate::gizmo_layer::Depicts, cx: &mut App) {
        let _ = self.0.update(cx, |v, _| v.gizmo_depicts = depicts);
    }
    fn outline_lock(&self, cx: &App) -> Option<crate::gizmo_layer::Lock> {
        Some(self.0.upgrade()?.read(cx).gizmo_lock.clone())
    }

    fn overlay(
        &self,
        lines: Vec<pm_engine_service::OverlayLine>,
        at: Option<crate::gizmo_layer::Placement>,
        cx: &mut App,
    ) {
        let _ = self.0.update(cx, |controller, cx| {
            if at.is_none() {
                controller.gizmo_depicts = crate::gizmo_layer::Depicts::Now;
                controller.gizmo_marks.clear();
            }
            controller.gizmo_lock.draw(crate::gizmo_layer::Drawing {
                depicts: controller.gizmo_depicts,
                lines,
                marks: controller.gizmo_marks.clone(),
                at,
                scale: 1.,
                since: std::time::Instant::now(),
            });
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
            controller.view.navigate(change, center, controller.zoom_limit());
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

    fn open_composition(&self, comp: String, cx: &mut App) {
        let _ = self.0.update(cx, |v, cx| v.open_builtin_composition(&comp, cx));
    }

    fn focus_group(&self, group: Option<String>, cx: &mut App) {
        let _ = self.0.update(cx, |v, cx| v.focus_builtin_group(group, false, cx));
    }

    fn layer_menu(&self, layer: Option<String>, window: &mut Window, cx: &mut App) {
        use crate::timeline_surface::Delegate;
        if let Some(id) = layer {
            let delegate = CompileTimelineDelegate(self.0.clone());
            let rows = delegate.layer_menu_rows(&id, cx);
            let chosen = rows.clone();
            let target = CompileTimelineDelegate(self.0.clone());
            delegate.menu(rows, window, cx, Box::new(move |index, cx| {
                if let Some((command, args)) =
                    index.and_then(|i| crate::layer_commands::layer_menu_choice(&chosen, i))
                {
                    target.run(&command, args, cx);
                }
            }));
            return;
        }
        let at = window.mouse_position();
        let _ = self.0.update(cx, |controller, cx| {
            let mut entries = vec![
                crate::layer_commands::viewer_new_menu(),
                pm_shell::MenuEntry::submenu("Add 3D Layer", Controller::studio_add_rows()),
            ];
            let has_layers = controller.published.as_ref()
                .is_some_and(|p| !p.snapshot.layers(None).is_empty());
            entries.extend(crate::layer_commands::canvas_menu_tail(
                has_layers,
                controller.compile_paste_available(cx),
            ));
            controller.host.borrow().context_menu(&entries, at.x.into(), at.y.into());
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
        let _ = self.0.update(cx, |controller, _| {
            // The transport wakes the playback loop, after this gizmo update ends.
            controller.transport(pm_protocol::clock::TransportCommand::Pause);
        });
    }

    fn command(&self, name: &str, cx: &mut App) {
        if let Some(controller) = self.0.upgrade() {
            controller.read(cx).host.borrow().send_command(name, vec![]);
        }
    }

    fn drop_project_items(&self, cx: &mut App) {
        let _ = self.0.update(cx, |controller, cx| {
            let at = controller.time();
            controller.place_project_items(at, Some(0), cx);
        });
    }

    fn drop_files(&self, paths: Vec<std::path::PathBuf>, alt: bool, cx: &mut App) {
        let _ = self
            .0
            .update(cx, |controller, cx| controller.drop_on_viewer(paths, alt, cx));
    }

    fn drop_effect(&self, drop: crate::timeline_surface::EffectDrop, cx: &mut App) {
        let _ = self
            .0
            .update(cx, |controller, cx| controller.drop_effect(drop, cx));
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

    fn text_input(
        &self,
        initial: &str,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Rc<dyn crate::gizmo::text::TextInput>> {
        let owner = self.0.clone();
        let restore_focus = Rc::new(move |window: &mut Window, cx: &mut App| {
            let Some(controller) = owner.upgrade() else {
                window.blur(cx);
                return;
            };
            let shell = controller.read(cx).shell.clone();
            if let Some(shell) = shell.and_then(|shell| shell.upgrade()) {
                let _ = shell.update(cx, |shell, cx| shell.focus_canvas(window, cx));
            } else {
                window.blur(cx);
            }
        });
        Some(Rc::new(crate::compile_canvas_text::CanvasTextInput::new(
            initial,
            window,
            cx,
            Some(restore_focus),
        )))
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

    pub(crate) fn refresh_comments(&self, cx: &mut Context<Self>) {
        if let Some(comments) = &self.builtins.comments {
            comments.update(cx, |c, cx| c.refresh(cx));
        }
    }

    pub(crate) fn comment_command(
        &mut self,
        name: &str,
        id: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let (Some(action), Some(comments)) =
            (name.strip_prefix("comment."), self.builtins.comments.clone())
        else {
            return false;
        };
        if action == "close" {
            comments.update(cx, |c, cx| c.close(cx));
            return true;
        }
        let Some(id) = id else { return false };
        let action = action.to_owned();
        cx.defer(move |cx| {
            comments.update(cx, |c, cx| match action.as_str() {
                "open" => c.show(id, cx),
                "resolve" => c.resolve(id, true, cx),
                "reopen" => c.resolve(id, false, cx),
                "delete" => c.delete(id, cx),
                _ => {}
            })
        });
        true
    }

    pub(crate) fn sync_from_shell(
        &mut self,
        shell: &Entity<pm_shell::view::Editor>,
        cx: &mut Context<Self>,
    ) {
        let (controls, timeline_chrome, interface_mods, hidden_panel_headers) =
            shell.read_with(cx, |editor, _| {
                (
                    editor.controls.clone(),
                    editor.chrome.timeline.clone(),
                    editor.interface_mods_fact(),
                    editor.hidden_panel_headers(),
                )
            });
        self.builtins.controls = controls;
        self.builtins.timeline_chrome = timeline_chrome;
        self.builtins.interface_mods = interface_mods;
        self.builtins.hidden_panel_headers = hidden_panel_headers;
        self.update_builtins(cx);
        cx.notify();
    }

    pub(crate) fn ensure_builtins_runtime(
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
        crate::media_thumbs::set_agent_cache(self.profile.join("caches").join("agent-thumbnails"));
        let runtime = match pm_builtins::Builtins::new(self.kernel.clone(), &project, || {}) {
            Ok(runtime) => runtime,
            Err(error) => {
                self.message = format!("Could not start panels: {error}");
                self.settled(&project);
                return None;
            }
        };
        runtime.refuse_extension_hosting(crate::seams::extensions::LINUX_UNAVAILABLE);
        let (agent_environment, agent_open) = crate::compile_agents::environment(self.profile.clone(), cx);
        runtime.set_agent_environment(agent_environment, agent_open);
        runtime.set_agent_media_preview(Arc::new(crate::media_thumbs::reply_preview));
        // Timeline, viewer and Inspector are the coherent transport surface
        // every project window needs at once. Other docked panels join through
        // `sync_parking` when the shell reports them open; window panels mount
        // when their sheet opens. Mounting every panel here multiplies the
        // process's isolate cage by panels no workspace is showing.
        let initial = ["timeline", "viewer", "inspector", "panel-header", "status-bar"];
        let mut tickets = Vec::new();
        for panel in initial {
            self.builtins.mounts.insert(panel.to_owned());
            tickets.push((panel.to_owned(), runtime.mount(panel)));
        }
        for panel in pm_builtins::BUILTIN_PANELS.iter() {
            if panel.parks && !initial.contains(&panel.id.as_str()) {
                runtime.defer_mount(&panel.id);
            }
        }

        // The builtins' native leases are real GPUI entities owned by this
        // controller: the timeline surface and the viewer's transparent gizmo
        // surface. The JSX surface mounts them through `Natives::views` when a
        // publication names their native lease.
        let tokens = self.host.borrow().tokens().clone();
        let delegate = Rc::new(CompileTimelineDelegate(cx.entity().downgrade()));
        let timeline = cx.new(|cx| {
            crate::timeline_surface::TimelineSurface::new_with_controls(
                self.kernel.clone(),
                project.clone(),
                tokens.clone(),
                self.builtins.controls.clone(),
                delegate,
                self.builtins.natives.outline.clone(),
                Default::default(),
                cx,
            )
        });
        self.builtins
            .natives
            .views
            .borrow_mut()
            .insert("timeline".into(), timeline.clone().into());
        self.builtins.timeline_expanded_properties = Some(timeline.read(cx).expanded_properties_flag());
        self.builtins.timeline_edit_tool = Some(timeline.read(cx).edit_tool_cell());
        self.builtins.timeline = Some(timeline);
        self.refresh_review(cx);
        let gizmo_host: Rc<dyn crate::gizmo::Host> =
            Rc::new(CompileGizmoHost(cx.entity().downgrade()));
        let gizmos = cx.new(|_| {
            crate::gizmo::GizmoSurface::new(
                self.kernel.clone(),
                project.clone(),
                tokens.clone(),
                gizmo_host.clone(),
            )
        });
        self.builtins
            .natives
            .views
            .borrow_mut()
            .insert("viewer.gizmos".into(), gizmos.clone().into());
        self.builtins.gizmos = Some(gizmos);
        let comments = cx.new(|_| {
            crate::comments::CommentsSurface::new(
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
            .insert("viewer.comments".into(), comments.clone().into());
        comments.update(cx, |c, cx| c.refresh(cx));
        self.builtins.comments = Some(comments);
        *self.builtins.natives.gain_preview.borrow_mut() = Some(cx.entity().downgrade());
        *self.builtins.natives.sample_color.borrow_mut() =
            crate::colour_picker::portal_sample_source();

        let runtime = Arc::new(runtime);
        if let Some(timeline) = &self.builtins.timeline {
            timeline.update(cx, |timeline, _| timeline.set_outline_runtime(&runtime));
        }
        self.builtins.runtime = Some(runtime.clone());
        let check = runtime.clone();
        let mounting = project.clone();
        cx.spawn(async move |this, cx| {
            for (id, ticket) in tickets {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        match ticket {
                            Ok(ticket) => pollster::block_on(ticket)
                                .map(|evaluation| evaluation.generation.number)
                                .map_err(|error| error.to_string()),
                            Err(error) => Err(error.to_string()),
                        }
                    })
                    .await;
                let _ = this.update(cx, |v, cx| {
                    if !v
                        .builtins
                        .runtime
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &check))
                    {
                        return;
                    }
                    if let Err(error) = result {
                        check.close_panel(&id);
                        v.message = format!("Panel {id} could not start: {error}");
                        eprintln!("{}", v.message);
                    }
                    v.drain_builtins(cx);
                });
            }
            let _ = this.update(cx, |v, cx| {
                if v
                    .builtins
                    .runtime
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &check))
                {
                    v.settled(&mounting);
                    cx.notify();
                }
            });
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

    fn builtins_facts(&self, cx: &App) -> serde_json::Value {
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
        let editing_points = matches!(self.tool.as_str(), "toolEditPoints" | "toolBend" | "toolCut");
        let (vector_edit, vector_ghosts) = &self.builtins.vector_facts;
        json!({
            "time": self.builtins.scrub_time.unwrap_or_else(|| self.time()),
            "playing": self.playing(),
            "looping": self.playback.looping,
            "channels": channels,
            "effectiveQuality": effective,
            "studioExportEstimate": &self.builtins.studio_estimate,
            "studioDenoiser": if pm_engine_service::studio::OIDN { "oidn" } else { "guided" },
            "focusPart": self.part_focus.as_ref().map(|(layer,slot,seq)| json!({"layer":layer, "slot":slot, "seq":seq})),
            "stage": self.view.stage,
            "timelineShown": self.timeline_shown,
            "light": self.host.borrow().tokens.scheme == pm_design::Scheme::Light,
            "tool": self.current_tool_state_json(),
            "vectorEdit": editing_points.then_some(vector_edit),
            "vectorGhosts": vector_ghosts,
            "skimming": self.skimming.on,
            "reduceInterfaceMotion": pm_shell::reduce_interface_motion(),
            "shortcuts": self.shortcuts_page,
            "interfaceMods": &self.builtins.interface_mods,
            "agentStarters": &self.builtins.interface_mods["agentStarters"],
            "mediaSettings": crate::pro_media::linux_settings_fact(&self.pro_media),
            "storageSettings": self.storage_settings_fact(),
            "settingsHeader": self.compile_settings_header(),
            "settingsVersion": crate::version::current_version(),
            "agentPopover": false,
            "agentClients": crate::compile_agent_clients::fact(cx),
            "userMcp": crate::user_mcp::fact(cx),
            "cloud": crate::cloud::fact(cx),
        })
    }

    /// Home has no project-owned panels to wait for. The shell still needs
    /// its readiness edge there; a project open sends it after panel mounting.
    pub(crate) fn panels_ready_without_project(&mut self) {
        if self.builtins.panels_ready
            || self.session.is_some()
            || self.opening
            || self.reopening
            || self.recovery_pending
            || self.opening_name.is_some()
        {
            return;
        }
        self.builtins.panels_ready = true;
        self.host.borrow().send_command("panels:ready", vec![]);
    }

    /// Every panel of `project` has mounted or failed: the open is over.
    /// Linux extension hosting is capability-gated off, so there is no
    /// extension-effect wait behind this boundary.
    pub(crate) fn settled(&mut self, project: &str) {
        self.finish_open(project);
    }

    /// The open of `project` is over: its panels show it.
    pub(crate) fn finish_open(&mut self, project: &str) {
        if self.settling.as_deref() != Some(project) {
            return;
        }
        self.settling = None;
        self.opening_name = None;
        self.ghost_retire();
        self.open_timer.mark("settled", serde_json::json!({}));
        self.busy = None;
        if !self.builtins.panels_ready {
            self.builtins.panels_ready = true;
            self.host.borrow().send_command("panels:ready", vec![]);
        }
        let shown = self.session.as_ref().is_some_and(|s| s.project == project);
        let (run, dropped) = self.after_open.settle(self.settling_open, shown);
        if let Some(note) = dropped {
            self.message = note;
        }
        for (name, args) in run {
            self.host.borrow().send_command(&name, args);
        }
        if shown && std::mem::take(&mut self.workspace_after_open) {
            self.host.borrow().send_command("bringWorkspace", vec![]);
        }
        if shown && self.media_after_open.as_ref().is_some_and(|(p, _)| p == project) {
            self.host.borrow().send_command("importHomeMedia", vec![]);
        }
    }

    /// Publishes current project facts to every mounted builtin panel.
    pub fn update_builtins(&mut self, cx: &mut Context<Self>) {
        self.sync_keymap();
        self.update_application_builtins(cx);
        let Some(runtime) = self.ensure_builtins_runtime(cx) else {
            return;
        };
        self.probe_builtin_media(cx);
        self.want_thumbnails(cx);
        self.publish_panels(runtime, true, cx);
    }

    pub(crate) fn update_view_builtins(&mut self, cx: &mut Context<Self>) {
        self.update_builtins_scoped(false, cx);
    }

    fn update_builtins_scoped(&mut self, full: bool, cx: &mut Context<Self>) {
        if let Some(runtime) = self.ensure_builtins_runtime(cx) {
            self.publish_panels(runtime, full, cx);
        }
    }

    fn publish_panels(
        &mut self,
        runtime: Arc<pm_builtins::Builtins>,
        full: bool,
        cx: &mut Context<Self>,
    ) {
        if self.builtins.updating {
            self.builtins.again = Some(full || self.builtins.again == Some(true));
            return;
        }
        let facts = self.builtins_facts(cx);
        let media = full.then(|| (self.media.originals.clone(), self.rendition_runtime()));
        let show_missing = full && std::mem::take(&mut self.builtins.show_missing);
        let selected = follows_selection(self.published.as_deref());
        self.builtins.fact_updates += 1;
        self.builtins.updating = true;
        let check = runtime.clone();
        let publish = cx.background_spawn(async move {
            runtime.update_facts(facts);
            if let Some((originals, observed)) = media {
                runtime.update_media(originals, observed);
            }
            if show_missing {
                runtime.show_missing_media();
            }
            let tickets = if full {
                runtime.publish()
            } else {
                runtime.publish_live(|id| follows_view(id, selected)).0
            };
            for (_, ticket) in tickets {
                if let Ok(ticket) = ticket {
                    let _ = pollster::block_on(ticket);
                }
            }
        });
        cx.spawn(async move |this, cx| {
            publish.await;
            let _ = this.update(cx, |v, cx| {
                if !v.builtins.runtime.as_ref().is_some_and(|r| Arc::ptr_eq(r, &check)) {
                    return;
                }
                v.builtins.updating = false;
                v.drain_builtins(cx);
                if let Some(full) = v.builtins.again.take() {
                    v.update_builtins_scoped(full, cx);
                }
            });
        }).detach();
    }

    pub fn drain_builtins(&mut self, cx: &mut Context<Self>) {
        self.poll_linked_sync(cx);
        let Some(runtime) = self.builtins.runtime.clone() else {
            return;
        };
        // The Export sheet's checks and speech model downloads finish on their
        // workers. Their new state is published here, then drained as any other
        // publication. Workers cannot wake the main thread, so a task waits.
        for ticket in [
            runtime.publish_finished_checks(),
            runtime.publish_speech_changes(),
        ]
        .into_iter()
        .flatten()
        .flatten()
        {
            let done = cx.background_spawn(async move { pollster::block_on(ticket).is_ok() });
            cx.spawn(async move |this, cx| {
                done.await;
                let _ = this.update(cx, |v, cx| v.drain_builtins(cx));
            })
            .detach();
        }
        let mut mounted = false;
        for publication in runtime.take_publications() {
            if !runtime.is_panel_generation(&publication.panel, publication.generation) {
                continue;
            }
            self.apply_timeline_publication(&runtime, &publication, cx);
            self.builtins.generations.insert(publication.panel.clone(), publication.generation);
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

    /// Reconciles parkable built-ins with the panels the shell workspace is
    /// actually showing. Parking waits on a worker; reopening mounts the panel
    /// again and its ordinary publication drain redraws the retained view.
    pub fn sync_parking(&mut self, open: &[&str], cx: &mut Context<Self>) {
        let Some(runtime) = self.builtins.runtime.clone() else {
            return;
        };
        self.builtins.open = open.iter().map(|id| (*id).to_owned()).collect();
        for panel in pm_builtins::BUILTIN_PANELS.iter() {
            let id = panel.id.as_str();
            let shown = match id {
                "settings" => self.builtins.settings_modal.is_some(),
                "export" => self.builtins.export_modal.is_some(),
                _ => open.contains(&id),
            };
            if shown && (runtime.is_parked(id) || !self.builtins.mounts.contains(id)) {
                self.start_builtin(id, false, cx);
            } else if !shown
                && panel.parks
                && !runtime.is_parked(id)
                && self.builtins.ready.contains(id)
                && self.builtins.parking.insert(id.to_owned())
            {
                let (runtime, panel) = (runtime.clone(), id.to_owned());
                cx.spawn(async move |this, cx| {
                    let parked = {
                        let runtime = runtime.clone();
                        let panel = panel.clone();
                        cx.background_executor()
                            .spawn(async move { runtime.park(&panel) })
                            .await
                    };
                    let _ = this.update(cx, |v, cx| {
                        v.builtins.parking.remove(&panel);
                        let still_shown = match panel.as_str() {
                            "settings" => v.builtins.settings_modal.is_some(),
                            "export" => v.builtins.export_modal.is_some(),
                            _ => v.builtins.open.contains(&panel),
                        };
                        if parked && still_shown {
                            v.start_builtin(&panel, false, cx);
                        }
                    });
                })
                .detach();
            }
        }
    }

    fn start_builtin(&mut self, panel: &str, show_after_mount: bool, cx: &mut Context<Self>) {
        self.start_builtin_panel(panel, show_after_mount, None, cx);
    }

    pub(crate) fn start_builtin_with_section(
        &mut self,
        panel: &str,
        section: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.start_builtin_panel(panel, true, section, cx);
    }

    fn start_builtin_panel(
        &mut self,
        panel: &str,
        show_after_mount: bool,
        section: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(runtime) = self.builtins.runtime.clone() else {
            return;
        };
        self.builtins.mounts.insert(panel.to_owned());
        if !self.builtins.unparking.insert(panel.to_owned()) {
            return;
        }
        let id = panel.to_owned();
        cx.spawn(async move |this, cx| {
            {
                let runtime = runtime.clone();
                let panel = id.clone();
                let section = section.clone();
                cx.background_executor()
                    .spawn(async move {
                        let ticket = if runtime.is_parked(&panel) {
                            runtime.unpark(&panel)
                        } else {
                            Some(runtime.mount(&panel))
                        };
                        let mounted = match ticket {
                            Some(Ok(ticket)) => pollster::block_on(ticket).is_ok(),
                            Some(Err(pm_runtime_v8::Error::Invalid(_))) => true,
                            _ => false,
                        };
                        if mounted && show_after_mount {
                            let shown = match &section {
                                Some(section) => runtime.show_section(&panel, section),
                                None => runtime.show(&panel),
                            };
                            if let Ok(ticket) = shown {
                                let _ = pollster::block_on(ticket);
                            }
                        }
                    })
                    .await;
            }
            let _ = this.update(cx, |v, cx| {
                v.builtins.unparking.remove(&id);
                if v.builtins
                    .runtime
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &runtime))
                {
                    v.drain_builtins(cx);
                    cx.notify();
                }
            });
        })
        .detach();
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
        let (tokens, controls) = if id == "timeline" {
            (self.timeline_panel_tokens(), Self::apply_timeline_chrome_to_controls(
                &self.builtins.controls, &self.builtins.timeline_chrome,
            ))
        } else {
            (self.host.borrow().tokens().panel(id), self.builtins.controls.clone())
        };
        if let Some(publication) = self.builtins.pending.remove(id) {
            let natives = self.builtins.natives.clone();
            let view = cx.new(|cx| {
                crate::v4_view::SurfaceView::new_with_controls(
                    runtime,
                    publication,
                    tokens.clone(),
                    controls.clone(),
                    natives,
                    window,
                    cx,
                )
            });
            if !matches!(id, "viewer" | "timeline" | "agent") {
                view.update(cx, |v, _| v.grows = true);
            }
            if id == "timeline" {
                self.builtins.natives.outline.bind(view.downgrade());
            }
            self.builtins.views.insert(id.into(), view);
        }
        let view = self.builtins.views.get(id).cloned()?;
        view.update(cx, |view, cx| {
            view.attach(window, cx);
            if *view.tokens() != tokens || *view.controls() != controls {
                view.retheme_with_controls(tokens.clone(), controls.clone(), cx);
            }
            view.set_header_hidden_deferred(self.builtins.hidden_panel_headers.contains(id), cx);
        });
        if id == "timeline" {
            self.builtins.timeline_place = Some((bounds, tokens.metrics.header));
            if let Some(timeline) = &self.builtins.timeline {
                let chrome = &self.builtins.timeline_chrome;
                timeline.update(cx, |timeline, cx| {
                    timeline.header_band = column_header_band(&chrome.to_camel_json());
                    timeline.set_control_styles(controls, cx);
                    timeline.set_tokens(tokens.clone(), cx);
                    timeline.set_footer_visibility(chrome.show_footer.unwrap_or(true), chrome.show_zoom_slider.unwrap_or(true), cx);
                });
            }
        }
        if id == "viewer" {
            self.builtins.viewer_place = Some(bounds);
            let tile = self.host.borrow().viewer_tiles.borrow().first().copied();
            let body = tile.map_or([
                bounds.w as f64,
                (bounds.h - tokens.metrics.header).max(1.) as f64,
            ], |tile| [tile.w as f64, tile.h as f64]);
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

    pub fn builtin_header(
        &mut self,
        id: &str,
        bounds: pm_shell::layout::Rect,
        tabbed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let place = self.builtins.timeline_place;
        let viewer_place = self.builtins.viewer_place;
        let _ = self.builtin_panel(id, bounds, window, cx);
        self.builtins.timeline_place = place;
        self.builtins.viewer_place = viewer_place;
        let view = self.builtins.views.get(id)?.clone();
        if !view.read(cx).has_header() {
            return None;
        }
        let header = self
            .builtins
            .headers
            .entry(id.into())
            .or_insert_with(|| cx.new(|cx| crate::v4_view::HeaderView::new(view.clone(), cx)))
            .clone();
        header.update(cx, |h, cx| h.set_tabbed(tabbed, cx));
        let viewer_time = (id == "viewer").then(|| crate::viewer2::live_timecode_overlay(self, view, cx));
        if tabbed {
            return Some(
                div()
                    .relative()
                    .flex()
                    .flex_none()
                    .h_full()
                    .child(header)
                    .children(viewer_time)
                    .into_any_element(),
            );
        }
        let agent_pad = (id == "agent").then(|| {
            let m = self.host.borrow().tokens.metrics;
            ((m.agent_gap - m.pill_inset).max(0.), m.gap)
        });
        Some(
            div()
                .relative()
                .w_full()
                .h_full()
                .when_some(agent_pad, |d, (left, right)| d.pl(px(left)).pr(px(right)))
                .child(header.cached(StyleRefinement::default().w_full().h_full()))
                .children(viewer_time)
                .into_any_element(),
        )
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
        self.start_builtin(id, true, cx);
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
            let border = tokens.colors.separator;
            let width = tokens.metrics.sheet_width_wide;
            let height = tokens.metrics.settings_height;
            let radius = tokens.radius.xl;
            let shadows = pm_shell::kit::shadows(&tokens, pm_design::Elevation::Sheet);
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
                        .bg(gpui::hsla(0., 0., 0., 0.28))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            gpui::div()
                                .rounded(gpui::px(radius))
                                .border_1()
                                .border_color(gpui::rgb(border))
                                .shadow(shadows.clone())
                                .child(
                                    gpui::div()
                                        .debug_selector(|| "export-card".into())
                                        .w(gpui::px(width))
                                        .h(gpui::px(height))
                                        .rounded(gpui::px(radius))
                                        .overflow_hidden()
                                        .bg(gpui::rgb(fill))
                                        .child(content),
                                ),
                        )
                        .into_any_element()
                }),
                cx,
            );
            self.builtins.export_modal = Some(modal_id);
            // A field behind the sheet stops taking what is typed.
            window.blur(cx);
        }
        let facts = self.builtins_facts(cx);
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

    fn cancel_studio_estimate(&mut self) {
        self.builtins.estimate_epoch.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.builtins.studio_estimate = Default::default();
    }

    fn estimate_studio_export(&mut self, input: &Value, cx: &mut Context<Self>) {
        use pm_engine_service::ExportEstimateState;
        use std::sync::atomic::Ordering;
        let Some(viewer) = self.viewer.clone() else { return };
        let dimension = |key: &str| input[key].as_u64().and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
        let size = pm_protocol::common::Size::new(dimension("width"), dimension("height"));
        let frames = input["frames"].as_u64().unwrap_or(1).max(1);
        let scale = input["renderScale"].as_f64().unwrap_or(1.) as f32;
        self.cancel_studio_estimate();
        let cancel = self.builtins.estimate_epoch.clone();
        let epoch = cancel.load(Ordering::Acquire);
        self.builtins.studio_estimate = ExportEstimateState::Queued;
        self.update_builtins(cx);
        cx.spawn(async move |this, cx| {
            let token = cancel.clone();
            let id = viewer.id();
            let result = cx.background_executor().spawn(async move {
                viewer.estimate_studio_export(size, frames, scale, &token, epoch)
            }).await;
            let _ = this.update(cx, |v, cx| {
                if cancel.load(Ordering::Acquire) != epoch || v.viewer.as_ref().is_none_or(|viewer|viewer.id() != id) {
                    return;
                }
                v.builtins.studio_estimate = match result {
                    Ok(estimate) => ExportEstimateState::Ready { estimate },
                    Err(error) => ExportEstimateState::Failed { message: error.to_string() },
                };
                v.update_builtins(cx);
            });
        }).detach();
    }

    /// Closes the embedded Export sheet without retiring its panel view.
    pub fn close_export_sheet(&mut self, cx: &mut Context<Self>) {
        self.cancel_studio_estimate();
        if let Some(id) = self.builtins.export_modal.take() {
            self.compile_sheet_host.borrow().modal().dismiss(id, cx);
            cx.notify();
        }
    }

    /// Retires panel state bound to the project being replaced. The next use
    /// lazily builds a fresh runtime, native leases and surface views for the
    /// newly adopted project.
    pub fn retire_project_builtins(&mut self, cx: &mut Context<Self>) {
        self.clear_project_preview(cx);
        self.close_export_sheet(cx);
        if let Some(runtime) = self.builtins.runtime.take() {
            runtime.close();
        }
        if let Some(job) = self.builtins.export_job.take() {
            job.cancel.store(true, std::sync::atomic::Ordering::Release);
        }
        self.builtins.pending.clear();
        self.builtins.views.clear();
        self.builtins.headers.clear();
        self.builtins.natives.views.borrow_mut().clear();
        self.builtins.natives.published.replace(None);
        self.builtins.timeline = None;
        self.builtins.timeline_expanded_properties = None;
        self.builtins.timeline_edit_tool = None;
        self.builtins.timing_preview = None;
        self.builtins.vector_facts = Default::default();
        self.builtins.scrubbing = false;
        self.builtins.scrubbed = false;
        self.builtins.scrub_time = None;
        self.builtins.clock = Default::default();
        self.builtins.followed = None;
        self.builtins.followed_at = None;
        self.builtins.updating = false;
        self.builtins.again = None;
        self.review = Default::default();
        self.studio_panes.clear();
        self.studio_pane_scenes = Default::default();
        self.host.borrow().viewer_split.set(1);
        self.builtins.studio_view = None;
        self.builtins.gizmos = None;
        self.builtins.comments = None;
        self.builtins.region_pick = None;
        self.builtins.ready.clear();
        self.builtins.generations.clear();
        self.builtins.panels_ready = false;
        self.builtins.open.clear();
        self.builtins.mounts.clear();
        self.builtins.parking.clear();
        self.builtins.unparking.clear();
        self.builtins.requests.clear();
        self.builtins.media_runtime = Default::default();
        self.builtins.media_probes = Default::default();
        self.builtins.media_probe_refresh = Default::default();
        self.builtins.set_media_observation_current(false);
        self.builtins.show_missing = false;
        self.builtins.publications = 0;
        self.builtins.platform_requests = 0;
        self.builtins.fact_updates = 0;
        self.close_settings_sheet(cx);
        if let Some(runtime) = self.builtins.application_runtime.take() {
            self.builtins.agent_carry = self.builtins.agent_carry.take().or_else(|| runtime.carry_agent());
            runtime.close();
        }
        self.builtins.application_ready.clear();
        self.builtins.application_mounts.clear();
        self.builtins.application_requests.clear();
        self.builtins.application_pending.clear();
        self.builtins.application_views.clear();
        self.builtins.application_unparking.clear();
        self.builtins.settings_sidebar = Value::Null;
        for (_, menu) in std::mem::take(&mut self.builtins.panel_menus) {
            menu.runtime.platform_reply(menu.request, Ok(Value::Null));
        }
    }

    /// Mounts one published builtin as the real shared `SurfaceView` element.
    pub fn builtin_panel(
        &mut self,
        id: &str,
        bounds: pm_shell::layout::Rect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let view = self.builtin_view(id, bounds, window, cx)?;
        if !view.read(cx).grows {
            return Some(view.into_any_element());
        }
        let tokens = self.host.borrow().tokens().panel(id);
        let body = (bounds.h - tokens.metrics.header).max(0.);
        let handle = self.builtins.scrolls.entry(id.into()).or_default().clone();
        view.update(cx, |v, _| {
            v.scrolls_in(&handle);
            v.placed_at(bounds.y);
        });
        let height = view.read(cx).body_height(body);
        Some(
            div()
                .id(SharedString::from(format!("panel-body-{id}")))
                .w_full()
                .h(px(body))
                .overflow_y_scroll()
                .track_scroll(&handle)
                .child(div().w_full().h(px(height)).child(view))
                .into_any_element(),
        )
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
            self.application_platform(window, cx);
            return;
        };
        while let Some(request) = self.builtins.requests.pop_front() {
            if !runtime.is_panel_generation(&request.panel, request.generation) {
                runtime.platform_reply(request.id, Ok(Value::Null));
                continue;
            }
            if !answers_before_ready(&request.operation) && !self.builtins.ready.contains(&request.panel) {
                runtime.platform_reply(request.id, Err("Panel is not ready".into()));
                continue;
            }
            if self.handle_panel_request(&runtime, &request, window, cx) {
                continue;
            }
            let result = match request.operation.as_str() {
                "chrome.statusBar.action" if request.panel == "status-bar" => {
                    self.status_bar_action(&request.input, window, cx);
                    Ok(Value::Null)
                }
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
                            let group = request.input["id"]
                                .as_str()
                                .filter(|id| !id.is_empty())
                                .map(str::to_owned);
                            self.focus_builtin_group(group, true, cx);
                        }
                        Some("openComposition") => {
                            if let Some(id) = request.input["id"].as_str() {
                                self.open_builtin_composition(id, cx);
                            }
                        }
                        Some("compositionSettings") => {
                            let target = request.input["composition"]
                                .as_str()
                                .or_else(|| request.input["id"].as_str())
                                .map(str::to_owned);
                            self.composition_sheet(true, target, cx);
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
                "project.view" => {
                    let path = self.profile.join("Project").join("view.json");
                    let project = self.session.as_ref().map(|s| s.project.clone());
                    let view = request.input["view"].as_str().map(str::to_owned);
                    let runtime = runtime.clone();
                    let io = cx
                        .background_executor()
                        .spawn(async move { project_view(&path, project.as_deref(), view) });
                    cx.spawn(async move |this, cx| {
                        let reply = io.await;
                        if reply.as_deref() == Ok("grid") {
                            let _ = this.update(cx, |c, cx| c.show_thumbnails(cx));
                        }
                        runtime.platform_reply(request.id, reply.map(Value::from));
                    })
                    .detach();
                    continue;
                }
                "partPick" => {
                    match (self.builtins.gizmos.clone(), request.input["layer"].as_str()) {
                        (Some(gizmos), Some(layer)) if !layer.is_empty() => {
                            let active = gizmos.update(cx, |g, cx| g.toggle_part_pick(layer.to_owned(), cx));
                            self.note(if active {
                                "Click a model part in the 3D viewport. Esc cancels.".into()
                            } else {
                                String::new()
                            }, cx);
                            Ok(Value::Null)
                        }
                        _ => Err("Select a 3D model to pick a part.".into()),
                    }
                }
                "project.effect" => self.project_panel_effect(&request.input, cx),
                "export.destination.choose" => {
                    self.choose_builtin_export_destination(request.input.clone(), cx);
                    Ok(Value::Null)
                }
                "export.estimate" => {
                    self.estimate_studio_export(&request.input, cx);
                    Ok(Value::Null)
                }
                "export.begin" | "export.retry" | "export.without" => {
                    self.cancel_studio_estimate();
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
                    self.cancel_studio_estimate();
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
        self.application_platform(window, cx);
    }

    /// One Project panel host effect against the publication that issued it.
    /// Stale stamps are refused so an action cannot land in a replacement or
    /// already-edited project by accident.
    pub(crate) fn project_panel_effect(
        &mut self,
        value: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let request: pm_panel_media::HostRequest =
            serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
        if !self.published.as_ref().is_some_and(|published| {
            published.project == request.owner.project
                && published.snapshot.doc_id == request.owner.document
                && published.revision() == request.owner.revision
        }) {
            return Err("Project panel action belongs to an earlier publication".into());
        }
        match request.effect {
            pm_panel_media::Effect::Deleted { message } => {
                self.show_project_delete_toast(request.owner.clone(), message, cx);
            }
            pm_panel_media::Effect::OpenComposition(id) => {
                self.open_builtin_composition(&id, cx);
            }
            pm_panel_media::Effect::CompositionSettings(id) => {
                self.composition_sheet(true, Some(id), cx);
            }
            pm_panel_media::Effect::NewComposition => {
                self.composition_sheet(false, None, cx);
            }
            pm_panel_media::Effect::Reveal { path, .. } => {
                let path = std::path::Path::new(&path);
                if path.exists() {
                    crate::platform::reveal(path);
                }
            }
            pm_panel_media::Effect::PickFiles { replace } => {
                let place = replace.is_none();
                self.pick_media(replace, place, cx);
            }
            pm_panel_media::Effect::PickFolder { folder } => {
                self.pick_media_folder(folder, cx);
            }
            pm_panel_media::Effect::Import {
                files,
                folder,
                as_folder,
            } => {
                if files.is_empty() {
                    self.pick_media(None, true, cx);
                } else {
                    self.import_to_panel(
                        files.into_iter().map(Into::into).collect(),
                        folder,
                        as_folder,
                        cx,
                    );
                }
            }
            pm_panel_media::Effect::Renditions { action, assets } => {
                self.renditions(action, assets, cx);
            }
            pm_panel_media::Effect::AddAsset(id) => {
                self.add_to_timeline(std::slice::from_ref(&id), &[], cx);
            }
            pm_panel_media::Effect::NestComposition(id) => {
                self.add_to_timeline(&[], std::slice::from_ref(&id), cx);
            }
            pm_panel_media::Effect::NewCompFromAsset(id) => {
                self.new_comp_from_asset(&id, cx);
            }
            pm_panel_media::Effect::InterpretFootage(id) => {
                self.interpret_asset_sheet(id, cx);
            }
            pm_panel_media::Effect::ConfirmDelete {
                token,
                assets,
                references,
            } => self.confirm_delete_media(request.owner.clone(), token, &assets, references, cx),
            pm_panel_media::Effect::ShowPreview(id) => {
                self.show_project_preview(request.owner, id, 0., cx);
            }
            pm_panel_media::Effect::TogglePreview(id) => {
                if self.builtins.project_preview.is_some() {
                    self.clear_project_preview(cx);
                } else {
                    self.show_project_preview(request.owner, id, 0., cx);
                }
            }
            pm_panel_media::Effect::SeekSource { id, seconds } => {
                self.seek_project_preview(&id, seconds, cx);
            }
            pm_panel_media::Effect::ClearPreview => self.clear_project_preview(cx),
            pm_panel_media::Effect::Focus(_) => {}
            other => {
                self.message = format!("Native media action unavailable: {other:?}");
                cx.notify();
            }
        }
        Ok(Value::Null)
    }

    fn open_builtin_composition(&mut self, id: &str, cx: &mut Context<Self>) {
        let valid = self
            .published
            .as_ref()
            .and_then(|published| published.snapshot.root())
            .is_some_and(|root| pm_kernel::model::comp_node(root, Some(id)).is_some());
        if !valid {
            self.message = "That composition is no longer in the project.".into();
            cx.notify();
            return;
        }
        let Some(published) = &self.published else { return };
        if published.snapshot.open_comp().as_deref() == Some(id) {
            return;
        }
        let document = published.snapshot.doc_id;
        self.transport(pm_protocol::clock::TransportCommand::Pause);
        self.compile_kernel_call(
            pm_kernel::Call::OpenComposition {
                comp_id: id.into(),
                document,
            },
            cx,
        );
    }

    fn asset_title(&self, id: &str) -> String {
        self.asset_names().get(id).cloned().unwrap_or_else(|| id.into())
    }

    fn original_path(&self, asset: &str) -> Option<std::path::PathBuf> {
        self.media_base.originals.get(asset).cloned()
    }

    /// A Project panel rendition command for selected videos. File work and
    /// validation stay on the pro-media service's threads.
    fn renditions(
        &mut self,
        action: pm_panel_media::RenditionAction,
        assets: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        use pm_panel_media::RenditionAction as A;
        let Some(project) = self.published.as_ref().map(|p| p.project.clone()) else {
            return;
        };
        let prefs = self.pro_media.preferences();
        let online: Vec<_> = assets
            .iter()
            .filter_map(|id| {
                self.original_path(id)
                    .map(|path| (id.clone(), self.asset_title(id), path))
            })
            .collect();
        let all: Vec<_> = assets
            .iter()
            .map(|id| (id.clone(), self.original_path(id)))
            .collect();
        let result = match action {
            A::CreateProxy => self
                .pro_media
                .create(&project, crate::pro_media::Rendition::Proxy, &prefs, online)
                .map(|_| ()),
            A::RebuildProxy => {
                self.pro_media.delete(
                    project,
                    crate::pro_media::Rendition::Proxy,
                    all,
                    Some((prefs, online)),
                );
                Ok(())
            }
            A::DeleteProxy => {
                self.pro_media
                    .delete(project, crate::pro_media::Rendition::Proxy, all, None);
                Ok(())
            }
            A::CreateOptimized => self
                .pro_media
                .create(
                    &project,
                    crate::pro_media::Rendition::Optimized,
                    &prefs,
                    online,
                )
                .map(|_| ()),
            A::DeleteOptimized => {
                self.pro_media
                    .delete(project, crate::pro_media::Rendition::Optimized, all, None);
                Ok(())
            }
            A::PlayOriginal(on) => {
                self.pro_media.set_play_original(&project, &assets, on);
                Ok(())
            }
            A::AttachProxy => {
                let Some((asset, _, original)) = online.into_iter().next() else {
                    return;
                };
                let owner = crate::seams::window::WindowRef::new(self.shell_window_id(cx));
                let rx = crate::platform::linux::io(cx).pick(
                    &owner,
                    crate::platform::PickKind::Files {
                        extensions: vec!["mov".into(), "mp4".into(), "m4v".into(), "mxf".into()],
                        multiple: false,
                        folders: false,
                    },
                );
                let pro_media = self.pro_media.clone();
                cx.spawn(async move |this, cx| {
                    let Ok(Ok(Some(paths))) = rx.recv().await else {
                        return;
                    };
                    let Some(file) = paths.into_iter().next() else {
                        return;
                    };
                    let result = pro_media
                        .attach(project, asset, original, file)
                        .recv()
                        .await
                        .unwrap_or_else(|_| Err("The proxy could not be attached".into()));
                    if let Err(error) = result {
                        let _ = this.update(cx, |controller, cx| {
                            controller.message = error;
                            cx.notify();
                        });
                    }
                })
                .detach();
                return;
            }
        };
        if let Err(error) = result {
            self.message = error;
        }
        cx.notify();
    }

    /// Settings › Media writes and folder actions. The pro-media service owns
    /// validation, generation and deletion; the controller only presents the
    /// picker/question and refreshes panel facts.
    pub(crate) fn media_settings(&mut self, input: &Value, cx: &mut Context<Self>) {
        if let Some(id) = input["write"].as_str() {
            if let Err(error) = self.pro_media.set_preference(id, &input["value"]) {
                self.message = error;
                cx.notify();
            } else {
                if id.starts_with("media.background") {
                    self.engine
                        .render_cache()
                        .set_background(self.pro_media.preferences().background());
                }
                crate::session::sync_render_storage(&self.pro_media, &self.engine);
                self.update_builtins(cx);
                self.update_application_builtins(cx);
            }
            return;
        }
        match input["action"].as_str() {
            Some("media.location") => {
                let owner = crate::seams::window::WindowRef::new(self.shell_window_id(cx));
                let rx = crate::platform::linux::io(cx).pick(
                    &owner,
                    crate::platform::PickKind::Files {
                        extensions: vec![],
                        multiple: false,
                        folders: true,
                    },
                );
                let pro_media = self.pro_media.clone();
                cx.spawn(async move |this, cx| {
                    let Ok(Ok(Some(paths))) = rx.recv().await else {
                        return;
                    };
                    let Some(folder) = paths.into_iter().next() else {
                        return;
                    };
                    let result = pro_media
                        .set_location(folder)
                        .recv()
                        .await
                        .unwrap_or_else(|_| Err("The media storage could not be changed".into()));
                    let _ = this.update(cx, |controller, cx| {
                        match result {
                            Ok(()) => {
                                crate::session::sync_render_storage(
                                    &controller.pro_media,
                                    &controller.engine,
                                );
                            }
                            Err(error) => controller.message = error,
                        }
                        controller.update_builtins(cx);
                        cx.notify();
                    });
                })
                .detach();
            }
            Some("media.reveal") => {
                crate::project_actions::reveal(
                    &crate::platform::linux::io(cx),
                    &self.pro_media.location(),
                );
            }
            Some("media.clear") => {
                use crate::seams::alert::{Alert, AlertHost, Button};
                let alert = Alert::new(
                    "Clear generated media?",
                    "Proxies, optimized media and renders the open project doesn’t use are removed. Originals, attached proxies and this project’s media stay. Powermove can make them again.",
                    vec![
                        Button::new("Clear", true).default(),
                        Button::new("Cancel", false).cancel(),
                    ],
                );
                let owner = crate::seams::window::WindowRef::new(self.shell_window_id(cx));
                let answer = self
                    .compile_alert_host
                    .borrow_mut()
                    .show(&owner, alert, cx)
                    .answer;
                let pro_media = self.pro_media.clone();
                let project = self
                    .published
                    .as_ref()
                    .map(|published| published.project.clone())
                    .unwrap_or_default();
                let pinned = self
                    .published
                    .as_ref()
                    .map(|published| {
                        published
                            .media
                            .iter()
                            .map(|entry| entry.id.to_string())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                cx.spawn(async move |this, cx| {
                    let accepted = answer
                        .recv()
                        .await
                        .ok()
                        .flatten()
                        .is_some_and(|outcome| outcome.action);
                    if !accepted {
                        return;
                    }
                    let freed = pro_media.clear(project, pinned).recv().await.unwrap_or(0);
                    let _ = this.update(cx, |controller, cx| {
                        crate::session::sync_render_storage(&controller.pro_media, &controller.engine);
                        controller.message = format!("Freed {}", crate::pro_media::bytes(freed));
                        controller.update_builtins(cx);
                        cx.notify();
                    });
                })
                .detach();
            }
            _ => {}
        }
    }

    /// The Linux canvas scales a capped texture after rendering, so zoom
    /// does not increase the GPU drawable beyond its maximum.
    pub(crate) fn zoom_limit(&self) -> f64 {
        64.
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
        let limit = self.zoom_limit();
        let at = if self.builtins.gizmos.as_ref().is_some_and(|g| g.read(cx).pointer_over(window)) {
            window.mouse_position()
        } else {
            center
        };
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

    /// The launcher opens the workspace's docked Agent panel. Linux's shell
    /// already owns docking, parking and activation; the compile controller
    /// does not duplicate them with a second floating panel.
    pub(crate) fn open_agent_from_launcher(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.builtins.open.contains("agent") {
            self.host.borrow().send_command("panel:activate:agent", vec![]);
        } else {
            self.host.borrow().send_command("panel:show:agent", vec![]);
        }
        self.start_builtin("agent", false, cx);
    }
}

include!("builtin_chrome.rs");
