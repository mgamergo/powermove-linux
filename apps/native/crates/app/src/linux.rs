#[cfg(debug_assertions)]
mod acceptance;
pub(crate) mod agent_clients;
mod agent_ops;
mod agents;
pub(crate) mod alert;
mod c11;
mod c12a;
mod c12b;
mod canvas_text;
pub(crate) mod caption_tasks;
mod captions;
pub(crate) mod engine;
pub(crate) mod entry;
pub(crate) mod export;
pub(crate) mod home;
pub(crate) mod instance;
mod key_prompt;
pub(crate) mod mcp_host;
mod native_panels;
pub(crate) mod panel_input;
pub(crate) mod panel_view;
mod panels;
mod popout;
pub(crate) mod project;
mod recovery_prompt;
pub(crate) mod render_cache;
mod render_commands;
pub(crate) mod render_tasks;
mod routing;
pub(crate) mod session_store;
mod settings;
pub(crate) mod sheet;
pub(crate) mod timeline;
pub(crate) mod viewer;
mod workspace;

use crate::gizmo::text::TextEditTicket;
use crate::notes_panel::{NotesFlushOutcome, NotesPanelController};
use crate::platform::{PickKind, PlatformIo, WindowRef};
use crate::seams::extensions::{ExtensionCapabilityGate, LinuxExtensionCapability};
use crate::seams::modal::ModalHost;
use crate::seams::sheet::{SheetEvent, SheetHost, SizeEditDecision, size_edit_decision};
use crate::seams::window::ShellWindow;
use crate::surfaces::new_project;
use anyhow::{Context as _, Result, bail, ensure};
use gpui::{
    App, AppContext, Bounds, Context, Entity, FocusHandle, FutureExt, KeyDownEvent, Task, Window,
};
use gpui_wgpu::{WgpuContextHandle, wgpu};
use pm_engine_service::linux_audio as audio;
use pm_engine_service::runtime::{
    EngineHost, LinuxEngineHost, ViewerDrawRequest, ViewerMedia, ViewerRequest, ViewerRuntime,
};
use pm_engine_service::{policy, resources::ResourceFeed};
use pm_kernel::{
    Ack, ActorHistoryMark, Call, Caller, Command, HistoryCall, KernelHandle, Published, Reply,
    Request, SelectionCall,
    session::{
        CloseExpectation, SaveExpectation, SessionDestination, SessionHandle, SessionSource,
        ShellCall, ShellReply,
    },
};
use pm_panel_inspector::{Binding, Inspector, PropertyAction, PropertyId};
use pm_panel_timeline::TimelineModel;
use pm_protocol::clock::TransportCommand;
use pm_protocol::common::{PlaybackRate, Ticks};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

thread_local! {
    static AGENT_CLIENT_EDITORS: RefCell<Vec<gpui::WeakEntity<Editor>>> =
        const { RefCell::new(Vec::new()) };
}

fn register_agent_client_editor(editor: gpui::WeakEntity<Editor>) {
    AGENT_CLIENT_EDITORS.with(|editors| editors.borrow_mut().push(editor));
}

pub(super) fn agent_client_editors() -> Vec<gpui::WeakEntity<Editor>> {
    AGENT_CLIENT_EDITORS.with(|editors| {
        let mut editors = editors.borrow_mut();
        editors.retain(|editor| editor.upgrade().is_some());
        editors.clone()
    })
}

fn editor_for_window_key(window_key: u64, cx: &App) -> Option<gpui::Entity<Editor>> {
    agent_client_editors()
        .into_iter()
        .filter_map(|editor| editor.upgrade())
        .find(|editor| editor.read(cx).window_key == window_key)
}

/// Whether the editor that owns `window_key` currently presents its Agent
/// surface. Notifications use the real panel window, not a guessed workspace state.
pub(crate) fn agent_panel_visible(window_key: u64, cx: &App) -> bool {
    editor_for_window_key(window_key, cx).is_some_and(|editor| {
        let editor = editor.read(cx);
        editor.panels.windows.get("agent").is_some_and(|panel| {
            cx.windows()
                .into_iter()
                .any(|window| window.window_id() == panel.window_id())
        })
    })
}

/// Activate the editor window a notification belongs to and present Agent there.
pub(crate) fn activate_agent_panel_window(window_key: u64, thread_id: &str, cx: &mut App) -> bool {
    let Some(editor) = editor_for_window_key(window_key, cx) else {
        return false;
    };
    let Some(handle) = cx
        .windows()
        .into_iter()
        .find(|handle| handle.window_id().as_u64() == window_key)
    else {
        return false;
    };
    handle
        .update(cx, |_, window, cx| {
            window.activate();
            let _ = editor.update(cx, |editor, cx| {
                if let Some(runtime) = editor
                    .panels
                    .application
                    .as_ref()
                    .map(|mounted| mounted.runtime.clone())
                    && let Err(error) = runtime.agent_launcher_try_switch(thread_id)
                {
                    eprintln!("Notification thread could not be selected: {error}");
                }
                editor.open_panel_window("agent", Some(window), cx);
            });
        })
        .is_ok()
}

/// Cancel the live export whose queue id a Linux utility surface shows.
pub(crate) fn cancel_running_export(id: u64) -> bool {
    export::cancel_running_export(id)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum EditorAttachment {
    Pending,
    Ready,
    Failed(String),
}

fn clear_failed_open(
    attachment: &EditorAttachment,
    queued_open: &mut Option<SessionSource>,
    opening: &mut bool,
    opening_project: &mut Option<project::ProjectIdentity>,
) -> Option<String> {
    let EditorAttachment::Failed(error) = attachment else {
        return None;
    };
    *queued_open = None;
    *opening = false;
    *opening_project = None;
    Some(error.clone())
}

#[derive(Clone)]
struct PlanSource {
    project: String,
    document: u64,
    composition: Option<String>,
    revision: u64,
    published: Arc<Published>,
}

impl PlanSource {
    fn capture(published: &Arc<Published>) -> Self {
        Self {
            project: published.project.clone(),
            document: published.snapshot.doc_id,
            composition: published.snapshot.open_comp(),
            revision: published.revision(),
            published: published.clone(),
        }
    }

    fn current(&self, published: &Published) -> bool {
        self.project == published.project
            && self.document == published.snapshot.doc_id
            && self.composition == published.snapshot.open_comp()
            && self.revision == published.revision()
    }
}

#[derive(Clone)]
struct LayerCommandIntent {
    name: String,
    args: Vec<serde_json::Value>,
    time: f64,
    project: String,
    document: u64,
    composition: Option<String>,
    retried: bool,
}

impl LayerCommandIntent {
    fn capture(name: &str, args: &[serde_json::Value], time: f64, source: &PlanSource) -> Self {
        Self {
            name: name.into(),
            args: args.to_vec(),
            time,
            project: source.project.clone(),
            document: source.document,
            composition: source.composition.clone(),
            retried: false,
        }
    }

    fn same_destination(&self, published: &Published) -> bool {
        self.project == published.project
            && self.document == published.snapshot.doc_id
            && self.composition == published.snapshot.open_comp()
    }
}

const COMMAND_CANCELLED: &str = "Command cancelled because the project changed";

#[derive(Debug)]
struct KernelThrow(pm_kernel::KernelError);

impl std::fmt::Display for KernelThrow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for KernelThrow {}

fn stale_kernel_throw(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<KernelThrow>(),
        Some(KernelThrow(pm_kernel::KernelError::Transaction(
            pm_kernel::TransactionError::Stale { .. }
        )))
    )
}

#[derive(Clone)]
struct NudgeInput {
    args: Vec<serde_json::Value>,
    time: f64,
}

impl NudgeInput {
    fn merge(&mut self, next: NudgeInput) {
        for index in 0..2 {
            let sum = self
                .args
                .get(index)
                .and_then(serde_json::Value::as_f64)
                .zip(next.args.get(index).and_then(serde_json::Value::as_f64))
                .map(|(a, b)| a + b);
            if let Some(sum) = sum {
                if self.args.len() <= index {
                    self.args.resize(index + 1, serde_json::json!(0.));
                }
                self.args[index] = serde_json::json!(sum);
            } else if self.args.len() <= index
                && let Some(value) = next.args.get(index)
            {
                self.args.push(value.clone());
            }
        }
        self.time = next.time;
    }
}

fn coalesce_nudge(queue: &mut VecDeque<NudgeInput>, input: NudgeInput) {
    if let Some(queued) = queue.front_mut() {
        queued.merge(input);
    } else {
        queue.push_back(input);
    }
}

fn nudge_close_ready(
    close_requested: bool,
    active: bool,
    busy: bool,
    queued: bool,
    mark: bool,
) -> bool {
    close_requested && !active && !busy && !queued && mark
}

fn end_nudge_burst_for_adoption(open: bool, same_context: bool, selection_changed: bool) -> bool {
    open && (!same_context || selection_changed)
}

struct NewProjectSheet {
    form: new_project::NewProjectForm,
    sheet: crate::seams::sheet::SheetId,
    owner: u64,
}

/// The legacy editor has exactly two dispositions. The development harness is
/// explicit rather than a second product architecture: it exists only when the
/// shared workspace router is absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditorDisposition {
    SharedWorkspace,
    DevelopmentHarness,
}

#[derive(Clone)]
pub(super) struct RegionPick {
    pub project: String,
    pub thread: String,
    pub document: Option<(String, u64)>,
    pub start: Option<[f64; 2]>,
    pub current: Option<[f64; 2]>,
}

impl RegionPick {
    pub(super) fn rect(&self) -> Option<(f64, f64, f64, f64)> {
        let ([x0, y0], [x1, y1]) = (self.start?, self.current?);
        let (w, h) = ((x1 - x0).abs(), (y1 - y0).abs());
        // The platform pick treats movement under three points in both axes as
        // a click (the composition or panel there), not as a degenerate drag.
        if w < 3. && h < 3. {
            Some((x0, y0, 0., 0.))
        } else {
            Some((x0.min(x1), y0.min(y1), w, h))
        }
    }
}

struct Editor {
    kernel: KernelHandle,
    profile: PathBuf,
    ready: bool,
    disposition: EditorDisposition,
    window_key: u64,
    attachment: EditorAttachment,
    busy: bool,
    session: Option<SessionHandle>,
    published: Option<Arc<Published>>,
    recent: Vec<(String, String)>,
    closing: bool,
    opening: bool,
    opening_project: Option<project::ProjectIdentity>,
    queued_open: Option<SessionSource>,
    close_after_save: Option<(CloseIntent, gpui::AnyWindowHandle)>,
    home: Option<gpui::WeakEntity<home::LinuxHome>>,
    timeline: TimelineModel,
    timeline_surface: Option<Entity<crate::timeline_surface::TimelineSurface>>,
    timeline_menu: Option<crate::timeline_surface::Choose>,
    gesture_snapshot: Option<pm_kernel::Snapshot>,
    queued_undo: Option<QueuedUndo>,
    viewer: viewer::Viewer,
    last_popout_geometry: Option<session_store::StoredWindowGeometry>,
    looping: bool,
    inspector: Option<Inspector>,
    fonts: pm_render::text::host::RenderFonts,
    preview_gpu: Option<WgpuContextHandle>,
    runtime_host: Option<Arc<LinuxEngineHost>>,
    viewer_activity: pm_engine_service::ExportActivity,
    viewer_runtime: Option<Arc<dyn ViewerRuntime>>,
    viewer_runtime_key: Option<(u64, String, u64, i64, i64, u64)>,
    resource_feed: ResourceFeed,
    render_wait: u64,
    picture: Option<Arc<wgpu::Texture>>,
    preview_error: Option<String>,
    extension_preview_notice: Option<String>,
    media: Option<Arc<ViewerMedia>>,
    pro_media: Arc<crate::pro_media::ProMedia>,
    pro_media_task: Option<Task<()>>,
    preview_running: bool,
    preview_requested: bool,
    time: f64,
    playing: Option<PlayRun>,
    scrubbing: bool,
    play_run: u64,
    play_task: Option<Task<()>>,
    audio: audio::Audio,
    status: String,
    focus: FocusHandle,
    shell: Option<gpui::WeakEntity<pm_shell::view::Editor>>,
    menu_bar: Entity<pm_shell::linux::MenuBar>,
    sheet_host: sheet::LinuxSheetHost,
    captions: captions::CaptionsState,
    notes: crate::notes_panel::State,
    perf: crate::perf_panel::State,
    perf_presented: u64,
    perf_frame_ms: Option<f64>,
    perf_measurement: Option<PerfMeasurementKey>,
    takes: crate::takes_panel::State,
    mixer: crate::mixer_panel::State,
    shader: crate::shader_panel::State,
    scopes: crate::scopes_panel::State,
    library: crate::panel_library::linux_library::State,
    alert_host: alert::LinuxAlertHost,
    action_toast: Option<Entity<crate::action_toast::ToastView>>,
    project_preview: Option<c11::ProjectPreview>,
    sequence_sheet: Option<c11::SequenceSheet>,
    import_active: bool,
    import_queue: VecDeque<Vec<pm_builtins::media_import::ImportRequest>>,
    new_project_sheet: Option<NewProjectSheet>,
    composition_sheet: Option<c12a::CompositionSheet>,
    precompose_sheet: Option<c12a::PrecomposeSheet>,
    keyframe_sheet: Option<c12a::KeyframeSheet>,
    interpret_sheet: Option<c12a::InterpretSheet>,
    speed_sheet: Option<c12b::SpeedSheet>,
    expression_sheet: Option<c12b::ExpressionSheet>,
    interpret_opening: bool,
    panels: panels::Panels,
    timeline_bounds: Bounds<gpui::Pixels>,
    disabled_commands: BTreeSet<String>,
    workspace_store:
        RefCell<Option<(u64, Option<pm_model::Value>, Rc<pm_shell::workspace::Store>)>>,
    transition_menu: RefCell<crate::layer_commands::TransitionMenuFacts>,
    nudge_open: bool,
    nudge_close_requested: bool,
    nudge_mark: Option<ActorHistoryMark>,
    nudge_queue: VecDeque<NudgeInput>,
    nudge_pending: Option<NudgeInput>,
    nudge_active: bool,
    nudge_write: bool,
    layer_command_write: Option<LayerCommandIntent>,
    layer_command_replan: Option<LayerCommandIntent>,
    mcp: Option<(Arc<crate::mcp::Host>, u64)>,
    shuttle: crate::shuttle::Shuttle,
    skimming: crate::skimming::Skimming,
    settings: settings::SettingsState,
    region_pick: Option<RegionPick>,
}

/// A looped run's wrap, in the direction of travel: forward plays into the
/// work area from before it and wraps past its end; reverse enters from
/// above and wraps below its start.
fn wrap_loop(current: f64, start: f64, end: f64, forward: bool) -> f64 {
    if end <= start {
        return current;
    }
    let past = if forward {
        current >= end
    } else {
        current < start
    };
    if past {
        start + (current - start).rem_euclid(end - start)
    } else {
        current
    }
}

/// Whether the media table can currently read this asset's bytes. Embedded
/// and in-memory payloads count even when the original import path is stale,
/// as Save reads them from the project rather than relinking that path.
fn media_entry_available(entry: &pm_kernel::project_io::MediaEntry) -> bool {
    use pm_kernel::project_io::MediaSource;
    match &entry.source {
        MediaSource::Memory(_) => true,
        MediaSource::Embedded { file, .. } => file.check(false).is_ok(),
        MediaSource::File { path, length, .. } => std::fs::metadata(path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() == *length),
    }
}

fn missing_lut_assets_in(
    assets: &pm_model::Value,
    media: &pm_kernel::project_io::MediaTable,
) -> BTreeSet<String> {
    assets
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(id, asset)| {
            if asset.get("kind").and_then(pm_model::Value::as_str) != Some("lut") {
                return false;
            }
            let Some(id) = id.as_str() else {
                return false;
            };
            let available = if let Some(entry) = media.get(id) {
                media_entry_available(entry)
            } else {
                asset
                    .get("sourcePath")
                    .and_then(pm_model::Value::as_str)
                    .is_some_and(|path| std::path::Path::new(path).is_file())
            };
            !available
        })
        .map(|(id, _)| id.to_string_lossy())
        .collect()
}

/// LUT assets whose retained source is absent, so Apply LUT can relink the
/// layer's open LUT effect instead of adding another one.
fn missing_lut_assets(p: &Published) -> BTreeSet<String> {
    let Some(assets) = p
        .snapshot
        .root()
        .and_then(|root| root.get("assets"))
        .map(|assets| assets.to_value())
    else {
        return BTreeSet::new();
    };
    missing_lut_assets_in(&assets, &p.media)
}

type PerfMeasurementKey = (u64, Option<String>, u64);

/// A playback run: its start position, rate and loop, re-anchored to the
/// audio clock while that answers and to the wall clock when it does not.
#[derive(Clone, Copy)]
struct PlayRun {
    started: Instant,
    from: f64,
    rate: PlaybackRate,
    repeat: Option<(f64, f64)>,
    /// Where a run that does not repeat stops, short of the end.
    stop: Option<f64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CloseIntent {
    Window,
    Project,
    Quit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextFinishOutcome {
    Committed,
    Failed,
    TimedOut,
}

#[derive(Clone, Copy)]
enum TextLifecycleAction {
    Close(CloseIntent),
    Quit,
    Save(Destination),
}

const TEXT_FINISH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
enum Pick {
    Project,
    Media,
    Sequence,
    Folder(Option<String>),
}

#[derive(Clone, Copy)]
enum Destination {
    Project,
    ProjectCopy,
    Export,
}

#[derive(Clone, Default)]
enum LinuxClipboard {
    #[default]
    Empty,
    Layers(Arc<crate::layer_commands::CopiedLayers>),
    Keys(Vec<pm_panel_timeline::ClipboardTrack>),
}

const LAYERS_CLIPBOARD_METADATA: &str = pm_shell::linux::LAYERS_CLIPBOARD_METADATA;
const KEYS_CLIPBOARD_METADATA: &str = pm_shell::linux::KEYS_CLIPBOARD_METADATA;

static CLIPBOARD: Mutex<(LinuxClipboard, u64)> = Mutex::new((LinuxClipboard::Empty, 0));

#[derive(Clone, Copy, Debug, Default)]
struct ClipboardAvailability {
    structured: bool,
    write_generation: u64,
    probe_serial: u64,
    active_probe: Option<(u64, u64)>,
    last_probe: Option<Instant>,
}

static CLIPBOARD_AVAILABILITY: Mutex<ClipboardAvailability> = Mutex::new(ClipboardAvailability {
    structured: false,
    write_generation: 0,
    probe_serial: 0,
    active_probe: None,
    last_probe: None,
});

const CLIPBOARD_AVAILABILITY_REFRESH: Duration = Duration::from_millis(100);
const CLIPBOARD_AVAILABILITY_TIMEOUT: Duration = Duration::from_secs(5);

fn clipboard_probe_due(cache: ClipboardAvailability, now: Instant, refresh: Duration) -> bool {
    cache.active_probe.is_none()
        && cache
            .last_probe
            .is_none_or(|last| now.duration_since(last) >= refresh)
}

fn cached_structured_clipboard(cache: ClipboardAvailability, current_generation: u64) -> bool {
    cache.structured && cache.write_generation == current_generation
}

fn begin_clipboard_probe(
    cache: &mut ClipboardAvailability,
    generation: u64,
    now: Instant,
    refresh: Duration,
) -> Option<u64> {
    if !clipboard_probe_due(*cache, now, refresh) {
        return None;
    }
    cache.probe_serial = cache.probe_serial.wrapping_add(1);
    let serial = cache.probe_serial;
    cache.active_probe = Some((serial, generation));
    cache.last_probe = Some(now);
    Some(serial)
}

fn finish_clipboard_probe(
    cache: &mut ClipboardAvailability,
    serial: u64,
    generation: u64,
    structured: bool,
) -> bool {
    if cache.active_probe.map(|(active, _)| active) != Some(serial) {
        return false;
    }
    if cache.active_probe == Some((serial, generation)) {
        cache.structured = structured;
        cache.write_generation = generation;
    }
    cache.active_probe = None;
    true
}

fn clipboard() -> (LinuxClipboard, u64) {
    CLIPBOARD.lock().map(|c| c.clone()).unwrap_or_default()
}

fn set_clipboard(value: LinuxClipboard, generation: u64) {
    if let Ok(mut clipboard) = CLIPBOARD.lock() {
        *clipboard = (value, generation);
    }
}

fn powermove_clipboard_item(text: String, metadata: &str) -> gpui::ClipboardItem {
    gpui::ClipboardItem::new_string_with_metadata(text, metadata.into())
}

fn layers_clipboard_metadata(payload: &str) -> String {
    format!("{LAYERS_CLIPBOARD_METADATA}\n{payload}")
}

fn layers_clipboard_payload(metadata: &str) -> Option<&str> {
    metadata
        .strip_prefix(LAYERS_CLIPBOARD_METADATA)?
        .strip_prefix('\n')
}

fn keys_clipboard_metadata(payload: &str) -> String {
    format!("{KEYS_CLIPBOARD_METADATA}\n{payload}")
}

fn keys_clipboard_payload(metadata: &str) -> Option<&str> {
    metadata
        .strip_prefix(KEYS_CLIPBOARD_METADATA)?
        .strip_prefix('\n')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StructuredClipboardKind {
    Layers,
    Keys,
}

fn potential_clipboard_envelope<'a>(payload: &'a str, kind: &str) -> Option<&'a str> {
    if payload.len() > crate::layer_commands::STRUCTURED_CLIPBOARD_LIMIT {
        return None;
    }
    // Full JSON validation is deliberately left to the background decoder:
    // even a bounded 8 MiB payload is too expensive to parse while rendering
    // a menu. These exact keys only decide whether a paste read is worth
    // decoding; a forged prefix still fails the real decoder before use.
    let mut header_end = payload.len().min(1024);
    while !payload.is_char_boundary(header_end) {
        header_end -= 1;
    }
    let header = &payload[..header_end];
    if header.contains("\"format\":\"powermove-linux-clipboard\"")
        && header.contains("\"version\":1")
        && header.contains(format!("\"kind\":\"{kind}\"").as_str())
        && header.contains("\"payload\":")
    {
        Some(payload)
    } else {
        None
    }
}

fn structured_clipboard_payload(metadata: &str) -> Option<(StructuredClipboardKind, &str)> {
    if let Some(payload) = layers_clipboard_payload(metadata)
        && potential_clipboard_envelope(payload, "layers").is_some()
    {
        return Some((StructuredClipboardKind::Layers, payload));
    }
    if let Some(payload) = keys_clipboard_payload(metadata)
        && potential_clipboard_envelope(payload, "keyframes").is_some()
    {
        return Some((StructuredClipboardKind::Keys, payload));
    }
    None
}

enum StructuredClipboardPaste {
    Layers(Arc<crate::layer_commands::CopiedLayers>),
    Keys(Vec<pm_panel_timeline::ClipboardTrack>),
}

fn clipboard_metadata(item: &gpui::ClipboardItem) -> Option<&str> {
    item.entries.iter().find_map(|entry| match entry {
        gpui::ClipboardEntry::String(text) => text.metadata.as_deref(),
        _ => None,
    })
}

fn write_powermove_clipboard(
    cx: &gpui::App,
    text: String,
    metadata: &str,
    payload: LinuxClipboard,
) {
    crate::platform::linux::io(cx).write_clipboard_item(powermove_clipboard_item(text, metadata));
    let generation = cx.clipboard_write_generation();
    set_clipboard(payload, generation);
    if let Ok(mut cache) = CLIPBOARD_AVAILABILITY.lock() {
        cache.structured = structured_clipboard_payload(metadata).is_some();
        cache.write_generation = generation;
        cache.active_probe = None;
        cache.last_probe = Some(Instant::now());
    }
}

/// The in-memory payload only for the exact clipboard write that carried it:
/// this process must still own the clipboard, and no later write from it may
/// have replaced that write. Text copied anywhere else falls back to text.
fn current_clipboard_payload(
    stored: LinuxClipboard,
    owned: bool,
    payload_generation: u64,
    current_generation: u64,
) -> LinuxClipboard {
    if owned && payload_generation == current_generation {
        stored
    } else {
        LinuxClipboard::Empty
    }
}

fn paste_availability(
    stored: LinuxClipboard,
    owned: bool,
    payload_generation: u64,
    current_generation: u64,
) -> bool {
    !matches!(
        current_clipboard_payload(stored, owned, payload_generation, current_generation),
        LinuxClipboard::Empty
    )
}

fn refresh_clipboard_availability(cx: &gpui::App) {
    let now = Instant::now();
    let generation = cx.clipboard_write_generation();
    let serial = {
        let Ok(mut cache) = CLIPBOARD_AVAILABILITY.lock() else {
            return;
        };
        let Some(serial) =
            begin_clipboard_probe(&mut cache, generation, now, CLIPBOARD_AVAILABILITY_REFRESH)
        else {
            return;
        };
        serial
    };
    let read = crate::platform::linux::io(cx).read_clipboard_async();
    let executor = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        let item = read
            .with_timeout(CLIPBOARD_AVAILABILITY_TIMEOUT, &executor)
            .await
            .ok()
            .and_then(|read| read.ok())
            .flatten();
        let structured = item
            .as_ref()
            .and_then(clipboard_metadata)
            .is_some_and(|metadata| structured_clipboard_payload(metadata).is_some());
        if let Ok(mut cache) = CLIPBOARD_AVAILABILITY.lock() {
            finish_clipboard_probe(&mut cache, serial, generation, structured);
        }
        cx.refresh();
    })
    .detach();
}

fn cached_paste_clipboard_available(current_generation: u64) -> bool {
    CLIPBOARD_AVAILABILITY
        .lock()
        .map(|cache| cached_structured_clipboard(*cache, current_generation))
        .unwrap_or(false)
}

fn paste_clipboard_available(cx: &gpui::App) -> bool {
    let (stored, generation) = clipboard();
    let current_generation = cx.clipboard_write_generation();
    if paste_availability(
        stored,
        crate::platform::linux::io(cx).owns_clipboard(),
        generation,
        current_generation,
    ) {
        return true;
    }
    refresh_clipboard_availability(cx);
    cached_paste_clipboard_available(current_generation)
}

fn disabled_commands(published: &Published) -> BTreeSet<String> {
    let layers = published
        .snapshot
        .root()
        .map(|root| pm_kernel::model::list_layers(root, None))
        .unwrap_or_default();
    let rows = crate::layer_commands::CommandRows::new(&layers);
    crate::layer_commands::disabled_indexed(
        Some(published),
        &layers,
        &rows,
        pm_panel_studio3d::viewport::supports_navigation(published),
    )
}

fn delete_selection_command(layer_ids: Vec<String>, time: f64) -> Command {
    pm_kernel::LayerCommand::DeleteAt { layer_ids, time }.into()
}

fn split_selection_command(layer_ids: Vec<String>, time: f64) -> (Command, Option<String>) {
    let new_ids: Vec<_> = layer_ids.iter().map(|_| pm_kernel::new_id("L")).collect();
    let select = new_ids.first().cloned();
    (
        pm_kernel::TimingCommand::Split {
            layer_ids,
            time,
            new_ids,
        }
        .into(),
        select,
    )
}

fn layer_plan_request(
    plan: &crate::layer_commands::Plan,
    published: &Published,
) -> Option<Request> {
    if let Some(call) = crate::layer_commands::transaction(plan, Some(published.revision())) {
        return Some(Request::new(Caller::native(), call).with_document(published.snapshot.doc_id));
    }
    let ids = plan.select.clone()?;
    Some(
        Request::new(
            Caller::native(),
            SelectionCall::Layers { ids, add: false }.user(),
        )
        .with_document(published.snapshot.doc_id),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct QueuedUndo {
    document: u64,
    edit: u64,
}

fn queue_document_undo(queued: &mut Option<QueuedUndo>, document: u64, edit: u64) -> bool {
    let new = queued.is_none();
    if new {
        *queued = Some(QueuedUndo { document, edit });
    }
    new
}

fn take_document_undo(
    queued: &mut Option<QueuedUndo>,
    document: u64,
    edit: u64,
    committed: bool,
) -> bool {
    if queued.as_ref().is_none_or(|queued| queued.edit != edit) {
        return false;
    }
    let same_document = queued
        .as_ref()
        .is_some_and(|queued| queued.document == document);
    *queued = None;
    committed && same_document
}

/// The New Project form reducer shared by the sheet event task and tests.
/// `width`/`height` are the controls' visible drafts; the form's stored pair is
/// the last accepted value. Returns whether both controls must be republished.
fn fold_new_project_event(
    form: &mut new_project::NewProjectForm,
    event: &SheetEvent,
    width: &str,
    height: &str,
    popup: Option<usize>,
) -> bool {
    let decision = size_edit_decision(
        event,
        form.linked == Some(true),
        width,
        height,
        &form.width,
        &form.height,
        "create",
    );
    match event {
        SheetEvent::Committed { id, .. } if id == "width" || id == "height" => {
            match decision {
                SizeEditDecision::Rebalance { width, draft } => {
                    let _ = form.edit_dimension(width, draft);
                }
                SizeEditDecision::AcceptPair { width, height } => {
                    let _ = form.edit_size(width, height);
                }
                SizeEditDecision::None => {}
            }
            true
        }
        SheetEvent::Action(id) if id == "link" => {
            form.linked = form.linked.map(|linked| !linked);
            false
        }
        SheetEvent::Action(id) if id == "resolution" => {
            let _ =
                form.choose_preset(popup.filter(|index| *index < pm_builtins::RESOLUTIONS.len()));
            true
        }
        _ => {
            if let SizeEditDecision::AcceptPair { width, height } = decision {
                let _ = form.edit_size(width, height);
            }
            false
        }
    }
}

impl Editor {
    fn new(
        kernel: KernelHandle,
        profile: PathBuf,
        fonts: pm_render::text::host::RenderFonts,
        audio: audio::Audio,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.entity().downgrade();
        register_agent_client_editor(editor.clone());
        let menu_bar = cx.new(|_| {
            pm_shell::linux::MenuBar::new(
                {
                    let editor = editor.clone();
                    move |item, cx| {
                        editor
                            .upgrade()
                            .is_some_and(|editor| editor.read(cx).menu_available(item, cx))
                    }
                },
                {
                    let editor = editor.clone();
                    move |item, window, cx| {
                        let _ =
                            editor.update(cx, |editor, cx| editor.menu_command(item, window, cx));
                    }
                },
            )
        });
        {
            let checked_editor = editor.clone();
            menu_bar.update(cx, |bar, _| {
                bar.set_checked(move |item, cx| {
                    checked_editor.upgrade().is_some_and(|editor| {
                        editor.read(cx).checked_commands(cx).contains(&item.command)
                    })
                });
            });
        }
        let looping = crate::play_range::load(&profile).unwrap_or(true);
        let mut skimming = crate::skimming::Skimming::default();
        if let Some((on, audio)) = crate::skimming::load(&profile) {
            skimming.on = on;
            skimming.audio = audio;
        }
        let sheet_host = sheet::LinuxSheetHost::new(pm_shell::scale().clone(), cx);
        let alert_host =
            alert::LinuxAlertHost::new(sheet_host.modal(), pm_shell::scale().clone(), cx);
        let viewer_activity = render_cache::activity();
        let pro_media = Arc::new(crate::pro_media::ProMedia::new(
            profile.clone(),
            crate::pro_media::media_objects_dir(&profile),
            viewer_activity.flag(),
        ));
        pro_media.refresh_usage();
        render_cache::sync_storage(&pro_media);
        render_cache::sync_background(&pro_media);
        render_cache::serve_background();
        let pro_events = pro_media.event_receiver.clone();
        // GPUI's deterministic test scheduler cannot be woken from the
        // service's file thread; tests drive `pro_media_changed` explicitly.
        let pro_media_task = (!cfg!(test)).then(|| {
            cx.spawn(async move |this, cx| {
                while let Ok(first) = pro_events.recv().await {
                    let mut renditions = matches!(first, crate::pro_media::Event::Renditions);
                    while let Ok(event) = pro_events.try_recv() {
                        renditions |= matches!(event, crate::pro_media::Event::Renditions);
                    }
                    if this
                        .update(cx, |editor, cx| editor.pro_media_changed(renditions, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
        });
        let editor = Self {
            kernel,
            profile,
            ready: false,
            disposition: if cx.try_global::<routing::Router>().is_none() {
                EditorDisposition::DevelopmentHarness
            } else {
                EditorDisposition::SharedWorkspace
            },
            window_key: 0,
            attachment: EditorAttachment::Pending,
            busy: false,
            session: None,
            published: None,
            recent: Vec::new(),
            closing: false,
            opening: false,
            opening_project: None,
            queued_open: None,
            close_after_save: None,
            home: None,
            timeline: TimelineModel::default(),
            timeline_surface: None,
            timeline_menu: None,
            gesture_snapshot: None,
            queued_undo: None,
            viewer: viewer::Viewer::default(),
            last_popout_geometry: None,
            looping,
            inspector: None,
            fonts,
            preview_gpu: None,
            runtime_host: None,
            viewer_activity,
            viewer_runtime: None,
            viewer_runtime_key: None,
            resource_feed: ResourceFeed::default(),
            render_wait: 0,
            picture: None,
            preview_error: None,
            extension_preview_notice: None,
            media: None,
            pro_media,
            pro_media_task,
            preview_running: false,
            preview_requested: false,
            time: 0.,
            playing: None,
            scrubbing: false,
            play_run: 0,
            play_task: None,
            audio,
            status: "Opening workspace…".into(),
            focus: cx.focus_handle(),
            shell: None,
            menu_bar,
            sheet_host,
            captions: captions::CaptionsState::default(),
            notes: crate::notes_panel::State::default(),
            perf: crate::perf_panel::State::default(),
            perf_presented: 0,
            perf_frame_ms: None,
            perf_measurement: None,
            takes: crate::takes_panel::State::default(),
            mixer: crate::mixer_panel::State::default(),
            shader: crate::shader_panel::State::default(),
            scopes: crate::scopes_panel::State::default(),
            library: crate::panel_library::linux_library::State::default(),
            alert_host,
            action_toast: None,
            project_preview: None,
            sequence_sheet: None,
            import_active: false,
            import_queue: VecDeque::new(),
            new_project_sheet: None,
            composition_sheet: None,
            precompose_sheet: None,
            keyframe_sheet: None,
            interpret_sheet: None,
            speed_sheet: None,
            expression_sheet: None,
            interpret_opening: false,
            panels: panels::Panels::default(),
            timeline_bounds: Bounds::default(),
            disabled_commands: BTreeSet::new(),
            workspace_store: RefCell::new(None),
            transition_menu: RefCell::new(Default::default()),
            nudge_open: false,
            nudge_close_requested: false,
            nudge_mark: None,
            nudge_queue: VecDeque::new(),
            nudge_pending: None,
            nudge_active: false,
            nudge_write: false,
            layer_command_write: None,
            layer_command_replan: None,
            mcp: None,
            shuttle: crate::shuttle::Shuttle::default(),
            skimming,
            settings: settings::SettingsState::default(),
            region_pick: None,
        };
        editor
    }

    /// Bind this editor window to the GUI MCP host. Project placement and
    /// focus then mean the same thing to stdio MCP clients as they do on macOS.
    pub(super) fn install_mcp(
        &mut self,
        host: Arc<crate::mcp::Host>,
        key: u64,
        changes: async_channel::Receiver<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mcp = Some((host.clone(), key));
        cx.on_release(move |_, _| host.detach_window(key)).detach();
        cx.observe_window_activation(window, |editor, window, cx| {
            if window.is_window_active() {
                editor.activate_mcp_window();
            } else {
                editor.nudge_focus_lost(cx);
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            while changes.recv().await.is_ok() {
                if this.update(cx, |editor, cx| editor.follow_mcp(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        self.activate_mcp_window();
        self.follow_mcp(cx);
    }

    fn activate_mcp_window(&mut self) {
        if let Some((host, key)) = &self.mcp {
            host.activate_window(*key);
        }
    }

    fn bind_mcp_current(&mut self) {
        if let Some((host, key)) = &self.mcp {
            host.bind_window(*key, self.session.clone());
        }
    }

    fn retry_mcp_follow(&self, cx: &mut Context<Self>) {
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            executor.timer(Duration::from_millis(50)).await;
            let _ = this.update(cx, |editor, cx| editor.follow_mcp(cx));
        })
        .detach();
    }

    /// Adopt the project MCP placed in this window. In the shared workspace an
    /// occupied window keeps its project: the MCP project moves to a fresh
    /// window, preserving the one-project-per-window invariant.
    fn follow_mcp(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.opening || self.closing {
            self.retry_mcp_follow(cx);
            return;
        }
        let Some((host, key)) = self.mcp.clone() else {
            return;
        };
        if self.session.is_some()
            && self.disposition == EditorDisposition::DevelopmentHarness
            && let Some(placement) = host.placed(key)
        {
            // A one-window editor may replace its project only through the same
            // close flow as a person: clean projects close directly, dirty ones
            // ask Save / Don't Save / Cancel first. The placement stays in the
            // host until that close succeeds and clear_project follows it.
            // This notification already runs inside this editor's lease, so the
            // close must wait for the next update turn rather than re-entering it.
            let handle = cx.windows().into_iter().find(|handle| {
                handle
                    .update(cx, |_, window, _| {
                        window.window_handle().window_id().as_u64() == key
                    })
                    .unwrap_or(false)
            });
            if let Some(handle) = handle {
                self.defer_with_window(handle, cx, move |editor, window, cx| {
                    if window.window_handle().window_id().as_u64() == key
                        && editor.session.is_some()
                        && editor.disposition == EditorDisposition::DevelopmentHarness
                        && host.placed(key).as_ref() == Some(&placement)
                    {
                        editor.request_close(CloseIntent::Project, window, cx);
                    }
                });
            }
            return;
        }
        let Some(session) = host.claim_placed(key) else {
            return;
        };
        if self.session.is_some() && self.disposition != EditorDisposition::DevelopmentHarness {
            host.bind_window(key, self.session.clone());
            cx.defer(move |cx| routing::open_mcp_session(session, cx));
            return;
        }
        self.adopt_mcp_session(session, cx);
    }

    pub(super) fn adopt_mcp_session(&mut self, session: SessionHandle, cx: &mut Context<Self>) {
        let Some(published) = self.kernel.published(&session.project) else {
            self.bind_mcp_current();
            return;
        };
        let previous = self
            .session
            .clone()
            .filter(|previous| previous.project != session.project);
        self.session = Some(session);
        self.timeline_surface = None;
        self.timeline_menu = None;
        self.gesture_snapshot = None;
        self.viewer = viewer::Viewer::default();
        self.time = 0.;
        self.media = None;
        self.inspector = None;
        self.picture = None;
        self.preview_error = None;
        self.adopt(published, cx);
        timeline::mount(self, cx);
        viewer::mount(self, cx);
        self.mount_panels(true, cx);
        self.load_recent(cx);
        cx.defer(routing::persist_windows);
        if let Some(previous) = previous {
            let kernel = self.kernel.clone();
            cx.spawn(async move |_, _| {
                let _ = project::shell(&kernel, ShellCall::DeferClose(previous)).await;
            })
            .detach();
        }
    }

    fn update_agent_client_facts(&mut self, cx: &mut Context<Self>) {
        self.refresh_settings_facts(cx);
    }

    fn attachment_ready(&mut self, cx: &mut Context<Self>) {
        self.ready = true;
        self.attachment = EditorAttachment::Ready;
        self.status.clear();
        self.mount_panels(false, cx);
        self.load_recent(cx);
        cx.notify();
    }

    fn attach(&mut self, source: Option<SessionSource>, cx: &mut Context<Self>) {
        self.opening = source.is_some();
        self.opening_project = source.as_ref().and_then(project::source_identity);
        let kernel = self.kernel.clone();
        let profile = self.profile.clone();
        if self.panels.host.is_some() {
            let events = kernel.subscribe();
            let (send, pending) = async_channel::bounded(1);
            let library_change = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let thread_library_change = library_change.clone();
            std::thread::spawn(move || {
                while let Ok(event) = events.recv() {
                    if matches!(
                        event,
                        pm_kernel::KernelEvent::Opened { .. }
                            | pm_kernel::KernelEvent::Closed { .. }
                    ) {
                        thread_library_change.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    if send.try_send(()).is_err_and(|error| error.is_closed()) {
                        break;
                    }
                }
            });
            cx.spawn(async move |this, cx| {
                while pending.recv().await.is_ok() {
                    let library_change =
                        library_change.swap(false, std::sync::atomic::Ordering::Relaxed);
                    if this
                        .update(cx, |editor, cx| {
                            editor.refresh(cx);
                            if library_change {
                                editor.refresh_home_library(cx);
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        let attachment = project::attachment(&kernel, &profile);
        let waiting = cx.background_spawn(async move { attachment.wait() });
        cx.spawn(async move |this, cx| {
            let result = waiting.await;
            let _ = this.update(cx, |editor, cx| match result {
                Ok(()) => {
                    editor.attachment_ready(cx);
                    let queued = editor.queued_open.take();
                    if let Some(source) = source.or(queued) {
                        editor.open(source, cx);
                    }
                }
                Err(error) => {
                    let error = error.to_string();
                    editor.attachment = EditorAttachment::Failed(error.clone());
                    editor.queued_open = None;
                    editor.opening = false;
                    editor.opening_project = None;
                    editor.message(error, cx);
                }
            });
        })
        .detach();
    }

    fn text_session_open(&self, cx: &App) -> bool {
        self.viewer
            .canvas
            .as_ref()
            .is_some_and(|canvas| canvas.read(cx).gizmo.read(cx).text_open().is_some())
    }

    fn text_session_finishing(&self, cx: &App) -> bool {
        self.viewer.canvas.as_ref().is_some_and(|canvas| {
            canvas
                .read(cx)
                .gizmo
                .read(cx)
                .text_open()
                .is_some_and(|session| session.finishing())
        })
    }

    fn text_edit_ticket(&self, cx: &App) -> Option<TextEditTicket> {
        self.viewer
            .canvas
            .as_ref()
            .and_then(|canvas| canvas.read(cx).gizmo.read(cx).text_edit_ticket())
    }

    fn own_colour_session_open(&self, cx: &App) -> bool {
        self.panels.colour_open(cx)
            || self.viewer.canvas.as_ref().is_some_and(|canvas| {
                canvas
                    .read(cx)
                    .gizmo
                    .read(cx)
                    .effect_colour_lifecycle_open()
            })
    }

    fn colour_project(&self) -> Option<String> {
        self.session
            .as_ref()
            .map(|session| session.project.clone())
            .or_else(|| {
                self.published
                    .as_ref()
                    .map(|published| published.project.clone())
            })
    }

    fn colour_session_open(&self, cx: &Context<Self>) -> bool {
        let own = self.own_colour_session_open(cx);
        if cx.try_global::<routing::Router>().is_none() {
            return own;
        }
        let Some(project) = self.colour_project() else {
            return own;
        };
        own || routing::colour_open_for_project_except(
            Some(project.as_str()),
            Some(&cx.entity()),
            cx,
        )
    }

    pub(super) fn settle_colour_edits(&mut self, cx: &mut Context<Self>) {
        self.panels.settle_colours(cx);
        if let Some(canvas) = &self.viewer.canvas {
            let gizmo = canvas.read(cx).gizmo.clone();
            gizmo.update(cx, |gizmo, cx| {
                gizmo.settle_effect_colour(cx);
            });
        }
    }

    /// Commit open colour gestures, then continue once every kernel Finish has
    /// been acknowledged. The bounded wait keeps a broken kernel from wedging
    /// window lifecycle forever.
    fn finish_colour_edits_then(
        &mut self,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, bool, &mut Context<Self>) + 'static,
    ) -> bool {
        self.finish_colour_edits_then_boxed(cx, Box::new(then))
    }

    fn finish_colour_edits_then_boxed(
        &mut self,
        cx: &mut Context<Self>,
        then: Box<dyn FnOnce(&mut Self, bool, &mut Context<Self>)>,
    ) -> bool {
        if !self.colour_session_open(cx) {
            return false;
        }
        if let Some(project) = self
            .colour_project()
            .filter(|_| cx.try_global::<routing::Router>().is_some())
        {
            cx.defer(move |cx| routing::settle_colours_for_project(Some(project.as_str()), cx));
        } else {
            self.settle_colour_edits(cx);
        }
        cx.spawn(async move |this, cx| {
            let deadline = Instant::now() + TEXT_FINISH_TIMEOUT;
            let settled = loop {
                let open = this
                    .update(cx, |editor, cx| editor.colour_session_open(cx))
                    .unwrap_or(false);
                if !open {
                    break true;
                }
                if Instant::now() >= deadline {
                    break false;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(25))
                    .await;
            };
            let _ = this.update(cx, |editor, cx| {
                if settled {
                    then(editor, true, cx);
                } else {
                    editor.prompt_colour_finish_timeout(then, cx);
                }
            });
        })
        .detach();
        true
    }

    fn colour_window_handle(&self, cx: &mut App) -> Option<gpui::AnyWindowHandle> {
        let key = self.mcp.as_ref().map(|(_, key)| *key);
        cx.windows()
            .into_iter()
            .find(|handle| {
                key.is_some_and(|key| {
                    handle
                        .update(cx, |_, window, _| {
                            window.window_handle().window_id().as_u64() == key
                        })
                        .unwrap_or(false)
                })
            })
            .or_else(|| cx.windows().into_iter().next())
    }

    fn prompt_colour_finish_timeout(
        &mut self,
        then: Box<dyn FnOnce(&mut Self, bool, &mut Context<Self>)>,
        cx: &mut Context<Self>,
    ) {
        let Some(handle) = self.colour_window_handle(cx) else {
            self.message(
                "The colour edit is still finishing; repeat the action in a moment",
                cx,
            );
            return;
        };
        let answer = handle.update(cx, |_, window, cx| {
            window.prompt(
                gpui::PromptLevel::Warning,
                "The colour edit is taking too long to finish.",
                Some("Retry waits for the colour edit again. Cancel leaves the action undone."),
                &["Retry", "Cancel"],
                cx,
            )
        });
        let Ok(answer) = answer else {
            self.message(
                "The colour edit is still finishing; repeat the action in a moment",
                cx,
            );
            return;
        };
        cx.spawn(async move |this, cx| {
            let answer = answer.await.ok();
            let _ = this.update(cx, |editor, cx| match answer {
                Some(0) => {
                    if editor.colour_session_open(cx) {
                        editor.finish_colour_edits_then_boxed(cx, then);
                    } else {
                        then(editor, true, cx);
                    }
                }
                _ => editor.message("Cancelled while the colour edit finishes", cx),
            });
        })
        .detach();
    }

    /// Commit the canvas text edit, then run `then`. The wait is bounded so a
    /// stalled kernel job cannot make a window impossible to close.
    fn finish_text_edits_then(
        &mut self,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, TextFinishOutcome, &mut Context<Self>) + 'static,
    ) -> bool {
        let Some(canvas) = &self.viewer.canvas else {
            return false;
        };
        let gizmo = canvas.read(cx).gizmo.clone();
        let Some(ticket) = gizmo.read(cx).text_edit_ticket() else {
            return false;
        };
        gizmo.update(cx, |gizmo, cx| {
            gizmo.finish_text(true, cx);
        });
        cx.spawn(async move |this, cx| {
            let deadline = Instant::now() + TEXT_FINISH_TIMEOUT;
            let outcome = loop {
                if let Some(committed) = ticket.result() {
                    break if committed {
                        TextFinishOutcome::Committed
                    } else {
                        TextFinishOutcome::Failed
                    };
                }
                let gone = this
                    .update(cx, |editor, cx| !editor.text_session_open(cx))
                    .unwrap_or(true);
                if gone {
                    break TextFinishOutcome::Failed;
                }
                if Instant::now() >= deadline {
                    break TextFinishOutcome::TimedOut;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(25))
                    .await;
            };
            let _ = this.update(cx, |editor, cx| then(editor, outcome, cx));
        })
        .detach();
        true
    }

    fn defer_with_window(
        &mut self,
        handle: gpui::AnyWindowHandle,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let editor = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = handle.update(cx, move |_, window, cx| {
                let _ = editor.update(cx, |editor, cx| then(editor, window, cx));
            });
        });
    }

    fn continue_lifecycle_after_text(
        &mut self,
        action: TextLifecycleAction,
        handle: gpui::AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        match action {
            TextLifecycleAction::Quit => {
                cx.defer(routing::request_quit);
            }
            TextLifecycleAction::Save(destination) => {
                if !self.finish_text_before_save(destination, handle, cx) {
                    self.choose_destination(destination, cx);
                }
            }
            TextLifecycleAction::Close(intent) => {
                self.defer_with_window(handle, cx, move |editor, window, cx| {
                    editor.request_close(intent, window, cx);
                });
            }
        }
    }

    fn prompt_text_finish_timeout(
        &mut self,
        action: TextLifecycleAction,
        handle: gpui::AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        let noun = match action {
            TextLifecycleAction::Close(_) => "closing",
            TextLifecycleAction::Quit => "quitting",
            TextLifecycleAction::Save(_) => "saving",
        };
        let answer = handle.update(cx, |_, window, cx| {
            window.prompt(
                gpui::PromptLevel::Warning,
                "The text edit is taking too long to finish.",
                Some("Retry to wait for it again, or proceed without finishing this text gesture."),
                &["Retry", "Proceed", "Cancel"],
                cx,
            )
        });
        let Ok(answer) = answer else {
            self.message(
                "The text edit is still finishing; try again in a moment",
                cx,
            );
            return;
        };
        cx.spawn(async move |this, cx| {
            let answer = answer.await.ok();
            let _ = this.update(cx, |editor, cx| match answer {
                Some(0) => editor.continue_lifecycle_after_text(action, handle, cx),
                Some(1) => {
                    if let Some(gizmo) = editor
                        .viewer
                        .canvas
                        .as_ref()
                        .map(|canvas| canvas.read(cx).gizmo.clone())
                    {
                        gizmo.update(cx, |gizmo, cx| {
                            gizmo.abandon_text(cx);
                        });
                    }
                    editor.continue_lifecycle_after_text(action, handle, cx);
                }
                _ => editor.message(format!("Cancelled {noun} while the text edit finishes"), cx),
            });
        })
        .detach();
    }

    fn finish_text_before_save(
        &mut self,
        destination: Destination,
        handle: gpui::AnyWindowHandle,
        cx: &mut Context<Self>,
    ) -> bool {
        let notes_handle = handle.clone();
        if self.finish_notes_then(cx, move |editor, outcome, cx| match outcome {
            NotesFlushOutcome::Clean => {
                if !editor.finish_text_before_save(destination, notes_handle.clone(), cx) {
                    editor.choose_destination(destination, cx);
                }
            }
            NotesFlushOutcome::Failed => editor.failure(
                "Notes",
                "The notes could not be saved; project save cancelled.",
                cx,
            ),
            NotesFlushOutcome::TimedOut => editor.message(
                "The notes are still saving; try saving again in a moment.",
                cx,
            ),
        }) {
            return true;
        }
        if !self.text_session_open(cx) {
            return false;
        }
        self.finish_text_edits_then(cx, move |editor, outcome, cx| {
            if outcome == TextFinishOutcome::TimedOut {
                editor.prompt_text_finish_timeout(
                    TextLifecycleAction::Save(destination),
                    handle.clone(),
                    cx,
                );
            } else {
                editor.choose_destination(destination, cx);
            }
        })
    }

    fn finish_text_before_close(
        &mut self,
        intent: CloseIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let handle = window.window_handle();
        let notes_handle = handle.clone();
        if self.finish_notes_then(cx, move |editor, outcome, cx| match outcome {
            NotesFlushOutcome::Clean => editor.continue_lifecycle_after_text(
                TextLifecycleAction::Close(intent),
                notes_handle.clone(),
                cx,
            ),
            NotesFlushOutcome::Failed => {
                editor.failure(
                    "Notes",
                    "The notes could not be saved; close cancelled.",
                    cx,
                );
                routing::close_aborted(intent, cx);
            }
            NotesFlushOutcome::TimedOut => {
                editor.message(
                    "The notes are still saving; try closing again in a moment.",
                    cx,
                );
                routing::close_aborted(intent, cx);
            }
        }) {
            return true;
        }
        if !self.text_session_open(cx) {
            return false;
        }
        self.finish_text_edits_then(cx, move |editor, outcome, cx| {
            if outcome == TextFinishOutcome::TimedOut {
                editor.prompt_text_finish_timeout(
                    TextLifecycleAction::Close(intent),
                    handle.clone(),
                    cx,
                );
            } else {
                editor.continue_lifecycle_after_text(
                    TextLifecycleAction::Close(intent),
                    handle,
                    cx,
                );
            }
        })
    }

    fn finish_text_before_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let handle = window.window_handle();
        let notes_handle = handle.clone();
        if self.finish_notes_then(cx, move |editor, outcome, cx| match outcome {
            NotesFlushOutcome::Clean => {
                editor.defer_with_window(notes_handle.clone(), cx, move |editor, window, cx| {
                    if !editor.finish_text_before_quit(window, cx) {
                        cx.defer(routing::request_quit);
                    }
                });
            }
            NotesFlushOutcome::Failed => {
                editor.failure("Notes", "The notes could not be saved; quit cancelled.", cx)
            }
            NotesFlushOutcome::TimedOut => editor.message(
                "The notes are still saving; try quitting again in a moment.",
                cx,
            ),
        }) {
            return true;
        }
        if !self.text_session_open(cx) {
            return false;
        }
        self.finish_text_edits_then(cx, move |editor, outcome, cx| {
            if outcome == TextFinishOutcome::TimedOut {
                editor.prompt_text_finish_timeout(TextLifecycleAction::Quit, handle.clone(), cx);
            } else {
                editor.continue_lifecycle_after_text(TextLifecycleAction::Quit, handle, cx);
            }
        })
    }

    pub(super) fn perf_measurement_key(&self) -> Option<PerfMeasurementKey> {
        let published = self.published.as_ref()?;
        Some((
            published.snapshot.doc_id,
            published.snapshot.open_comp(),
            if self.playing.is_some() {
                self.play_run
            } else {
                0
            },
        ))
    }

    fn message(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.status = message.into();
        cx.notify();
    }

    /// A failure the person already sees in the status line also belongs in
    /// the persistent Error Log. Progress and success stay status-only.
    fn failure(&mut self, source: &str, message: impl Into<String>, cx: &mut Context<Self>) {
        let message = message.into();
        crate::error_log::shared(cx)
            .borrow_mut()
            .push(source, &message);
        cx.refresh_windows();
        self.message(message, cx);
    }

    /// Present the portable New Project form as this window's sheet. Linux
    /// keeps the GPUI controls in `linux::sheet`; this reducer sees only the
    /// same typed row events as macOS.
    pub(super) fn show_new_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner_key = window.window_handle().window_id().as_u64();
        self.show_new_project_for_owner(owner_key, cx);
    }

    pub(super) fn show_new_project_for_owner(&mut self, owner_key: u64, cx: &mut Context<Self>) {
        if self.new_project_sheet.is_some() || self.opening || self.busy {
            return;
        }
        let owner = WindowRef::new(owner_key);
        if self.sheet_host.modal().active(&owner).is_some() {
            return;
        }
        let published = self.current_published();
        let current = new_project::current_format(published.as_deref());
        let store = pm_kernel::library::LibraryStore::open(&self.profile);
        let mut names = store
            .projects()
            .into_iter()
            .chain(store.trash())
            .flatten()
            .map(|entry| entry.name)
            .collect::<Vec<_>>();
        if names.is_empty() {
            names = self.recent.iter().map(|(_, name)| name.clone()).collect();
        }
        let form = new_project::NewProjectForm::new(
            owner_key.to_string(),
            current.as_ref(),
            &new_project::default_format(),
            &names,
        );
        let blueprint = new_project::blueprint(&form);
        let open = match self
            .sheet_host
            .open_blueprint(&owner, blueprint, Some("name"))
        {
            Ok(open) => open,
            Err(error) => {
                self.message(format!("The New Project sheet could not open: {error}"), cx);
                return;
            }
        };
        let sheet = open.id;
        let events = open.events.clone();
        self.new_project_sheet = Some(NewProjectSheet {
            form,
            sheet,
            owner: owner_key,
        });
        self.sheet_host.notify(cx);
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let done = this.update(cx, |editor, cx| editor.new_project_action(&event, cx));
                if !matches!(done, Ok(false)) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn close_new_project_sheet(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = self.new_project_sheet.take() {
            let return_focus = self.sheet_host.return_focus(open.sheet);
            self.sheet_host.close(open.sheet);
            self.sheet_host.notify(cx);
            let handle = cx.windows().into_iter().find(|handle| {
                handle
                    .update(cx, |_, window, _| {
                        window.window_handle().window_id().as_u64() == open.owner
                    })
                    .unwrap_or(false)
            });
            if let Some(handle) = handle {
                self.defer_with_window(handle, cx, move |editor, window, cx| {
                    window.focus(return_focus.as_ref().unwrap_or(&editor.focus), cx);
                });
            }
        }
    }

    /// Reads the sheet back into the portable form. Returns true once the
    /// sheet has ended. The size/link/resolution decisions mirror macOS.
    fn new_project_action(&mut self, event: &SheetEvent, cx: &mut Context<Self>) -> bool {
        let Some(open) = self.new_project_sheet.as_mut() else {
            return true;
        };
        let sheet = open.sheet;
        let form = &mut open.form;
        form.name = self.sheet_host.text(sheet, "name");
        form.fps = self.sheet_host.text(sheet, "fps");
        form.duration = self.sheet_host.text(sheet, "duration");
        if let Some(colour) = self.sheet_host.swatch(sheet, "background") {
            form.background = colour;
        }
        let (width, height) = (
            self.sheet_host.text(sheet, "width"),
            self.sheet_host.text(sheet, "height"),
        );
        let popup = self.sheet_host.popup(sheet, "resolution");
        if fold_new_project_event(form, event, &width, &height, popup) {
            self.sheet_host.set_text(sheet, "width", &form.width);
            self.sheet_host.set_text(sheet, "height", &form.height);
            let custom = pm_builtins::RESOLUTIONS.len() + 1;
            self.sheet_host
                .select(sheet, "resolution", form.preset.unwrap_or(custom));
        }
        let validation = form.validation();
        let danger = pm_shell::scale().colors.danger;
        for (id, error) in [
            ("name", validation.name),
            ("width", validation.size),
            ("fps", validation.fps),
            ("duration", validation.duration),
        ] {
            self.sheet_host
                .describe(sheet, id, error.unwrap_or(""), danger);
        }
        self.sheet_host.enable(sheet, "create", form.can_create());
        self.sheet_host.notify(cx);
        if matches!(event, SheetEvent::Cancelled)
            || matches!(event, SheetEvent::Action(id) if id == "cancel")
        {
            self.close_new_project_sheet(cx);
            cx.notify();
            true
        } else if matches!(event, SheetEvent::Action(id) if id == "create") {
            let Some(values) = form.values() else {
                form.submitting = false;
                self.sheet_host.enable(sheet, "create", form.can_create());
                self.sheet_host.enable(sheet, "cancel", true);
                self.sheet_host.notify(cx);
                self.message("The project values are incomplete.", cx);
                return false;
            };
            form.submitting = true;
            let id = pm_kernel::new_id("P");
            match new_project::project_value(&id, &values) {
                Ok(project) => {
                    self.close_new_project_sheet(cx);
                    routing::open_from_editor(self, SessionSource::New(project), cx);
                }
                Err(_) => {
                    form.submitting = false;
                    self.sheet_host.enable(sheet, "create", form.can_create());
                    self.sheet_host.enable(sheet, "cancel", true);
                    self.sheet_host.notify(cx);
                    self.message("The project could not be created.", cx);
                    return false;
                }
            }
            true
        } else {
            false
        }
    }

    fn load_recent(&mut self, cx: &mut Context<Self>) {
        if cx.try_global::<routing::Router>().is_some() {
            cx.defer(routing::refresh_recents);
            return;
        }
        let kernel = self.kernel.clone();
        cx.spawn(async move |this, cx| {
            let result = project::recent(&kernel).await;
            let _ = this.update(cx, |editor, cx| {
                if let Ok(recent) = result {
                    editor.recent = recent;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn current_published(&self) -> Option<Arc<Published>> {
        self.session
            .as_ref()
            .and_then(|session| self.kernel.published(&session.project))
            .or_else(|| self.published.clone())
    }

    pub(super) fn set_window_key(&mut self, key: u64) {
        self.window_key = key;
    }

    pub(super) fn window_ref(&self) -> WindowRef {
        WindowRef::new(self.window_key)
    }

    /// Synchronize inferred surface visibility into the ViewerSurface objects
    /// and the runtime. The reducer is deliberately app-side because GPUI's
    /// Linux backends do not expose one truthful minimized/occluded bit.
    pub(super) fn sync_viewer_visibility(&mut self, cx: &mut Context<Self>) {
        let popout_open = self.viewer.popout.is_some();
        let main_visible = self.viewer.visibility.main_visible();
        let popout_visible = self.viewer.visibility.popout_visible(popout_open);
        self.viewer.surface.set_visible(main_visible);
        if let Some(popout) = &self.viewer.popout {
            popout.surface.set_visible(popout_visible);
        }
        let shown = self.viewer.visibility.requests_frames(popout_open);
        if let Some(runtime) = &self.viewer_runtime {
            let _ = runtime.set_shown(shown);
        }
        cx.notify();
    }

    fn viewer_presentation_size(&self) -> [u32; 2] {
        let mut size = self
            .viewer
            .model
            .as_ref()
            .and_then(|model| self.viewer.presentation_size(model))
            .unwrap_or([2, 2]);
        self.viewer.surface.set_requested_size(size);
        if self.viewer.visibility.main_visible()
            && let Some(popout) = &self.viewer.popout
            && self.viewer.visibility.popout_visible(true)
            && let Some(popout_size) = popout.surface.requested_size()
        {
            size[0] = size[0].max(popout_size[0]);
            size[1] = size[1].max(popout_size[1]);
        } else if !self.viewer.visibility.main_visible()
            && let Some(popout) = &self.viewer.popout
            && self.viewer.visibility.popout_visible(true)
            && let Some(popout_size) = popout.surface.requested_size()
        {
            size = popout_size;
        }
        size.map(|dimension| dimension.max(2))
    }

    pub(super) fn toggle_popout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.viewer.popout.is_some() {
            self.close_popout(true, cx);
        } else {
            let parent = window.window_handle();
            let scale = window.scale_factor();
            let editor = cx.entity();
            // GPUI draws a new window synchronously inside open_window. Open
            // after this command update, as the other Linux secondary windows do.
            cx.defer(move |cx| {
                popout::open_deferred(editor, Some(parent), scale, cx);
            });
        }
    }

    /// Command-layer popout toggles that do not carry a window (viewer command
    /// invocations and tests) still follow the same path. The compositor owns
    /// placement then; menu dispatch passes the real parent and scale.
    pub(super) fn toggle_popout_detached(&mut self, cx: &mut Context<Self>) {
        if self.viewer.popout.is_some() {
            self.close_popout(true, cx);
        } else {
            let editor = cx.entity();
            cx.defer(move |cx| popout::open_deferred(editor, None, 1., cx));
        }
    }

    /// Close ordering is explicit: remove the surface from the fanout and mark
    /// it closed before the GPUI window can disappear. `remove` is false when
    /// the compositor is already closing that window.
    pub(super) fn close_popout(&mut self, remove: bool, cx: &mut Context<Self>) {
        let Some(popout) = self.viewer.popout.take() else {
            return;
        };
        self.last_popout_geometry = Some(popout.shell.stored_geometry());
        self.viewer.surface_fanout.set_popout(None);
        popout.surface.close_surface();
        if remove {
            let shell = popout.shell.clone();
            cx.defer(move |cx| shell.request_close(cx));
        }
        self.sync_viewer_visibility(cx);
        self.request_preview(cx);
        cx.notify();
    }

    fn stored_project(&self) -> Option<session_store::StoredWindow> {
        let published = self.published.as_ref()?;
        let project = match &published.session.as_ref()?.destination {
            SessionDestination::File(path) => session_store::StoredProject::File {
                path: project::absolute_file_path(path),
            },
            SessionDestination::Library(id) => {
                session_store::StoredProject::Library { id: id.clone() }
            }
        };
        let geometry = self.panels.host.as_ref().map(|host| {
            let host = host.borrow();
            let frame = if host.is_fullscreen() || host.is_maximized() {
                host.restore_frame()
            } else {
                host.frame()
            };
            let (x, y) = host
                .position()
                .map_or((None, None), |(x, y)| (Some(x), Some(y)));
            session_store::StoredWindowGeometry {
                x,
                y,
                width: frame[2],
                height: frame[3],
                fullscreen: host.is_fullscreen(),
                maximized: host.is_maximized(),
            }
        });
        let popout_geometry = self
            .viewer
            .popout
            .as_ref()
            .map(|popout| popout.shell.stored_geometry())
            .or(self.last_popout_geometry)
            .or_else(|| {
                session_store::load(&self.profile)
                    .into_iter()
                    .find(|record| record.project == project)
                    .and_then(|record| record.popout_geometry)
            });
        Some(session_store::StoredWindow {
            project,
            geometry,
            popout_geometry,
        })
    }

    fn request_close(&mut self, intent: CloseIntent, window: &mut Window, cx: &mut Context<Self>) {
        let handle = window.window_handle();
        if self.finish_colour_edits_then(cx, move |editor, settled, cx| {
            if settled {
                editor.defer_with_window(handle.clone(), cx, move |editor, window, cx| {
                    editor.request_close(intent, window, cx);
                });
            }
        }) {
            return;
        }
        if intent == CloseIntent::Quit {
            if self.finish_text_before_quit(window, cx) {
                return;
            }
            cx.defer(routing::request_quit);
            return;
        }
        if self.finish_text_before_close(intent, window, cx) {
            return;
        }
        if routing::refuse_individual_close(cx) {
            return;
        }
        if self.closing {
            return;
        }
        if self.session.is_none() {
            if intent != CloseIntent::Project {
                self.close_popout(true, cx);
                window.remove_window();
            }
            return;
        }
        if self.busy {
            self.message("Finish the current operation before closing", cx);
            routing::close_aborted(intent, cx);
            return;
        }
        self.queued_undo = None;
        self.pause();
        self.closing = true;
        let published = self.current_published();
        let dirty = published.as_ref().is_some_and(|published| published.dirty);
        if !dirty {
            let expectation = published
                .as_deref()
                .map(|published| CloseExpectation::Clean {
                    document: published.snapshot.doc_id,
                    revision: published.revision(),
                });
            self.close_session(intent, false, expectation, window, cx);
            return;
        }
        let name = published
            .as_ref()
            .and_then(|published| published.snapshot.root())
            .and_then(|root| root.get("name"))
            .and_then(|name| name.to_value().as_str().map(str::to_owned))
            .unwrap_or_else(|| "this project".into());
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &format!("Save changes to “{name}” before closing?"),
            Some("If you don't save, your changes will be discarded."),
            &["Save", "Don't Save", "Cancel"],
            cx,
        );
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let answer = answer.await.ok();
            let _ = handle.update(cx, |_, window, cx| {
                this.update(cx, |editor, cx| {
                    editor.close_answered(answer, intent, window, cx)
                })
            });
        })
        .detach();
    }

    fn ask_quit_decision(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.pause();
        self.closing = true;
        let published = self.current_published();
        let revision = published
            .as_deref()
            .map(routing::CoveredRevision::of)
            .unwrap_or_else(routing::CoveredRevision::unknown);
        let name = published
            .as_ref()
            .and_then(|published| published.snapshot.root())
            .and_then(|root| root.get("name"))
            .and_then(|name| name.to_value().as_str().map(str::to_owned))
            .unwrap_or_else(|| "this project".into());
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &format!("Save changes to “{name}” before quitting?"),
            Some("If you don't save, your changes will be discarded."),
            &["Save", "Don't Save", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let answer = answer.await.ok();
            let _ = this.update(cx, |_, cx| {
                let decision = match answer {
                    Some(0) => routing::QuitDecision::Save,
                    Some(1) => routing::QuitDecision::DontSave,
                    _ => routing::QuitDecision::Cancel,
                };
                cx.defer(move |cx| routing::quit_decision(key, decision, revision, cx));
            });
        })
        .detach();
    }

    fn close_answered(
        &mut self,
        answer: Option<usize>,
        intent: CloseIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match answer {
            Some(0) => {
                self.close_after_save = Some((intent, window.window_handle()));
                self.save(None, cx);
            }
            Some(1) => self.close_session(intent, true, None, window, cx),
            _ => {
                self.closing = false;
                routing::close_aborted(intent, cx);
                cx.notify();
            }
        }
    }

    fn close_session(
        &mut self,
        intent: CloseIntent,
        discard: bool,
        expectation: Option<CloseExpectation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session.clone() else {
            self.closing = false;
            if intent != CloseIntent::Project {
                window.remove_window();
            }
            return;
        };
        self.busy = true;
        self.closing = true;
        self.message("Closing project…", cx);
        let kernel = self.kernel.clone();
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let result = project::close(&kernel, session, discard, expectation).await;
            let mismatch = handle.clone();
            let _ = handle.update(cx, |_, window, cx| {
                this.update(cx, |editor, cx| {
                    editor.busy = false;
                    match result {
                        Ok(project::CloseOutcome::Closed) => {
                            if let Some(published) = &editor.published {
                                render_cache::forget_document(published.snapshot.doc_id);
                            }
                            editor.close_popout(true, cx);
                            cx.defer(routing::persist_windows);
                            if intent == CloseIntent::Project {
                                editor.closing = false;
                                editor.clear_project(cx);
                            } else {
                                window.remove_window();
                            }
                        }
                        Ok(project::CloseOutcome::Mismatch) => {
                            editor.closing = false;
                            cx.notify();
                            if intent == CloseIntent::Quit {
                                cx.defer(move |cx| routing::close_mismatched(mismatch, cx));
                            } else {
                                editor.request_close(intent, window, cx);
                            }
                        }
                        Err(error) => {
                            editor.closing = false;
                            editor.message(format!("The project could not close: {error:#}"), cx);
                            routing::close_aborted(intent, cx);
                        }
                    }
                })
            });
        })
        .detach();
    }

    fn clear_project(&mut self, cx: &mut Context<Self>) {
        self.close_popout(true, cx);
        self.session = None;
        self.published = None;
        self.timeline = TimelineModel::default();
        self.timeline_surface = None;
        self.timeline_menu = None;
        self.gesture_snapshot = None;
        self.viewer = viewer::Viewer::default();
        self.inspector = None;
        self.picture = None;
        self.preview_error = None;
        self.extension_preview_notice = None;
        self.media = None;
        self.time = 0.;
        self.playing = None;
        self.panels.project = None;
        if self.panels.windows.contains_key("settings")
            && let Some(application) = &self.panels.application
        {
            match application.runtime.show("settings") {
                Ok(ticket) => cx
                    .spawn(async move |_, _| {
                        if let Err(error) = ticket.await {
                            eprintln!("Panel settings show: {error}");
                        }
                    })
                    .detach(),
                Err(error) => eprintln!("Panel settings show: {error}"),
            }
        }
        self.status.clear();
        self.bind_mcp_current();
        if let Some(host) = &self.panels.host {
            host.borrow()
                .set_document_metadata("Powermove", "", false, None);
        }
        cx.notify();
        self.follow_mcp(cx);
    }

    fn open(&mut self, source: SessionSource, cx: &mut Context<Self>) {
        if let Some(error) = clear_failed_open(
            &self.attachment,
            &mut self.queued_open,
            &mut self.opening,
            &mut self.opening_project,
        ) {
            self.message(error, cx);
            return;
        }
        if self.finish_colour_edits_then(cx, {
            let retry = source.clone();
            move |editor, settled, cx| {
                if settled {
                    editor.open(retry, cx);
                }
            }
        }) {
            return;
        }
        if self.text_session_open(cx) {
            let retry = source.clone();
            if self.finish_text_edits_then(cx, move |editor, outcome, cx| {
                if outcome == TextFinishOutcome::Committed {
                    editor.open(retry, cx);
                } else {
                    editor.message(
                        "The text edit did not finish; the project was not opened",
                        cx,
                    );
                }
            }) {
                return;
            }
        }
        if !self.ready {
            if self.queued_open.is_none() {
                self.opening_project = project::source_identity(&source);
                self.queued_open = Some(source);
                self.opening = true;
                self.message("Opening project…", cx);
            }
            return;
        }
        if self.busy {
            return;
        }
        self.queued_open = None;
        self.pause();
        self.busy = true;
        self.opening = true;
        self.opening_project = project::source_identity(&source);
        self.message("Opening project…", cx);
        let kernel = self.kernel.clone();
        let profile = self.profile.clone();
        let previous = self.session.clone();
        let recovery_source = match &source {
            SessionSource::Library {
                profile,
                project: id,
            } => project::library_project_file(profile, id)
                .map(SessionSource::File)
                .unwrap_or_else(|| source.clone()),
            _ => source.clone(),
        };
        cx.spawn(async move |this, cx| {
            let result = project::open(&kernel, &profile, source).await;
            let result = match (result, previous) {
                (Ok(opened), Some(previous)) => {
                    match project::shell(&kernel, ShellCall::DeferClose(previous)).await {
                        Ok(_) => Ok(opened),
                        Err(error) => {
                            let _ = project::shell(&kernel, ShellCall::DeferClose(opened.0)).await;
                            Err(error)
                        }
                    }
                }
                (result, _) => result,
            };
            let orphaned = result.as_ref().ok().map(|(session, _, _)| session.clone());
            let updated = this.update(cx, |editor, cx| {
                editor.busy = false;
                editor.opening = false;
                editor.opening_project = None;
                match result {
                    Ok((session, published, notice)) => {
                        editor.session = Some(session);
                        editor.timeline_surface = None;
                        editor.timeline_menu = None;
                        editor.gesture_snapshot = None;
                        editor.viewer = viewer::Viewer::default();
                        editor.time = 0.;
                        editor.media = None;
                        editor.inspector = None;
                        editor.picture = None;
                        editor.preview_error = None;
                        editor.extension_preview_notice = None;
                        editor.adopt(published, cx);
                        timeline::mount(editor, cx);
                        viewer::mount(editor, cx);
                        editor.mount_panels(true, cx);
                        editor.message(notice.unwrap_or_default(), cx);
                        editor.load_recent(cx);
                        cx.defer(routing::persist_windows);
                        editor.follow_mcp(cx);
                    }
                    Err(error) => editor.report_open_failure(recovery_source.clone(), error, cx),
                }
            });
            if updated.is_err()
                && let Some(session) = orphaned
            {
                let kernel = kernel.clone();
                std::thread::spawn(move || {
                    let _ = kernel.shell(ShellCall::DeferClose(session)).wait();
                });
            }
        })
        .detach();
    }

    /// Offer a proven interrupted-save version after a file failed to open.
    /// The version is installed only after the person explicitly confirms it.
    fn report_open_failure(
        &mut self,
        source: SessionSource,
        error: anyhow::Error,
        cx: &mut Context<Self>,
    ) {
        let SessionSource::File(file) = source.clone() else {
            self.message(error.to_string(), cx);
            return;
        };
        let kernel = self.kernel.clone();
        let original_error = error.to_string();
        cx.spawn(async move |this, cx| {
            let rows = match project::shell(&kernel, ShellCall::Leftovers(file.clone())).await {
                Ok(ShellReply::Leftovers(rows)) => rows,
                _ => Vec::new(),
            };
            let text = |row: &pm_model::Value, key: &str| {
                row.get(key)
                    .and_then(pm_model::Value::as_str)
                    .map(str::to_owned)
            };
            let at = |row: &pm_model::Value| {
                row.get("at")
                    .and_then(pm_model::Value::as_f64)
                    .unwrap_or(0.0)
            };
            let offered = rows
                .iter()
                .filter(|row| {
                    row.get("proven") == Some(&pm_model::Value::Bool(true))
                        && text(row, "why").as_deref() != Some("active")
                })
                .max_by(|a, b| {
                    at(a).total_cmp(&at(b)).then_with(|| {
                        let saving = |row: &pm_model::Value| {
                            text(row, "role").as_deref() == Some("saving")
                        };
                        saving(a).cmp(&saving(b))
                    })
                });
            let Some(offered) = offered else {
                let _ = this.update(cx, |editor, cx| editor.message(original_error.clone(), cx));
                return;
            };
            let chosen = PathBuf::from(text(offered, "path").unwrap_or_default());
            let name = file
                .file_stem()
                .and_then(|name| name.to_str())
                .unwrap_or("This project")
                .to_string();
            let when = pm_kernel::project_io::local_time((at(offered) / 1000.0) as u64);
            let version = if text(offered, "role").as_deref() == Some("saving") {
                format!("the version Powermove was saving at {when}")
            } else {
                format!("the version already there before the save at {when}")
            };
            let detail = format!(
                "Powermove found {version}, which it can prove is intact. Open that version?\n\nThe incomplete file at the project's name will be kept beside it."
            );
            let (send, answer) = async_channel::bounded(1);
            let opened = this
                .update(cx, |_, cx| {
                    cx.windows().into_iter().next().is_some_and(|handle| {
                        handle
                            .update(cx, |_, window, cx| {
                                recovery_prompt::open(
                                    format!("“{name}” could not be opened"),
                                    detail.clone(),
                                    send,
                                    window,
                                    cx,
                                )
                            })
                            .unwrap_or(false)
                    })
                })
                .unwrap_or(false);
            if !opened || answer.recv().await != Ok(0) {
                let _ = this.update(cx, |editor, cx| editor.message(original_error.clone(), cx));
                return;
            }
            let recovered = project::shell(
                &kernel,
                ShellCall::UseLeftover {
                    path: file,
                    leftover: chosen,
                    unproven: false,
                },
            )
            .await;
            let _ = this.update(cx, |editor, cx| match recovered {
                Ok(_) => {
                    editor.open(source.clone(), cx);
                }
                Err(error) => editor.message(error.to_string(), cx),
            });
        })
        .detach();
    }

    fn open_project_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.finish_colour_edits_then(cx, {
            let retry = path.clone();
            move |editor, settled, cx| {
                if settled {
                    editor.open_project_path(retry, cx);
                }
            }
        }) {
            return;
        }
        if self.text_session_open(cx) {
            let retry = path.clone();
            if self.finish_text_edits_then(cx, move |editor, outcome, cx| {
                if outcome == TextFinishOutcome::Committed {
                    editor.open_project_path(retry, cx);
                } else {
                    editor.message(
                        "The text edit did not finish; the project was not opened",
                        cx,
                    );
                }
            }) {
                return;
            }
        }
        if cx.try_global::<routing::Router>().is_some() {
            cx.defer(move |cx| {
                let _ = routing::open_external(path, None, cx);
            });
        } else {
            self.open(SessionSource::File(project::absolute_file_path(&path)), cx);
        }
    }

    /// Project drops are asynchronous user input, not open work in the drop
    /// callback itself. Deferral also lets routed single-instance delivery run
    /// through the ordinary open path.
    fn open_dropped_project(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let editor = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = editor.update(cx, |editor, cx| editor.open_project_path(path, cx));
        });
    }

    fn pick(&mut self, pick: Pick, cx: &mut Context<Self>) {
        if !self.ready || self.busy {
            return;
        }
        let result_pick = pick.clone();
        let kind = match &pick {
            Pick::Project => PickKind::Project {
                save: false,
                suggested_name: "Project.pmv".into(),
                start: None,
            },
            Pick::Media => PickKind::Media {
                extensions: pm_builtins::media_import::extensions()
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            },
            Pick::Sequence => PickKind::Files {
                extensions: [
                    "png", "jpg", "jpeg", "webp", "bmp", "tif", "tiff", "exr", "dpx", "tga", "psd",
                ]
                .into_iter()
                .map(str::to_owned)
                .collect(),
                multiple: true,
                folders: false,
            },
            Pick::Folder(_) => PickKind::Files {
                extensions: vec![],
                multiple: false,
                folders: true,
            },
        };
        self.busy = true;
        cx.notify();
        let chosen = {
            let mut platform = crate::platform::linux::io(cx);
            platform.pick(&self.window_ref(), kind)
        };
        cx.spawn(async move |this, cx| {
            let result = chosen.recv().await.unwrap_or_else(|_| {
                Err(crate::platform::PickError::Failed(
                    "The file picker closed".into(),
                ))
            });
            let _ = this.update(cx, |editor, cx| {
                editor.busy = false;
                cx.notify();
                match result {
                    Ok(Some(paths)) => match result_pick {
                        Pick::Project => {
                            if let Some(path) = paths.into_iter().next() {
                                editor.open_project_path(path, cx)
                            }
                        }
                        Pick::Media => editor.import_files(
                            paths,
                            Some((editor.time, None)),
                            None,
                            false,
                            pm_builtins::media_import::SvgPlacement::default(),
                            false,
                            cx,
                        ),
                        Pick::Sequence => editor.import_files(
                            paths,
                            Some((editor.time, None)),
                            None,
                            false,
                            pm_builtins::media_import::SvgPlacement::default(),
                            true,
                            cx,
                        ),
                        Pick::Folder(folder) => {
                            if !paths.is_empty() {
                                editor.run_import_requests(
                                    vec![pm_builtins::media_import::ImportRequest {
                                        paths,
                                        folder,
                                        keep_folders: true,
                                        ..Default::default()
                                    }],
                                    cx,
                                );
                            }
                        }
                    },
                    Ok(None) => {}
                    Err(error) => editor.failure("File Picker", error.to_string(), cx),
                }
            });
        })
        .detach();
    }

    fn selected_layer(&self) -> Option<String> {
        self.timeline.selection.layers().first().cloned()
    }

    /// Whether the menu's colour-file operations have an existing selected
    /// layer; Export CDL also needs the correction it reads.
    fn colour_file_command_available(&self, export: bool) -> bool {
        if self.busy {
            return false;
        }
        let (Some(layer), Some(published)) = (self.selected_layer(), self.published.as_ref())
        else {
            return false;
        };
        let Some(root) = published.snapshot.root() else {
            return false;
        };
        if pm_kernel::model::find_layer(root, &layer).is_none() {
            return false;
        }
        !export || crate::colour_ops::has_color_wheels(published, &layer)
    }

    /// `Apply LUT…`: portal-pick a `.cube`/`.3dl`, validate and retain it,
    /// then write the same kernel commands as the macOS shell.
    fn apply_lut(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(layer) = self.selected_layer() else {
            self.message("Select a layer to apply a LUT", cx);
            return;
        };
        self.busy = true;
        cx.notify();
        let chosen = {
            let mut platform = crate::platform::linux::io(cx);
            platform.pick(&self.window_ref(), PickKind::Lut)
        };
        let profile = self.profile.clone();
        cx.spawn(async move |this, cx| {
            let result = chosen.recv().await.unwrap_or_else(|_| {
                Err(crate::platform::PickError::Failed(
                    "The file picker closed".into(),
                ))
            });
            let outcome = match result {
                Ok(Some(paths)) => match paths.into_iter().next() {
                    Some(path) => {
                        let name = path
                            .file_name()
                            .map_or_else(|| "LUT".into(), |n| n.to_string_lossy().into_owned());
                        if crate::colour_ops::lut_file(&path).is_none() {
                            Some((name, Err("Choose a .cube or .3dl LUT.".to_owned())))
                        } else {
                            let source = path.clone();
                            let retained = cx
                                .background_spawn(async move {
                                    crate::colour_ops::retain_lut(&profile, &source)
                                })
                                .await;
                            Some((name, retained))
                        }
                    }
                    None => None,
                },
                Ok(None) => None,
                Err(error) => Some(("LUT".into(), Err(error.to_string()))),
            };
            let _ = this.update(cx, |editor, cx| {
                editor.busy = false;
                let Some((name, retained)) = outcome else {
                    cx.notify();
                    return;
                };
                match retained {
                    Ok(retained) => {
                        let Some(p) = editor.published.clone() else {
                            return;
                        };
                        let asset_id = pm_kernel::new_id("lut");
                        let missing = missing_lut_assets(&p);
                        match crate::colour_ops::lut_commands(
                            &p, &layer, &asset_id, &name, &retained, &missing,
                        ) {
                            Ok(commands) => editor.commands("Apply LUT", commands, None, cx),
                            Err(message) => editor.message(message, cx),
                        }
                    }
                    Err(message) => editor.message(message, cx),
                }
            });
        })
        .detach();
    }

    /// Import CDL…, either through the portal picker or from the path an
    /// agent named. The portable picker validates cancellation and type; the
    /// agent path gets the same type refusal here.
    fn import_cdl(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(layer) = self.selected_layer() else {
            self.message("Select a layer to import a CDL onto", cx);
            return;
        };
        self.busy = true;
        cx.notify();
        let picked = match path {
            Some(path) => {
                let (tx, rx) = async_channel::bounded(1);
                let _ = tx.try_send(Ok(Some(vec![path])));
                rx
            }
            None => {
                let mut platform = crate::platform::linux::io(cx);
                platform.pick(&self.window_ref(), PickKind::Cdl)
            }
        };
        cx.spawn(async move |this, cx| {
            let result = picked.recv().await.unwrap_or_else(|_| {
                Err(crate::platform::PickError::Failed(
                    "The file picker closed".into(),
                ))
            });
            let outcome = match result {
                Ok(Some(paths)) => match paths.into_iter().next() {
                    Some(path) if crate::colour_ops::cdl_file_type(&path) => Some(
                        cx.background_spawn(async move {
                            let text = std::fs::read_to_string(&path)
                                .map_err(|e| format!("The CDL can’t be read: {e}."))?;
                            pm_color::cdl::parse(&text)
                        })
                        .await,
                    ),
                    Some(_) => Some(Err("Choose an ASC CDL (.cc, .cdl or .ccc).".into())),
                    None => None,
                },
                Ok(None) => None,
                Err(error) => Some(Err(error.to_string())),
            };
            let _ = this.update(cx, |editor, cx| {
                editor.busy = false;
                let Some(read) = outcome else {
                    cx.notify();
                    return;
                };
                let Some(p) = editor.published.clone() else {
                    return;
                };
                match read
                    .and_then(|cdl| crate::colour_ops::cdl_commands(&p, &layer, &cdl, editor.time))
                {
                    Ok(commands) => editor.commands("Import CDL", commands, None, cx),
                    Err(message) => editor.message(message, cx),
                }
            });
        })
        .detach();
    }

    /// Export CDL… through the portable save picker (or the agent's explicit
    /// path), writing the layer's Color Wheels at the playhead.
    fn export_cdl(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let (Some(layer), Some(p)) = (self.selected_layer(), self.published.clone()) else {
            self.message("Select a layer to export its CDL", cx);
            return;
        };
        let cdl = match crate::colour_ops::layer_cdl(&p, &layer, self.time) {
            Ok(cdl) => cdl,
            Err(message) => {
                self.message(message, cx);
                return;
            }
        };
        self.busy = true;
        cx.notify();
        let agent = path.is_some();
        let picked = match path {
            Some(path) => {
                let (tx, rx) = async_channel::bounded(1);
                let _ = tx.try_send(Ok(Some(vec![path])));
                rx
            }
            None => {
                let name = format!("{}.cc", cdl.id.as_deref().unwrap_or("Grade"));
                let start = std::env::var_os("HOME").map(PathBuf::from);
                let mut platform = crate::platform::linux::io(cx);
                platform.pick(
                    &self.window_ref(),
                    PickKind::Save {
                        suggested_name: name,
                        start,
                    },
                )
            }
        };
        cx.spawn(async move |this, cx| {
            let result = picked.recv().await.unwrap_or_else(|_| {
                Err(crate::platform::PickError::Failed(
                    "The save dialog closed".into(),
                ))
            });
            let outcome = match result {
                Ok(Some(paths)) => match paths.into_iter().next() {
                    Some(path) => Some(
                        cx.background_spawn(async move {
                            if agent && path.exists() {
                                return Err(
                                    "A file is already there; choose another name.".to_owned()
                                );
                            }
                            let name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            let text = pm_color::cdl::write(&cdl, pm_color::cdl::Layout::of(&name));
                            std::fs::write(&path, text)
                                .map_err(|e| format!("The CDL can’t be written: {e}."))
                        })
                        .await,
                    ),
                    None => None,
                },
                Ok(None) => None,
                Err(error) => Some(Err(error.to_string())),
            };
            let _ = this.update(cx, |editor, cx| {
                editor.busy = false;
                if let Some(written) = outcome {
                    if let Err(message) = written {
                        editor.message(message, cx);
                    } else {
                        cx.notify();
                    }
                } else {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn choose_destination(&mut self, destination: Destination, cx: &mut Context<Self>) {
        if self.busy || self.session.is_none() {
            return;
        }
        let current = self.published.as_ref().and_then(|p| p.path.as_ref());
        if matches!(destination, Destination::Project) && current.is_some() {
            self.save(None, cx);
            return;
        }
        let directory = current
            .and_then(|path| path.parent())
            .map(std::path::Path::to_path_buf)
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_else(|| self.profile.clone());
        let name = match destination {
            Destination::Project | Destination::ProjectCopy => "Untitled.pmv",
            Destination::Export => "Export.mp4",
        };
        self.busy = true;
        cx.notify();
        let chosen = {
            let mut platform = crate::platform::linux::io(cx);
            platform.pick(
                &self.window_ref(),
                PickKind::Project {
                    save: true,
                    suggested_name: name.into(),
                    start: Some(directory),
                },
            )
        };
        let session = self.session.clone();
        cx.spawn(async move |this, cx| {
            let result = chosen.recv().await.unwrap_or_else(|_| {
                Err(crate::platform::PickError::Failed(
                    "The save dialog closed".into(),
                ))
            });
            let _ = this.update(cx, |editor, cx| {
                editor.busy = false;
                cx.notify();
                if session != editor.session {
                    return;
                }
                match result {
                    Ok(Some(paths)) => {
                        if let Some(mut path) = paths.into_iter().next() {
                            match destination {
                                Destination::Project | Destination::ProjectCopy => {
                                    if path.extension().is_none() {
                                        path.set_extension("pmv");
                                    }
                                    editor.save(Some(path), cx);
                                }
                                Destination::Export => {
                                    if path.extension().is_none() {
                                        path.set_extension("mp4");
                                    }
                                    editor.export(path, cx);
                                }
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(error) => editor.message(error.to_string(), cx),
                }
            });
        })
        .detach();
    }

    fn save(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone().filter(|_| !self.busy) else {
            return;
        };
        self.busy = true;
        self.message("Saving project…", cx);
        let kernel = self.kernel.clone();
        cx.spawn(async move |this, cx| {
            let result = async {
                let call = match path {
                    Some(path) => ShellCall::SaveAs {
                        session: session.clone(),
                        path,
                        replace: false,
                    },
                    None => ShellCall::Save(session.clone()),
                };
                let reply = project::shell(&kernel, call).await?;
                ensure!(
                    matches!(reply, ShellReply::Saved { .. }),
                    "Save did not complete"
                );
                Ok::<_, anyhow::Error>(kernel.published(&session.project))
            }
            .await;
            let _ = this.update(cx, |editor, cx| {
                editor.busy = false;
                match result {
                    Ok(published) => {
                        if let Some(published) = published {
                            editor.adopt(published, cx);
                        }
                        editor.message("Project saved", cx);
                        editor.load_recent(cx);
                        cx.defer(routing::persist_windows);
                        if let Some((intent, handle)) = editor.close_after_save.take() {
                            let entity = cx.entity().downgrade();
                            cx.defer(move |cx| {
                                let _ = handle.update(cx, |_, window, cx| {
                                    entity.update(cx, |editor, cx| {
                                        editor.close_session(intent, false, None, window, cx)
                                    })
                                });
                            });
                        }
                    }
                    Err(error) => {
                        if let Some((intent, _)) = editor.close_after_save.take() {
                            editor.closing = false;
                            routing::close_aborted(intent, cx);
                        }
                        editor.failure("Project Save", error.to_string(), cx);
                    }
                }
            });
        })
        .detach();
    }

    fn save_for_quit(&mut self, key: u64, expectation: SaveExpectation, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone().filter(|_| !self.busy) else {
            cx.defer(move |cx| {
                routing::quit_save_finished(key, routing::QuitSaveOutcome::Failed, cx)
            });
            return;
        };
        self.busy = true;
        self.message("Saving project…", cx);
        let kernel = self.kernel.clone();
        cx.spawn(async move |this, cx| {
            let result = async {
                let reply = project::shell(
                    &kernel,
                    ShellCall::SaveIf {
                        session: session.clone(),
                        expectation,
                    },
                )
                .await?;
                if matches!(reply, ShellReply::SaveMismatch) {
                    return Ok::<_, anyhow::Error>((routing::QuitSaveOutcome::Mismatch, None));
                }
                ensure!(
                    matches!(reply, ShellReply::Saved { .. }),
                    "Save did not complete"
                );
                Ok((
                    routing::QuitSaveOutcome::Saved,
                    kernel.published(&session.project),
                ))
            }
            .await;
            let _ = this.update(cx, |editor, cx| {
                editor.busy = false;
                let (outcome, published) = match result {
                    Ok((outcome, published)) => (outcome, published),
                    Err(error) => {
                        let message = format!("{error:#}");
                        editor.message(message.clone(), cx);
                        (routing::QuitSaveOutcome::Failed, None)
                    }
                };
                if let Some(published) = published {
                    editor.adopt(published, cx);
                    editor.message("Project saved", cx);
                    editor.load_recent(cx);
                }
                if matches!(&outcome, routing::QuitSaveOutcome::Mismatch) {
                    editor.closing = false;
                    editor.message("The project changed before it could be saved", cx);
                }
                cx.defer(move |cx| routing::quit_save_finished(key, outcome, cx));
            });
        })
        .detach();
    }

    fn export(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(published) = self.published.clone().filter(|_| !self.busy) else {
            return;
        };
        self.pause();
        self.busy = true;
        self.message("Exporting composition…", cx);
        let fonts = self.fonts.sibling();
        let time = self.time;
        let work = cx.background_spawn(async move {
            let media = engine::Media::resolve(&published.snapshot, published.media.clone())?;
            engine::export(published.snapshot.clone(), &media.paths, path, time, fonts)
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |editor, cx| {
                editor.busy = false;
                match result {
                    Ok(path) => editor.message(format!("Exported {}", path.display()), cx),
                    Err(error) => editor.failure("Export", format!("Export failed: {error:#}"), cx),
                }
            });
        })
        .detach();
    }

    fn drop_file(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("pmv"))
        {
            let path = path.to_owned();
            self.open_dropped_project(path, cx);
        } else {
            self.import(path.to_owned(), cx);
        }
    }

    /// Files dropped away from a more specific target: a project opens;
    /// otherwise the whole media batch imports at the playhead.
    fn drop_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let (projects, media): (Vec<_>, Vec<_>) = paths.into_iter().partition(|path| {
            path.extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("pmv"))
        });
        if let Some(path) = projects.first() {
            self.open_dropped_project(path.clone(), cx);
        } else if !media.is_empty() {
            self.import_files(
                media,
                Some((self.time, None)),
                None,
                false,
                pm_builtins::media_import::SvgPlacement::default(),
                false,
                cx,
            );
        }
    }

    fn import(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.import_at(path, self.time, None, cx);
    }

    fn import_at(
        &mut self,
        path: PathBuf,
        time: f64,
        index: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(published) = self.published.clone().filter(|_| !self.busy) else {
            return;
        };
        self.pause();
        self.busy = true;
        self.message("Importing media…", cx);
        let profile = self.profile.clone();
        let project_id = published.project.clone();
        let kernel = self.kernel.clone();
        let work = cx.background_spawn(async move {
            project::import(&profile, &published, &path, time, index)
        });
        cx.spawn(async move |this, cx| {
            let result = async {
                let (layer, request) = work.await?;
                apply(&kernel, &project_id, request, Some(layer)).await
            }
            .await;
            let _ = this.update(cx, |editor, cx| editor.finish_edit(result, cx));
        })
        .detach();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(old) = &self.published
            && let Some(next) = self.kernel.published(&old.project)
            && !Arc::ptr_eq(old, &next)
        {
            self.adopt(next, cx);
        }
    }

    fn open_composition(&mut self, comp_id: String, cx: &mut Context<Self>) {
        if self.finish_colour_edits_then(cx, {
            let retry = comp_id.clone();
            move |editor, settled, cx| {
                if settled {
                    editor.open_composition(retry, cx);
                }
            }
        }) {
            return;
        }
        if let Some(published) = &self.published {
            let document = published.snapshot.doc_id;
            self.submit(
                Request::new(
                    Caller::native(),
                    Call::OpenComposition { comp_id, document },
                )
                .with_document(document),
                None,
                cx,
            );
        }
    }

    fn adopt(&mut self, published: Arc<Published>, cx: &mut Context<Self>) {
        let changed = self
            .published
            .as_ref()
            .is_none_or(|old| !Arc::ptr_eq(old, &published));
        let redraw = self.published.as_ref().is_none_or(|old| {
            old.snapshot.doc_id != published.snapshot.doc_id
                || old.revision() != published.revision()
                || old.snapshot.open_comp() != published.snapshot.open_comp()
                || !old.media.shares_entries_with(&published.media)
        });
        let old_quality = self.viewer.quality();
        let same_project = self
            .published
            .as_ref()
            .is_some_and(|old| old.project == published.project);
        let same_context = self.published.as_ref().is_some_and(|old| {
            old.project == published.project
                && old.snapshot.doc_id == published.snapshot.doc_id
                && old.snapshot.open_comp() == published.snapshot.open_comp()
        });
        if !same_project {
            self.last_popout_geometry = None;
        }
        let selection_changed = self.published.as_ref().is_some_and(|old| {
            same_context && old.selection.layers() != published.selection.layers()
        });
        if self.region_pick.is_some() && !same_context {
            self.region_pick = None;
        }
        let end_nudge_burst =
            end_nudge_burst_for_adoption(self.nudge_open, same_context, selection_changed);
        self.timeline.sync(&published);
        match &mut self.inspector {
            Some(inspector) => inspector.sync(published.clone()),
            None => self.inspector = Some(Inspector::new(published.clone(), Default::default())),
        }
        if let Some(host) = &self.panels.host {
            let title = published
                .snapshot
                .root()
                .and_then(|root| root.get("name"))
                .and_then(|name| name.to_value().as_str().map(str::to_owned))
                .unwrap_or_else(|| "Powermove".into());
            host.borrow().set_document_metadata(
                &title,
                "",
                published.dirty,
                published.path.as_deref(),
            );
        }
        if self.panels.host.is_some() {
            self.viewer.model =
                pm_panel_viewerchrome::ViewModel::read(&published, self.kernel.state().revision)
                    .ok();
        }
        self.viewer.sync_quality();
        self.disabled_commands = disabled_commands(&published);
        let quality_changed = old_quality != self.viewer.quality();
        self.published = Some(published.clone());
        if let Some(runtime) = self.ensure_viewer_runtime() {
            let _ = runtime.publish(&published);
            let _ = runtime.quality(self.viewer.quality());
        }
        self.sync_pro_media();
        self.bind_mcp_current();
        if end_nudge_burst {
            self.request_nudge_close(true, cx);
        }
        if changed {
            self.refresh_gizmo(cx);
        }
        if changed && let Some(timeline) = self.timeline_surface.clone() {
            cx.defer(move |cx| timeline.update(cx, |timeline, cx| timeline.published(cx)));
        }
        if same_project && changed {
            self.publish_panels();
        }
        if redraw || quality_changed {
            self.clamp_time();
            self.request_preview(cx);
        }
        let hosting = LinuxExtensionCapability.hosting();
        self.extension_preview_notice = crate::seams::extensions::preview_preflight(
            &published.snapshot.document,
            &published.snapshot.render_comp(),
            &hosting,
        )
        .preview_notice();
        cx.notify();
    }

    /// The open project's asset ids.
    fn project_asset_ids(&self) -> Vec<String> {
        self.published
            .as_ref()
            .and_then(|p| p.snapshot.root())
            .and_then(|root| root.get("assets"))
            .and_then(|assets| match assets.kind() {
                pm_model::NodeKind::Object(map) => {
                    Some(map.keys().map(|key| key.to_string()).collect())
                }
                _ => None,
            })
            .unwrap_or_default()
    }

    fn asset_title(&self, id: &str) -> String {
        self.published
            .as_ref()
            .and_then(|p| p.snapshot.root())
            .and_then(|root| root.get("assets"))
            .and_then(|assets| assets.get(id))
            .and_then(|asset| asset.get("name"))
            .and_then(crate::node_string)
            .unwrap_or(id)
            .to_owned()
    }

    /// Linked originals in the current media table. Embedded items are
    /// identified again once the viewer materializes them.
    fn linked_originals(&self) -> Vec<(String, PathBuf)> {
        self.published
            .as_ref()
            .map(|published| {
                published
                    .media
                    .iter()
                    .filter_map(|entry| match &entry.source {
                        pm_kernel::project_io::MediaSource::File { path, .. } => {
                            Some((entry.id.to_string(), path.clone()))
                        }
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The viewer catalog with this project's renditions and per-asset
    /// playback choices. Kernel media remains authoritative for originals;
    /// the runtime merges these rendition maps into its resolved paths.
    fn decorated_media_catalog(&self) -> pm_engine_service::MediaCatalog {
        let mut catalog = pm_engine_service::MediaCatalog::default();
        for (asset, path) in self.linked_originals() {
            catalog.originals.insert(asset, path);
        }
        if let Some(project) = self.published.as_ref().map(|p| p.project.clone()) {
            self.pro_media
                .decorate(&project, &mut catalog, &self.project_asset_ids());
        }
        catalog
    }

    fn publish_pro_media_catalog(&self) {
        if let Some(runtime) = &self.viewer_runtime {
            let _ = runtime.media(self.decorated_media_catalog());
        }
    }

    /// Identify the current originals off the UI thread and publish the
    /// rendition-decorated catalog to the viewer runtime.
    fn sync_pro_media(&self) {
        let Some(published) = self.published.as_ref() else {
            return;
        };
        let originals = self.linked_originals();
        self.pro_media
            .prioritize(&published.project, &published.snapshot, self.time);
        let imported = self
            .pro_media
            .take_imported(|asset| originals.iter().any(|(id, _)| id == asset));
        if !imported.is_empty() {
            let candidates: Vec<_> = imported
                .iter()
                .filter_map(|asset| {
                    originals
                        .iter()
                        .find(|(id, _)| id == asset)
                        .map(|(_, path)| (asset.clone(), self.asset_title(asset), path.clone()))
                })
                .collect();
            if !candidates.is_empty() {
                self.pro_media.create_on_import(
                    published.project.clone(),
                    self.pro_media.preferences(),
                    candidates,
                );
            }
        }
        self.pro_media
            .identify(published.project.clone(), originals);
        self.publish_pro_media_catalog();
    }

    /// The original files behind the viewer's current paths. `originals` is
    /// sparse by design: it only overrides the entries played from a copy.
    fn viewer_original_paths(paths: &pm_export::render::MediaPaths) -> BTreeMap<String, PathBuf> {
        paths
            .paths
            .iter()
            .map(|(asset, path)| {
                (
                    asset.clone(),
                    paths.originals.get(asset).unwrap_or(path).clone(),
                )
            })
            .collect()
    }

    /// Every original the Project panel can read: linked files whether the
    /// viewer omits them in Proxy Only or not, plus materialized embedded
    /// media once the viewer owns it.
    fn panel_original_paths(&self) -> BTreeMap<String, PathBuf> {
        let mut originals: BTreeMap<_, _> = self.linked_originals().into_iter().collect();
        if let Some(media) = &self.media
            && self
                .published
                .as_ref()
                .is_some_and(|p| panels::viewer_media_matches(media, &p.media))
        {
            for (asset, path) in Self::viewer_original_paths(&media.paths()) {
                originals.entry(asset).or_insert(path);
            }
        }
        originals
    }

    /// The original file for an asset, never the proxy or optimized copy the
    /// viewer may currently be playing.
    fn original_path(&self, asset: &str) -> Option<PathBuf> {
        if let Some(media) = &self.media
            && self
                .published
                .as_ref()
                .is_some_and(|p| panels::viewer_media_matches(media, &p.media))
        {
            let paths = media.paths();
            if let Some(path) = paths
                .originals
                .get(asset)
                .or_else(|| paths.paths.get(asset))
            {
                return Some(path.clone());
            }
        }
        self.linked_originals()
            .into_iter()
            .find_map(|(id, path)| (id == asset).then_some(path))
    }

    /// Identification can only use the materialized path the viewer owns for
    /// embedded media; linked files hash at their stable paths.
    fn identify_resolved_media(&self, media: &ViewerMedia) {
        let Some(project) = self.published.as_ref().map(|p| p.project.clone()) else {
            return;
        };
        self.pro_media.identify(
            project,
            Self::viewer_original_paths(&media.paths())
                .into_iter()
                .collect(),
        );
    }

    fn pro_media_changed(&mut self, renditions: bool, cx: &mut Context<Self>) {
        if let Some(published) = self.published.as_ref() {
            self.pro_media
                .prioritize(&published.project, &published.snapshot, self.time);
        }
        if renditions {
            self.publish_pro_media_catalog();
            self.request_preview(cx);
        }
        self.refresh_settings_facts(cx);
        cx.notify();
    }

    fn published_ingest_rate(published: &Published) -> pm_model::ingest::IngestRate {
        published
            .snapshot
            .root()
            .and_then(|root| {
                pm_kernel::model::comp_node(root, Some(&published.snapshot.render_comp()))
            })
            .and_then(|composition| {
                let rational = composition.get("fpsRational").map(|node| node.to_value());
                pm_model::ingest::IngestRate::from_document(
                    pm_model::ingest::fps_rational_of(rational.as_ref()),
                    composition.get("fps").and_then(crate::node_number),
                )
                .ok()
            })
            .unwrap_or(pm_model::ingest::IngestRate {
                rate: pm_time::Rate::FPS_30,
                source: pm_time::RateSource::Integer,
                fps: 30.,
            })
    }

    fn ingest_rate(&self) -> pm_model::ingest::IngestRate {
        self.published
            .as_deref()
            .map(Self::published_ingest_rate)
            .unwrap_or(pm_model::ingest::IngestRate {
                rate: pm_time::Rate::FPS_30,
                source: pm_time::RateSource::Integer,
                fps: 30.,
            })
    }

    fn time_to_ticks(&self, seconds: f64) -> Ticks {
        self.ingest_rate()
            .time(seconds)
            .map(|time| Ticks::saturating_from_i128(time.ticks as i128))
            .unwrap_or_else(|_| engine::ticks(seconds))
    }

    fn ticks_to_time(&self, ticks: i64) -> f64 {
        self.ingest_rate().seconds_of(ticks)
    }

    /// The editor's one viewer runtime. It is opened lazily because the wgpu
    /// device belongs to the window; once open, the runtime owns playback
    /// timing, audio runs, media resolution and measured preview quality.
    fn ensure_viewer_runtime(&mut self) -> Option<Arc<dyn ViewerRuntime>> {
        let published = self.published.clone()?;
        let ingest = Self::published_ingest_rate(&published);
        let key = (
            published.snapshot.doc_id,
            published.snapshot.render_comp(),
            self.timeline.index.duration.to_bits(),
            ingest.rate.num(),
            ingest.rate.den(),
            ingest.fps.to_bits(),
        );
        if self.viewer_runtime_key.as_ref() == Some(&key)
            && let Some(runtime) = &self.viewer_runtime
        {
            return Some(runtime.clone());
        }
        let gpu = self.preview_gpu.clone().filter(|gpu| !gpu.device_lost());
        if self.runtime_host.is_none() {
            self.runtime_host = match gpu.clone() {
                Some(gpu) => LinuxEngineHost::with_audio(
                    gpu.device().clone(),
                    gpu.queue().clone(),
                    self.fonts.sibling(),
                    self.audio.clone(),
                ),
                None => {
                    LinuxEngineHost::transport_with_audio(self.fonts.sibling(), self.audio.clone())
                }
            }
            .ok()
            .map(|mut host| {
                host.share_activity(self.viewer_activity.clone());
                host.share_render_cache(render_cache::disk());
                Arc::new(host)
            });
        }
        if let (Some(host), Some(gpu)) = (self.runtime_host.clone(), gpu) {
            host.attach_gpu(gpu.device().clone(), gpu.queue().clone());
        }
        let host = self.runtime_host.clone()?;
        let rate = ingest.rate;
        let request = ViewerRequest {
            snapshot: published.snapshot.clone(),
            composition: published.snapshot.render_comp(),
            media: self.decorated_media_catalog(),
            output: policy::Output {
                width: 2,
                height: 2,
                display: 60,
                headroom: 1.,
                crop: None,
            },
            surface: Some(pm_engine_service::runtime::ViewerSurface::engine_handle(
                self.viewer.surface_fanout.as_ref(),
            )),
            rate,
            end: Some(self.time_to_ticks(self.timeline.index.duration).get()),
            audio: true,
        };
        let old = self.viewer_runtime.take();
        let replacing = old.is_some();
        let feed = self.resource_feed.clone();
        let (id, runtime) = match old {
            Some(old) => host.replace_viewer_fed(old.id(), request, feed.clone()),
            None => host.open_viewer_fed(request, feed),
        }
        .ok()?;
        debug_assert_eq!(runtime.id(), id);
        let shown = self
            .viewer
            .visibility
            .requests_frames(self.viewer.popout.is_some());
        let _ = runtime.set_shown(shown);
        let _ = runtime.quality(self.viewer.quality());
        let _ = runtime.media_mode(self.viewer.media_mode);
        let _ = runtime.command(TransportCommand::AudioScrub {
            enabled: self.skimming.on && self.skimming.audio,
        });
        let _ = runtime.publish(&published);
        let clamped = self.time.clamp(0., self.timeline.index.duration.max(0.));
        let _ = runtime.scrub(self.time_to_ticks(clamped));
        if replacing && let Some(run) = self.playing {
            let _ = runtime.command(TransportCommand::Play { rate: run.rate });
        }
        self.viewer_runtime = Some(runtime.clone());
        self.viewer_runtime_key = Some(key);
        Some(runtime)
    }

    fn request_preview(&mut self, cx: &mut Context<Self>) {
        self.preview_requested = true;
        if self.preview_running {
            return;
        }
        if !self
            .viewer
            .visibility
            .requests_frames(self.viewer.popout.is_some())
        {
            self.preview_requested = false;
            return;
        }
        let Some(published) = self.published.clone() else {
            return;
        };
        let Some(runtime) = self.ensure_viewer_runtime() else {
            return;
        };
        self.preview_requested = false;
        self.preview_running = true;
        let playing = self.playing.is_some();
        let scrubbing = self.scrubbing;
        let presentation_size = self.viewer_presentation_size();
        self.viewer
            .requested_presentation
            .set(Some(presentation_size));
        let channels = self.viewer.channels;
        let stamp = (
            published.snapshot.doc_id,
            published.revision(),
            published.snapshot.open_comp(),
            channels,
            presentation_size,
        );
        let time = self.preview_time();
        let play_run = self.play_run;
        let snapshot = self
            .gesture_snapshot
            .clone()
            .filter(|snapshot| snapshot.doc_id == published.snapshot.doc_id)
            .or_else(|| Some(published.snapshot.clone()));
        let trace = std::env::var_os("PM_LINUX_PREVIEW_TRACE").is_some();
        let phase = Instant::now();
        let request = ViewerDrawRequest {
            snapshot,
            presentation_size,
            channels,
            scrubbing,
        };
        let worker = runtime.clone();
        let work = cx.background_spawn(async move { worker.draw(request) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |editor, cx| {
                editor.preview_running = false;
                let current = editor
                    .published
                    .as_ref()
                    .is_some_and(|p| {
                        (
                            p.snapshot.doc_id,
                            p.revision(),
                            p.snapshot.open_comp(),
                            editor.viewer.channels,
                            editor.viewer_presentation_size(),
                        ) == stamp
                    });
                if editor.viewer_presentation_size() != presentation_size
                {
                    editor.preview_requested = true;
                }
                if current && editor.viewer_runtime.as_ref().is_some_and(|current| Arc::ptr_eq(current, &runtime)) {
                    match result {
                        Ok(draw) => {
                            if let Some(media) = draw.media {
                                let changed = !editor
                                    .media
                                    .as_ref()
                                    .is_some_and(|old| Arc::ptr_eq(old, &media));
                                editor.media = Some(media.clone());
                                if changed {
                                    editor.identify_resolved_media(&media);
                                    editor.update_timeline_media(cx);
                                    editor.publish_panels();
                                }
                            }
                            if draw.quality_changed {
                                editor.preview_requested = true;
                                editor.publish_panels();
                            }
                            let state_current = editor.play_run == play_run
                                && editor.playing.is_some() == playing
                                && editor.scrubbing == scrubbing;
                            let display_current = state_current
                                && (playing || editor.preview_time() == time || scrubbing);
                            let presentation_surface = if editor.viewer.visibility.main_visible() {
                                Some(editor.viewer.surface.clone())
                            } else if editor.viewer.visibility.popout_visible(true) {
                                editor
                                    .viewer
                                    .popout
                                    .as_ref()
                                    .map(|popout| popout.surface.clone())
                            } else {
                                None
                            };
                            if display_current && let Some(surface) = presentation_surface {
                                match surface.presented_texture::<wgpu::Texture>(
                                    draw.frame.time,
                                    draw.frame.size,
                                ) {
                                    Some((texture, presented)) => {
                                        if let Some(key) = editor.perf_measurement_key() {
                                            if editor.perf_measurement.as_ref() != Some(&key) {
                                                editor.perf_presented = 0;
                                            }
                                            editor.perf_measurement = Some(key);
                                            editor.perf_presented =
                                                editor.perf_presented.saturating_add(1);
                                            editor.perf_frame_ms = Some(draw.frame.cost_ms);
                                        }
                                        editor.picture = Some(texture);
                                        editor.preview_error = presented.failure.clone();
                                        editor.viewer.validated_frame = Some(presented.clone());
                                        // Scope analysis waits for this
                                        // acceptance: frames a seek or edit
                                        // discards are never read back. The
                                        // submit itself encodes on the GPU
                                        // queue, so it stays off the UI thread.
                                        let scope_runtime = runtime.clone();
                                        let scope_frame =
                                            (draw.frame.time, draw.frame.size);
                                        cx.background_spawn(async move {
                                            let _ = scope_runtime.scopes_presented(
                                                scope_frame.0,
                                                scope_frame.1,
                                            );
                                        })
                                        .detach();
                                        if editor.viewer.presented_scale != presented.quality_scale
                                        {
                                            editor.viewer.presented_scale =
                                                presented.quality_scale;
                                            editor.publish_panels();
                                        }
                                        if trace && playing {
                                            let host = pm_audio::clock::host_now_us();
                                            let status = runtime.status();
                                            eprintln!(
                                                "PM_PREVIEW_READY time={:.6} runtime={:.6} host_us={host}",
                                                draw.frame.time.get() as f64
                                                    / pm_protocol::common::TICKS_PER_SECOND as f64,
                                                status.time.get() as f64
                                                    / pm_protocol::common::TICKS_PER_SECOND as f64,
                                            );
                                        }
                                    }
                                    None => {
                                        editor.preview_error =
                                            Some("Preview texture has an unexpected type".into());
                                    }
                                }
                            }
                            if trace {
                                eprintln!(
                                    "PM_PREVIEW time={time:.6} playing={playing} ms={:.3} gpu_ms={:.3} total_ms={:.3}",
                                    draw.frame.cost_ms,
                                    draw.frame.gpu_ms,
                                    phase.elapsed().as_secs_f64() * 1000.
                                );
                            }
                        }
                        Err(error) => {
                            editor.preview_error = Some(format!("Preview failed: {error:#}"));
                        }
                    }
                }
                if editor.preview_requested {
                    editor.request_preview(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn sync_preview_device(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self
            .preview_gpu
            .as_ref()
            .is_some_and(|gpu| !gpu.device_lost())
        {
            return;
        }
        self.picture = None;
        let Some(gpu) = WgpuContextHandle::from_window(window).filter(|gpu| !gpu.device_lost())
        else {
            return;
        };
        pm_gpu::pipeline_cache::install(gpu.device(), gpu.adapter_info());
        if std::env::var_os("PM_LINUX_PREVIEW_TRACE").is_some() {
            let adapter = gpu.adapter_info();
            eprintln!(
                "PM_PREVIEW adapter={:?} backend={:?} device={:#06x}",
                adapter.name, adapter.backend, adapter.device
            );
        }
        self.preview_gpu = Some(gpu.clone());
        if let Some(host) = &self.runtime_host {
            host.attach_gpu(gpu.device().clone(), gpu.queue().clone());
        }
        self.request_preview(cx);
    }

    fn update_timeline_media(&self, cx: &mut Context<Self>) {
        let (Some(timeline), Some(media)) = (self.timeline_surface.clone(), &self.media) else {
            return;
        };
        let sources = media.paths().paths.clone();
        let owner = media.owner();
        cx.defer(move |cx| {
            timeline.update(cx, |timeline, cx| {
                timeline.set_audio_sources_owned(sources, Some(owner), cx)
            })
        });
    }

    fn transport_command(
        &mut self,
        name: &str,
        args: &[serde_json::Value],
        key_token: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if name.starts_with("shuttle") {
            return self.shuttle_command(name, args, key_token, cx);
        }
        if matches!(name, "toggleSkimming" | "toggleAudioSkimming") {
            self.skimming_command(name, cx);
            self.refresh_settings_facts(cx);
            return true;
        }
        if self.published.is_none() || self.busy {
            return false;
        }
        match name {
            "play" => self.toggle_play(cx),
            "toggleLoop" => self.toggle_loop(cx),
            "stepFrames" => {
                let Some(frames) = args.first().and_then(serde_json::Value::as_i64) else {
                    return false;
                };
                let Ok(frames) = i32::try_from(frames) else {
                    return false;
                };
                return self.transport_apply(TransportCommand::Step { frames }, cx);
            }
            "gotoWorkIn" | "gotoWorkOut" => {
                let Some(model) = &self.viewer.model else {
                    return false;
                };
                self.seek(
                    if name == "gotoWorkIn" {
                        model.transport.work.0
                    } else {
                        model.transport.work.1
                    },
                    cx,
                );
            }
            _ => return false,
        }
        true
    }

    fn clamp_time(&mut self) {
        let frame = 1. / self.timeline.index.fps.max(1.);
        let end = (self.timeline.index.duration - frame).max(0.);
        self.time = self.time.clamp(0., end);
    }

    fn seek(&mut self, time: f64, cx: &mut Context<Self>) {
        self.pause();
        let fps = self.timeline.index.fps.max(1.);
        self.time = (time * fps).round() / fps;
        self.clamp_time();
        if let Some(runtime) = &self.viewer_runtime {
            let _ = runtime.scrub(self.time_to_ticks(self.time));
        }
        self.refresh_gizmo(cx);
        self.request_preview(cx);
        self.publish_panels();
        cx.notify();
    }

    fn pause(&mut self) {
        if self.playing.is_some()
            && let Some(runtime) = &self.viewer_runtime
        {
            let _ = runtime.command(TransportCommand::Pause);
        }
        self.playing = None;
        self.play_task = None;
    }

    /// Loop Playback: the person's choice, kept in the profile; a run in
    /// progress takes it from where it is.
    fn toggle_loop(&mut self, cx: &mut Context<Self>) {
        self.looping = !self.looping;
        let (profile, looping) = (self.profile.clone(), self.looping);
        std::thread::spawn(move || {
            let _ = crate::play_range::save(&profile, looping);
        });
        if let Some(rate) = self.playing.map(|run| run.rate) {
            self.start_play(rate, cx);
        }
        self.publish_panels();
        cx.notify();
    }

    /// The open composition's stored work area, as macOS reads it.
    fn work_area(&self) -> Option<[f64; 2]> {
        crate::play_range::work_area(self.published.as_deref()?)
    }

    /// Starts a run at `rate` (negative reverses), shaped around the work
    /// area as macOS shapes it. The runtime owns the resulting clock and
    /// audio run; the shell keeps only presentation policy (loop/stop) and
    /// its displayed-time mirror.
    fn start_play(&mut self, rate: PlaybackRate, cx: &mut Context<Self>) -> bool {
        if rate.num == 0 || self.published.is_none() || self.busy {
            return false;
        }
        let Some(runtime) = self.ensure_viewer_runtime() else {
            return false;
        };
        let now = self
            .playback_time()
            .map(|(time, _)| time)
            .unwrap_or(self.time);
        self.pause();
        self.time = now;
        let duration = self.timeline.index.duration;
        let shaped = crate::play_range::run(self.work_area(), duration, self.time, self.looping);
        let frame = 1. / self.timeline.index.fps.max(1.);
        // The ends of the composition, as the engine's transport enters
        // them: forward from its end starts over, reverse from its start
        // enters at the end. Inside it the run plays on from the playhead.
        if rate.num > 0 && self.time >= duration - frame / 2. {
            self.time = 0.;
        }
        if rate.num < 0 && self.time <= frame / 2. {
            self.time = duration;
        }
        // A run that starts outside its loop enters it the way the picture
        // wraps: one position for the audio and the picture, never a run
        // whose clocks disagree about where it began.
        if let Some([start, end]) = shaped.repeat {
            self.time = wrap_loop(self.time, start, end, rate.num > 0);
        }
        let loop_range = shaped
            .repeat
            .map(|[start, end]| pm_protocol::common::TickRange {
                start: self.time_to_ticks(start),
                end: self.time_to_ticks(end),
            });
        if runtime
            .command(TransportCommand::SetLoop { range: loop_range })
            .and_then(|_| {
                runtime.command(TransportCommand::Seek {
                    time: self.time_to_ticks(self.time),
                    mode: pm_protocol::clock::SeekMode::Exact,
                })
            })
            .and_then(|_| runtime.command(TransportCommand::Play { rate }))
            .is_err()
        {
            return false;
        }
        self.play_run = self.play_run.wrapping_add(1).max(1);
        self.playing = Some(PlayRun {
            started: Instant::now(),
            from: self.time,
            rate,
            repeat: shaped.repeat.map(|[a, b]| (a, b)),
            stop: shaped.stop,
        });
        self.publish_panels();
        let executor = cx.background_executor().clone();
        self.play_task = Some(cx.spawn(async move |this, cx| {
            loop {
                executor.timer(Duration::from_millis(16)).await;
                let keep = this
                    .update(cx, |editor, cx| editor.tick(cx))
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
        cx.notify();
        true
    }

    /// The run's media time now, re-anchored to the audio clock while it
    /// answers and to the wall clock when it does not; the bool is the
    /// audio device's pre-roll.
    fn playback_status(&self) -> Option<(i64, bool)> {
        let runtime = self.viewer_runtime.as_ref()?;
        let status = runtime.status();
        if !status.playing {
            return None;
        }
        Some((status.time.get(), status.starting))
    }

    fn playback_time(&mut self) -> Option<(f64, bool)> {
        let (ticks, starting) = self.playback_status()?;
        Some((self.ticks_to_time(ticks), starting))
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if self.playing.is_some() {
            let time = self
                .playback_time()
                .map(|(time, _)| time)
                .unwrap_or(self.time);
            self.seek(time, cx);
            return;
        }
        self.start_play(PlaybackRate::NORMAL, cx);
    }

    /// A transport command as macOS `play_range::transport` shapes it:
    /// play at a rate, pause keeping the displayed frame, step by frames.
    fn transport_apply(&mut self, command: TransportCommand, cx: &mut Context<Self>) -> bool {
        match command {
            TransportCommand::Play { rate } => {
                if rate == PlaybackRate::STOPPED {
                    if self.playing.is_some() {
                        let time = self
                            .playback_time()
                            .map(|(time, _)| time)
                            .unwrap_or(self.time);
                        self.seek(time, cx);
                    }
                    return true;
                }
                self.start_play(rate, cx)
            }
            TransportCommand::Pause => {
                if self.playing.is_some() {
                    let time = self
                        .playback_time()
                        .map(|(time, _)| time)
                        .unwrap_or(self.time);
                    self.seek(time, cx);
                }
                true
            }
            TransportCommand::Step { frames } => {
                if self.published.is_none() || self.busy {
                    return false;
                }
                let Some(runtime) = self.ensure_viewer_runtime() else {
                    return false;
                };
                let fps = self.timeline.index.fps.max(1.);
                let frame = 1. / fps;
                let end = (self.timeline.index.duration - frame).max(0.);
                let target = (self.time + frames as f64 * frame).clamp(0., end);
                if runtime.command(TransportCommand::Step { frames }).is_err() {
                    return false;
                }
                if frames > 0 && target == end {
                    let _ = runtime.scrub(self.time_to_ticks(end));
                }
                let status = runtime.status();
                self.time = self.ticks_to_time(status.time.get());
                self.clamp_time();
                self.pause();
                self.refresh_gizmo(cx);
                self.request_preview(cx);
                self.publish_panels();
                cx.notify();
                true
            }
            _ => false,
        }
    }

    /// J/K/L, as macOS `shuttle.rs` runs it: the shared speeds, K-held slow
    /// motion and frame steps. `key_token` is a keyboard dispatch; a menu
    /// row starts from a stop, the keyboard only when its binding says so.
    fn shuttle_command(
        &mut self,
        name: &str,
        args: &[serde_json::Value],
        key_token: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::shuttle::Press;
        let Some(key) = crate::shuttle::key(name, args) else {
            return false;
        };
        if name == "shuttleRelease" {
            if let Some(command) = self.shuttle.release(key) {
                self.transport_apply(command, cx);
            }
            return true;
        }
        let from_pause = !key_token || args.first().and_then(|a| a.as_bool()) == Some(true);
        let rate = self
            .playing
            .map(|run| run.rate)
            .unwrap_or(PlaybackRate::STOPPED);
        let handled = match self.shuttle.press(key) {
            Press::Speeds => match pm_engine_service::transport::shuttle(key, rate, from_pause) {
                Some(command) => self.transport_apply(command, cx),
                None => key == pm_engine_service::transport::ShuttleKey::K && from_pause,
            },
            Press::Send(command) => self.transport_apply(command, cx),
            Press::Held => true,
        };
        // A key's release is reported; a menu row's press never holds, as
        // macOS gates the hold on the keyboard token.
        if handled && key_token {
            self.shuttle.hold(key);
        }
        handled
    }

    /// A shuttle key came up: slow motion ends, as its macOS release does.
    pub(super) fn shuttle_key_up(&mut self, key: &str, cx: &mut Context<Self>) {
        let name = match key {
            "j" => "shuttleBackward",
            "k" => "shuttleStop",
            "l" => "shuttleForward",
            _ => return,
        };
        let args = vec![serde_json::json!(name)];
        let Some(key) = crate::shuttle::key("shuttleRelease", &args) else {
            return;
        };
        if let Some(command) = self.shuttle.release(key) {
            self.transport_apply(command, cx);
        }
    }

    /// View ▸ Skimming / Audio Skimming: the person's choice, kept in the
    /// profile, pushed to the timeline, the audio and the preview.
    fn skimming_command(&mut self, name: &str, cx: &mut Context<Self>) {
        match name {
            "toggleSkimming" => self.skimming.on = !self.skimming.on,
            "toggleAudioSkimming" => self.skimming.audio = !self.skimming.audio,
            _ => return,
        }
        crate::skimming::save_now(&self.profile, self.skimming.on, self.skimming.audio);
        if !self.skimming.on {
            self.skim(None, cx);
        }
        if let Some(runtime) = &self.viewer_runtime {
            let _ = runtime.command(TransportCommand::AudioScrub {
                enabled: self.skimming.on && self.skimming.audio,
            });
        }
        if let Some(timeline) = self.timeline_surface.clone() {
            cx.defer(move |cx| timeline.update(cx, |timeline, cx| timeline.skimming_changed(cx)));
        }
        cx.notify();
    }

    /// The skimmer moved to `seconds` (`None`: it left the timeline). The
    /// viewer shows that frame on a frame boundary; the playhead stays.
    pub(super) fn skim(&mut self, seconds: Option<f64>, cx: &mut Context<Self>) {
        let fps = self.timeline.index.fps.max(1.);
        let frame = 1. / fps;
        let end = (self.timeline.index.duration - frame).max(0.);
        let seconds = seconds
            .filter(|_| self.skimming.on)
            .map(|s| ((s.clamp(0., end) * fps).floor() / fps).clamp(0., end));
        if self.skimming.at == seconds {
            return;
        }
        self.skimming.at = seconds;
        if let Some(runtime) = &self.viewer_runtime {
            let input = pm_audio::clock::host_now_us() as f64 / 1_000_000.;
            let _ = runtime.skim(seconds.map(|time| self.time_to_ticks(time)), input);
        }
        self.request_preview(cx);
        cx.notify();
    }

    /// The time the viewer shows: the skimmer's frame while it hovers and
    /// nothing plays, the playhead otherwise.
    fn preview_time(&self) -> f64 {
        if self.playing.is_none() {
            self.skimming.at.unwrap_or(self.time)
        } else {
            self.time
        }
    }

    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(run) = self.playing else {
            return false;
        };
        let Some((current_ticks, starting)) = self.playback_status() else {
            self.playing = None;
            self.play_task = None;
            self.publish_panels();
            cx.notify();
            return false;
        };
        if starting {
            return true;
        }
        self.viewer.visibility.playback_tick();
        self.sync_viewer_visibility(cx);
        let ingest = self.ingest_rate();
        let current = self.ticks_to_time(current_ticks);
        let previous = self.time;
        // The timeline shows the frame containing the exact runtime tick.
        // Deriving that frame through a float multiplication can land one ulp
        // below an integer at NTSC rates and display the previous frame.
        self.time = ingest.rate.frame_of(current_ticks) as f64 / ingest.fps;
        self.clamp_time();
        if previous != self.time {
            self.request_preview(cx);
            cx.notify();
        }
        if run.repeat.is_none() {
            let duration = self.timeline.index.duration;
            if run.rate.num > 0 {
                let stop = run.stop.unwrap_or(duration);
                let current_ticks = self
                    .viewer_runtime
                    .as_ref()
                    .map(|runtime| runtime.status().time.get())
                    .unwrap_or_else(|| self.time_to_ticks(current).get());
                if current_ticks >= self.time_to_ticks(stop).get() {
                    self.seek(stop, cx);
                    return false;
                }
            }
            if run.rate.num < 0 && current <= 0. {
                self.seek(0., cx);
                return false;
            }
        }
        true
    }

    fn finish_edit(&mut self, result: Result<Arc<Published>>, cx: &mut Context<Self>) {
        self.busy = false;
        if self.nudge_write {
            self.nudge_write = false;
            self.nudge_active = false;
        }
        let layer_command = self.layer_command_write.take();
        match result {
            Ok(published) => {
                self.adopt(published, cx);
                self.message("", cx);
            }
            Err(error) => {
                if let Some(intent) = layer_command {
                    if intent.retried {
                        self.message(COMMAND_CANCELLED, cx);
                    } else if stale_kernel_throw(&error) {
                        self.retry_layer_command(intent, cx);
                    } else {
                        self.failure("Project Edit", error.to_string(), cx);
                    }
                } else {
                    self.failure("Project Edit", error.to_string(), cx);
                }
            }
        }
        if let Some(intent) = self.layer_command_replan.take() {
            self.start_replanned_command(intent, cx);
        }
        self.pump_nudge(cx);
    }

    fn submit(&mut self, request: Request, select: Option<String>, cx: &mut Context<Self>) {
        self.submit_kind(request, select, false, cx);
    }

    fn submit_kind(
        &mut self,
        request: Request,
        select: Option<String>,
        nudge: bool,
        cx: &mut Context<Self>,
    ) {
        if !nudge {
            self.request_nudge_close(false, cx);
        }
        let Some(published) = self.published.as_ref().filter(|_| !self.busy) else {
            return;
        };
        let project_id = published.project.clone();
        self.pause();
        self.busy = true;
        let kernel = self.kernel.clone();
        cx.spawn(async move |this, cx| {
            let result = apply(&kernel, &project_id, request, select).await;
            let _ = this.update(cx, |editor, cx| editor.finish_edit(result, cx));
        })
        .detach();
    }

    fn commands(
        &mut self,
        label: &str,
        commands: Vec<Command>,
        select: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(published) = &self.published {
            self.submit(project::transaction(published, label, commands), select, cx);
        }
    }

    fn add(&mut self, kind: &str, cx: &mut Context<Self>) {
        let (layer, command) = project::add_layer(kind, None, self.time, None, Default::default());
        self.commands("Add Layer", vec![command], Some(layer), cx);
    }

    fn select(&mut self, id: String, add: bool, cx: &mut Context<Self>) {
        if let Some(published) = &self.published {
            let call = SelectionCall::Layers { ids: vec![id], add };
            let request = Request::new(Caller::native(), call.user())
                .with_document(published.snapshot.doc_id);
            self.submit(request, None, cx);
        }
    }

    fn extend_nudge_burst(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        if self.nudge_open {
            return;
        }
        self.nudge_open = true;
        self.nudge_close_requested = false;
        self.nudge_mark = None;
        let mark = self.kernel.call(
            &session.project,
            Request::new(Caller::native(), HistoryCall::Mark),
        );
        cx.spawn(async move |this, cx| {
            let mark = mark.await;
            let _ = this.update(cx, |editor, cx| {
                if let Some(Ok(Ack {
                    reply: Reply::Mark(mark),
                    ..
                })) = mark
                {
                    editor.nudge_mark = Some(mark);
                } else {
                    editor.nudge_open = false;
                    editor.nudge_close_requested = false;
                    editor.nudge_mark = None;
                }
                editor.finish_nudge_burst_if_ready(cx);
            });
        })
        .detach();
    }

    fn request_nudge_close(&mut self, discard_queued: bool, cx: &mut Context<Self>) {
        if !self.nudge_open {
            return;
        }
        if discard_queued {
            self.nudge_queue.clear();
            self.nudge_pending = None;
        }
        self.nudge_close_requested = true;
        self.finish_nudge_burst_if_ready(cx);
    }

    fn finish_nudge_burst_if_ready(&mut self, cx: &mut Context<Self>) {
        if !self.nudge_open || !self.nudge_close_requested {
            return;
        }
        if !nudge_close_ready(
            self.nudge_close_requested,
            self.nudge_active,
            self.busy,
            !self.nudge_queue.is_empty(),
            self.nudge_mark.is_some(),
        ) {
            return;
        }
        let (Some(mark), Some(session), Some(published)) = (
            self.nudge_mark.take(),
            self.session.clone(),
            self.published.clone(),
        ) else {
            return;
        };
        self.nudge_open = false;
        self.nudge_close_requested = false;
        let squash = HistoryCall::Squash {
            mark,
            label: "Nudge Selection".into(),
            expected_revision: published.revision(),
        };
        let pending = self
            .kernel
            .call(&session.project, Request::new(Caller::native(), squash));
        cx.spawn(async move |_, _| {
            let _ = pending.await;
        })
        .detach();
        if let Some(input) = self.nudge_pending.take() {
            self.extend_nudge_burst(cx);
            self.start_nudge(input, cx);
        }
    }

    pub(super) fn nudge_key_up(&mut self, key: &str, cx: &mut Context<Self>) {
        if matches!(key, "left" | "right" | "up" | "down") {
            self.request_nudge_close(false, cx);
        }
    }

    pub(super) fn nudge_focus_lost(&mut self, cx: &mut Context<Self>) {
        self.request_nudge_close(false, cx);
        if let Some(gizmo) = self
            .viewer
            .canvas
            .as_ref()
            .map(|canvas| canvas.read(cx).gizmo.clone())
        {
            cx.defer(move |cx| {
                gizmo.update(cx, |gizmo, cx| {
                    gizmo.finish_text(false, cx);
                });
            });
        }
    }

    fn run_layer_plan(
        &mut self,
        plan: crate::layer_commands::Plan,
        source: &PlanSource,
        intent: Option<LayerCommandIntent>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.busy
            || self
                .published
                .as_deref()
                .is_none_or(|published| !source.current(published))
        {
            return false;
        }
        let Some(request) = layer_plan_request(&plan, &source.published) else {
            return false;
        };
        let nudge = intent.is_none();
        self.layer_command_write = intent;
        self.submit_kind(request, None, nudge, cx);
        true
    }

    fn retry_layer_command(&mut self, mut intent: LayerCommandIntent, cx: &mut Context<Self>) {
        if intent.retried {
            self.message(COMMAND_CANCELLED, cx);
            return;
        }
        let Some(latest) = self.kernel.published(&intent.project) else {
            self.message(COMMAND_CANCELLED, cx);
            return;
        };
        if !intent.same_destination(&latest) {
            self.message(COMMAND_CANCELLED, cx);
            return;
        }
        intent.retried = true;
        if self.busy {
            self.layer_command_replan = Some(intent);
            return;
        }
        self.adopt_replan_source(latest, cx);
        self.plan_layer_command(intent, cx);
    }

    fn start_replanned_command(&mut self, intent: LayerCommandIntent, cx: &mut Context<Self>) {
        let Some(latest) = self.kernel.published(&intent.project) else {
            self.message(COMMAND_CANCELLED, cx);
            return;
        };
        if !intent.same_destination(&latest) {
            self.message(COMMAND_CANCELLED, cx);
            return;
        }
        self.adopt_replan_source(latest, cx);
        self.plan_layer_command(intent, cx);
    }

    fn adopt_replan_source(&mut self, latest: Arc<Published>, cx: &mut Context<Self>) {
        if self
            .published
            .as_ref()
            .is_none_or(|published| !Arc::ptr_eq(published, &latest))
        {
            self.adopt(latest, cx);
        }
    }

    fn plan_layer_command(&mut self, intent: LayerCommandIntent, cx: &mut Context<Self>) {
        let Some(published) = self.published.clone().filter(|_| !self.busy) else {
            if intent.retried {
                self.message(COMMAND_CANCELLED, cx);
            }
            return;
        };
        let source = PlanSource::capture(&published);
        cx.spawn(async move |this, cx| {
            let plan_intent = intent.clone();
            let plan_published = source.published.clone();
            let (plan, reason) = cx
                .background_executor()
                .spawn(async move {
                    let plan = crate::layer_commands::command_plan(
                        &plan_intent.name,
                        &plan_intent.args,
                        &plan_published,
                        plan_intent.time,
                    );
                    let reason = plan
                        .is_none()
                        .then(|| {
                            crate::layer_commands::nothing_reason(
                                &plan_intent.name,
                                &plan_published,
                            )
                        })
                        .flatten();
                    (plan, reason)
                })
                .await;
            let _ = this.update(cx, |editor, cx| {
                editor.finish_layer_command_plan(intent, source, plan, reason, cx)
            });
        })
        .detach();
    }

    fn finish_layer_command_plan(
        &mut self,
        intent: LayerCommandIntent,
        source: PlanSource,
        plan: Option<crate::layer_commands::Plan>,
        reason: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        match plan {
            Some(plan) => {
                if !self.run_layer_plan(plan, &source, Some(intent.clone()), cx) {
                    self.retry_layer_command(intent, cx);
                }
            }
            None => {
                if intent.retried {
                    self.message(COMMAND_CANCELLED, cx);
                } else {
                    self.message(reason.unwrap_or("Nothing to change"), cx);
                }
            }
        }
    }

    fn pump_nudge(&mut self, cx: &mut Context<Self>) {
        if self.nudge_active || self.busy || self.published.is_none() {
            return;
        }
        let Some(input) = self.nudge_queue.pop_front() else {
            self.finish_nudge_burst_if_ready(cx);
            return;
        };
        self.start_nudge(input, cx);
    }

    fn queue_nudge(&mut self, args: &[serde_json::Value], cx: &mut Context<Self>) -> bool {
        if self.published.is_none() {
            return false;
        }
        let input = NudgeInput {
            args: args.to_vec(),
            time: self.time,
        };
        if self.nudge_close_requested {
            if let Some(pending) = &mut self.nudge_pending {
                pending.merge(input);
            } else {
                self.nudge_pending = Some(input);
            }
            return true;
        }
        self.extend_nudge_burst(cx);
        if self.nudge_active || self.busy {
            coalesce_nudge(&mut self.nudge_queue, input);
        } else {
            self.start_nudge(input, cx);
        }
        true
    }

    fn start_nudge(&mut self, input: NudgeInput, cx: &mut Context<Self>) {
        let Some(published) = self.published.clone() else {
            return;
        };
        self.nudge_active = true;
        let source = PlanSource::capture(&published);
        cx.spawn(async move |this, cx| {
            let plan_input = input.clone();
            let plan_published = source.published.clone();
            let plan = cx
                .background_executor()
                .spawn(async move {
                    crate::layer_commands::command_plan(
                        "nudgeSelection",
                        &plan_input.args,
                        &plan_published,
                        plan_input.time,
                    )
                })
                .await;
            let _ = this.update(cx, |editor, cx| {
                editor.finish_nudge_plan(input, source, plan, cx)
            });
        })
        .detach();
    }

    fn finish_nudge_plan(
        &mut self,
        input: NudgeInput,
        source: PlanSource,
        plan: Option<crate::layer_commands::Plan>,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            coalesce_nudge(&mut self.nudge_queue, input);
            self.nudge_active = false;
            return;
        }
        match plan {
            Some(plan) => {
                if self.run_layer_plan(plan, &source, None, cx) {
                    self.nudge_write = true;
                } else {
                    self.nudge_active = false;
                    self.pump_nudge(cx);
                    self.finish_nudge_burst_if_ready(cx);
                }
            }
            None => {
                self.message("Nothing to change", cx);
                self.nudge_active = false;
                self.pump_nudge(cx);
                self.finish_nudge_burst_if_ready(cx);
            }
        }
    }

    fn run_plan(&mut self, name: &str, args: &[serde_json::Value], cx: &mut Context<Self>) -> bool {
        if name == "nudgeSelection" {
            return self.queue_nudge(args, cx);
        }
        let Some(published) = self.published.clone().filter(|_| !self.busy) else {
            return false;
        };
        let source = PlanSource::capture(&published);
        let intent = LayerCommandIntent::capture(name, args, self.time, &source);
        self.plan_layer_command(intent, cx);
        true
    }

    fn layer_command(
        &mut self,
        name: &str,
        args: &[serde_json::Value],
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::layer_commands::Route;
        if matches!(name, "selectAll" | "contextSelectAll")
            && let Some(timeline) = self.timeline_surface.clone()
            && timeline.update(cx, |timeline, cx| timeline.select_all(cx))
        {
            return true;
        }
        match crate::layer_commands::route(name, args) {
            Some(Route::Plan(plan)) => self.run_plan(plan, args, cx),
            Some(Route::Timeline { frames, shift }) => {
                let Some(timeline) = self.timeline_surface.clone() else {
                    return match name {
                        "delete" => {
                            self.delete_selected(cx);
                            true
                        }
                        "split" => {
                            self.split(cx);
                            true
                        }
                        _ => false,
                    };
                };
                if name.starts_with("timeline.keyProperty:")
                    && self
                        .published
                        .as_ref()
                        .is_none_or(|p| p.selection.layers().is_empty())
                {
                    return false;
                }
                if name == "timeline.toggleHold"
                    && self
                        .published
                        .as_ref()
                        .is_none_or(|p| p.selection.keys().is_empty())
                {
                    return false;
                }
                let action = name.to_owned();
                let time = self.time;
                cx.defer(move |cx| {
                    timeline.update(cx, |timeline, cx| {
                        timeline.command(&action, time, frames, shift, cx)
                    })
                });
                true
            }
            Some(Route::Copy { cut }) => {
                self.copy_selection(cut, cx);
                true
            }
            Some(Route::Paste) => {
                self.paste_clipboard(cx);
                true
            }
            None => false,
        }
    }

    fn delete_selected(&mut self, cx: &mut Context<Self>) {
        let ids = self.timeline.selection.layers().to_vec();
        if !ids.is_empty() {
            self.commands(
                "Delete Layers",
                vec![delete_selection_command(ids, self.time)],
                None,
                cx,
            );
        }
    }

    fn split(&mut self, cx: &mut Context<Self>) {
        let ids = self.timeline.selection.layers().to_vec();
        if ids.is_empty() {
            return;
        }
        let (command, select) = split_selection_command(ids, self.time);
        self.commands("Split", vec![command], select, cx);
    }

    fn history(&mut self, redo: bool, cx: &mut Context<Self>) {
        if !redo && self.text_session_finishing(cx) {
            if let (Some(document), Some(ticket)) = (
                self.published.as_ref().map(|p| p.snapshot.doc_id),
                self.text_edit_ticket(cx),
            ) {
                let edit = ticket.id();
                if queue_document_undo(&mut self.queued_undo, document, edit) {
                    cx.spawn(async move |this, cx| {
                        let committed = loop {
                            if let Some(committed) = ticket.result() {
                                break committed;
                            }
                            let gone = this
                                .update(cx, |editor, cx| !editor.text_session_open(cx))
                                .unwrap_or(true);
                            if gone {
                                break false;
                            }
                            cx.background_executor()
                                .timer(Duration::from_millis(15))
                                .await;
                        };
                        let _ = this.update(cx, |editor, cx| {
                            let document = editor.published.as_ref().map(|p| p.snapshot.doc_id);
                            if let Some(document) = document
                                && take_document_undo(
                                    &mut editor.queued_undo,
                                    document,
                                    edit,
                                    committed,
                                )
                            {
                                editor.history(false, cx);
                            }
                        });
                    })
                    .detach();
                }
            }
            return;
        }
        if let Some(published) = &self.published {
            let call = if redo {
                HistoryCall::Redo
            } else {
                HistoryCall::Undo
            };
            let request = Request::new(Caller::native(), Call::History(call))
                .with_document(published.snapshot.doc_id);
            self.submit(request, None, cx);
        }
    }

    fn property(&mut self, id: PropertyId, value: Option<f64>, cx: &mut Context<Self>) {
        let Some(inspector) = &mut self.inspector else {
            return;
        };
        let caller = Caller::native();
        let request = match value {
            Some(value) => inspector.set(
                caller,
                Binding::Property(id),
                pm_model::Value::Number(value),
                self.time,
            ),
            None => inspector.property_action(caller, &[id], PropertyAction::Diamond, self.time),
        };
        match request {
            Ok(request) => self.submit(request, None, cx),
            Err(error) => self.message(error.to_string(), cx),
        }
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke.key;
        let mods = event.keystroke.modifiers;
        if window.has_active_prompt() {
            return;
        }
        if key == "escape" && self.menu_bar.update(cx, |bar, cx| bar.dismiss(cx)) {
            window.focus(&self.focus, cx);
        } else if mods.secondary() {
            let item = self
                .menu_bar
                .read(cx)
                .shortcut(event, |item| self.menu_available(item, cx));
            if let Some(item) = item {
                self.menu_bar.update(cx, |bar, cx| bar.dismiss(cx));
                self.menu_command(&item, window, cx);
            } else if mods.number_of_modifiers() == 1 {
                // Keep the simple editor's existing New and Redo shortcuts.
                match key.as_str() {
                    "n" => self.show_new_project(window, cx),
                    "y" => self.history(true, cx),
                    _ => return,
                }
            } else {
                return;
            }
        } else {
            let frame = 1. / self.timeline.index.fps.max(1.);
            match key.as_str() {
                "space" if self.focus.is_focused(window) => self.toggle_play(cx),
                "tab" if mods.shift => window.focus_prev(cx),
                "tab" => window.focus_next(cx),
                "left" => self.seek(self.time - frame, cx),
                "right" => self.seek(self.time + frame, cx),
                "home" => self.seek(0., cx),
                "end" => self.seek(self.timeline.index.duration, cx),
                "delete" | "backspace" => {
                    self.layer_command("delete", &[], cx);
                }
                _ => return,
            }
        }
        cx.stop_propagation();
    }

    fn menu_available(&self, item: &pm_shell::menu::Item, cx: &gpui::App) -> bool {
        self.command_available(&item.command, cx)
    }

    /// Copy the timeline's selected keys when it has any, otherwise the
    /// selected layers. Layer copies use the shared macOS capture, including
    /// nested compositions and media references, and the system clipboard's
    /// string metadata carries that payload for another Powermove process.
    fn copy_selection(&mut self, cut: bool, cx: &mut Context<Self>) {
        let Some(published) = self.published.clone().filter(|_| !self.busy) else {
            return;
        };
        if let Some(timeline) = self.timeline_surface.clone() {
            let keys = timeline.read(cx).copied_keys();
            if !keys.is_empty() {
                let metadata = crate::layer_commands::encode_keys_clipboard(&keys)
                    .map(|payload| keys_clipboard_metadata(&payload))
                    .unwrap_or_else(|_| KEYS_CLIPBOARD_METADATA.to_owned());
                write_powermove_clipboard(
                    cx,
                    "Powermove keyframes".into(),
                    &metadata,
                    LinuxClipboard::Keys(keys),
                );
                self.message(
                    if cut {
                        "Cut keyframes"
                    } else {
                        "Copied keyframes"
                    },
                    cx,
                );
                if cut {
                    let time = self.time;
                    timeline.update(cx, |timeline, cx| {
                        timeline.command("delete", time, None, false, cx)
                    });
                }
                return;
            }
        }
        let Some((copied, captured_ids)) =
            crate::layer_commands::copy_layers(&published, None, cut, &BTreeMap::new())
        else {
            return;
        };
        let text = copied
            .layers
            .iter()
            .filter_map(|layer| layer.get("name").and_then(pm_model::Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        let copied = Arc::new(copied);
        let metadata = crate::layer_commands::encode_layers_clipboard(&copied)
            .map(|payload| layers_clipboard_metadata(&payload))
            .unwrap_or_else(|_| LAYERS_CLIPBOARD_METADATA.to_owned());
        write_powermove_clipboard(cx, text, &metadata, LinuxClipboard::Layers(copied));
        self.message(if cut { "Cut layers" } else { "Copied layers" }, cx);
        if cut && !captured_ids.is_empty() {
            let command = pm_kernel::LayerCommand::DeleteAt {
                layer_ids: captured_ids,
                time: self.time,
            };
            self.commands("Cut", vec![command.into()], None, cx);
        }
    }

    fn paste_copied_layers(
        &mut self,
        copied: Arc<crate::layer_commands::CopiedLayers>,
        cx: &mut Context<Self>,
    ) {
        let Some(published) = self.published.clone().filter(|_| !self.busy) else {
            return;
        };
        let Some(plan) = copied.paste(&published, self.time) else {
            return;
        };
        let Some(request) = layer_plan_request(&plan, &published) else {
            return;
        };
        self.submit(request, None, cx);
    }

    /// Paste the process-local payload only while this process still owns the
    /// exact write that carried it. Otherwise read the system clipboard through
    /// the async platform contract and decode a layer payload from its string
    /// metadata off the UI thread, so another Powermove process can paste here.
    fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.published.is_none() {
            return;
        }
        let (stored, generation) = clipboard();
        let stored = if gpui::guess_compositor() == "X11" {
            // X11 ownership is cached for menu rendering, so it can lag the
            // selection-clear event by a short race. Let the asynchronous read
            // perform its real ownership check off-thread instead of trusting
            // that cache for a mutation.
            LinuxClipboard::Empty
        } else {
            stored
        };
        match current_clipboard_payload(
            stored,
            crate::platform::linux::io(cx).owns_clipboard(),
            generation,
            cx.clipboard_write_generation(),
        ) {
            LinuxClipboard::Keys(tracks) => {
                if let Some(timeline) = self.timeline_surface.clone() {
                    let time = self.time;
                    timeline.update(cx, |timeline, cx| timeline.paste_keys(tracks, time, cx));
                }
                return;
            }
            LinuxClipboard::Layers(copied) => {
                self.paste_copied_layers(copied, cx);
                return;
            }
            LinuxClipboard::Empty => {}
        }

        let Some(published) = self.published.clone() else {
            return;
        };
        let target_document = published.snapshot.doc_id;
        let target_comp = published.snapshot.open_comp();
        let read_generation = cx.clipboard_write_generation();
        let read = crate::platform::linux::io(cx).read_clipboard_async();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let item = read
                .with_timeout(CLIPBOARD_AVAILABILITY_TIMEOUT, &executor)
                .await
                .ok()
                .and_then(|read| read.ok())
                .flatten();
            let payload = item
                .as_ref()
                .and_then(clipboard_metadata)
                .and_then(structured_clipboard_payload)
                .map(|(kind, payload)| (kind, payload.to_owned()));
            let copied = if let Some((kind, payload)) = payload {
                cx.background_executor()
                    .spawn(async move {
                        match kind {
                            StructuredClipboardKind::Layers => {
                                crate::layer_commands::decode_layers_clipboard(&payload)
                                    .ok()
                                    .map(|copied| {
                                        StructuredClipboardPaste::Layers(Arc::new(copied))
                                    })
                            }
                            StructuredClipboardKind::Keys => {
                                crate::layer_commands::decode_keys_clipboard(&payload)
                                    .ok()
                                    .map(StructuredClipboardPaste::Keys)
                            }
                        }
                    })
                    .await
            } else {
                None
            };
            let _ = this.update(cx, |editor, cx| {
                let current = editor
                    .published
                    .as_ref()
                    .map(|published| (published.snapshot.doc_id, published.snapshot.open_comp()));
                if current != Some((target_document, target_comp))
                    || cx.clipboard_write_generation() != read_generation
                {
                    editor.message(COMMAND_CANCELLED, cx);
                    return;
                }
                match copied {
                    Some(StructuredClipboardPaste::Layers(copied)) => {
                        editor.paste_copied_layers(copied, cx);
                    }
                    Some(StructuredClipboardPaste::Keys(tracks)) => {
                        if let Some(timeline) = editor.timeline_surface.clone() {
                            let time = editor.time;
                            timeline
                                .update(cx, |timeline, cx| timeline.paste_keys(tracks, time, cx));
                        }
                    }
                    None => {}
                }
            });
        })
        .detach();
    }

    fn layer_command_available(&self, command: &str, cx: &gpui::App) -> bool {
        use crate::layer_commands::Route;
        if self.published.is_none() || (self.busy && command != "nudgeSelection") {
            return false;
        }
        let availability = match command {
            "contextCopy" => "copyLayers",
            "contextCut" => "cutLayers",
            "contextSelectAll" => "selectAll",
            other => other,
        };
        match crate::layer_commands::route(command, &[]) {
            Some(Route::Plan(name)) => !self.disabled_commands.contains(name),
            Some(Route::Timeline { .. }) => {
                self.timeline_surface.is_some() && !self.disabled_commands.contains(availability)
            }
            Some(Route::Copy { .. }) => !self.disabled_commands.contains(availability),
            Some(Route::Paste) => paste_clipboard_available(cx),
            None => false,
        }
    }

    fn transition_refusal(&self) -> Option<&'static str> {
        let published = self.published.as_deref()?;
        let layers = published
            .snapshot
            .root()
            .map(|root| pm_kernel::model::list_layers(root, None))
            .unwrap_or_default();
        self.transition_menu
            .borrow_mut()
            .refusal(published, &layers, self.time)
    }

    fn selected_text_editable(&self) -> bool {
        let Some(published) = &self.published else {
            return false;
        };
        let [id] = published.selection.layers() else {
            return false;
        };
        published.snapshot.root().is_some_and(|root| {
            pm_kernel::model::list_layers(root, None)
                .iter()
                .any(|layer| &layer.id == id && layer.kind == "text" && !layer.effectively_locked)
        })
    }

    /// Menu checkmarks, as macOS `checked_commands` answers them: the loop
    /// and skimming choices, and the timeline's own toggles.
    pub(super) fn checked_commands(&self, cx: &gpui::App) -> BTreeSet<String> {
        let mut on = BTreeSet::new();
        if self.looping {
            on.insert("toggleLoop".to_owned());
        }
        if self.skimming.on {
            on.insert("toggleSkimming".to_owned());
        }
        if self.skimming.audio {
            on.insert("toggleAudioSkimming".to_owned());
        }
        on.insert(viewer::channel_command_name(self.viewer.channels).to_owned());
        if self.viewer.surface.output_mode() == crate::viewer_model::OutputMode::Sdr {
            on.insert("viewer.output.sdr".to_owned());
        }
        if self.viewer.safe_areas {
            on.insert("viewer.safeAreas".to_owned());
        }
        if self.viewer.guides {
            on.insert("viewer.guides".to_owned());
        }
        if self.viewer.rulers {
            on.insert("viewer.rulers".to_owned());
        }
        if self.viewer.surface.grid() {
            on.insert("viewer.grid".to_owned());
        }
        if self.viewer.popout.is_some() {
            on.insert("viewer.popout".to_owned());
        }
        if crate::viewer_model::proxies_checked(self.viewer.media_mode) {
            on.insert("viewer.toggleProxies".to_owned());
        }
        if let Some(timeline) = &self.timeline_surface {
            let timeline = timeline.read(cx);
            if timeline.hides_shy() {
                on.insert("timeline.toggleShy".to_owned());
            }
            let (tracks, snapping) = timeline.toggles();
            if tracks {
                on.insert("timeline.toggleMode".to_owned());
            }
            if snapping {
                on.insert("timeline.toggleSnapping".to_owned());
            }
        }
        on
    }

    fn command_available(&self, command: &str, cx: &gpui::App) -> bool {
        if command == "addDefaultTransition" && self.transition_refusal().is_some() {
            return false;
        }
        if command.starts_with("captions.cue:") || command.starts_with("captions.layer:") {
            return self.published.is_some();
        }
        if command.starts_with("openRecentProject:") {
            return self.ready && !self.busy;
        }
        if matches!(
            command,
            "viewer.renderSelection" | "viewer.keepRendered" | "viewer.deleteRendered"
        ) {
            return self.published.is_some() && !self.busy;
        }
        if self.viewer_available(command) || self.timeline_available(command) {
            return true;
        }
        match command {
            "performMiniaturize:"
            | "performZoom:"
            | "toggleFullScreen:"
            | "quit"
            | pm_shell::menu::QUIT_ACTION
            | "closeWindow" => true,
            // Linux opens projects in separate windows, so New Tab is New
            // Window, as macOS reads it with Separate Windows. The tab
            // model's own commands stay disabled until it exists.
            "newWindow" | "newTab" => self.disposition != EditorDisposition::DevelopmentHarness,
            "nextTab" | "previousTab" | "moveTabToNewWindow" | "mergeAllWindows"
            | "toggleTabOverview:" => false,
            "closeTab" => self.session.is_some(),
            "toggleSkimming" | "toggleAudioSkimming" | "skimmingOn" | "skimmingOff" => true,
            "shortcuts" => self.panels.application.is_some(),
            "openRecent" => self.ready && !self.recent.is_empty(),
            "newProject" => self.ready && !self.busy && self.new_project_sheet.is_none(),
            "errorLog" | "backgroundTasks" => true,
            "importSequence" | "importFolder" => self.published.is_some() && !self.busy,
            "addCaption" | "importCaptions" | "exportCaptions" | "generateCaptions" => {
                self.published.is_some()
            }
            "deleteCaptions" | "splitCaption" => {
                self.published.is_some() && !self.captions.selection.cues.is_empty()
            }
            "newComposition" | "compositionSettings" => {
                self.published.is_some() && !self.busy && self.composition_sheet.is_none()
            }
            "precompose" => {
                self.published.is_some()
                    && !self.busy
                    && self.precompose_sheet.is_none()
                    && self
                        .published
                        .as_ref()
                        .is_some_and(|published| !published.selection.layers().is_empty())
            }
            "keyframeValue" | "keyframeVelocity" | "scaleKeyframes" => {
                self.published.is_some()
                    && !self.busy
                    && self.keyframe_sheet.is_none()
                    && !self.disabled_commands.contains(command)
            }
            "interpretFootage" => {
                self.published.is_some()
                    && !self.busy
                    && self.interpret_sheet.is_none()
                    && !self.interpret_opening
                    && !self.disabled_commands.contains(command)
            }
            "speedDuration" => {
                self.published.is_some()
                    && !self.busy
                    && self.speed_sheet.is_none()
                    && !self.disabled_commands.contains(command)
            }
            "properties.expression" => {
                self.published.is_some() && !self.busy && self.expression_sheet.is_none()
            }
            "open" => self.ready && !self.busy,
            "delete" => {
                !self.busy
                    && (!self.timeline.selection.layers().is_empty()
                        || !self.timeline.selection.keys().is_empty())
            }
            "split" | "copyLayers" | "cutLayers" | "contextCopy" | "contextCut" => {
                !self.busy && !self.timeline.selection.layers().is_empty()
            }
            "pasteLayers" | "contextPaste" => {
                !self.busy && self.published.is_some() && paste_clipboard_available(cx)
            }
            "viewer.applyLut" => self.colour_file_command_available(false),
            "color.importCdl" => self.colour_file_command_available(false),
            "color.exportCdl" => self.colour_file_command_available(true),
            "text.editSelected" => self.selected_text_editable(),
            "agent.pause" | "agent.stop" => {
                self.session.is_some()
                    && self.mcp.is_some()
                    && self
                        .panels
                        .application
                        .as_ref()
                        .is_some_and(|mounted| mounted.runtime.agent_status().0)
            }
            "save" | "saveAs" | "import" | "export" | "contextUndo" | "contextRedo" | "undo"
            | "redo" | "newSolid" | "newShape" | "workArea.set" | "play" | "gotoStart"
            | "gotoEnd" | "prevFrame" | "nextFrame" | "toggleLoop" | "stepFrames"
            | "gotoWorkIn" | "gotoWorkOut" | "shuttleBackward" | "shuttleStop"
            | "shuttleForward" | "shuttleRelease" => self.published.is_some() && !self.busy,
            "native.saveTake" => self.published.is_some() && !self.busy && self.takes.idle(),
            _ => self.layer_command_available(command, cx),
        }
    }

    fn menu_command(
        &mut self,
        item: &pm_shell::menu::Item,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_prompt() || !self.menu_available(item, cx) {
            return;
        }
        window.focus(&self.focus, cx);
        self.edit_command(&item.command, &item.args, window, cx);
    }

    fn edit_command(
        &mut self,
        command: &str,
        args: &[serde_json::Value],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if command == "viewer.popout" {
            self.toggle_popout(window, cx);
            return true;
        }
        if let Some(id) = command.strip_prefix("openRecentProject:") {
            routing::open_from_editor(
                self,
                SessionSource::Library {
                    profile: self.profile.clone(),
                    project: id.to_owned(),
                },
                cx,
            );
            return true;
        }
        if self.captions_command(command, cx) {
            return true;
        }
        match crate::command_matrix::route(command, args, self.playing.is_some()) {
            Some(crate::command_matrix::CommandRoute::Playback(route)) => {
                use crate::command_matrix::PlaybackRoute;
                match route {
                    PlaybackRoute::Transport(transport) => {
                        return self.transport_apply(transport, cx);
                    }
                    PlaybackRoute::GotoStart => {
                        self.seek(0., cx);
                        return true;
                    }
                    PlaybackRoute::GotoEnd => {
                        self.seek(self.timeline.index.duration, cx);
                        return true;
                    }
                }
            }
            Some(crate::command_matrix::CommandRoute::ToggleLoop) => {
                self.toggle_loop(cx);
                return true;
            }
            Some(crate::command_matrix::CommandRoute::ToggleSkimming) => {
                self.skimming_command("toggleSkimming", cx);
                self.refresh_settings_facts(cx);
                return true;
            }
            Some(crate::command_matrix::CommandRoute::ToggleAudioSkimming) => {
                self.skimming_command("toggleAudioSkimming", cx);
                return true;
            }
            Some(crate::command_matrix::CommandRoute::Shuttle(_)) => {
                return self.shuttle_command(command, args, false, cx);
            }
            Some(crate::command_matrix::CommandRoute::Layer(_)) => {
                return self.layer_command(command, args, cx);
            }
            Some(crate::command_matrix::CommandRoute::WorkAreaSet { .. }) => {
                let Some(published) = self.published.clone().filter(|_| !self.busy) else {
                    return false;
                };
                let Some(plan) = crate::agent_commands::plan(command, args, &published, self.time)
                else {
                    return false;
                };
                let Some(request) = layer_plan_request(&plan, &published) else {
                    return false;
                };
                self.submit(request, None, cx);
                return true;
            }
            Some(crate::command_matrix::CommandRoute::Viewer(action)) => {
                return self.viewer_action(action, false, cx);
            }
            Some(crate::command_matrix::CommandRoute::Window(route)) => {
                use crate::command_matrix::WindowRoute;
                match route {
                    WindowRoute::NewWindow | WindowRoute::NewTab => {
                        if self.disposition == EditorDisposition::DevelopmentHarness {
                            return false;
                        }
                        if let Err(error) = routing::open_window(None, cx) {
                            self.message(format!("Could not open a window: {error:#}"), cx);
                        }
                    }
                    WindowRoute::CloseWindow => {
                        self.request_close(CloseIntent::Window, window, cx);
                    }
                    WindowRoute::CloseTab => {
                        self.request_close(CloseIntent::Project, window, cx);
                    }
                    WindowRoute::Miniaturize => window.minimize_window(),
                    WindowRoute::Zoom => window.zoom_window(),
                    WindowRoute::FullScreen => window.toggle_fullscreen(),
                    WindowRoute::NextTab
                    | WindowRoute::PreviousTab
                    | WindowRoute::MoveTabToNewWindow
                    | WindowRoute::MergeAllWindows
                    | WindowRoute::ToggleTabOverview => return false,
                }
                return true;
            }
            _ => {}
        }
        match command {
            "newProject" => self.show_new_project(window, cx),
            "newComposition" => self.show_composition_sheet(false, None, window, cx),
            "compositionSettings" => self.show_composition_sheet(true, None, window, cx),
            "precompose" => self.show_precompose_sheet(window, cx),
            "keyframeValue" => self.show_keyframe_sheet(
                crate::dialogs::keyframe_sheet_model::Kind::Value,
                window,
                cx,
            ),
            "keyframeVelocity" => self.show_keyframe_sheet(
                crate::dialogs::keyframe_sheet_model::Kind::Velocity,
                window,
                cx,
            ),
            "scaleKeyframes" => self.show_keyframe_sheet(
                crate::dialogs::keyframe_sheet_model::Kind::Scale,
                window,
                cx,
            ),
            "interpretFootage" => self.show_interpret_footage_sheet(window, cx),
            "speedDuration" => self.show_speed_sheet(window, cx),
            "properties.expression" => {
                if let Some(input) = args.first() {
                    self.show_expression_sheet(input, window, cx);
                }
            }
            "open" => self.pick(Pick::Project, cx),
            "quit" | pm_shell::menu::QUIT_ACTION => {
                if !self.finish_text_before_quit(window, cx) {
                    cx.defer(routing::request_quit);
                }
            }
            "save" => {
                let handle = window.window_handle();
                if self.finish_colour_edits_then(cx, move |editor, settled, cx| {
                    if settled
                        && !editor.finish_text_before_save(Destination::Project, handle.clone(), cx)
                    {
                        editor.choose_destination(Destination::Project, cx);
                    }
                }) {
                } else if !self.finish_text_before_save(Destination::Project, handle, cx) {
                    self.choose_destination(Destination::Project, cx);
                }
            }
            "saveAs" => {
                let handle = window.window_handle();
                if self.finish_colour_edits_then(cx, move |editor, settled, cx| {
                    if settled
                        && !editor.finish_text_before_save(
                            Destination::ProjectCopy,
                            handle.clone(),
                            cx,
                        )
                    {
                        editor.choose_destination(Destination::ProjectCopy, cx);
                    }
                }) {
                } else if !self.finish_text_before_save(Destination::ProjectCopy, handle, cx) {
                    self.choose_destination(Destination::ProjectCopy, cx);
                }
            }
            "import" => self.pick(Pick::Media, cx),
            "importSequence" => self.pick(Pick::Sequence, cx),
            "importFolder" => self.pick(Pick::Folder(None), cx),
            "errorLog" => crate::error_log::open(crate::error_log::shared(cx), cx),
            "backgroundTasks" => {
                let queue_runtime = self.panels.queue_runtime.clone();
                crate::tasks_window::open_linux(
                    &self.profile,
                    self.pro_media.clone(),
                    cx,
                    std::sync::Arc::new(move |queue| queue_runtime.publish(queue)),
                )
            }
            "export" => self.choose_destination(Destination::Export, cx),
            "contextUndo" | "undo" => self.history(false, cx),
            "contextRedo" | "redo" => self.history(true, cx),
            "copyLayers" | "contextCopy" => self.copy_selection(false, cx),
            "cutLayers" | "contextCut" => self.copy_selection(true, cx),
            "pasteLayers" | "contextPaste" => self.paste_clipboard(cx),
            "viewer.applyLut" => self.apply_lut(cx),
            "color.importCdl" => self.import_cdl(None, cx),
            "color.exportCdl" => self.export_cdl(None, cx),
            "text.editSelected" => {
                self.edit_selected_text(window, cx);
            }
            "agent.pause" => return self.agent_pause_command(cx),
            "agent.stop" => return self.agent_stop_command(cx),
            "newSolid" => self.add("solid", cx),
            "newShape" => self.add("shape", cx),
            "skimmingOn" | "skimmingOff" => {
                let on = command == "skimmingOn";
                if self.skimming.on != on {
                    self.skimming_command("toggleSkimming", cx);
                }
                self.refresh_settings_facts(cx);
            }
            "speechDelete" => {
                if let Some(id) = args.first().and_then(serde_json::Value::as_str) {
                    self.confirm_speech_delete(id, cx);
                }
            }
            "shortcuts" => {
                if let Some(action) = args.first() {
                    self.shortcuts_action(action, window, cx);
                }
            }
            name if name.starts_with("shuttle") => {
                return self.shuttle_command(name, args, false, cx);
            }
            _ => return self.layer_command(command, args, cx),
        }
        true
    }
}

async fn apply(
    kernel: &KernelHandle,
    project_id: &str,
    request: Request,
    select: Option<String>,
) -> Result<Arc<Published>> {
    let document = kernel
        .published(project_id)
        .context("The project was closed")?
        .snapshot
        .doc_id;
    let reply = kernel
        .call(project_id, request)
        .await
        .context("The project service stopped")??;
    match reply.reply {
        Reply::Throw(error) => return Err(KernelThrow(error).into()),
        Reply::Edit(result) if !result.ok => {
            bail!("{}", result.message.unwrap_or_else(|| "Edit failed".into()));
        }
        _ => {}
    }
    if let Some(layer) = select {
        let call = SelectionCall::Layers {
            ids: vec![layer],
            add: false,
        };
        kernel
            // This is the edit's automatic selection. An undo should step
            // back over the edit, without a separate selection-only step.
            .call(
                project_id,
                Request::new(Caller::native(), call).with_document(document),
            )
            .await
            .context("The project service stopped")??;
    }
    kernel
        .published(project_id)
        .context("The project was closed")
}

mod view;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gizmo::{
        GizmoSurface, Host, Navigate, Tool, ViewFrame,
        text::{TextEvent, TextInput},
    };
    use gpui::{AppContext as _, Bounds, ParentElement as _, Pixels};
    use pm_kernel::{KernelActor, KernelConfig};
    use std::cell::{Cell, RefCell};

    #[derive(Default)]
    struct LifecycleInput {
        value: RefCell<String>,
        events: RefCell<Vec<TextEvent>>,
        wake: RefCell<Option<Rc<dyn Fn()>>>,
        focused: Cell<bool>,
    }

    impl LifecycleInput {
        fn send(&self, event: TextEvent) {
            self.events.borrow_mut().push(event);
            if let Some(wake) = self.wake.borrow().clone() {
                wake();
            }
        }
        fn type_text(&self, text: &str) {
            self.value.borrow_mut().push_str(text);
            self.send(TextEvent::Changed(self.value.borrow().clone()));
        }
        fn key(&self, key: &'static str) {
            self.send(TextEvent::Key(key));
        }
    }

    impl TextInput for LifecycleInput {
        fn value(&self) -> String {
            self.value.borrow().clone()
        }
        fn selection(&self) -> (usize, usize) {
            (0, 0)
        }
        fn set_selection(&self, _: usize, _: usize) {}
        fn replace_value(&self, value: &str) {
            *self.value.borrow_mut() = value.into();
        }
        fn composing(&self) -> bool {
            false
        }
        fn focused(&self) -> bool {
            self.focused.get()
        }
        fn focus(&self) {
            self.focused.set(true);
        }
        fn set_font(&self, _: &str, _: f64) {}
        fn misspelled(&self) -> Vec<(usize, usize)> {
            Vec::new()
        }
        fn context_menu(&self, _: (usize, usize)) {}
        fn place(&self, _: Bounds<Pixels>, _: Bounds<Pixels>) {}
        fn stage_caret(&self, _: Option<(Bounds<Pixels>, Bounds<Pixels>)>) {}
        fn stage_input_rect(&self, _: Option<Bounds<Pixels>>) {}
        fn marked_range(&self) -> Option<(usize, usize)> {
            None
        }
        fn take_events(&self) -> Vec<TextEvent> {
            std::mem::take(&mut *self.events.borrow_mut())
        }
        fn on_event(&self, wake: Rc<dyn Fn()>) {
            *self.wake.borrow_mut() = Some(wake);
        }
        fn take_pending(&self) {}
    }

    #[derive(Default)]
    struct LifecycleHost {
        input: RefCell<Option<Rc<LifecycleInput>>>,
        commands: RefCell<Vec<String>>,
    }

    impl Host for LifecycleHost {
        fn time(&self, _: &App) -> f64 {
            0.
        }
        fn playing(&self, _: &App) -> bool {
            false
        }
        fn frame(&self, _: Bounds<Pixels>, _: &App) -> Option<ViewFrame> {
            None
        }
        fn tool(&self, _: &App) -> Tool {
            Tool::Text
        }
        fn overlay(
            &self,
            _: Vec<pm_engine_service::OverlayLine>,
            _: Option<crate::gizmo_layer::Placement>,
            _: &mut App,
        ) {
        }
        fn navigate(&self, _: Navigate, _: &mut App) {}
        fn layer_menu(&self, _: Option<String>, _: &mut Window, _: &mut App) {}
        fn report(&self, _: String, _: &mut App) {}
        fn command(&self, name: &str, _: &mut App) {
            self.commands.borrow_mut().push(name.into());
        }
        fn text_input(
            &self,
            initial: &str,
            _: &mut Window,
            _: &mut App,
        ) -> Option<Rc<dyn TextInput>> {
            let input = Rc::new(LifecycleInput::default());
            *input.value.borrow_mut() = initial.into();
            *self.input.borrow_mut() = Some(input.clone());
            Some(input)
        }
    }

    #[test]
    fn failed_attachment_clears_reservations_and_rejects_opens() {
        let attachment = EditorAttachment::Failed("profile is unavailable".into());
        let mut queued = Some(SessionSource::New(project::new_project()));
        let mut opening = true;
        let mut opening_project = Some(project::ProjectIdentity::Library("project".into()));
        assert_eq!(
            clear_failed_open(&attachment, &mut queued, &mut opening, &mut opening_project),
            Some("profile is unavailable".into())
        );
        assert!(queued.is_none());
        assert!(!opening);
        assert!(opening_project.is_none());
        assert_eq!(
            clear_failed_open(
                &EditorAttachment::Ready,
                &mut queued,
                &mut opening,
                &mut opening_project,
            ),
            None
        );
    }

    struct LinuxMenuRoot {
        bar: Entity<pm_shell::linux::MenuBar>,
    }

    impl gpui::Render for LinuxMenuRoot {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            gpui::div().child(self.bar.clone())
        }
    }

    fn copied_layers_fixture() -> Arc<crate::layer_commands::CopiedLayers> {
        let (_actor, published) = layer_selection_fixture(&["front"]);
        let (copied, _) =
            crate::layer_commands::copy_layers(&published, None, false, &BTreeMap::new())
                .expect("the fixture layer copies");
        Arc::new(copied)
    }

    #[test]
    fn clipboard_ownership_and_generation_gate_the_stored_layer_payload() {
        let stored = LinuxClipboard::Layers(copied_layers_fixture());
        assert!(matches!(
            current_clipboard_payload(stored.clone(), true, 7, 7),
            LinuxClipboard::Layers(_)
        ));
        assert!(matches!(
            current_clipboard_payload(stored.clone(), false, 7, 7),
            LinuxClipboard::Empty
        ));
        assert!(matches!(
            current_clipboard_payload(stored, true, 7, 8),
            LinuxClipboard::Empty
        ));
    }

    fn layer_selection_fixture(selected: &[&str]) -> (pm_kernel::KernelActor, Arc<Published>) {
        let actor = pm_kernel::KernelActor::spawn(KernelConfig::default());
        let kernel = actor.handle();
        let mut commands = Vec::new();
        for (index, id) in ["back", "front"].into_iter().enumerate() {
            let (_, pm_kernel::Command::Layer(pm_kernel::LayerCommand::Add(mut add))) =
                project::add_layer("solid", Some(id.into()), 0., Some(5.), Default::default())
            else {
                unreachable!()
            };
            add.id = id.into();
            add.index = Some(index);
            commands.push(pm_kernel::LayerCommand::Add(add).into());
        }
        let mut store = pm_kernel::DocumentStore::new_untitled(project::new_project());
        store
            .transact("Fixture", pm_kernel::Origin::Interface, &commands)
            .unwrap();
        let fixture = store.root().unwrap().to_value();
        kernel
            .open("layer-selection", pm_kernel::OpenSource::Untitled(fixture))
            .wait()
            .unwrap()
            .unwrap();
        if !selected.is_empty() {
            kernel
                .call(
                    "layer-selection",
                    Request::new(
                        Caller::native(),
                        SelectionCall::Layers {
                            ids: selected.iter().map(|id| (*id).to_owned()).collect(),
                            add: false,
                        },
                    ),
                )
                .wait()
                .unwrap()
                .unwrap();
        }
        (actor, kernel.published("layer-selection").unwrap())
    }

    #[test]
    fn linux_layer_navigation_routes_to_shared_selection_plans() {
        for (command, selected, expected) in [
            ("selectNextLayer", vec!["back"], vec!["front"]),
            ("selectPreviousLayer", vec!["front"], vec!["back"]),
        ] {
            let (_actor, published) = layer_selection_fixture(&selected);
            let Some(crate::layer_commands::Route::Plan(name)) =
                crate::layer_commands::route(command, &[])
            else {
                panic!("{command} did not route to a shared plan")
            };
            assert_eq!(name, command);
            let plan = crate::layer_commands::command_plan(name, &[], &published, 0.)
                .unwrap_or_else(|| panic!("{command} had no plan"));
            let request = layer_plan_request(&plan, &published)
                .unwrap_or_else(|| panic!("{command} had no kernel request"));
            assert_eq!(request.expected_document, Some(published.snapshot.doc_id));
            let Call::Selection(SelectionCall::User(inner)) = request.call else {
                panic!("{command} did not become a user selection")
            };
            let SelectionCall::Layers { ids, add: false } = *inner else {
                panic!("{command} did not select layers")
            };
            assert_eq!(ids, expected, "{command}");
        }
    }

    #[test]
    fn delete_and_split_route_to_the_shared_timeline() {
        for command in ["delete", "split"] {
            assert!(matches!(
                crate::layer_commands::route(command, &[]),
                Some(crate::layer_commands::Route::Timeline { .. })
            ));
        }
    }

    #[test]
    fn simple_editor_delete_and_split_fallbacks_keep_their_kernel_commands() {
        let delete = delete_selection_command(vec!["layer".into()], 2.);
        assert!(matches!(
            delete,
            Command::Layer(pm_kernel::LayerCommand::DeleteAt { ref layer_ids, time })
            if layer_ids.as_slice() == ["layer"] && time == 2.
        ));

        let (split, select) = split_selection_command(vec!["layer".into()], 2.);
        let Command::Timing(pm_kernel::TimingCommand::Split {
            layer_ids,
            time,
            new_ids,
        }) = split
        else {
            panic!("split fallback did not split timing")
        };
        assert_eq!(layer_ids, vec!["layer".to_string()]);
        assert_eq!(time, 2.);
        assert_eq!(new_ids.len(), 1);
        assert_eq!(select.as_ref(), new_ids.first());
    }

    #[test]
    fn asynchronous_plans_keep_their_source_revision_and_reject_later_publications() {
        let (actor, published) = layer_selection_fixture(&["back"]);
        let kernel = actor.handle();
        let source = PlanSource::capture(&published);
        let plan = crate::layer_commands::command_plan(
            "nudgeSelection",
            &[serde_json::json!(1.0), serde_json::json!(0.0)],
            &published,
            0.,
        )
        .expect("nudge plan");
        let request = layer_plan_request(&plan, &source.published).expect("kernel request");
        let Call::Transact {
            expected_revision, ..
        } = &request.call
        else {
            panic!("nudge did not become a transaction")
        };
        assert_eq!(*expected_revision, Some(published.revision()));

        let (_, extra) = project::add_layer("solid", None, 0., None, Default::default());
        kernel
            .call(
                "layer-selection",
                project::transaction(&published, "Intervening edit", vec![extra]),
            )
            .wait()
            .unwrap()
            .unwrap();
        let moved = kernel.published("layer-selection").unwrap();
        assert!(moved.revision() > source.revision);
        assert!(!source.current(&moved));

        let ack = kernel
            .call("layer-selection", request)
            .wait()
            .unwrap()
            .unwrap();
        assert!(matches!(
            ack.reply,
            Reply::Throw(pm_kernel::KernelError::Transaction(
                pm_kernel::TransactionError::Stale { .. }
            ))
        ));
    }

    #[test]
    fn stale_new_text_replans_against_the_latest_publication_and_succeeds() {
        let (actor, published) = layer_selection_fixture(&[]);
        let kernel = actor.handle();
        let source = PlanSource::capture(&published);
        let intent = LayerCommandIntent::capture("newText", &[], 0., &source);
        let first_plan = crate::layer_commands::command_plan("newText", &[], &published, 0.)
            .expect("initial New Text plan");
        let first_request = layer_plan_request(&first_plan, &published).expect("initial request");

        let (_, extra) = project::add_layer("solid", None, 0., None, Default::default());
        kernel
            .call(
                "layer-selection",
                project::transaction(&published, "Intervening edit", vec![extra]),
            )
            .wait()
            .unwrap()
            .unwrap();
        let latest = kernel.published("layer-selection").unwrap();
        assert!(!source.current(&latest));
        assert!(intent.same_destination(&latest));

        let stale = kernel
            .call("layer-selection", first_request)
            .wait()
            .unwrap()
            .unwrap();
        assert!(matches!(
            stale.reply,
            Reply::Throw(pm_kernel::KernelError::Transaction(
                pm_kernel::TransactionError::Stale { .. }
            ))
        ));

        let retry_plan = crate::layer_commands::command_plan("newText", &[], &latest, 0.)
            .expect("replanned New Text");
        let retry = layer_plan_request(&retry_plan, &latest).expect("retry request");
        let before = latest.revision();
        let ack = kernel
            .call("layer-selection", retry)
            .wait()
            .unwrap()
            .unwrap();
        assert!(!matches!(ack.reply, Reply::Throw(_)));
        let after = kernel.published("layer-selection").unwrap();
        assert!(after.revision() > before);
        assert!(
            pm_kernel::model::list_layers(after.snapshot.root().unwrap(), None)
                .iter()
                .any(|layer| layer.kind == "text")
        );
        actor.shutdown();
    }

    #[test]
    fn a_changed_command_destination_is_not_replanned() {
        let (_actor, published) = layer_selection_fixture(&[]);
        let source = PlanSource::capture(&published);
        let mut intent = LayerCommandIntent::capture("newText", &[], 0., &source);
        assert!(intent.same_destination(&published));
        intent.composition = Some("other-composition".into());
        assert!(!intent.same_destination(&published));
        intent.composition = source.composition.clone();
        intent.document += 1;
        assert!(!intent.same_destination(&published));
    }

    #[test]
    fn queued_nudges_coalesce_into_one_accumulated_delta() {
        fn input(x: f64, y: f64, time: f64) -> NudgeInput {
            NudgeInput {
                args: vec![serde_json::json!(x), serde_json::json!(y)],
                time,
            }
        }
        let mut queue = VecDeque::new();
        for index in 0..128 {
            coalesce_nudge(&mut queue, input(1., -2., index as f64));
        }
        assert_eq!(queue.len(), 1);
        let merged = queue.pop_front().unwrap();
        assert_eq!(merged.args[0].as_f64(), Some(128.));
        assert_eq!(merged.args[1].as_f64(), Some(-256.));
        assert_eq!(merged.time, 127.);
    }

    #[test]
    fn nudge_squash_waits_for_the_final_write_queue_and_mark() {
        assert!(nudge_close_ready(true, false, false, false, true));
        for (active, busy, queued, mark) in [
            (true, false, false, true),
            (false, true, false, true),
            (false, false, true, true),
            (false, false, false, false),
        ] {
            assert!(!nudge_close_ready(true, active, busy, queued, mark));
        }
        assert!(!nudge_close_ready(false, false, false, false, true));
    }

    #[test]
    fn adoption_ends_a_nudge_burst_only_for_context_or_selection_changes() {
        assert!(end_nudge_burst_for_adoption(true, false, false));
        assert!(end_nudge_burst_for_adoption(true, true, true));
        assert!(!end_nudge_burst_for_adoption(true, true, false));
        assert!(!end_nudge_burst_for_adoption(false, false, true));
    }

    #[test]
    fn layer_clipboard_metadata_round_trips_without_the_real_clipboard() {
        let copied = copied_layers_fixture();
        let encoded = crate::layer_commands::encode_layers_clipboard(&copied).unwrap();
        let metadata = layers_clipboard_metadata(&encoded);
        let item = gpui::ClipboardItem::new_string_with_metadata("Layer".into(), metadata);
        let payload = clipboard_metadata(&item).and_then(layers_clipboard_payload);
        assert_eq!(payload, Some(encoded.as_str()));
        let decoded = crate::layer_commands::decode_layers_clipboard(payload.unwrap()).unwrap();
        let mut recoded: serde_json::Value = serde_json::from_str(
            &crate::layer_commands::encode_layers_clipboard(&decoded).unwrap(),
        )
        .unwrap();
        let mut original: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        original["payload"]["document"] = recoded["payload"]["document"].clone();
        assert_eq!(recoded, original);
        assert_eq!(recoded["payload"]["document"], serde_json::json!(0));
        assert_eq!(layers_clipboard_payload(LAYERS_CLIPBOARD_METADATA), None);
    }

    #[test]
    fn paste_availability_follows_clipboard_ownership_and_generation() {
        let stored = LinuxClipboard::Layers(copied_layers_fixture());
        assert!(paste_availability(stored.clone(), true, 7, 7));
        assert!(!paste_availability(stored.clone(), false, 7, 7));
        assert!(!paste_availability(stored, true, 7, 8));
        assert!(!paste_availability(LinuxClipboard::Empty, true, 7, 7));
    }

    #[test]
    fn clipboard_availability_cache_throttles_probes_and_invalidates_generations() {
        let start = Instant::now();
        let mut cache = ClipboardAvailability::default();
        let serial = begin_clipboard_probe(&mut cache, 7, start, Duration::from_millis(100))
            .expect("the first probe starts");
        assert_eq!(
            begin_clipboard_probe(&mut cache, 7, start, Duration::from_millis(100)),
            None,
            "an active probe is not duplicated"
        );
        assert!(finish_clipboard_probe(&mut cache, serial, 7, true));
        assert!(cached_structured_clipboard(cache, 7));
        assert!(
            !cached_structured_clipboard(cache, 8),
            "a later write by this process invalidates the cached answer"
        );
        assert!(!finish_clipboard_probe(&mut cache, serial, 7, true));

        let later = start + Duration::from_millis(100);
        let serial = begin_clipboard_probe(&mut cache, 8, later, Duration::from_millis(100))
            .expect("the refresh interval starts another probe");
        assert!(finish_clipboard_probe(&mut cache, serial, 8, false));
        assert!(
            !cached_structured_clipboard(cache, 8),
            "a foreign unstructured write invalidates structured paste"
        );
    }

    #[test]
    fn keyframe_clipboard_metadata_is_validated_before_structured_paste() {
        let key = pm_model::json::parse(r#"{"t":1.25,"v":80}"#).unwrap();
        let tracks = vec![pm_panel_timeline::ClipboardTrack {
            layer_id: "L1".into(),
            channel: "transform.opacity".into(),
            keys: vec![pm_kernel::commands::keyframes::CopiedKey { at: 0., key }],
        }];
        let encoded = crate::layer_commands::encode_keys_clipboard(&tracks).unwrap();
        let metadata = keys_clipboard_metadata(&encoded);
        let item = gpui::ClipboardItem::new_string_with_metadata(
            "Powermove keyframes".into(),
            metadata.clone(),
        );
        assert_eq!(
            clipboard_metadata(&item).and_then(structured_clipboard_payload),
            Some((StructuredClipboardKind::Keys, encoded.as_str()))
        );
        assert_eq!(
            crate::layer_commands::decode_keys_clipboard(&encoded).unwrap(),
            tracks
        );
        let malformed = metadata.replacen("\"version\":1", "\"version\":2", 1);
        assert_eq!(
            structured_clipboard_payload(&malformed),
            None,
            "wrong-version envelopes are ignored"
        );
        let oversized = format!(
            "{KEYS_CLIPBOARD_METADATA}\n{}",
            " ".repeat(crate::layer_commands::STRUCTURED_CLIPBOARD_LIMIT + 1)
        );
        assert_eq!(structured_clipboard_payload(&oversized), None);
    }

    #[gpui::test]
    fn clipboard_probe_reads_time_out_instead_of_waiting_forever(cx: &mut gpui::TestAppContext) {
        let executor = cx.executor();
        let pending = executor.spawn(async move {
            std::future::pending::<Result<Option<gpui::ClipboardItem>, gpui::ClipboardReadError>>()
                .await
        });
        let timeout_executor = executor.clone();
        let probe = executor.spawn(async move {
            pending
                .with_timeout(Duration::from_millis(20), &timeout_executor)
                .await
        });
        cx.executor().advance_clock(Duration::from_millis(21));
        cx.run_until_parked();
        assert!(probe.is_ready());
        assert!(pollster::block_on(probe).is_err());
    }

    #[gpui::test]
    fn a_menu_render_never_calls_the_synchronous_clipboard_probe(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        crate::platform::linux::SYNC_CLIPBOARD_PROBES.store(0, std::sync::atomic::Ordering::SeqCst);
        if let Ok(mut cache) = CLIPBOARD_AVAILABILITY.lock() {
            *cache = ClipboardAvailability::default();
        }
        if let Ok(mut clipboard) = CLIPBOARD.lock() {
            *clipboard = (LinuxClipboard::Empty, 0);
        }
        let bar = cx.new(|_| {
            pm_shell::linux::MenuBar::new(
                |item, app| {
                    if matches!(item.command.as_str(), "pasteLayers" | "contextPaste") {
                        paste_clipboard_available(app)
                    } else {
                        true
                    }
                },
                |_, _, _| {},
            )
        });
        let root_bar = bar.clone();
        let (_window, vcx) = cx.add_window_view(move |_, _| LinuxMenuRoot { bar: root_bar });
        let mut vcx = vcx.clone();
        vcx.simulate_resize(gpui::size(gpui::px(900.), gpui::px(640.)));
        let paste_menu = pm_shell::menu::menus()
            .iter()
            .position(|(_, items)| {
                items
                    .iter()
                    .any(|item| matches!(item.command.as_str(), "pasteLayers" | "contextPaste"))
            })
            .expect("the desktop menu has a paste menu");
        vcx.update(|_, cx| {
            bar.update(cx, |bar, cx| bar.open_menu(paste_menu, cx));
        });
        vcx.run_until_parked();
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
        assert_eq!(
            crate::platform::linux::SYNC_CLIPBOARD_PROBES.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "menu availability used only the cached asynchronous clipboard probe"
        );
    }

    #[gpui::test]
    fn every_clipboard_write_advances_its_generation(cx: &mut gpui::TestAppContext) {
        cx.update(|app| {
            let first = app.clipboard_write_generation();
            app.write_to_clipboard(gpui::ClipboardItem::new_string("layer".into()));
            let payload = app.clipboard_write_generation();
            assert_eq!(payload, first + 1);
            app.write_to_clipboard(gpui::ClipboardItem::new_string("plain text".into()));
            assert_eq!(app.clipboard_write_generation(), payload + 1);
        });
    }

    #[test]
    fn group_selection_expands_to_nested_descendants() {
        fn info(id: &str, group: Option<&str>) -> pm_kernel::model::LayerInfo {
            pm_kernel::model::LayerInfo {
                id: id.into(),
                name: id.into(),
                kind: if group.is_none() { "group" } else { "solid" }.into(),
                parent: None,
                group: group.map(str::to_owned),
                in_time: 0.,
                out_time: 1.,
                locked: false,
                effectively_locked: false,
                visible: true,
                solo: false,
                shy: false,
                index: 0,
            }
        }
        let layers = vec![
            info("group", None),
            info("child", Some("group")),
            info("inner", Some("child")),
            info("grandchild", Some("inner")),
            info("outside", None),
        ];
        let expanded = crate::layer_placement::expanded_layer_selection(&layers, ["group"]);
        for id in ["group", "child", "inner", "grandchild"] {
            assert!(expanded.contains(id), "missing {id}");
        }
        assert!(!expanded.contains("outside"));
    }

    struct TestCanvasRoot(Entity<viewer::Canvas>);

    impl gpui::Render for TestCanvasRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            self.0.clone()
        }
    }

    struct EditorWindowRoot(Entity<Editor>);

    impl gpui::Render for EditorWindowRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            self.0.clone()
        }
    }

    pub(super) struct OpenedEditor {
        pub(super) actor: KernelActor,
        pub(super) kernel: KernelHandle,
        pub(super) session: SessionHandle,
        pub(super) editor: Entity<Editor>,
        pub(super) profile: PathBuf,
        pub(super) fonts: pm_render::text::host::RenderFonts,
        pub(super) audio: audio::Audio,
        _temporary: tempfile::TempDir,
    }

    pub(super) fn opened_editor(cx: &mut gpui::TestAppContext) -> OpenedEditor {
        cx.executor().allow_parking();
        let temporary = tempfile::tempdir().unwrap();
        let profile = temporary.path().join("profile");
        let actor = KernelActor::spawn(Default::default());
        let kernel = actor.handle();
        project::attachment(&kernel, &profile).wait().unwrap();
        let (session, published, _) = pollster::block_on(project::open(
            &kernel,
            &profile,
            SessionSource::New(project::new_project()),
        ))
        .unwrap();
        let fonts = pm_render::text::host::RenderFonts::new(pm_text::host::FontBroker::new());
        let audio = audio::Audio::new().unwrap();
        let editor = cx.new(|cx| {
            Editor::new(
                kernel.clone(),
                profile.clone(),
                fonts.clone(),
                audio.clone(),
                cx,
            )
        });
        cx.update(|cx| {
            editor.update(cx, |editor, cx| {
                editor.ready = true;
                editor.attachment = EditorAttachment::Ready;
                editor.session = Some(session.clone());
                editor.adopt(published, cx);
            });
        });
        OpenedEditor {
            actor,
            kernel,
            session,
            editor,
            profile,
            fonts,
            audio,
            _temporary: temporary,
        }
    }

    fn real_text_canvas(
        fixture: &OpenedEditor,
        cx: &mut gpui::TestAppContext,
    ) -> (Entity<GizmoSurface>, Entity<viewer::Canvas>) {
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                let gizmo = viewer::mount_test_real_canvas(editor, cx);
                let canvas = editor.viewer.canvas.clone().expect("viewer canvas");
                (gizmo, canvas)
            })
        })
    }

    fn layer_count(kernel: &KernelHandle, project: &str) -> usize {
        kernel
            .published(project)
            .map(|published| {
                published
                    .snapshot
                    .root()
                    .map(|root| pm_kernel::model::list_layers(root, None).len())
                    .unwrap_or(0)
            })
            .unwrap_or(0)
    }

    fn captions_document(fixture: &OpenedEditor) -> Option<crate::captions_panel::Doc> {
        fixture
            .kernel
            .published(&fixture.session.project)
            .and_then(|published| crate::captions_panel::read(&published))
    }

    fn refresh_editor(fixture: &OpenedEditor, cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| editor.refresh(cx));
        });
    }

    fn wait_for_kernel_edit(
        fixture: &OpenedEditor,
        cx: &mut gpui::TestAppContext,
        mut ready: impl FnMut() -> bool,
        failure: &str,
    ) {
        let events = fixture.kernel.subscribe();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            cx.run_until_parked();
            refresh_editor(fixture, cx);
            if ready() {
                let barrier = fixture.kernel.call_blocking(
                    &fixture.session.project,
                    pm_kernel::Request::new(
                        pm_kernel::Caller::native(),
                        pm_kernel::Call::QueryTx {
                            txid: pm_kernel::TxId {
                                realm: u32::MAX,
                                generation: u32::MAX,
                                txid: u64::MAX,
                            },
                        },
                    ),
                );
                assert!(barrier.is_ok(), "the kernel barrier failed: {barrier:?}");
                cx.run_until_parked();
                refresh_editor(fixture, cx);
                assert!(ready(), "{failure}");
                return;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                panic!("{failure}");
            };
            match events.recv_timeout(remaining) {
                Ok(pm_kernel::KernelEvent::Published { project, .. })
                    if project == fixture.session.project => {}
                Ok(_) => {}
                Err(_) => panic!("{failure}"),
            }
        }
    }

    fn wait_for_captions(
        fixture: &OpenedEditor,
        cx: &mut gpui::TestAppContext,
        ready: impl Fn(&crate::captions_panel::Doc) -> bool,
    ) -> crate::captions_panel::Doc {
        let mut current = None;
        wait_for_kernel_edit(
            fixture,
            cx,
            || {
                current = captions_document(fixture);
                current.as_ref().is_some_and(|doc| ready(doc))
            },
            "the captions kernel edit did not publish",
        );
        current.expect("the ready captions document was just read")
    }

    fn wait_for_caption_layer_selection(
        fixture: &OpenedEditor,
        cx: &mut gpui::TestAppContext,
        layer: &str,
    ) {
        wait_for_kernel_edit(
            fixture,
            cx,
            || {
                fixture
                    .kernel
                    .published(&fixture.session.project)
                    .is_some_and(|published| published.selection.layers() == [layer])
            },
            "the captions layer selection did not publish",
        );
    }

    fn write_captions(fixture: &OpenedEditor, name: &str, text: &str) -> std::path::PathBuf {
        let path = fixture._temporary.path().join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    fn import_test_captions(
        fixture: &OpenedEditor,
        cx: &mut gpui::TestAppContext,
        name: &str,
        at: f64,
    ) -> crate::captions_panel::Doc {
        let path = write_captions(
            fixture,
            name,
            "1\n00:00:00,500 --> 00:00:02,000\nOriginal caption\n\n",
        );
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                editor.import_caption_file(path, at, cx);
            });
        });
        wait_for_captions(fixture, cx, |doc| {
            doc.layers.len() == 1 && doc.layers[0].cues.len() == 1
        })
    }

    #[gpui::test]
    fn dropped_caption_file_imports_through_the_file_drop_lease(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        let root = fixture._temporary.path().join("incoming-captions");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("dropped.srt");
        std::fs::write(
            &path,
            "1\n00:00:00,000 --> 00:00:01,250\nDropped caption\n\n",
        )
        .unwrap();
        let second = root.join("dropped.vtt");
        std::fs::write(
            &second,
            "WEBVTT\n\n00:00.000 --> 00:01.250\nSecond dropped caption\n\n",
        )
        .unwrap();
        let owner = crate::seams::file_drop::publish_materialized(
            root.clone(),
            vec![path.clone(), second.clone()],
        )
        .unwrap();
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                editor.import_caption_files(vec![path.clone(), second.clone()], 0.75, cx);
            });
        });
        drop(owner);

        let doc = wait_for_captions(&fixture, cx, |doc| {
            doc.layers.len() == 2 && doc.layers.iter().all(|layer| layer.cues.len() == 1)
        });
        assert!(
            doc.layers
                .iter()
                .any(|layer| layer.cues[0].text == "Dropped caption")
        );
        assert!(
            doc.layers
                .iter()
                .any(|layer| layer.cues[0].text == "Second dropped caption")
        );
        assert!(doc.layers.iter().all(|layer| layer.from == 0.75));
        assert!(
            !path.exists() && !second.exists(),
            "the unretained materialized drops were cleaned up"
        );
        fixture.actor.shutdown();
    }

    /// Fake transcripts are process-global test state, so every Generate
    /// Captions test runs one at a time.
    fn captions_test_lock() -> &'static std::sync::Mutex<()> {
        super::caption_tasks::test_lock()
    }

    /// A linked video clip named "Interview" in the test project, selected:
    /// the captionable target every Generate Captions test starts from.
    fn captionable_clip(fixture: &OpenedEditor, file: &str) -> std::path::PathBuf {
        use pm_kernel::commands::media::CopiedMedia;
        use pm_kernel::project_io::{MediaEntry, MediaSource};

        let media_path = fixture._temporary.path().join(file);
        std::fs::write(&media_path, b"not really audio, but a linked fixture").unwrap();
        let length = std::fs::metadata(&media_path).unwrap().len();
        let asset_id = "speech-asset";
        let layer_id = "speech-layer";
        let entry = MediaEntry {
            id: asset_id.into(),
            media_type: "video/mp4".into(),
            revision: "fixture".into(),
            source: MediaSource::File {
                path: media_path.clone(),
                length,
                sha256: None,
            },
        };
        let asset = serde_json::json!({
            "name":"Fake speech","kind":"video","duration":4.0,"format":"mp4"
        });
        let asset = pm_model::json::parse(&asset.to_string()).unwrap();
        let (_, pm_kernel::Command::Layer(pm_kernel::LayerCommand::Add(mut add))) =
            project::add_layer(
                "video",
                Some(layer_id.into()),
                0.,
                Some(4.),
                Default::default(),
            )
        else {
            unreachable!()
        };
        add.id = layer_id.into();
        add.name = Some("Interview".into());
        add.content =
            match pm_model::json::parse(&format!(r#"{{"asset":"{asset_id}","trim":0,"speed":1}}"#))
                .unwrap()
            {
                pm_model::Value::Object(map) => map,
                _ => unreachable!(),
            };
        let commands = vec![
            pm_kernel::MediaCommand::AddCopy {
                asset_id: asset_id.into(),
                asset,
                media: Some(CopiedMedia(std::sync::Arc::new(entry))),
                originals: vec![],
            }
            .into(),
            pm_kernel::LayerCommand::Add(add).into(),
        ];
        let ack = fixture.kernel.call_blocking(
            &fixture.session.project,
            Request::new(
                Caller::native(),
                Call::Transact {
                    label: Some("Fixture media".into()),
                    expected_revision: None,
                    body: pm_kernel::WriteBody::Commands(commands),
                },
            ),
        );
        assert!(ack.is_ok(), "fixture media transaction failed: {ack:?}");
        assert!(
            fixture
                .kernel
                .call_blocking(
                    &fixture.session.project,
                    Request::new(
                        Caller::native(),
                        SelectionCall::Layers {
                            ids: vec![layer_id.into()],
                            add: false,
                        },
                    ),
                )
                .is_ok()
        );
        media_path
    }

    /// Without a runtime the captionable selection is told the truth, and
    /// without a model the model sheet or its store-less refusal appears:
    /// never a silent no-op, never a pretended caption layer.
    #[gpui::test]
    fn generate_captions_refuses_truthfully_without_runtime_or_model(
        cx: &mut gpui::TestAppContext,
    ) {
        let _serial = captions_test_lock().lock().unwrap();
        let fixture = opened_editor(cx);
        super::caption_tasks::reset_for_tests();
        captionable_clip(&fixture, "no-runtime-speech.wav");
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                editor.refresh(cx);
                editor.generate_captions(None, cx);
            });
        });
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, _cx| {
                if !crate::transcription::runtime_available() {
                    assert_eq!(
                        editor.status,
                        "Captions can’t be generated: the transcription runtime is missing."
                    );
                } else {
                    // No store is installed in this test process, so the
                    // missing store/model refuses visibly rather than no-oping.
                    assert_eq!(editor.status, "Transcription isn’t available here.");
                }
            });
        });
        assert!(
            super::caption_tasks::tasks()
                .lock()
                .unwrap()
                .all()
                .is_empty(),
            "a refused generation starts no background task"
        );
        fixture.actor.shutdown();
    }

    /// A path-keyed fake speech runtime drives the Linux Generate Captions
    /// flow end to end: target selection, source/composition word mapping,
    /// Background Tasks completion and one kernel captions layer write.
    #[gpui::test]
    fn generate_captions_fake_runtime_writes_a_kernel_layer(cx: &mut gpui::TestAppContext) {
        use pm_transcribe::pipeline::{Segment, Word};

        let _serial = captions_test_lock().lock().unwrap();
        let fixture = opened_editor(cx);
        super::caption_tasks::reset_for_tests();
        let media_path = captionable_clip(&fixture, "fake-speech.wav");
        crate::transcription::install_fake_transcript(
            &media_path,
            crate::transcription::Transcript {
                model_id: "fake".into(),
                language: Some("en".into()),
                duration: 2.,
                timing: "word".into(),
                segments: vec![Segment {
                    text: "hello captions".into(),
                    start: 0.,
                    end: 1.,
                    words: vec![
                        Word {
                            text: "hello".into(),
                            start: 0.,
                            end: 0.45,
                            confidence: None,
                        },
                        Word {
                            text: "captions".into(),
                            start: 0.5,
                            end: 1.,
                            confidence: None,
                        },
                    ],
                }],
            },
        );
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                editor.refresh(cx);
                editor.generate_captions(None, cx);
            });
        });
        let doc = wait_for_captions(&fixture, cx, |doc| {
            doc.layers.iter().any(|layer| {
                layer
                    .cues
                    .iter()
                    .any(|cue| cue.text.contains("hello captions"))
            })
        });
        let layer = doc
            .layers
            .iter()
            .find(|layer| {
                layer
                    .cues
                    .iter()
                    .any(|cue| cue.text.contains("hello captions"))
            })
            .unwrap();
        let published = fixture
            .kernel
            .published(&fixture.session.project)
            .expect("captioned project publication");
        let document = pm_model::json::to_canonical_string(
            &published.snapshot.root().expect("document root").to_value(),
        );
        assert!(document.contains("Interview Captions"), "{document}");
        assert!(document.contains("\"en\""), "{document}");
        let text: Vec<_> = layer.cues.iter().map(|cue| cue.text.as_str()).collect();
        assert_eq!(text, ["hello captions"]);
        let row = super::caption_tasks::tasks()
            .lock()
            .unwrap()
            .all()
            .into_iter()
            .find(|task| task.title.contains("Interview"))
            .expect("the captions background task row was projected");
        assert_eq!(row.state, pm_promedia::tasks::TaskState::Completed);
        crate::transcription::remove_fake_transcript(&media_path);
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn caption_text_and_timing_edits_write_kernel_cues(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        let doc = import_test_captions(&fixture, cx, "edit-me.srt", 1.0);
        let layer = doc.layers[0].clone();
        let cue = layer.cues[0].clone();
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                editor.captions_select(
                    layer.clone(),
                    &cue.id,
                    pm_services::surfaces::captions::SelectionMode::Replace,
                    cx,
                );
            });
        });
        wait_for_caption_layer_selection(&fixture, cx, &layer.id);

        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                editor.begin_caption_edit(&layer, &cue.id, cx);
            });
        });
        let view = cx.update(|cx| {
            fixture
                .editor
                .update(cx, |editor, _| editor.caption_editing_view_for_test())
        });
        let view = view.expect("the caption composer opened");
        cx.update(|cx| {
            view.update(cx, |field, cx| field.set_value("Edited caption", cx));
            fixture.editor.update(cx, |editor, cx| {
                editor.finish_caption_composer(true, cx);
            });
        });
        let doc = wait_for_captions(&fixture, cx, |doc| {
            doc.layers
                .first()
                .and_then(|layer| layer.cues.first())
                .is_some_and(|cue| cue.text == "Edited caption")
        });
        let layer = doc.layers[0].clone();
        let cue = layer.cues[0].clone();

        let (start, end) = cx.update(|cx| {
            fixture
                .editor
                .update(cx, |editor, cx| editor.timing_editor(&layer, &cue, cx))
        });
        cx.update(|cx| {
            start.update(cx, |field, cx| field.set_value("2.25", cx));
            end.update(cx, |field, cx| field.set_value("4.00", cx));
            fixture.editor.update(cx, |editor, cx| {
                editor.commit_caption_timing(cx);
            });
        });
        let doc = wait_for_captions(&fixture, cx, |doc| {
            doc.layers
                .first()
                .and_then(|layer| layer.cues.first())
                .is_some_and(|cue| {
                    (cue.start - 1.25).abs() < 0.001 && (cue.end - 3.0).abs() < 0.001
                })
        });
        assert_eq!(doc.layers[0].cues[0].text, "Edited caption");

        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                editor.history(false, cx);
            });
        });
        let doc = wait_for_captions(&fixture, cx, |doc| {
            doc.layers
                .first()
                .and_then(|layer| layer.cues.first())
                .is_some_and(|cue| (cue.start - 0.5).abs() < 0.001 && (cue.end - 2.0).abs() < 0.001)
        });
        let layer = doc.layers[0].clone();
        let cue = layer.cues[0].clone();
        let (start, end) = cx.update(|cx| {
            fixture
                .editor
                .update(cx, |editor, cx| editor.timing_editor(&layer, &cue, cx))
        });
        cx.update(|cx| {
            assert_eq!(start.read(cx).editing_text(), "1.500");
            assert_eq!(end.read(cx).editing_text(), "3.000");
        });
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn caption_add_split_and_delete_reach_the_kernel(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        let doc = import_test_captions(&fixture, cx, "edit-ops.srt", 1.0);
        let layer = doc.layers[0].clone();
        let first = layer.cues[0].id.clone();

        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                editor.time = 5.0;
                editor.add_caption(cx);
            });
        });
        wait_for_captions(&fixture, cx, |doc| {
            doc.layers.len() == 1 && doc.layers[0].cues.len() == 2
        });

        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                editor.captions_select(
                    layer.clone(),
                    &first,
                    pm_services::surfaces::captions::SelectionMode::Replace,
                    cx,
                );
            });
        });
        wait_for_caption_layer_selection(&fixture, cx, &layer.id);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                editor.time = 2.0;
                assert!(editor.split_caption_at_playhead(cx));
            });
        });
        wait_for_captions(&fixture, cx, |doc| {
            doc.layers.len() == 1 && doc.layers[0].cues.len() == 3
        });

        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                assert!(editor.delete_captions(cx));
            });
        });
        let doc = wait_for_captions(&fixture, cx, |doc| {
            doc.layers.len() == 1 && doc.layers[0].cues.len() == 1
        });
        assert_eq!(doc.layers[0].cues[0].text, "Caption");
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn generate_captions_requires_a_captionable_selection(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                assert!(editor.captions_command("generateCaptions", cx));
                assert_eq!(editor.status, "Select an audio or video clip to caption.");
            });
        });
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn malformed_caption_import_is_refused_visibly_without_a_layer(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        let path = write_captions(
            &fixture,
            "malformed.srt",
            "not captions\n00:xx --> nowhere\n",
        );
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                editor.import_caption_file(path, 0.0, cx);
            });
        });
        let mut status = String::new();
        for _ in 0..200 {
            cx.run_until_parked();
            status = cx.update(|cx| fixture.editor.update(cx, |editor, _| editor.status.clone()));
            if status.contains("No captions found") {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            status.contains("No captions found"),
            "status was {status:?}"
        );
        refresh_editor(&fixture, cx);
        assert!(captions_document(&fixture).is_none_or(|doc| doc.layers.is_empty()));
        fixture.actor.shutdown();
    }

    #[test]
    fn new_project_reducer_dispatches_changed_committed_and_action_events() {
        let mut form = new_project::NewProjectForm::new(
            "owner".into(),
            None,
            &new_project::default_format(),
            &[],
        );
        assert!(!fold_new_project_event(
            &mut form,
            &SheetEvent::Changed {
                id: "width".into(),
                value: "960".into(),
            },
            "960",
            "1080",
            None,
        ));
        assert_eq!(
            (form.width.as_str(), form.height.as_str()),
            ("1920", "1080")
        );

        assert!(fold_new_project_event(
            &mut form,
            &SheetEvent::Committed {
                id: "width".into(),
                value: "960".into(),
            },
            "960",
            "1080",
            None,
        ));
        assert_eq!((form.width.as_str(), form.height.as_str()), ("960", "540"));

        assert!(!fold_new_project_event(
            &mut form,
            &SheetEvent::Action("link".into()),
            "960",
            "540",
            None,
        ));
        assert_eq!(form.linked, Some(false));

        assert!(fold_new_project_event(
            &mut form,
            &SheetEvent::Action("resolution".into()),
            "960",
            "540",
            Some(2),
        ));
        let (_, width, height) = pm_builtins::RESOLUTIONS[2];
        assert_eq!(
            (form.width, form.height),
            (width.to_string(), height.to_string())
        );

        form.width = "1920".into();
        form.height = "1080".into();
        assert!(!fold_new_project_event(
            &mut form,
            &SheetEvent::Action("create".into()),
            "800",
            "600",
            None,
        ));
        assert_eq!((form.width.as_str(), form.height.as_str()), ("800", "600"));
    }

    #[gpui::test]
    fn new_project_events_refresh_notes_colour_and_resolution(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let temporary = tempfile::tempdir().unwrap();
        let profile = temporary.path().join("profile");
        let actor = KernelActor::spawn(Default::default());
        let kernel = actor.handle();
        project::attachment(&kernel, &profile).wait().unwrap();
        let fonts = pm_render::text::host::RenderFonts::new(pm_text::host::FontBroker::new());
        let audio = audio::Audio::new().unwrap();
        let editor = cx.new(|cx| Editor::new(kernel.clone(), profile.clone(), fonts, audio, cx));
        cx.update(|cx| {
            editor.update(cx, |editor, cx| {
                editor.ready = true;
                editor.attachment = EditorAttachment::Ready;
                let form = new_project::NewProjectForm::new(
                    "owner".into(),
                    None,
                    &new_project::default_format(),
                    &[],
                );
                let seed_background = form.background.clone();
                let open = editor
                    .sheet_host
                    .open_blueprint(
                        &WindowRef::new(23),
                        new_project::blueprint(&form),
                        Some("name"),
                    )
                    .unwrap();
                let sheet = open.id;
                editor.new_project_sheet = Some(NewProjectSheet {
                    form,
                    sheet,
                    owner: 23,
                });

                editor.sheet_host.set_text(sheet, "name", "");
                assert!(!editor.new_project_action(
                    &SheetEvent::Changed {
                        id: "name".into(),
                        value: String::new(),
                    },
                    cx,
                ));
                assert_eq!(
                    editor.sheet_host.description(sheet, "name").as_deref(),
                    Some(new_project::NAME_ERROR)
                );
                editor.sheet_host.set_text(sheet, "name", "Valid");
                assert!(!editor.new_project_action(
                    &SheetEvent::Changed {
                        id: "name".into(),
                        value: "Valid".into(),
                    },
                    cx,
                ));
                assert_eq!(
                    editor.sheet_host.description(sheet, "name").as_deref(),
                    Some(""),
                    "a corrected note clears its text but keeps its reserved row"
                );

                editor.sheet_host.set_swatch(sheet, "background", "#112233");
                assert!(!editor.new_project_action(&SheetEvent::Action("background".into()), cx,));
                assert_eq!(
                    editor.new_project_sheet.as_ref().unwrap().form.background,
                    "#112233"
                );
                editor
                    .sheet_host
                    .set_swatch(sheet, "background", &seed_background);
                assert!(!editor.new_project_action(&SheetEvent::Action("background".into()), cx,));
                assert_eq!(
                    editor.new_project_sheet.as_ref().unwrap().form.background,
                    seed_background,
                    "resetting the picker to its seed still reaches the form"
                );

                assert_ne!(
                    editor.sheet_host.popup(sheet, "resolution"),
                    Some(pm_builtins::RESOLUTIONS.len() + 1)
                );
                editor.sheet_host.set_text(sheet, "width", "960");
                editor.sheet_host.set_text(sheet, "height", "540");
                assert!(!editor.new_project_action(
                    &SheetEvent::Committed {
                        id: "width".into(),
                        value: "960".into(),
                    },
                    cx,
                ));
                assert_eq!(
                    editor.sheet_host.popup(sheet, "resolution"),
                    Some(pm_builtins::RESOLUTIONS.len() + 1),
                    "editing a custom size selects Custom in the popup"
                );

                assert!(editor.new_project_action(&SheetEvent::Cancelled, cx));
            });
        });
        actor.shutdown();
    }

    #[test]
    fn a_valid_form_project_value_opens_in_the_kernel_with_its_authored_identity() {
        let temporary = tempfile::tempdir().unwrap();
        let profile = temporary.path().join("profile");
        let actor = KernelActor::spawn(Default::default());
        let kernel = actor.handle();
        project::attachment(&kernel, &profile).wait().unwrap();
        let form = new_project::NewProjectForm::new(
            "owner".into(),
            None,
            &new_project::default_format(),
            &[],
        );
        let values = form.values().expect("the seeded form is valid");
        let id = pm_kernel::new_id("P");
        let value = new_project::project_value(&id, &values).unwrap();
        let (session, published, _) =
            pollster::block_on(project::open(&kernel, &profile, SessionSource::New(value)))
                .unwrap();
        assert_eq!(session.project, id);
        assert_eq!(published.project, id);
        let root = published.snapshot.root().unwrap();
        assert_eq!(
            root.get("name").and_then(crate::node_string),
            Some(values.name.as_str())
        );
        let comp = pm_kernel::model::comp_node(root, published.snapshot.open_comp().as_deref())
            .expect("the new project has an open composition");
        assert_eq!(comp.get("w").and_then(crate::node_number), Some(1920.));
        assert_eq!(comp.get("h").and_then(crate::node_number), Some(1080.));
        assert_eq!(comp.get("fps").and_then(crate::node_number), Some(30.));
        assert_eq!(comp.get("dur").and_then(crate::node_number), Some(10.));
        assert_eq!(comp.get("bg").and_then(crate::node_string), Some("#09090A"));
        assert!(matches!(
            published.session.as_ref().map(|session| &session.destination),
            Some(SessionDestination::Library(library)) if library == &id
        ));
    }

    #[gpui::test]
    fn cancelling_the_new_project_sheet_writes_no_project(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let temporary = tempfile::tempdir().unwrap();
        let profile = temporary.path().join("profile");
        let actor = KernelActor::spawn(Default::default());
        let kernel = actor.handle();
        project::attachment(&kernel, &profile).wait().unwrap();
        let fonts = pm_render::text::host::RenderFonts::new(pm_text::host::FontBroker::new());
        let audio = audio::Audio::new().unwrap();
        let editor = cx.new(|cx| Editor::new(kernel.clone(), profile.clone(), fonts, audio, cx));
        cx.update(|cx| {
            editor.update(cx, |editor, cx| {
                editor.ready = true;
                editor.attachment = EditorAttachment::Ready;
                let form = new_project::NewProjectForm::new(
                    "owner".into(),
                    None,
                    &new_project::default_format(),
                    &[],
                );
                let open = editor
                    .sheet_host
                    .open_blueprint(
                        &WindowRef::new(9),
                        new_project::blueprint(&form),
                        Some("name"),
                    )
                    .unwrap();
                editor.new_project_sheet = Some(NewProjectSheet {
                    form,
                    sheet: open.id,
                    owner: 9,
                });
                assert!(editor.new_project_action(&SheetEvent::Cancelled, cx));
                assert!(editor.new_project_sheet.is_none());
                assert!(editor.session.is_none());
                assert!(!editor.busy);
            });
        });
        let store = pm_kernel::library::LibraryStore::open(&profile);
        assert!(store.projects().unwrap().is_empty());
    }

    #[gpui::test]
    fn creating_the_new_project_sheet_opens_the_authored_project(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let temporary = tempfile::tempdir().unwrap();
        let profile = temporary.path().join("profile");
        let actor = KernelActor::spawn(Default::default());
        let kernel = actor.handle();
        project::attachment(&kernel, &profile).wait().unwrap();
        let fonts = pm_render::text::host::RenderFonts::new(pm_text::host::FontBroker::new());
        let audio = audio::Audio::new().unwrap();
        let editor = cx.new(|cx| Editor::new(kernel.clone(), profile.clone(), fonts, audio, cx));
        cx.update(|cx| {
            editor.update(cx, |editor, cx| {
                editor.ready = true;
                editor.attachment = EditorAttachment::Ready;
                let mut form = new_project::NewProjectForm::new(
                    "owner".into(),
                    None,
                    &new_project::default_format(),
                    &[],
                );
                form.name = "Authored Film".into();
                let open = editor
                    .sheet_host
                    .open_blueprint(
                        &WindowRef::new(10),
                        new_project::blueprint(&form),
                        Some("name"),
                    )
                    .unwrap();
                editor.new_project_sheet = Some(NewProjectSheet {
                    form,
                    sheet: open.id,
                    owner: 10,
                });
                assert!(editor.new_project_action(&SheetEvent::Action("create".into()), cx));
                assert!(editor.new_project_sheet.is_none());
                assert!(editor.busy);
            });
        });
        for _ in 0..400 {
            cx.run_until_parked();
            if cx.update(|cx| editor.read_with(cx, |editor, _| !editor.busy)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        cx.update(|cx| {
            editor.read_with(cx, |editor, _| {
                assert!(!editor.busy);
                let published = editor.published.as_ref().expect("the project opened");
                assert_eq!(
                    published
                        .snapshot
                        .root()
                        .and_then(|root| root.get("name"))
                        .and_then(crate::node_string),
                    Some("Authored Film")
                );
                assert!(matches!(
                    published
                        .session
                        .as_ref()
                        .map(|session| &session.destination),
                    Some(SessionDestination::Library(_))
                ));
            });
        });
        actor.shutdown();
    }

    #[gpui::test]
    fn ctrl_z_behind_ctrl_enter_survives_the_real_gizmo_dispatch(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        let (gizmo, canvas) = real_text_canvas(&fixture, cx);
        let window = cx.add_window(move |_, _| TestCanvasRoot(canvas));
        let any_window: gpui::AnyWindowHandle = window.into();
        window
            .update(cx, |_, window, cx| {
                gizmo.update(cx, |gizmo, cx| {
                    gizmo.new_text([100., 100.], None, window, cx)
                });
            })
            .unwrap();
        cx.run_until_parked();

        cx.simulate_keystrokes(any_window, "h e l l o");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|cx| gizmo.read(cx).text_input_value_for_test()),
            Some("hello".into()),
            "the real canvas input received the typed text"
        );
        cx.simulate_keystrokes(any_window, "ctrl-enter ctrl-z");
        cx.run_until_parked();

        for _ in 0..400 {
            cx.executor().advance_clock(Duration::from_millis(15));
            cx.run_until_parked();
            if layer_count(&fixture.kernel, &fixture.session.project) == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            layer_count(&fixture.kernel, &fixture.session.project),
            0,
            "the queued document undo removed the committed text layer"
        );
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn closing_a_real_window_reroutes_its_unclaimed_mcp_placement(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        let host = crate::mcp::Host::new(fixture.kernel.clone(), fixture.profile.clone());
        let mut open_window = || {
            let kernel = fixture.kernel.clone();
            let profile = fixture.profile.clone();
            let fonts = fixture.fonts.clone();
            let audio = fixture.audio.clone();
            let host = host.clone();
            cx.add_window(move |window, cx| {
                let editor = cx.new(|cx| {
                    let mut editor = Editor::new(kernel, profile, fonts, audio, cx);
                    let key = window.window_handle().window_id().as_u64();
                    let changes = host.attach_window(key);
                    editor.install_mcp(host.clone(), key, changes, window, cx);
                    editor.busy = true; // keep the test placement unclaimed until window release
                    editor
                });
                EditorWindowRoot(editor)
            })
        };
        let first = open_window();
        let second = open_window();
        let first_key = first.window_id().as_u64();
        let second_key = second.window_id().as_u64();
        host.activate_window(first_key);
        host.open(
            "mcp-detach-placement".into(),
            SessionSource::New(project::new_project()),
        )
        .unwrap();
        assert!(host.placed(first_key).is_some());

        first
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while host.placed(second_key).is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "the real window release did not reroute the placement"
            );
            std::thread::sleep(Duration::from_millis(10));
            cx.run_until_parked();
        }
        assert!(host.placed(first_key).is_none());
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn simple_editor_mcp_replacement_close_is_deferred_out_of_the_editor_update(
        cx: &mut gpui::TestAppContext,
    ) {
        let fixture = opened_editor(cx);
        let host = crate::mcp::Host::new(fixture.kernel.clone(), fixture.profile.clone());
        let editor_slot = Rc::new(RefCell::new(None));
        let editor_out = editor_slot.clone();
        let kernel = fixture.kernel.clone();
        let profile = fixture.profile.clone();
        let fonts = fixture.fonts.clone();
        let audio = fixture.audio.clone();
        let host_for_window = host.clone();
        let session = fixture.session.clone();
        let window = cx.add_window(move |window, cx| {
            let editor = cx.new(|cx| {
                let mut editor = Editor::new(kernel, profile, fonts, audio, cx);
                let key = window.window_handle().window_id().as_u64();
                let changes = host_for_window.attach_window(key);
                editor.install_mcp(host_for_window.clone(), key, changes, window, cx);
                editor.session = Some(session);
                editor
            });
            *editor_out.borrow_mut() = Some(editor.clone());
            EditorWindowRoot(editor)
        });
        let key = window.window_id().as_u64();
        host.open(
            "simple-editor-mcp-placement".into(),
            SessionSource::New(project::new_project()),
        )
        .unwrap();
        assert!(host.placed(key).is_some());
        let editor = editor_slot.borrow().clone().expect("editor entity");

        // This is the MCP notification shape: follow_mcp runs while the editor
        // entity is already leased. Before deferral, re-entering that lease to
        // request the close panicked here.
        cx.update(|cx| {
            editor.update(cx, |editor, cx| editor.follow_mcp(cx));
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            cx.run_until_parked();
            let adopted = cx.update(|cx| {
                editor
                    .read(cx)
                    .session
                    .as_ref()
                    .is_some_and(|session| session.project == "simple-editor-mcp-placement")
            });
            if adopted {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the deferred close did not adopt the MCP replacement"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(host.placed(key).is_none());
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn quit_after_a_text_finish_is_deferred_out_of_the_editor_update(
        cx: &mut gpui::TestAppContext,
    ) {
        let fixture = opened_editor(cx);
        cx.set_global(routing::Router::new(
            fixture.kernel.clone(),
            fixture.profile.clone(),
            fixture.fonts.clone(),
            fixture.audio.clone(),
            crate::mcp::Host::new(fixture.kernel.clone(), fixture.profile.clone()),
        ));
        let (gizmo, canvas) = real_text_canvas(&fixture, cx);
        let window = cx.add_window(move |_, _| TestCanvasRoot(canvas));
        let any_window: gpui::AnyWindowHandle = window.into();
        cx.update(|cx| routing::add_test_window(1, any_window, &fixture.editor, cx));
        window
            .update(cx, |_, window, cx| {
                gizmo.update(cx, |gizmo, cx| {
                    gizmo.new_text([100., 100.], None, window, cx)
                });
            })
            .unwrap();
        cx.run_until_parked();
        cx.simulate_keystrokes(any_window, "h ctrl-enter");
        cx.run_until_parked();
        let ticket = cx.update(|cx| {
            fixture
                .editor
                .read(cx)
                .text_edit_ticket(cx)
                .expect("finish ticket")
        });

        window
            .update(cx, |_, window, cx| {
                fixture.editor.update(cx, |editor, cx| {
                    editor.request_close(CloseIntent::Quit, window, cx)
                })
            })
            .unwrap();

        for _ in 0..200 {
            cx.executor().advance_clock(Duration::from_millis(25));
            cx.run_until_parked();
            if cx.read(routing::quitting) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(ticket.result(), Some(true));
        let (text_open, closing, busy, quitting) = cx.update(|cx| {
            let editor = fixture.editor.read(cx);
            (
                editor.text_session_open(cx),
                editor.closing,
                editor.busy,
                routing::quitting(cx),
            )
        });
        assert!(
            quitting,
            "quit routing resumed after the editor and window updates returned (text_open={text_open}, closing={closing}, busy={busy}, prompt={})",
            cx.has_pending_prompt()
        );
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn quit_waits_for_the_notes_write_acknowledgement(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        cx.set_global(routing::Router::new(
            fixture.kernel.clone(),
            fixture.profile.clone(),
            fixture.fonts.clone(),
            fixture.audio.clone(),
            crate::mcp::Host::new(fixture.kernel.clone(), fixture.profile.clone()),
        ));
        let window = cx.add_window(|_, _| gpui::EmptyView);
        let any_window: gpui::AnyWindowHandle = window.into();
        cx.update(|cx| routing::add_test_window(1, any_window, &fixture.editor, cx));
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, _| {
                let published = editor.published.clone().unwrap();
                editor
                    .notes
                    .seed_draft_for_test(&published, "notes before quit");
            });
        });
        window
            .update(cx, |_, window, cx| {
                fixture.editor.update(cx, |editor, cx| {
                    editor.request_close(CloseIntent::Quit, window, cx)
                })
            })
            .unwrap();
        assert!(
            !cx.update(|cx| routing::quitting(cx)),
            "quit routing must wait for the notes write"
        );

        for _ in 0..200 {
            cx.executor().advance_clock(Duration::from_millis(25));
            cx.run_until_parked();
            if cx.update(|cx| routing::quitting(cx)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(cx.update(|cx| routing::quitting(cx)));
        let published = fixture.kernel.published(&fixture.session.project).unwrap();
        assert_eq!(
            crate::notes_panel::published_notes(&published),
            "notes before quit"
        );
        if cx.has_pending_prompt() {
            cx.simulate_prompt_answer("Cancel");
            cx.run_until_parked();
        }
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn a_window_close_waits_for_the_text_finish_ticket(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let temporary = tempfile::tempdir().unwrap();
        let profile = temporary.path().join("profile");
        let actor = KernelActor::spawn(Default::default());
        let kernel = actor.handle();
        project::attachment(&kernel, &profile).wait().unwrap();
        let (session, published, _) = pollster::block_on(project::open(
            &kernel,
            &profile,
            SessionSource::New(project::new_project()),
        ))
        .unwrap();
        let fonts = pm_render::text::host::RenderFonts::new(pm_text::host::FontBroker::new());
        let audio = audio::Audio::new().unwrap();
        let host = Rc::new(LifecycleHost::default());
        let gizmo = cx.new(|_| {
            GizmoSurface::new(
                kernel.clone(),
                session.project.clone(),
                pm_shell::scale().clone(),
                host.clone(),
            )
        });
        let editor = cx.new(|cx| Editor::new(kernel.clone(), profile, fonts, audio, cx));
        cx.update(|cx| {
            editor.update(cx, |editor, cx| {
                editor.ready = true;
                editor.attachment = EditorAttachment::Ready;
                editor.session = Some(session.clone());
                editor.adopt(published.clone(), cx);
                viewer::mount_test_canvas(editor, gizmo.clone(), cx);
            });
        });
        let window = cx.add_window(|_, _| gpui::EmptyView);
        window
            .update(cx, |_, window, cx| {
                gizmo.update(cx, |gizmo, cx| {
                    gizmo.new_text([100., 100.], None, window, cx)
                });
            })
            .unwrap();
        for _ in 0..100 {
            cx.run_until_parked();
            if host.input.borrow().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let input = host.input.borrow().clone().expect("text input");
        input.type_text("Hello");
        input.key("commit");
        input.key("documentUndo");
        input.key("documentRedo");
        // The input's own event drain sees the undo keys behind the commit,
        // before the kernel's finish jobs have completed.
        cx.run_until_parked();
        assert!(
            host.commands
                .borrow()
                .iter()
                .any(|command| command == "undo"),
            "document undo was forwarded while the commit drained"
        );
        assert!(
            host.commands
                .borrow()
                .iter()
                .any(|command| command == "redo"),
            "document redo was forwarded while the commit drained"
        );
        let ticket = cx.update(|cx| editor.read(cx).text_edit_ticket(cx).expect("finish ticket"));

        window
            .update(cx, |_, window, cx| {
                editor.update(cx, |editor, cx| {
                    editor.request_close(CloseIntent::Window, window, cx)
                })
            })
            .unwrap();
        assert!(
            ticket.result().is_none(),
            "close did not jump ahead of the text finish"
        );

        for _ in 0..200 {
            cx.run_until_parked();
            if ticket.result().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(ticket.result(), Some(true));
        cx.run_until_parked();
        actor.shutdown();
    }

    #[test]
    fn a_document_undo_queued_during_text_commit_runs_after_it() {
        let mut queued = None;
        assert!(queue_document_undo(&mut queued, 7, 11));
        assert!(!queue_document_undo(&mut queued, 7, 11));
        assert!(take_document_undo(&mut queued, 7, 11, true));
        assert_eq!(queued, None);
    }

    #[test]
    fn a_document_undo_is_dropped_when_its_text_commit_fails() {
        let mut queued = None;
        assert!(queue_document_undo(&mut queued, 7, 11));
        assert!(!take_document_undo(&mut queued, 7, 11, false));
        assert_eq!(queued, None);
    }

    #[test]
    fn a_document_undo_is_dropped_when_the_document_changes() {
        let mut queued = None;
        assert!(queue_document_undo(&mut queued, 7, 11));
        assert!(!take_document_undo(&mut queued, 8, 11, true));
        assert_eq!(queued, None);
    }

    #[test]
    fn a_document_undo_is_tied_to_one_text_edit() {
        let mut queued = None;
        assert!(queue_document_undo(&mut queued, 7, 11));
        assert!(!take_document_undo(&mut queued, 7, 12, true));
        assert_eq!(
            queued,
            Some(QueuedUndo {
                document: 7,
                edit: 11
            })
        );
    }

    #[test]
    fn linux_project_edit_import_save_and_reopen() {
        pollster::block_on(async {
            let temporary = tempfile::tempdir().unwrap();
            let profile = temporary.path().join("profile");
            let actor = KernelActor::spawn(KernelConfig {
                journal_root: Some(profile.join("journals")),
                backup_root: Some(profile.join("backups")),
                lock_root: Some(profile.join("locks")),
                ..Default::default()
            });
            let kernel = actor.handle();
            project::attachment(&kernel, &profile).wait().unwrap();
            let (session, opened, _) = project::open(
                &kernel,
                &profile,
                SessionSource::New(project::new_project()),
            )
            .await
            .unwrap();
            let (solid, add) = project::add_layer("solid", None, 0., None, Default::default());
            let changed = apply(
                &kernel,
                &session.project,
                project::transaction(&opened, "Add Layer", vec![add]),
                Some(solid.clone()),
            )
            .await
            .unwrap();
            let document = changed.snapshot.doc_id;
            let after_undo = apply(
                &kernel,
                &session.project,
                Request::new(Caller::native(), Call::History(HistoryCall::Undo))
                    .with_document(document),
                None,
            )
            .await
            .unwrap();
            assert!(
                pm_kernel::model::find_layer(after_undo.snapshot.root().unwrap(), &solid).is_none()
            );
            let changed = apply(
                &kernel,
                &session.project,
                Request::new(Caller::native(), Call::History(HistoryCall::Redo))
                    .with_document(document),
                None,
            )
            .await
            .unwrap();
            assert!(
                pm_kernel::model::find_layer(changed.snapshot.root().unwrap(), &solid).is_some()
            );
            let mut inspector = Inspector::new(changed.clone(), Default::default());
            let opacity = Binding::Property(PropertyId::new(&solid, "opacity"));
            let request = inspector
                .set(
                    Caller::native(),
                    opacity.clone(),
                    pm_model::Value::Number(75.),
                    0.,
                )
                .unwrap();
            let changed = apply(&kernel, &session.project, request, None)
                .await
                .unwrap();
            let media = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../../../engine/fixtures/h264-aac.mp4");
            let (layer, import) = project::import(&profile, &changed, &media, 1., None).unwrap();
            let imported = apply(&kernel, &session.project, import, Some(layer))
                .await
                .unwrap();
            let asset = pm_export::render::asset_ids(&imported.snapshot.document)
                .into_iter()
                .next()
                .unwrap();
            assert!(imported.media.get(&asset).is_some());

            let path = temporary.path().join("edit.pmv");
            let saved = project::shell(
                &kernel,
                ShellCall::SaveAs {
                    session: session.clone(),
                    path: path.clone(),
                    replace: false,
                },
            )
            .await
            .unwrap();
            assert!(matches!(saved, ShellReply::Saved { .. }));
            project::shell(&kernel, ShellCall::DeferClose(session))
                .await
                .unwrap();

            let (_, reopened, _) = project::open(&kernel, &profile, SessionSource::File(path))
                .await
                .unwrap();
            assert_eq!(reopened.snapshot.layers(None).len(), 2);
            assert!(reopened.media.get(&asset).is_some());
            let mut inspector = Inspector::new(reopened, Default::default());
            assert_eq!(
                inspector
                    .binding_state(&opacity, 0.)
                    .unwrap()
                    .value
                    .as_f64(),
                Some(75.)
            );
            actor.shutdown();
        });
    }
    /// Menu shuttle (no keyboard token) starts from a stop and steps the
    /// shared speeds; K pauses. The keyboard's plain press declines while
    /// stopped, so the keys can fall through like macOS.
    #[gpui::test]
    fn shuttle_steps_the_shared_speeds_on_linux(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                assert!(
                    !editor.transport_command("shuttleForward", &[], true, cx),
                    "a keyboard press declines while stopped"
                );
                assert!(editor.playing.is_none());

                assert!(editor.transport_command("shuttleForward", &[], false, cx));
                let run = editor.playing.expect("the menu shuttle plays");
                assert_eq!(run.rate, PlaybackRate::NORMAL);

                assert!(editor.transport_command("shuttleForward", &[], false, cx));
                let run = editor.playing.expect("still playing");
                assert_eq!(run.rate.num, 2, "a second press doubles");

                assert!(editor.transport_command("shuttleBackward", &[], false, cx));
                let run = editor.playing.expect("still playing");
                assert_eq!(run.rate.num, -1, "against travel turns around at once");

                assert!(editor.transport_command("shuttleStop", &[], false, cx));
                assert!(editor.playing.is_none(), "K pauses the run");
            });
        });
        fixture.actor.shutdown();
    }

    /// K stops a run and stays down; a held J then steps a frame and its
    /// repeat runs in slow motion until the key comes up, as macOS plays it.
    #[gpui::test]
    fn shuttle_slow_motion_ends_when_either_key_comes_up(cx: &mut gpui::TestAppContext) {
        use pm_engine_service::transport::SHUTTLE_SLOW;
        let fixture = opened_editor(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                let from_stop = [serde_json::json!(true)];
                assert!(editor.transport_command("shuttleForward", &from_stop, true, cx));
                assert!(editor.playing.is_some(), "the binding starts from a stop");
                editor.shuttle_key_up("l", cx);

                assert!(editor.transport_command("shuttleStop", &[], true, cx));
                assert!(editor.playing.is_none(), "K stops the run");

                assert!(editor.transport_command("shuttleBackward", &[], true, cx));
                assert!(editor.playing.is_none(), "K held: J steps a frame");
                assert!(editor.transport_command("shuttleBackward", &[], true, cx));
                let run = editor.playing.expect("the repeat runs in slow motion");
                assert_eq!((run.rate.num, run.rate.den), (-1, SHUTTLE_SLOW));

                editor.shuttle_key_up("j", cx);
                assert!(editor.playing.is_none(), "the release pauses slow motion");
            });
        });
        fixture.actor.shutdown();
    }

    /// Loop Playback persists the person's choice in the profile, and the
    /// default is on, as the shipped app had it.
    #[gpui::test]
    fn toggle_loop_persists_the_choice(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                assert!(editor.looping, "Loop is on until the person turns it off");
                assert!(editor.transport_command("toggleLoop", &[], false, cx));
                assert!(!editor.looping);
            });
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while crate::play_range::load(&fixture.profile).is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "the choice was not saved"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(crate::play_range::load(&fixture.profile), Some(false));
        fixture.actor.shutdown();
    }

    #[test]
    fn lut_availability_reads_embedded_media_before_a_stale_source_path() {
        use pm_kernel::project_io::{FileVersion, MediaEntry, MediaSource, MediaTable};
        let dir = tempfile::tempdir().unwrap();
        let project_path = dir.path().join("project.pmv");
        std::fs::write(&project_path, b"0123456789").unwrap();
        let version = Arc::new(FileVersion::read(&project_path).unwrap().unwrap());
        let linked = dir.path().join("linked.cube");
        std::fs::write(&linked, b"linked").unwrap();
        let entry = |id: &str, source: MediaSource| MediaEntry {
            id: id.into(),
            media_type: "text/plain".into(),
            revision: "r".into(),
            source,
        };
        let mut media = MediaTable::default();
        media.insert(entry(
            "embedded",
            MediaSource::Embedded {
                file: version,
                offset: 1,
                length: 3,
                sha256: None,
            },
        ));
        media.insert(entry(
            "memory",
            MediaSource::Memory(Arc::from(&b"bytes"[..])),
        ));
        media.insert(entry(
            "file",
            MediaSource::File {
                path: linked.clone(),
                length: 6,
                sha256: None,
            },
        ));
        media.insert(entry(
            "missing-file",
            MediaSource::File {
                path: dir.path().join("gone.cube"),
                length: 6,
                sha256: None,
            },
        ));
        let stale = dir.path().join("stale.cube");
        let assets = pm_model::json::parse(&format!(
            r#"{{"embedded":{{"kind":"lut","sourcePath":"{0}"}},
                "memory":{{"kind":"lut","sourcePath":"{0}"}},
                "file":{{"kind":"lut","sourcePath":"{0}"}},
                "missing-file":{{"kind":"lut","sourcePath":"{0}"}},
                "absent":{{"kind":"lut"}}}}"#,
            stale.display()
        ))
        .unwrap();
        let missing = missing_lut_assets_in(&assets, &media);
        assert!(!missing.contains("embedded"));
        assert!(!missing.contains("memory"));
        assert!(!missing.contains("file"));
        assert!(missing.contains("missing-file"));
        assert!(missing.contains("absent"));
    }

    /// View ▸ Skimming / Audio Skimming persist, snap the skimmer to a
    /// frame and clear it when skimming goes off.
    #[gpui::test]
    fn skimming_toggles_snap_and_clear_the_skimmer(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                assert!(editor.skimming.on && editor.skimming.audio);
                let fps = editor.timeline.index.fps.max(1.);
                editor.skim(Some(1.234567), cx);
                let at = editor.skimming.at.expect("the skimmer shows");
                assert_eq!(at, (1.234567 * fps).floor() / fps, "snapped to a frame");
                assert_eq!(editor.preview_time(), at);
                assert_eq!(editor.time, 0., "the playhead stays");

                assert!(editor.transport_command("toggleSkimming", &[], false, cx));
                assert!(!editor.skimming.on);
                assert_eq!(editor.skimming.at, None, "the skimmer clears");
                editor.skim(Some(2.), cx);
                assert_eq!(editor.skimming.at, None, "no skim while it is off");
                assert!(editor.transport_command("toggleAudioSkimming", &[], false, cx));
                assert!(!editor.skimming.audio);
            });
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while crate::skimming::load(&fixture.profile).is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "the choice was not saved"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            crate::skimming::load(&fixture.profile),
            Some((false, false))
        );
        fixture.actor.shutdown();
    }

    /// Notification activation resolves the editor by its real window key and
    /// activates the Agent panel belonging to that window, never another one.
    #[gpui::test]
    fn notification_activation_routes_to_the_matching_editor_window(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        let mut editors = Vec::new();
        let mut keys = Vec::new();
        for _ in 0..2 {
            let editor_slot = Rc::new(RefCell::new(None));
            let editor_out = editor_slot.clone();
            let kernel = fixture.kernel.clone();
            let profile = fixture.profile.clone();
            let fonts = fixture.fonts.clone();
            let audio = fixture.audio.clone();
            let editor_window = cx.add_window(move |window, cx| {
                let editor = cx.new(|cx| {
                    let mut editor = Editor::new(kernel, profile, fonts, audio, cx);
                    editor.set_window_key(window.window_handle().window_id().as_u64());
                    editor
                });
                *editor_out.borrow_mut() = Some(editor.clone());
                EditorWindowRoot(editor)
            });
            keys.push(editor_window.window_id().as_u64());
            editors.push(editor_slot.borrow().clone().expect("editor entity"));
        }
        let first_panel = cx.add_window(|_, _| gpui::EmptyView);
        let second_panel = cx.add_window(|_, _| gpui::EmptyView);
        cx.update(|cx| {
            editors[0].update(cx, |editor, _| {
                editor.panels.windows.insert("agent", first_panel.into());
            });
            editors[1].update(cx, |editor, _| {
                editor.panels.windows.insert("agent", second_panel.into());
            });
        });
        assert!(cx.update(|cx| agent_panel_visible(keys[0], cx)));
        assert!(cx.update(|cx| agent_panel_visible(keys[1], cx)));
        assert!(!cx.update(|cx| agent_panel_visible(u64::MAX, cx)));
        assert!(cx.update(|cx| activate_agent_panel_window(keys[1], "thread-b", cx)));
        assert!(!cx.update(|cx| activate_agent_panel_window(u64::MAX, "thread-b", cx)));
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| second_panel.is_active(cx)), Some(true));
        assert_ne!(cx.update(|cx| first_panel.is_active(cx)), Some(true));
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn mixer_solo_rejects_a_layer_without_a_strip(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                editor.mixer_toggle_solo("layer-without-audio", cx);
                assert!(editor.mixer.monitor_heard().is_empty());
            });
        });
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn perf_measurements_are_hidden_outside_their_recorded_scope(cx: &mut gpui::TestAppContext) {
        use crate::perf_panel::PerfPanelController;

        let fixture = opened_editor(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, _| {
                editor.perf_presented = 7;
                editor.perf_frame_ms = Some(12.5);
                assert_eq!(editor.perf_facts().presented, 0);
                assert_eq!(editor.perf_facts().frame_ms, None);

                let key = editor.perf_measurement_key().unwrap();
                editor.perf_measurement = Some(key.clone());
                assert_eq!(editor.perf_facts().presented, 7);
                assert_eq!(editor.perf_facts().frame_ms, Some(12.5));

                editor.perf_measurement = Some((key.0 + 1, key.1.clone(), key.2));
                assert_eq!(editor.perf_facts().presented, 0);
                assert_eq!(editor.perf_facts().frame_ms, None);
            });
        });
        fixture.actor.shutdown();
    }

    /// Menu availability matches command availability: shuttle and the
    /// skimming toggles are enabled with a project open, the tab commands
    /// are disabled rather than dead, and the window roles stay enabled.
    #[gpui::test]
    fn menu_availability_matches_routed_commands(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                timeline::mount_test(editor, cx);
                for command in [
                    "shuttleBackward",
                    "shuttleStop",
                    "shuttleForward",
                    "toggleLoop",
                    "toggleSkimming",
                    "toggleAudioSkimming",
                    "resetWorkArea",
                    "prevEdge",
                    "nextEdge",
                    "workIn",
                    "workOut",
                    "performMiniaturize:",
                    "performZoom:",
                    "toggleFullScreen:",
                    "errorLog",
                    "backgroundTasks",
                    "importSequence",
                    "importFolder",
                    "native.saveTake",
                ] {
                    assert!(
                        editor.command_available(command, cx),
                        "{command} must be enabled"
                    );
                }
                let published = editor.published.take();
                editor.busy = true;
                for command in ["errorLog", "backgroundTasks"] {
                    assert!(
                        editor.command_available(command, cx),
                        "{command} stays available without a project"
                    );
                }
                for command in ["importSequence", "importFolder"] {
                    assert!(
                        !editor.command_available(command, cx),
                        "{command} is disabled while no project can accept media"
                    );
                }
                editor.busy = false;
                editor.published = published;
                // New Tab is a separate window here, as macOS reads it with
                // Separate Windows; the tab model's own commands stay off.
                assert_eq!(
                    editor.command_available("newTab", cx),
                    editor.command_available("newWindow", cx),
                    "newTab follows newWindow"
                );
                // Selected-event navigation is availability-gated on a
                // selection, as the shared planner answers it: disabled
                // here, never dead. So are the colour-file menu items.
                for command in [
                    "prevSelectedEvent",
                    "nextSelectedEvent",
                    "viewer.applyLut",
                    "color.importCdl",
                    "color.exportCdl",
                ] {
                    assert!(
                        !editor.command_available(command, cx),
                        "{command} needs a selection"
                    );
                }
                for command in [
                    "nextTab",
                    "previousTab",
                    "moveTabToNewWindow",
                    "mergeAllWindows",
                    "toggleTabOverview:",
                ] {
                    assert!(
                        !editor.command_available(command, cx),
                        "{command} must be disabled, not dead"
                    );
                }
            });
        });
        fixture.actor.shutdown();
    }

    #[test]
    fn viewer_original_paths_overlay_only_copied_entries() {
        let mut paths = pm_export::render::MediaPaths::default();
        paths.insert("original", PathBuf::from("/media/original.mov"));
        paths.insert("proxy", PathBuf::from("/cache/proxy.mov"));
        paths.insert("embedded", PathBuf::from("/tmp/embedded.mov"));
        paths
            .originals
            .insert("proxy".into(), PathBuf::from("/media/proxy-source.mov"));

        let originals = super::Editor::viewer_original_paths(&paths);
        assert_eq!(
            originals,
            BTreeMap::from([
                ("original".into(), PathBuf::from("/media/original.mov")),
                ("proxy".into(), PathBuf::from("/media/proxy-source.mov")),
                ("embedded".into(), PathBuf::from("/tmp/embedded.mov")),
            ])
        );
    }

    /// Project panel rendition effects reach the pro-media service with the
    /// publication stamp they were authored against; a stale stamp is refused.
    #[gpui::test]
    fn c28_project_rendition_commands_reach_pro_media(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        captionable_clip(&fixture, "proxy-command-source.mov");
        cx.run_until_parked();
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| editor.refresh(cx));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                let published = editor.published.clone().expect("published fixture");
                let owner = serde_json::json!({
                    "project": published.project.clone(),
                    "document": published.snapshot.doc_id,
                    "revision": published.revision(),
                });
                let create = serde_json::json!({
                    "owner": owner.clone(),
                    "effect": {"Renditions":{"action":"CreateProxy","assets":["speech-asset"]}}
                });
                assert_eq!(
                    editor.project_panel_effect(&create, cx),
                    Ok(serde_json::Value::Null)
                );
                assert!(
                    editor.pro_media.snapshot().iter().any(|task| {
                        task.project == published.project
                            && task.kind == pm_promedia::tasks::TaskKind::Proxy
                            && task.title == "Fake speech"
                    }),
                    "Create Proxy queued a background media task"
                );

                let play_original = serde_json::json!({
                    "owner": owner,
                    "effect": {"Renditions":{"action":{"PlayOriginal":true},"assets":["speech-asset"]}}
                });
                assert_eq!(
                    editor.project_panel_effect(&play_original, cx),
                    Ok(serde_json::Value::Null)
                );
                assert!(
                    editor
                        .decorated_media_catalog()
                        .play_original
                        .contains("speech-asset"),
                    "Always Play Original reached the playback catalog"
                );

                let mut stale = play_original.clone();
                stale["owner"]["revision"] = serde_json::json!(published.revision() + 1);
                assert_eq!(
                    editor.project_panel_effect(&stale, cx),
                    Err("Project panel action belongs to an earlier publication".to_owned())
                );
            });
        });
        fixture.actor.shutdown();
    }

    /// Viewer's safe areas, guides, grid and output commands dispatch directly
    /// into the app-owned ViewerSurface; unsupported HDR output is refused
    /// explicitly and its menu command stays disabled.
    #[gpui::test]
    fn c20_viewer_commands_reach_the_linux_viewer_surface(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                viewer::mount_test_real_canvas(editor, cx);
                assert!(editor.command_available("viewer.safeAreas", cx));
                assert!(editor.command_available("viewer.guides", cx));
                assert!(editor.command_available("viewer.grid", cx));
                assert!(editor.command_available("viewer.output.sdr", cx));
                assert!(!editor.command_available("viewer.output.pq", cx));

                assert!(editor.viewer_command("viewer.safeAreas", &[], false, cx));
                assert!(editor.viewer.safe_areas);
                assert_eq!(editor.viewer.surface.static_lines().len(), 8);
                assert!(editor.viewer_command("viewer.guides", &[], false, cx));
                assert!(editor.viewer.guides);
                assert_eq!(editor.viewer.surface.static_lines().len(), 14);
                assert!(editor.viewer_command("viewer.grid", &[], false, cx));
                assert!(editor.viewer.surface.grid());
                let checked = editor.checked_commands(cx);
                assert!(checked.contains("viewer.safeAreas"));
                assert!(checked.contains("viewer.guides"));
                assert!(checked.contains("viewer.grid"));
                assert!(checked.contains("viewer.output.sdr"));

                assert!(editor.viewer_command(
                    "viewer.output",
                    &[serde_json::json!("sdr")],
                    false,
                    cx
                ));
                assert_eq!(
                    editor.viewer.surface.output_mode(),
                    crate::viewer_model::OutputMode::Sdr
                );
                assert!(editor.status.contains("SDR (sRGB)"));

                assert!(editor.viewer_command(
                    "viewer.output",
                    &[serde_json::json!("pq")],
                    false,
                    cx
                ));
                assert_eq!(
                    editor.viewer.surface.output_mode(),
                    crate::viewer_model::OutputMode::Sdr,
                    "a refused HDR mode never changes Linux's SDR surface"
                );
                assert!(editor.status.contains("capability gap"));
                assert!(editor.viewer_command("viewer.output.hlg", &[], false, cx));
                assert!(editor.status.contains("capability gap"));

                assert!(editor.viewer_command("viewer.toggleProxies", &[], false, cx));
                assert_eq!(
                    editor.viewer.media_mode,
                    pm_engine_service::MediaMode::ProxyPreferred
                );
                assert!(editor.checked_commands(cx).contains("viewer.toggleProxies"));
                assert!(editor.viewer_command("viewer.renderSelection", &[], false, cx));
                assert!(
                    !editor
                        .status
                        .contains("render-cache controls are not available")
                );
            });
        });
        fixture.actor.shutdown();
    }

    /// View ▸ Render Selection, Keep Rendered and Delete Rendered Frames use
    /// the Linux viewer-command path rather than a missing macOS menu action.
    /// With no settled viewer frame their truthful states are "waiting" or
    /// "nothing rendered", never the old unsupported-platform message.
    #[gpui::test]
    fn linux_render_cache_commands_dispatch(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                assert!(editor.command_available("viewer.renderSelection", cx));
                assert!(editor.command_available("viewer.keepRendered", cx));
                assert!(editor.command_available("viewer.deleteRendered", cx));
                assert!(editor.viewer_command("viewer.keepRendered", &[], false, cx));
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                assert!(
                    editor.status.contains("Render the selection first")
                        || editor.status.contains("Couldn't keep"),
                    "unexpected Keep Rendered status: {}",
                    editor.status
                );
                assert!(editor.viewer_command("viewer.deleteRendered", &[], false, cx));
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                assert!(
                    editor.status.contains("No rendered frames")
                        || editor.status.contains("Couldn't delete"),
                    "unexpected Delete Rendered status: {}",
                    editor.status
                );
                assert!(editor.viewer_command("viewer.renderSelection", &[], false, cx));
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, _cx| {
                assert!(
                    editor.status.contains("Reading the composition to render")
                        || editor
                            .status
                            .contains("Render Selection starts once resources have loaded"),
                    "unexpected Render Selection status: {}",
                    editor.status
                );
            });
        });
        fixture.actor.shutdown();
    }

    /// The View menu's Popout row dispatches through the same command path as
    /// the menu, opens one presentation-only surface in the runtime fanout,
    /// and toggles closed without a second decode or a stale sink.
    #[gpui::test]
    fn c21_popout_command_toggles_surface_and_close_ordering(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                viewer::mount_test_real_canvas(editor, cx);
                let published = editor.published.clone().expect("published fixture");
                editor.viewer.model = pm_panel_viewerchrome::ViewModel::read(
                    &published,
                    editor.kernel.state().revision,
                )
                .ok();
                assert!(editor.command_available("viewer.popout", cx));
            });
        });
        let editor = fixture.editor.clone();
        let window = cx.add_window(move |_, _| EditorWindowRoot(editor));
        window
            .update(cx, |root, window, cx| {
                root.0.update(cx, |editor, cx| {
                    assert!(editor.edit_command("viewer.popout", &[], window, cx));
                });
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |root, _, cx| {
                root.0.update(cx, |editor, cx| {
                    assert!(
                        editor.viewer.popout.is_some(),
                        "popout did not open; status={} model={}",
                        editor.status,
                        editor.viewer.model.is_some()
                    );
                    assert!(editor.viewer.surface_fanout.popout().is_some());
                    assert!(editor.checked_commands(cx).contains("viewer.popout"));

                    let popout_surface = editor
                        .viewer
                        .popout
                        .as_ref()
                        .map(|popout| popout.surface.clone())
                        .expect("popout surface");
                    editor.close_popout(true, cx);
                    assert!(editor.viewer.popout.is_none());
                    assert!(editor.viewer.surface_fanout.popout().is_none());
                    use pm_engine_service::runtime::ViewerFrameSink as _;
                    popout_surface.enqueue_present(pm_engine_service::runtime::ViewerFrame {
                        time: pm_protocol::common::Ticks::ZERO,
                        size: (2, 2),
                        texture: pm_engine_service::runtime::ViewerTexture::new(1_u32),
                        mastering: pm_engine_service::color::Mastering::LinearP3,
                        cost_ms: 0.,
                        gpu_ms: 0.,
                        quality_scale: 1.,
                        failure: None,
                    });
                    assert!(
                        popout_surface.presented().is_none(),
                        "close ordering removes the sink before the window can drop"
                    );
                });
            })
            .unwrap();
        cx.run_until_parked();

        // Project close uses the same explicit retire-before-window-drop path.
        window
            .update(cx, |root, window, cx| {
                root.0.update(cx, |editor, cx| {
                    assert!(editor.edit_command("viewer.popout", &[], window, cx));
                });
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |root, _, cx| {
                root.0.update(cx, |editor, cx| {
                    assert!(editor.viewer.popout.is_some());
                    editor.clear_project(cx);
                    assert!(editor.viewer.popout.is_none());
                    assert!(editor.viewer.surface_fanout.popout().is_none());
                });
            })
            .unwrap();
        fixture.actor.shutdown();
    }

    /// Quit close uses the same project-close completion path as the router:
    /// the popout leaves the fanout and its surface is closed before the main
    /// GPUI window is allowed to disappear.
    #[gpui::test]
    fn c21_quit_with_popout_closes_the_surface_before_the_window(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                viewer::mount_test_real_canvas(editor, cx);
                let published = editor.published.clone().expect("published fixture");
                editor.viewer.model = pm_panel_viewerchrome::ViewModel::read(
                    &published,
                    editor.kernel.state().revision,
                )
                .ok();
            });
        });
        let editor = fixture.editor.clone();
        let window = cx.add_window(move |_, _| EditorWindowRoot(editor));
        window
            .update(cx, |root, window, cx| {
                root.0.update(cx, |editor, cx| {
                    assert!(editor.edit_command("viewer.popout", &[], window, cx));
                });
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |root, window, cx| {
                root.0.update(cx, |editor, cx| {
                    assert!(editor.viewer.popout.is_some());
                    editor.close_session(CloseIntent::Quit, false, None, window, cx);
                });
            })
            .unwrap();
        for _ in 0..100 {
            cx.run_until_parked();
            if cx.update(|cx| fixture.editor.read(cx).viewer.popout.is_none()) {
                break;
            }
            cx.executor().advance_clock(Duration::from_millis(10));
            std::thread::sleep(Duration::from_millis(2));
        }
        cx.update(|cx| {
            let editor = fixture.editor.read(cx);
            assert!(
                editor.viewer.popout.is_none(),
                "quit close left a live popout surface"
            );
            assert!(editor.viewer.surface_fanout.popout().is_none());
        });
        fixture.actor.shutdown();
    }

    /// View ▸ Apply LUT / Import CDL follow a real selected layer, and
    /// Export CDL stays unavailable until that layer has Color Wheels.
    #[gpui::test]
    fn colour_file_menu_availability_follows_the_selection(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        let project_id = fixture.session.project.clone();
        let run_commands = |label: &str, commands: Vec<Command>| {
            let published = fixture.kernel.published(&project_id).unwrap();
            let ack = fixture
                .kernel
                .call(
                    &project_id,
                    project::transaction(&published, label, commands),
                )
                .wait()
                .unwrap()
                .unwrap();
            assert!(
                !matches!(ack.reply, Reply::Throw(_)),
                "{label}: {:?}",
                ack.reply
            );
        };
        let published = fixture.kernel.published(&project_id).unwrap();
        let (layer, add) = project::add_layer("solid", None, 0., None, Default::default());
        run_commands("Add Layer", vec![add]);
        let document = published.snapshot.doc_id;
        let select = SelectionCall::Layers {
            ids: vec![layer.clone()],
            add: false,
        };
        fixture
            .kernel
            .call(
                &project_id,
                Request::new(Caller::native(), select).with_document(document),
            )
            .wait()
            .unwrap()
            .unwrap();
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                timeline::mount_test(editor, cx);
                let published = fixture.kernel.published(&project_id).unwrap();
                editor.adopt(published, cx);
                assert!(editor.command_available("viewer.applyLut", cx));
                assert!(editor.command_available("color.importCdl", cx));
                assert!(
                    !editor.command_available("color.exportCdl", cx),
                    "Export CDL needs Color Wheels to read"
                );
            });
        });
        let published = fixture.kernel.published(&project_id).unwrap();
        let cdl = pm_color::cdl::parse(
            r#"<ColorCorrection><SOPNode><Slope>1 1 1</Slope><Offset>0 0 0</Offset><Power>1 1 1</Power></SOPNode><SatNode><Saturation>1</Saturation></SatNode></ColorCorrection>"#,
        )
        .unwrap();
        let commands = crate::colour_ops::cdl_commands(&published, &layer, &cdl, 0.).unwrap();
        run_commands("Import CDL", commands);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                let published = fixture.kernel.published(&project_id).unwrap();
                editor.adopt(published, cx);
                assert!(editor.command_available("color.exportCdl", cx));
            });
        });
        fixture.actor.shutdown();
    }

    /// Speed/Duration follows the shared clip eligibility facts, and the
    /// Properties panel's expression action passes the same command gate.
    #[gpui::test]
    fn c12b_sheet_commands_pass_the_availability_gate(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        let project_id = fixture.session.project.clone();
        let published = fixture.kernel.published(&project_id).unwrap();
        let (layer, add) = project::add_layer("video", None, 0., None, Default::default());
        let ack = fixture
            .kernel
            .call(
                &project_id,
                project::transaction(&published, "Add Layer", vec![add]),
            )
            .wait()
            .unwrap()
            .unwrap();
        assert!(!matches!(ack.reply, Reply::Throw(_)), "{:?}", ack.reply);
        let document = published.snapshot.doc_id;
        fixture
            .kernel
            .call(
                &project_id,
                Request::new(
                    Caller::native(),
                    SelectionCall::Layers {
                        ids: vec![layer],
                        add: false,
                    },
                )
                .with_document(document),
            )
            .wait()
            .unwrap()
            .unwrap();
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                let published = fixture.kernel.published(&project_id).unwrap();
                editor.adopt(published, cx);
                assert!(editor.command_available("speedDuration", cx));
                assert!(editor.command_available("properties.expression", cx));
            });
        });
        fixture.actor.shutdown();
    }

    /// Set Work Area Start/End run through the shared layer-command route
    /// into the timeline surface and land in the composition's stored work
    /// area, as macOS writes it.
    #[gpui::test]
    fn work_area_commands_write_the_compositions_work_area(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                timeline::mount_test(editor, cx);
                editor.seek(1., cx);
                assert!(editor.layer_command("workIn", &[], cx), "workIn routes");
                editor.seek(3., cx);
                assert!(editor.layer_command("workOut", &[], cx), "workOut routes");
            });
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let work = fixture
                .kernel
                .published(&fixture.session.project)
                .and_then(|p| crate::play_range::work_area(&p));
            if work == Some([1., 3.]) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the work area never landed in the composition (last: {work:?})"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        fixture.actor.shutdown();
    }

    #[test]
    fn region_pick_uses_the_shared_three_point_click_threshold() {
        let pick = |start, current| RegionPick {
            project: "project".into(),
            thread: "thread".into(),
            document: None,
            start,
            current,
        };
        assert_eq!(
            pick(Some([10., 10.]), Some([12.99, 12.99])).rect(),
            Some((10., 10., 0., 0.))
        );
        assert_eq!(
            pick(Some([10., 10.]), Some([13., 12.99])).rect(),
            Some((10., 10., 3., 2.99))
        );
        assert_eq!(
            pick(Some([10., 10.]), Some([12.99, 13.])).rect(),
            Some((10., 10., 2.99, 3.))
        );
    }

    #[test]
    fn the_loop_wraps_in_the_direction_of_travel() {
        // Forward: before the work area plays in, past its end wraps.
        assert_eq!(wrap_loop(0.5, 1., 3., true), 0.5);
        assert_eq!(wrap_loop(3., 1., 3., true), 1.);
        assert_eq!(wrap_loop(3.5, 1., 3., true), 1.5);
        // Reverse: the end is the entry point, not a wrap; below the start wraps.
        assert_eq!(wrap_loop(3., 1., 3., false), 3.);
        assert_eq!(wrap_loop(2., 1., 3., false), 2.);
        assert_eq!(wrap_loop(0.5, 1., 3., false), 2.5);
    }

    /// Playback is rate-aware: a reverse run started near the composition
    /// start enters from the work area's end, as the shaped run requires.
    #[gpui::test]
    fn reverse_play_enters_from_the_work_area_end(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                editor.seek(0., cx);
                let reverse = PlaybackRate { num: -1, den: 1 };
                assert!(editor.start_play(reverse, cx));
                let run = editor.playing.expect("reverse plays");
                let duration = editor.timeline.index.duration;
                assert_eq!(run.from, duration, "reverse enters at the end");
                assert!(run.repeat.is_some(), "Loop shapes the run");
                editor.pause();
            });
        });
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn a_loop_wrap_reads_wrapped_for_every_caller(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                editor.seek(2., cx);
                assert!(editor.start_play(PlaybackRate::NORMAL, cx));
                // The wall clock runs past the loop's end unwrapped; the
                // position every caller reads is the displayed, wrapped one.
                if let Some(run) = &mut editor.playing {
                    run.from = 5.;
                    run.started = Instant::now();
                }
                let (time, _) = editor.playback_time().expect("a run reads its time");
                let Some((start, end)) = editor.playing.and_then(|run| run.repeat) else {
                    panic!("Loop shapes the run");
                };
                assert!(
                    (start..end).contains(&time),
                    "wrapped {time} inside [{start}, {end})"
                );
                editor.pause();
            });
        });
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn forward_play_beyond_the_work_area_enters_its_loop(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                timeline::mount_test(editor, cx);
                editor.seek(1., cx);
                assert!(editor.layer_command("workIn", &[], cx), "workIn routes");
                editor.seek(3., cx);
                assert!(editor.layer_command("workOut", &[], cx), "workOut routes");
            });
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let work = fixture
                .kernel
                .published(&fixture.session.project)
                .and_then(|p| crate::play_range::work_area(&p));
            if work == Some([1., 3.]) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the work area never landed (last: {work:?})"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                // Past the work area's end with Loop on, forward play enters
                // the loop: one position for the audio and the picture.
                editor.seek(4., cx);
                assert!(editor.start_play(PlaybackRate::NORMAL, cx));
                let run = editor.playing.expect("forward plays");
                let Some((start, end)) = run.repeat else {
                    panic!("Loop shapes the run");
                };
                assert!(
                    (start..end).contains(&run.from),
                    "entered {} inside [{start}, {end})",
                    run.from
                );
                editor.pause();
            });
        });
        fixture.actor.shutdown();
    }

    /// Back/Forward 10 Frames step the playhead through the transport
    /// handler the menu now routes to; no argument is not a command.
    #[gpui::test]
    fn step_frames_moves_the_playhead_through_the_transport(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                timeline::mount_test(editor, cx);
                let frame = 1. / editor.timeline.index.fps.max(1.);
                let ten = [serde_json::json!(10)];
                assert!(editor.transport_command("stepFrames", &ten, false, cx));
                assert!(
                    (editor.time - 10. * frame).abs() < 1e-9,
                    "forward ten frames: {}",
                    editor.time
                );
                let back = [serde_json::json!(-10)];
                assert!(editor.transport_command("stepFrames", &back, false, cx));
                assert!(
                    editor.time.abs() < 1e-9,
                    "back ten returns to the start: {}",
                    editor.time
                );
                assert!(
                    !editor.transport_command("stepFrames", &[], false, cx),
                    "no argument is not a command"
                );
            });
        });
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn composition_sheet_events_validate_and_cancel_without_writing(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        let project = fixture.session.project.clone();
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                let context = crate::dialogs::kernel::Context::capture(&editor.kernel, &project)
                    .expect("open composition context");
                let seed = context.composition_draft(true).expect("composition draft");
                let surface = seed.surface(
                    crate::surfaces::dialog_model::DialogId("composition:test".into()),
                    crate::surfaces::dialog_model::WindowId(project.clone()),
                    true,
                    0,
                );
                let open = editor
                    .sheet_host
                    .open_blueprint(
                        &WindowRef::new(31),
                        crate::seams::sheet::surface_blueprint(&surface),
                        surface.first_selected.as_deref(),
                    )
                    .unwrap();
                let sheet = open.id;
                editor.composition_sheet = Some(c12a::CompositionSheet {
                    context,
                    seed,
                    settings: true,
                    sheet,
                });
                let revision = editor.published.as_ref().unwrap().revision();
                editor.sheet_host.set_text(sheet, "fps", "0");
                assert!(!editor.composition_action(
                    &SheetEvent::Committed {
                        id: "fps".into(),
                        value: "0".into(),
                    },
                    cx,
                ));
                assert_eq!(
                    editor.sheet_host.description(sheet, "fps").as_deref(),
                    Some(crate::dialogs::RATE_ERROR)
                );
                editor.sheet_host.set_text(sheet, "duration", "0");
                assert!(!editor.composition_action(
                    &SheetEvent::Committed {
                        id: "duration".into(),
                        value: "0".into(),
                    },
                    cx,
                ));
                assert_eq!(
                    editor.sheet_host.description(sheet, "duration").as_deref(),
                    Some(crate::dialogs::DURATION_ERROR),
                    "validation must not be overwritten by the duration helper"
                );
                assert!(editor.composition_action(&SheetEvent::Cancelled, cx));
                assert!(editor.composition_sheet.is_none());
                assert_eq!(
                    editor.kernel.published(&project).unwrap().revision(),
                    revision,
                    "cancel writes no composition settings"
                );
            });
        });
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn keyframe_sheet_events_validate_and_cancel_without_writing(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        let project = fixture.session.project.clone();
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                let context = crate::dialogs::kernel::Context::capture(&editor.kernel, &project)
                    .expect("open composition context");
                let surface = crate::dialogs::ScaleDraft::default().surface(
                    crate::surfaces::dialog_model::DialogId("keyframes:test".into()),
                    crate::surfaces::dialog_model::WindowId(project.clone()),
                );
                let open = editor
                    .sheet_host
                    .open_blueprint(
                        &WindowRef::new(32),
                        crate::seams::sheet::surface_blueprint(&surface),
                        surface.first_selected.as_deref(),
                    )
                    .unwrap();
                let sheet = open.id;
                let seeded = crate::dialogs::keyframe_sheet_model::Fields::read(|id| {
                    editor.sheet_host.text(sheet, id)
                });
                editor.keyframe_sheet = Some(c12a::KeyframeSheet {
                    kind: crate::dialogs::keyframe_sheet_model::Kind::Scale,
                    ids: vec!["missing".into()],
                    context,
                    seeded,
                    sheet,
                });
                let revision = editor.published.as_ref().unwrap().revision();
                editor.sheet_host.set_text(sheet, "time", "0");
                assert!(!editor.keyframe_action(
                    &SheetEvent::Changed {
                        id: "time".into(),
                        value: "0".into(),
                    },
                    cx,
                ));
                assert_eq!(
                    editor.sheet_host.description(sheet, "time").as_deref(),
                    Some(crate::dialogs::TIME_PERCENT_ERROR)
                );
                editor.sheet_host.set_text(sheet, "time", "50");
                assert!(!editor.keyframe_action(
                    &SheetEvent::Changed {
                        id: "time".into(),
                        value: "50".into(),
                    },
                    cx,
                ));
                assert_eq!(
                    editor.sheet_host.description(sheet, "time").as_deref(),
                    Some("")
                );
                assert!(editor.keyframe_action(&SheetEvent::Cancelled, cx));
                assert!(editor.keyframe_sheet.is_none());
                assert_eq!(
                    editor.kernel.published(&project).unwrap().revision(),
                    revision,
                    "cancel writes no keyframe edit"
                );
            });
        });
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn precompose_sheet_radio_events_are_exclusive_and_cancel_writes_nothing(
        cx: &mut gpui::TestAppContext,
    ) {
        let fixture = opened_editor(cx);
        let project = fixture.session.project.clone();
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                let seed = crate::dialogs::PrecomposeDraft {
                    name: "Pre-comp 1".into(),
                    layer_name: Some("Layer".into()),
                    can_leave: true,
                    leave: false,
                    adjust_duration: false,
                    size_to_selection: false,
                    open_after: false,
                };
                let surface = seed.surface(
                    crate::surfaces::dialog_model::DialogId("precompose:test".into()),
                    crate::surfaces::dialog_model::WindowId(project.clone()),
                );
                let open = editor
                    .sheet_host
                    .open_blueprint(
                        &WindowRef::new(33),
                        crate::seams::sheet::surface_blueprint(&surface),
                        surface.first_selected.as_deref(),
                    )
                    .unwrap();
                let sheet = open.id;
                editor.precompose_sheet = Some(c12a::PrecomposeSheet { seed, sheet });
                let revision = editor.published.as_ref().unwrap().revision();
                editor.sheet_host.set_choice(sheet, "leave", true);
                assert!(!editor.precompose_action(&SheetEvent::Action("leave".into()), cx));
                assert!(editor.sheet_host.choice(sheet, "leave"));
                assert!(!editor.sheet_host.choice(sheet, "move"));
                editor.sheet_host.set_choice(sheet, "move", true);
                assert!(!editor.precompose_action(&SheetEvent::Action("move".into()), cx));
                assert!(editor.sheet_host.choice(sheet, "move"));
                assert!(!editor.sheet_host.choice(sheet, "leave"));
                assert!(editor.precompose_action(&SheetEvent::Cancelled, cx));
                assert!(editor.precompose_sheet.is_none());
                assert_eq!(
                    editor.kernel.published(&project).unwrap().revision(),
                    revision,
                    "cancel writes no precompose"
                );
            });
        });
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn speed_sheet_cancel_writes_nothing(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        let project = fixture.session.project.clone();
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                let draft = crate::surfaces::speed_sheet_model::Draft {
                    layer_id: "clip".into(),
                    name: "Clip".into(),
                    speed: Some(1.0),
                    duration: 4.0,
                    keep_pitch: true,
                    ripple: false,
                };
                let open = editor
                    .sheet_host
                    .open_blueprint(&WindowRef::new(35), draft.blueprint(), Some("speed"))
                    .unwrap();
                let sheet = open.id;
                let seeded = crate::surfaces::speed_sheet_model::Fields::read(|id| {
                    editor.sheet_host.text(sheet, id)
                });
                editor.speed_sheet = Some(c12b::SpeedSheet {
                    draft,
                    seeded,
                    time: 0.,
                    source: PlanSource::capture(editor.published.as_ref().unwrap()),
                    sheet,
                });
                let revision = editor.published.as_ref().unwrap().revision();
                assert!(editor.speed_action(&SheetEvent::Cancelled, cx));
                assert!(editor.speed_sheet.is_none());
                assert_eq!(
                    editor.kernel.published(&project).unwrap().revision(),
                    revision,
                    "cancel writes no speed edit"
                );
            });
        });
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn stale_speed_apply_reports_that_the_project_changed(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        let project = fixture.session.project.clone();
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                let source = PlanSource::capture(editor.published.as_ref().unwrap());
                let published = fixture.kernel.published(&project).unwrap();
                let (_, add) = project::add_layer("solid", None, 0., None, Default::default());
                let ack = fixture
                    .kernel
                    .call(
                        &project,
                        project::transaction(&published, "Add Layer", vec![add]),
                    )
                    .wait()
                    .unwrap()
                    .unwrap();
                assert!(!matches!(ack.reply, Reply::Throw(_)), "{:?}", ack.reply);
                let latest = fixture.kernel.published(&project).unwrap();
                editor.adopt(latest, cx);

                let draft = crate::surfaces::speed_sheet_model::Draft {
                    layer_id: "missing".into(),
                    name: "Clip".into(),
                    speed: Some(1.0),
                    duration: 4.0,
                    keep_pitch: true,
                    ripple: false,
                };
                let open = editor
                    .sheet_host
                    .open_blueprint(&WindowRef::new(37), draft.blueprint(), Some("speed"))
                    .unwrap();
                let sheet = open.id;
                editor.sheet_host.set_text(sheet, "speed", "200");
                editor.speed_sheet = Some(c12b::SpeedSheet {
                    draft,
                    seeded: crate::surfaces::speed_sheet_model::Fields {
                        speed: "100".into(),
                        duration: "4".into(),
                        reverse: false,
                        keep_pitch: true,
                        ripple: false,
                    },
                    time: 0.,
                    source,
                    sheet,
                });
                assert!(editor.speed_action(&SheetEvent::Action("apply".into()), cx));
                assert_eq!(editor.status, COMMAND_CANCELLED);
            });
        });
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn expression_sheet_events_validate_mark_and_cancel_without_writing(
        cx: &mut gpui::TestAppContext,
    ) {
        let fixture = opened_editor(cx);
        let project = fixture.session.project.clone();
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                let document = editor.published.as_ref().unwrap().snapshot.doc_id;
                let target = crate::surfaces::expression_sheet_model::Target {
                    document,
                    subject: "Layer · Position".into(),
                    source: Some("t".into()),
                    targets: vec![("layer".into(), "position.x".into())],
                };
                let open = editor
                    .sheet_host
                    .open_blueprint(&WindowRef::new(36), target.blueprint(), Some("expression"))
                    .unwrap();
                let sheet = open.id;
                editor.expression_sheet = Some(c12b::ExpressionSheet { target, sheet });
                let revision = editor.published.as_ref().unwrap().revision();
                editor.sheet_host.set_text(sheet, "expression", "1 +");
                assert!(!editor.expression_action(
                    &SheetEvent::Changed {
                        id: "expression".into(),
                        value: "1 +".into(),
                    },
                    cx,
                ));
                assert!(
                    !editor
                        .sheet_host
                        .description(sheet, "expression")
                        .unwrap_or_default()
                        .is_empty()
                );
                assert_eq!(
                    editor.sheet_host.mark_state(sheet, "expression"),
                    Some((Some(3), pm_shell::scale().colors.danger))
                );
                assert_eq!(editor.sheet_host.enabled_state(sheet, "apply"), Some(false));
                assert!(editor.expression_action(&SheetEvent::Cancelled, cx));
                assert!(editor.expression_sheet.is_none());
                assert_eq!(
                    editor.kernel.published(&project).unwrap().revision(),
                    revision,
                    "cancel writes no expression edit"
                );
            });
        });
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn interpret_sheet_cancel_writes_nothing(cx: &mut gpui::TestAppContext) {
        let fixture = opened_editor(cx);
        let project = fixture.session.project.clone();
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                let chosen = pm_media::interpret::Interpretation::default();
                let surface = crate::surfaces::interpret_model::surface(
                    crate::surfaces::dialog_model::DialogId("interpret:test".into()),
                    crate::surfaces::dialog_model::WindowId(project.clone()),
                    "Clip.mov",
                    true,
                    &chosen,
                    None,
                    false,
                );
                let opened = crate::surfaces::interpret_model::Chosen::shown(&surface);
                let open = editor
                    .sheet_host
                    .open_blueprint(
                        &WindowRef::new(34),
                        crate::seams::sheet::surface_blueprint(&surface),
                        None,
                    )
                    .unwrap();
                editor.interpret_sheet = Some(c12a::InterpretSheet {
                    asset: "asset".into(),
                    opened,
                    sheet: open.id,
                });
                let revision = editor.published.as_ref().unwrap().revision();
                assert!(editor.interpret_action(&SheetEvent::Cancelled, cx));
                assert!(editor.interpret_sheet.is_none());
                assert_eq!(
                    editor.kernel.published(&project).unwrap().revision(),
                    revision,
                    "cancel writes no interpretation"
                );
            });
        });
        fixture.actor.shutdown();
    }
}
