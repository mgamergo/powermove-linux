//! Mount the authored panel bundles in the shared dock host.
use super::{
    Editor,
    export::{ActiveExport, ExportDestination, ExportRetry},
    panel_view::PanelView,
};
use crate::platform::PlatformIo;
use crate::seams::file_drop::FileDrops;
use crate::seams::window::WindowRef;
use gpui::{prelude::*, *};
use pm_builtins::{Builtins, PlatformRequest};
use pm_design::Tokens;
use pm_engine_service::runtime::ViewerMedia;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

/// Whether resolved viewer media still belongs to `table`. A runtime owner that
/// is not Linux viewer media was generation-checked by the runtime before install.
pub(super) fn viewer_media_matches(
    media: &ViewerMedia,
    table: &pm_kernel::project_io::MediaTable,
) -> bool {
    media
        .owner()
        .downcast::<pm_engine_service::linux_viewer::Media>()
        .map_or(true, |viewer| viewer.matches(table))
}

pub(super) const PROJECT_PANELS: &[&str] = &[
    "assets",
    "inspector",
    "layer-effects",
    "fxbrowser",
    "color",
    "easing",
    "viewer",
    "export",
];
const APPLICATION_PANELS: &[&str] = &["settings", "agent"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum PanelMenuAnswer {
    Id,
    AgentValue,
}

pub(super) struct PanelContextMenu {
    pub runtime: Arc<Builtins>,
    pub request: u64,
    pub options: Vec<Value>,
    panel: String,
    token: String,
    entries: Vec<pm_shell::menu::MenuEntry>,
    answer: PanelMenuAnswer,
}

#[derive(Default)]
pub(super) struct Panels {
    pub application: Option<Mounted>,
    pub project: Option<Mounted>,
    pub(super) windows: BTreeMap<&'static str, AnyWindowHandle>,
    pub(super) open: HashSet<String>,
    parking: std::sync::Arc<std::sync::Mutex<HashSet<String>>>,
    pub(super) context_menus: HashMap<String, PanelContextMenu>,
    pub host: Option<std::rc::Rc<std::cell::RefCell<pm_shell::Host>>>,
    project_grid: bool,
    settings_sidebar: Value,
    pub(super) export: Option<ActiveExport>,
    pub(super) export_busy: bool,
    pub(super) export_starting: bool,
    pub(super) export_destinations: BTreeMap<(u64, String), ExportDestination>,
    pub(super) export_retry: Option<ExportRetry>,
    pub(super) export_completed: Option<PathBuf>,
    pub(super) queue_runtime: QueueRuntime,
    ready: bool,
}

#[derive(Clone, Default)]
pub(super) struct QueueRuntime(Arc<Mutex<Option<Arc<Builtins>>>>);

impl QueueRuntime {
    fn mount(&self, runtime: &Arc<Builtins>) {
        *self.0.lock().unwrap() = Some(runtime.clone());
    }

    pub(super) fn publish(&self, queue: &crate::render_queue::Queue) {
        let runtime = self.0.lock().unwrap().clone();
        if let Some(runtime) = runtime {
            let _ = runtime.observe_render_queue(queue.projection());
        }
    }
}

impl Panels {
    pub(super) fn grade_views(&self) -> Vec<Entity<PanelView>> {
        [self.application.as_ref(), self.project.as_ref()]
            .into_iter()
            .flatten()
            .flat_map(|mounted| mounted.views.values().cloned())
            .collect()
    }

    pub(super) fn settle_colours(&mut self, cx: &mut App) {
        for mounted in [self.application.as_mut(), self.project.as_mut()]
            .into_iter()
            .flatten()
        {
            mounted.settle_colours(cx);
        }
    }

    pub(super) fn colour_open(&self, cx: &App) -> bool {
        [self.application.as_ref(), self.project.as_ref()]
            .into_iter()
            .flatten()
            .any(|mounted| mounted.colour_open(cx))
    }
}

impl Mounted {
    fn settle_colours(&mut self, cx: &mut App) {
        for view in self.views.values() {
            let _ = view.update(cx, |view, cx| {
                view.settle_colour(cx);
            });
        }
    }

    fn colour_open(&self, cx: &App) -> bool {
        self.views
            .values()
            .any(|view| view.read(cx).colour_activity_open())
    }
}

pub(super) struct Mounted {
    pub(super) runtime: Arc<Builtins>,
    views: BTreeMap<String, Entity<PanelView>>,
    _wake: Task<()>,
    publish: async_channel::Sender<PanelUpdate>,
    _poster_workers: PosterWorkers,
    _publisher: Task<()>,
}

struct PanelUpdate {
    published: Arc<super::Published>,
    time: f64,
    playing: bool,
    looping: bool,
    stage: [f32; 2],
    frame_loading: bool,
    frame_failed: bool,
    channels: &'static str,
    /// Auto's measured scale: the picture the viewer drew, which the chrome
    /// shows rather than claiming the choice is exact.
    effective_quality: f64,
    media: Option<Arc<ViewerMedia>>,
    originals: BTreeMap<String, PathBuf>,
    pro_media: Arc<crate::pro_media::ProMedia>,
    profile: PathBuf,
    settings_facts: Value,
}

pub(super) fn linux_ffmpeg() -> Option<PathBuf> {
    std::env::var_os("POWERMOVE_FFMPEG")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| {
            std::env::var_os("PM_FFMPEG_DIR")
                .map(|dir| PathBuf::from(dir).join("bin/ffmpeg"))
                .filter(|path| path.is_file())
        })
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|dir| dir.join("ffmpeg")))
                .filter(|path| path.is_file())
        })
        .or_else(|| {
            PathBuf::from("/usr/bin/ffmpeg")
                .is_file()
                .then(|| PathBuf::from("/usr/bin/ffmpeg"))
        })
}

struct PosterJob {
    generation: u64,
    item: crate::media_thumbs::Item,
    source: String,
    dir: PathBuf,
    ffmpeg: Option<PathBuf>,
    /// Keeps the resolved owner of `item.path` alive while the job waits and runs.
    _media: Arc<dyn std::any::Any + Send + Sync>,
}

struct PosterDone {
    generation: u64,
    asset: String,
    source: String,
    made: Option<(String, PathBuf)>,
}

struct MediaObserveRequest {
    serial: u64,
    generation: u64,
    stamp: pm_panel_media::Stamp,
    snapshot: pm_kernel::Snapshot,
    originals: BTreeMap<String, PathBuf>,
}

struct MediaObserved {
    serial: u64,
    generation: u64,
    stamp: pm_panel_media::Stamp,
    originals: BTreeMap<String, PathBuf>,
    result: Result<pm_panel_media::readiness::ObservedRuntime, String>,
}

enum PublisherEvent {
    Poster(PosterDone),
    Media(MediaObserved),
}

struct Poster {
    source: String,
    key: String,
}

struct MediaPublication {
    stamp: pm_panel_media::Stamp,
    originals: BTreeMap<String, PathBuf>,
    observed: pm_panel_media::readiness::ObservedRuntime,
}

fn pending_media_publication(
    stamp: pm_panel_media::Stamp,
    originals: BTreeMap<String, PathBuf>,
) -> MediaPublication {
    MediaPublication {
        observed: pm_panel_media::readiness::ObservedRuntime::new(stamp.clone(), BTreeMap::new()),
        stamp,
        originals,
    }
}

struct PosterWorkers {
    jobs: async_channel::Sender<PosterJob>,
    cancel: Arc<AtomicBool>,
}

impl PosterWorkers {
    fn new(events: async_channel::Sender<PublisherEvent>) -> Self {
        let (jobs, pending) = async_channel::bounded::<PosterJob>(64);
        let workers = Self {
            jobs,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        for worker in 0..crate::media_thumbs::AT_ONCE {
            let pending = pending.clone();
            let events = events.clone();
            let cancel = workers.cancel.clone();
            let spawn = std::thread::Builder::new()
                .name(format!("panel poster {worker}"))
                .spawn(move || {
                    while let Ok(job) = pending.recv_blocking() {
                        if cancel.load(Ordering::Acquire) {
                            continue;
                        }
                        let made = crate::media_thumbs::make_cancellable(
                            &job.dir,
                            &job.item,
                            job.ffmpeg.as_deref(),
                            Some(cancel.as_ref()),
                        );
                        if events
                            .send_blocking(PublisherEvent::Poster(PosterDone {
                                generation: job.generation,
                                asset: job.item.asset.clone(),
                                source: job.source.clone(),
                                made,
                            }))
                            .is_err()
                        {
                            break;
                        }
                    }
                });
            if let Err(error) = spawn {
                eprintln!("Panel poster worker {worker}: {error}");
            }
        }
        workers
    }

    fn sender(&self) -> async_channel::Sender<PosterJob> {
        self.jobs.clone()
    }
}

impl Drop for PosterWorkers {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.jobs.close();
    }
}

fn observe_worker(
    events: async_channel::Sender<PublisherEvent>,
) -> async_channel::Sender<MediaObserveRequest> {
    let (requests, pending) = async_channel::bounded::<MediaObserveRequest>(1);
    let spawn = std::thread::Builder::new()
        .name("panel media observe".into())
        .spawn(move || {
            let probes = pm_builtins::delivery::MediaProbes::default();
            while let Ok(mut request) = pending.recv_blocking() {
                while let Ok(newer) = pending.try_recv() {
                    request = newer;
                }
                let result = pm_builtins::delivery::observe_media(
                    &request.stamp.project,
                    &request.snapshot,
                    &request.originals,
                    &BTreeMap::new(),
                    &probes,
                );
                if events
                    .send_blocking(PublisherEvent::Media(MediaObserved {
                        serial: request.serial,
                        generation: request.generation,
                        stamp: request.stamp,
                        originals: request.originals,
                        result,
                    }))
                    .is_err()
                {
                    break;
                }
            }
        });
    if let Err(error) = spawn {
        eprintln!("Panel media observer: {error}");
    }
    requests
}

fn poster_list(posters: &BTreeMap<String, Poster>) -> Vec<(String, String)> {
    posters
        .iter()
        .map(|(asset, poster)| (asset.clone(), poster.key.clone()))
        .collect()
}

fn rendition_status(status: crate::pro_media::Status) -> pm_panel_media::ProxyStatus {
    use crate::pro_media::Status;
    use pm_panel_media::ProxyStatus;
    match status {
        Status::Absent => ProxyStatus::Absent,
        Status::Queued => ProxyStatus::Queued,
        Status::Creating { percent } => ProxyStatus::Generating { percent },
        Status::Ready => ProxyStatus::Ready {
            version: "generated".into(),
        },
        Status::Failed => ProxyStatus::Failed("The task couldn’t be completed.".into()),
    }
}

fn apply_renditions(
    runtime: pm_panel_media::readiness::ObservedRuntime,
    pro_media: &crate::pro_media::ProMedia,
    project: &str,
    originals: &BTreeMap<String, PathBuf>,
) -> pm_panel_media::readiness::ObservedRuntime {
    runtime.with_states(|asset, state| {
        let (proxy, optimized) =
            pro_media.status(project, asset, originals.get(asset).map(PathBuf::as_path));
        state.proxy = rendition_status(proxy);
        state.optimized = rendition_status(optimized);
        state.play_original = pro_media.plays_original(project, asset);
    })
}

fn rendition_signature(
    pro_media: &crate::pro_media::ProMedia,
    project: &str,
    originals: &BTreeMap<String, PathBuf>,
) -> Vec<(
    String,
    crate::pro_media::Status,
    crate::pro_media::Status,
    bool,
)> {
    originals
        .keys()
        .map(|asset| {
            let (proxy, optimized) =
                pro_media.status(project, asset, originals.get(asset).map(PathBuf::as_path));
            (
                asset.clone(),
                proxy,
                optimized,
                pro_media.plays_original(project, asset),
            )
        })
        .collect()
}

fn media_with_posters(
    media: &MediaPublication,
    posters: &BTreeMap<String, Poster>,
    pro_media: &crate::pro_media::ProMedia,
) -> pm_panel_media::readiness::ObservedRuntime {
    let runtime = media
        .observed
        .clone()
        .with_states(|asset, state| {
            if !posters.contains_key(asset) {
                state.poster = None;
            }
        })
        .with_posters(media.stamp.clone(), poster_list(posters));
    apply_renditions(runtime, pro_media, &media.stamp.project, &media.originals)
}

fn publish_posters(
    runtime: &Builtins,
    media: &MediaPublication,
    posters: &BTreeMap<String, Poster>,
    pro_media: &crate::pro_media::ProMedia,
) {
    runtime.update_media(
        media.originals.clone(),
        media_with_posters(media, posters, pro_media),
    );
}

fn publish_media_update(changed: bool, posters_changed: bool, renditions_changed: bool) -> bool {
    changed || posters_changed || renditions_changed
}

fn finish_poster_state(
    posters: &mut BTreeMap<String, Poster>,
    queued: &mut BTreeMap<String, String>,
    failed: &mut HashSet<(String, String)>,
    done: PosterDone,
) -> Option<Option<(String, PathBuf)>> {
    if queued.get(&done.asset) != Some(&done.source) {
        return None;
    }
    queued.remove(&done.asset);
    let Some((key, file)) = done.made else {
        failed.insert((done.asset, done.source));
        return Some(None);
    };
    posters.insert(
        done.asset,
        Poster {
            source: done.source,
            key: key.clone(),
        },
    );
    Some(Some((key, file)))
}

fn finish_poster(
    runtime: &Builtins,
    generation: u64,
    media: &mut Option<MediaPublication>,
    posters: &mut BTreeMap<String, Poster>,
    queued: &mut BTreeMap<String, String>,
    failed: &mut HashSet<(String, String)>,
    done: PosterDone,
    pro_media: &crate::pro_media::ProMedia,
) -> (bool, bool) {
    if generation != done.generation {
        return (false, true);
    }
    let Some(made) = finish_poster_state(posters, queued, failed, done) else {
        return (false, true);
    };
    let Some((key, file)) = made else {
        return (false, true);
    };
    crate::media_thumbs::register(&key, file);
    let Some(media) = media.as_ref() else {
        return (false, true);
    };
    publish_posters(runtime, media, posters, pro_media);
    (true, true)
}

fn pump_poster_jobs(jobs: &async_channel::Sender<PosterJob>, waiting: &mut VecDeque<PosterJob>) {
    while let Some(job) = waiting.pop_front() {
        match jobs.try_send(job) {
            Ok(()) => {}
            Err(error) => {
                waiting.push_front(error.into_inner());
                break;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn queue_poster_item(
    id: String,
    item: crate::media_thumbs::Item,
    source: String,
    generation: u64,
    thumbnails: &Path,
    ffmpeg: &Option<PathBuf>,
    media: Arc<dyn std::any::Any + Send + Sync>,
    posters: &mut BTreeMap<String, Poster>,
    waiting: &mut VecDeque<PosterJob>,
    queued: &mut BTreeMap<String, String>,
    failed: &mut HashSet<(String, String)>,
) -> bool {
    if posters
        .get(&id)
        .is_some_and(|poster| poster.source == source)
    {
        return false;
    }
    let changed = posters.remove(&id).is_some();
    if queued.get(&id) == Some(&source) {
        return changed;
    }
    waiting.retain(|job| job.item.asset != id);
    queued.remove(&id);
    if failed.contains(&(id.clone(), source.clone())) {
        return changed;
    }
    if let Some((key, file)) = crate::media_thumbs::cached(thumbnails, &item) {
        crate::media_thumbs::register(&key, file);
        posters.insert(id, Poster { source, key });
        true
    } else {
        queued.insert(id.clone(), source.clone());
        waiting.push_back(PosterJob {
            generation,
            item,
            source,
            dir: thumbnails.to_owned(),
            ffmpeg: ffmpeg.clone(),
            _media: media,
        });
        changed
    }
}

#[allow(clippy::too_many_arguments)]
fn queue_posters(
    jobs: &async_channel::Sender<PosterJob>,
    update: &PanelUpdate,
    media: &Arc<ViewerMedia>,
    originals: &BTreeMap<String, PathBuf>,
    generation: u64,
    posters: &mut BTreeMap<String, Poster>,
    waiting: &mut VecDeque<PosterJob>,
    queued: &mut BTreeMap<String, String>,
    failed: &mut HashSet<(String, String)>,
) -> bool {
    let Some(assets) = update
        .published
        .snapshot
        .root()
        .and_then(|root| root.get("assets"))
        .map(|assets| assets.kind())
    else {
        return false;
    };
    let pm_model::doc::NodeKind::Object(assets) = assets else {
        return false;
    };
    let ffmpeg = linux_ffmpeg();
    let thumbnails = crate::media_thumbs::cache_dir(&update.profile);
    let mut items = Vec::new();
    let mut current = HashSet::new();
    for (id, record) in assets.iter() {
        let Some(id) = id.as_str() else { continue };
        let Some(path) = originals.get(id).cloned() else {
            continue;
        };
        let Some(item) = crate::media_thumbs::item_of(id, record, path) else {
            continue;
        };
        let Some(source) = crate::media_thumbs::item_source_key(&item) else {
            continue;
        };
        current.insert(id.to_owned());
        items.push((id.to_owned(), item, source));
    }
    let poster_count = posters.len();
    posters.retain(|asset, _| current.contains(asset));
    let mut changed = posters.len() != poster_count;
    queued.retain(|asset, _| current.contains(asset));
    waiting.retain(|job| current.contains(&job.item.asset));
    failed.retain(|(asset, _)| current.contains(asset));
    for (id, item, source) in items {
        changed |= queue_poster_item(
            id,
            item,
            source,
            generation,
            &thumbnails,
            &ffmpeg,
            media.clone(),
            posters,
            waiting,
            queued,
            failed,
        );
    }
    pump_poster_jobs(jobs, waiting);
    changed
}

fn panel_transport<T, U>() -> (
    async_channel::Sender<T>,
    async_channel::Receiver<T>,
    async_channel::Sender<U>,
    async_channel::Receiver<U>,
) {
    let (updates, update_receiver) = async_channel::bounded(1);
    let (events, event_receiver) = async_channel::unbounded();
    (updates, update_receiver, events, event_receiver)
}

const POSTER_COMPLETIONS_BEFORE_UPDATE: usize = 8;

enum PublisherInput<T, U> {
    Update(Result<T, async_channel::RecvError>),
    Event(Result<U, async_channel::RecvError>),
}

async fn next_input<T, U>(
    updates: &async_channel::Receiver<T>,
    events: &async_channel::Receiver<U>,
    updates_first: bool,
) -> PublisherInput<T, U> {
    use std::{future::Future, task::Poll};
    let mut update = Box::pin(updates.recv());
    let mut event = Box::pin(events.recv());
    std::future::poll_fn(move |cx| {
        if updates_first {
            if let Poll::Ready(update) = Future::poll(update.as_mut(), cx) {
                return Poll::Ready(PublisherInput::Update(update));
            }
            if let Poll::Ready(event) = Future::poll(event.as_mut(), cx) {
                return Poll::Ready(PublisherInput::Event(event));
            }
        } else {
            if let Poll::Ready(event) = Future::poll(event.as_mut(), cx) {
                return Poll::Ready(PublisherInput::Event(event));
            }
            if let Poll::Ready(update) = Future::poll(update.as_mut(), cx) {
                return Poll::Ready(PublisherInput::Update(update));
            }
        }
        Poll::Pending
    })
    .await
}

async fn publish_now(runtime: &Builtins) {
    for (id, ticket) in runtime.publish() {
        if let Ok(ticket) = ticket
            && let Err(error) = ticket.await
            && error != pm_runtime_v8::Error::Superseded
        {
            eprintln!("Panel {id} publish: {error}");
        }
    }
}

async fn publish(
    runtime: Arc<Builtins>,
    updates: async_channel::Receiver<PanelUpdate>,
    events: async_channel::Receiver<PublisherEvent>,
    event_sender: async_channel::Sender<PublisherEvent>,
    poster_jobs: async_channel::Sender<PosterJob>,
) {
    let observe_requests = observe_worker(event_sender.clone());
    let _event_sender = event_sender;
    let mut media_publication = None;
    let mut posters = BTreeMap::new();
    let mut waiting = VecDeque::new();
    let mut queued = BTreeMap::new();
    let mut failed = HashSet::new();
    let mut document = None;
    let mut generation = 0u64;
    let mut probe_serial = 0u64;
    let mut latest_media: Option<Arc<ViewerMedia>> = None;
    let mut latest_revision = None;
    let mut latest_pro_media: Option<Arc<crate::pro_media::ProMedia>> = None;
    let mut latest_renditions = None;
    let mut poster_completions = 0usize;
    loop {
        let mut publish = false;
        match next_input(
            &updates,
            &events,
            poster_completions >= POSTER_COMPLETIONS_BEFORE_UPDATE,
        )
        .await
        {
            PublisherInput::Update(Ok(update)) => {
                poster_completions = 0;
                let mut facts = json!({
                    "time": update.time, "playhead": update.time, "playing": update.playing,
                    "looping": update.looping, "stage": update.stage,
                    "frameLoading": update.frame_loading, "frameFailed": update.frame_failed,
                    "channels": update.channels,
                    "effectiveQuality": update.effective_quality,
                });
                if let (Some(facts), Some(settings)) =
                    (facts.as_object_mut(), update.settings_facts.as_object())
                {
                    for (key, value) in settings {
                        facts.insert(key.clone(), value.clone());
                    }
                }
                runtime.update_facts(facts);
                if let Some(media) = update.media.clone() {
                    let stamp = pm_panel_media::Stamp {
                        project: update.published.project.clone(),
                        document: update.published.snapshot.doc_id,
                        revision: update.published.revision(),
                    };
                    let this_document = (stamp.project.clone(), stamp.document);
                    if document.as_ref() != Some(&this_document) {
                        generation += 1;
                        document = Some(this_document);
                        media_publication = None;
                        posters.clear();
                        waiting.clear();
                        queued.clear();
                        failed.clear();
                        latest_media = None;
                        latest_revision = None;
                        latest_renditions = None;
                    }
                    latest_pro_media = Some(update.pro_media.clone());
                    let originals = &update.originals;
                    let posters_changed = queue_posters(
                        &poster_jobs,
                        &update,
                        &media,
                        originals,
                        generation,
                        &mut posters,
                        &mut waiting,
                        &mut queued,
                        &mut failed,
                    );
                    let changed = latest_media
                        .as_ref()
                        .is_none_or(|old| !Arc::ptr_eq(old, &media))
                        || latest_revision != Some(stamp.revision);
                    let renditions =
                        rendition_signature(&update.pro_media, &stamp.project, originals);
                    let renditions_changed = latest_renditions.as_ref() != Some(&renditions);
                    latest_renditions = Some(renditions);
                    if changed {
                        probe_serial += 1;
                        media_publication =
                            Some(pending_media_publication(stamp.clone(), originals.clone()));
                        latest_media = Some(media.clone());
                        latest_revision = Some(stamp.revision);
                        let _ = observe_requests.force_send(MediaObserveRequest {
                            serial: probe_serial,
                            generation,
                            stamp,
                            snapshot: update.published.snapshot.clone(),
                            originals: originals.clone(),
                        });
                    }
                    if publish_media_update(changed, posters_changed, renditions_changed)
                        && let Some(publication) = media_publication.as_ref()
                    {
                        publish_posters(&runtime, publication, &posters, &update.pro_media);
                    }
                }
                publish = true;
            }
            PublisherInput::Event(Ok(PublisherEvent::Poster(done))) => {
                poster_completions += 1;
                let (update_media, finished) = if let Some(pro_media) = latest_pro_media.clone() {
                    finish_poster(
                        &runtime,
                        generation,
                        &mut media_publication,
                        &mut posters,
                        &mut queued,
                        &mut failed,
                        done,
                        &pro_media,
                    )
                } else {
                    (false, true)
                };
                if finished {
                    pump_poster_jobs(&poster_jobs, &mut waiting);
                }
                publish = update_media;
            }
            PublisherInput::Event(Ok(PublisherEvent::Media(observed))) => {
                if observed.serial == probe_serial && observed.generation == generation {
                    match observed.result {
                        Ok(observed_runtime) => {
                            let publication = MediaPublication {
                                stamp: observed.stamp.clone(),
                                originals: observed.originals.clone(),
                                observed: observed_runtime,
                            };
                            if let Some(pro_media) = latest_pro_media.clone() {
                                publish_posters(&runtime, &publication, &posters, &pro_media);
                                media_publication = Some(publication);
                                publish = true;
                            }
                        }
                        Err(error) => eprintln!("Project media: {error}"),
                    }
                }
            }
            PublisherInput::Update(Err(_)) | PublisherInput::Event(Err(_)) => break,
        }
        if publish {
            publish_now(&runtime).await;
        }
    }
}

fn panel_menu_rows(
    values: &[Value],
    token: &str,
    index: &mut usize,
) -> Vec<pm_shell::menu::MenuEntry> {
    values
        .iter()
        .filter_map(|row| {
            let current = *index;
            *index += 1;
            if row.is_null() || row.get("separator") == Some(&Value::Bool(true)) {
                return Some(pm_shell::menu::MenuEntry::separator());
            }
            let label = row["label"].as_str()?;
            if let Some(children) = row["children"].as_array() {
                return Some(pm_shell::menu::MenuEntry::submenu(
                    label,
                    panel_menu_rows(children, token, index),
                ));
            }
            if row["header"] == true {
                return Some(pm_shell::menu::MenuEntry::header(label));
            }
            let mut item = pm_shell::menu::MenuEntry::item(
                label,
                format!("linux.panel.menu.{token}.{current}"),
            )
            .checked(row["checked"] == true);
            item.enabled = row["disabled"] != true;
            Some(item)
        })
        .collect()
}

/// The Agent composer's menu rows. The authored model's `value` is the reply;
/// categories become non-choice headings and `separatorAfter` stays cosmetic,
/// so row indices continue to name the original flat option list.
fn agent_menu_rows(values: &[Value], token: &str) -> Vec<pm_shell::menu::MenuEntry> {
    let mut rows = Vec::new();
    let mut last_category: Option<&str> = None;
    for (index, row) in values.iter().enumerate() {
        let Some(label) = row["label"].as_str() else {
            continue;
        };
        let category = row["category"].as_str();
        if category.is_some() && category != last_category {
            rows.push(pm_shell::menu::MenuEntry::header(category.unwrap()));
        }
        last_category = category;
        let informational = row["informational"] == true || row["kind"] == "heading";
        let mut item = if informational {
            pm_shell::menu::MenuEntry::header(label)
        } else {
            pm_shell::menu::MenuEntry::item(label, format!("linux.panel.menu.{token}.{index}"))
                .checked(row["checked"] == true)
        };
        item.enabled = !informational
            && row["disabled"] != true
            && row["kind"] != "status"
            && row["value"].as_str().is_some_and(|value| !value.is_empty());
        rows.push(item);
        if row["separatorAfter"] == true {
            rows.push(pm_shell::menu::MenuEntry::separator());
        }
    }
    rows
}

fn panel_menu_item(options: &[Value], index: usize) -> Option<&Value> {
    fn find<'a>(options: &'a [Value], index: usize, next: &mut usize) -> Option<&'a Value> {
        for option in options {
            let current = *next;
            *next += 1;
            if current == index {
                return Some(option);
            }
            if let Some(children) = option.get("children").and_then(Value::as_array)
                && let Some(found) = find(children, index, next)
            {
                return Some(found);
            }
        }
        None
    }
    find(options, index, &mut 0)
}

impl Editor {
    pub(super) fn mount_panels(&mut self, project: bool, cx: &mut Context<Self>) {
        let Some(tokens) = self.panel_tokens() else {
            return;
        };
        let (wake, pending) = async_channel::bounded(1);
        let mut ids = if project {
            PROJECT_PANELS.to_vec()
        } else {
            APPLICATION_PANELS.to_vec()
        };
        if project {
            ids.push("settings");
        }
        let signal = {
            let wake = wake.clone();
            move || {
                let _ = wake.try_send(());
            }
        };
        let runtime = if project {
            let Some(published) = &self.published else {
                return;
            };
            Builtins::new(self.kernel.clone(), &published.project, signal)
        } else {
            Builtins::application(self.kernel.clone(), signal, None)
        };
        let mut runtime = match runtime {
            Ok(runtime) => runtime,
            Err(error) => {
                self.message(format!("Could not start panels: {error}"), cx);
                return;
            }
        };
        runtime.refuse_extension_hosting(crate::seams::extensions::LINUX_UNAVAILABLE);
        runtime.set_drop_lookup(crate::media_import::lookup_received_drop);
        let (environment, open) = super::agents::environment(self.profile.clone());
        runtime.set_agent_environment(environment, open);
        runtime.set_agent_notices(crate::notifications::sink(self.window_key));
        for id in ids {
            match runtime.mount(id) {
                Ok(ticket) => cx
                    .spawn(async move |_, _| {
                        if let Err(error) = ticket.await {
                            eprintln!("Panel {id} mount: {error}");
                        }
                    })
                    .detach(),
                Err(error) => eprintln!("Panel {id} mount: {error}"),
            }
        }
        if !project {
            runtime.update_facts(json!({
                "agentClients": super::agent_clients::fact(cx)
            }));
        }
        let runtime = Arc::new(runtime);
        if project {
            self.panels.queue_runtime.mount(&runtime);
        }
        let task = cx.spawn({
            let runtime = runtime.clone();
            async move |editor, cx| {
                while pending.recv().await.is_ok() {
                    if editor
                        .update(cx, |editor, cx| {
                            editor.drain_panels(project, &runtime, &tokens, cx);
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }
        });
        let (send, updates, events, publisher_events) = panel_transport();
        let poster_workers = PosterWorkers::new(events.clone());
        let poster_jobs = poster_workers.sender();
        let publisher = cx.background_spawn(publish(
            runtime.clone(),
            updates,
            publisher_events,
            events,
            poster_jobs,
        ));
        let mounted = Mounted {
            runtime,
            views: BTreeMap::new(),
            _wake: task,
            publish: send,
            _poster_workers: poster_workers,
            _publisher: publisher,
        };
        if project {
            if let Some(handle) = self.panels.windows.remove("export") {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
            self.panels.export_destinations.clear();
            let show_settings = self.panels.windows.contains_key("settings");
            self.panels.project = Some(mounted);
            if show_settings && let Some(mounted) = &self.panels.project {
                match mounted.runtime.show("settings") {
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
            self.publish_panels();
            self.publish_render_queue();
        } else {
            self.panels.application = Some(mounted);
            self.refresh_settings_facts(cx);
        }
        if !self.panels.ready {
            self.panels.ready = true;
            if let Some(host) = &self.panels.host {
                host.borrow().send_command("panels:ready", vec![]);
            }
        }
    }

    fn panel_tokens(&self) -> Option<Tokens> {
        let host = self.panels.host.as_ref()?;
        Some(host.borrow().tokens().clone())
    }

    fn mounted_panel(&self, id: &str) -> Option<&Mounted> {
        if id == "settings" {
            self.panels
                .project
                .as_ref()
                .or(self.panels.application.as_ref())
        } else if APPLICATION_PANELS.contains(&id) {
            self.panels.application.as_ref()
        } else {
            self.panels.project.as_ref()
        }
    }

    pub(super) fn panel_view(&self, id: &str) -> Option<Entity<PanelView>> {
        self.mounted_panel(id)?.views.get(id).cloned()
    }

    pub(super) fn publish_panels(&self) {
        let (Some(panels), Some(published)) = (&self.panels.project, &self.published) else {
            return;
        };
        let _ = panels.publish.force_send(PanelUpdate {
            published: published.clone(),
            time: self.time,
            playing: self.playing.is_some(),
            looping: self.looping,
            stage: [
                self.viewer.stage.size.width.into(),
                self.viewer.stage.size.height.into(),
            ],
            frame_loading: self.picture.is_none() && self.preview_error.is_none(),
            frame_failed: self.picture.is_none() && self.preview_error.is_some(),
            channels: super::viewer::channel_command_name(self.viewer.channels),
            effective_quality: self.viewer.presented_scale,
            media: self.media.clone(),
            originals: self.panel_original_paths(),
            pro_media: self.pro_media.clone(),
            profile: self.profile.clone(),
            settings_facts: crate::linux::settings::fact_bundle(self),
        });
    }

    fn drain_panels(
        &mut self,
        project: bool,
        runtime: &Arc<Builtins>,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) {
        // Speech model downloads and deletions end off this thread: the wake
        // only drains, so republish Settings when the store actually moved.
        let speech_revision = pm_builtins::speech::revision();
        if self.settings.speech_revision != Some(speech_revision) {
            self.settings.speech_revision = Some(speech_revision);
            self.refresh_settings_facts(cx);
        }
        let mounted = if project {
            &mut self.panels.project
        } else {
            &mut self.panels.application
        };
        let Some(mounted) = mounted
            .as_mut()
            .filter(|m| Arc::ptr_eq(runtime, &m.runtime))
        else {
            return;
        };
        if project {
            let runtime = runtime.clone();
            cx.background_spawn(async move {
                if let Some(Ok(ticket)) = runtime.publish_finished_checks() {
                    let _ = ticket.await;
                }
            })
            .detach();
        }
        let mut changed = false;
        for publication in runtime.take_publications() {
            let id = publication.panel.clone();
            if let Some(view) = mounted.views.get(&id) {
                view.update(cx, |view, cx| view.install(publication, cx));
            } else {
                let split_header = matches!(
                    id.as_str(),
                    "inspector" | "layer-effects" | "fxbrowser" | "color" | "easing" | "viewer"
                );
                let view = cx.new(|_| {
                    let mut view =
                        PanelView::new(runtime.clone(), publication, tokens.clone(), split_header);
                    if id == "viewer" {
                        view.viewer = self.viewer.canvas.clone().zip(self.viewer.clock.clone());
                    }
                    view
                });
                mounted.views.insert(id, view);
            }
            changed = true;
        }
        for error in runtime.take_errors() {
            #[cfg(debug_assertions)]
            if let Some(trace) = cx.try_global::<super::acceptance::DispatchTrace>() {
                trace.panel_errors.borrow_mut().push(error.clone());
            }
            eprintln!("Panel runtime: {error}");
        }
        for request in runtime.take_platform_requests() {
            if runtime.is_panel_generation(&request.panel, request.generation) {
                self.panel_request(runtime, request, cx);
            }
        }
        if changed {
            cx.notify();
        }
    }

    fn agent_client_request(&mut self, id: String, add: bool, cx: &mut Context<Self>) {
        let Some(handle) = self.panels.windows.get("settings").cloned() else {
            return;
        };
        let editor = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                editor.update(cx, |editor, cx| {
                    super::agent_clients::request(id.clone(), add, window, cx)
                })
            });
        });
    }

    fn panel_request(
        &mut self,
        runtime: &Arc<Builtins>,
        request: PlatformRequest,
        cx: &mut Context<Self>,
    ) {
        let result = match request.operation.as_str() {
            "settings.present" | "settings.title" => Ok(Value::Null),
            "settings.close" => {
                self.cancel_shortcut_recording(cx);
                if let Some(handle) = self.panels.windows.remove("settings") {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
                Ok(Value::Null)
            }
            "settings.reveal" => {
                if let Some(path) = self
                    .published
                    .as_ref()
                    .and_then(|published| published.path.clone())
                {
                    crate::project_actions::reveal(&crate::platform::linux::io(cx), &path);
                }
                Ok(Value::Null)
            }
            "settings.sidebar" => {
                self.panels.settings_sidebar = request.input;
                cx.notify();
                Ok(Value::Null)
            }
            "settings.scroll" => {
                if let Some(view) = self.panel_view("settings") {
                    view.update(cx, |view, cx| view.scroll_to_start(cx));
                }
                Ok(Value::Null)
            }
            "media.settings" => {
                self.media_settings(&request.input, cx);
                Ok(Value::Null)
            }
            "project.view" => {
                if let Some(view) = request.input["view"].as_str() {
                    self.panels.project_grid = view == "grid";
                }
                Ok(json!(if self.panels.project_grid {
                    "grid"
                } else {
                    "list"
                }))
            }
            "project.effect" => self.project_panel_effect(&request.input, cx),
            "timeline.effect" => match request.input["kind"].as_str() {
                Some("command") => {
                    self.panel_command(&request.input);
                    Ok(Value::Null)
                }
                Some("openComposition") => {
                    if let Some(id) = request.input["id"].as_str() {
                        self.open_composition(id.into(), cx);
                    }
                    Ok(Value::Null)
                }
                Some("compositionSettings") => {
                    if let Some(id) = request.input["id"].as_str() {
                        let owner = self.window_ref().key();
                        self.show_composition_sheet_for(true, Some(id.into()), owner, cx);
                    }
                    Ok(Value::Null)
                }
                _ => Err("This timeline action is unavailable on Linux".into()),
            },
            "command" => {
                let name = request.input["name"].as_str().unwrap_or_default();
                if let Some(id) = name.strip_prefix("agentClientAdd.") {
                    self.agent_client_request(id.to_owned(), true, cx);
                    Ok(Value::Null)
                } else if let Some(id) = name.strip_prefix("agentClientRemove.") {
                    self.agent_client_request(id.to_owned(), false, cx);
                    Ok(Value::Null)
                } else if name == "agentClientsCopy" {
                    cx.defer(super::agent_clients::copy_setup);
                    Ok(Value::Null)
                } else {
                    self.panel_command(&request.input);
                    Ok(Value::Null)
                }
            }
            "viewer.action" => match request.input["kind"].as_str() {
                Some("command") => {
                    self.panel_command(&request.input);
                    Ok(Value::Null)
                }
                Some("seek") => {
                    if let Some(time) = request.input["time"].as_f64() {
                        self.seek(time, cx);
                    }
                    Ok(Value::Null)
                }
                Some("pause") => {
                    self.seek(self.time, cx);
                    Ok(Value::Null)
                }
                Some("openComposition") => {
                    if let Some(id) = request.input["id"].as_str() {
                        self.open_composition(id.into(), cx);
                    }
                    Ok(Value::Null)
                }
                _ => Err("This viewer action is unavailable on Linux".into()),
            },
            "agent.subscribe" => Err("Subscriptions are unavailable in the Linux workspace".into()),
            "agent.settings" => {
                self.agent_settings_request(runtime.clone(), cx);
                Ok(Value::Null)
            }
            "agent.open" | "agent.pin" => {
                self.open_panel_window("agent", None, cx);
                Ok(Value::Null)
            }
            "agent.close" => {
                if let Some(handle) = self.panels.windows.remove("agent") {
                    let key = handle.window_id().as_u64();
                    self.cancel_panel_menus_for("agent", cx);
                    self.dismiss_alerts_for_window(key, cx);
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
                Ok(Value::Null)
            }
            "agent.blur" => {
                let key = self.window_key;
                if let Some(handle) = cx.windows().into_iter().find(|handle| {
                    handle
                        .update(cx, |_, window, _| {
                            window.window_handle().window_id().as_u64() == key
                        })
                        .unwrap_or(false)
                }) {
                    let _ = handle.update(cx, |_, window, _| window.activate());
                }
                Ok(Value::Null)
            }
            "agent.delete" => {
                self.agent_delete_request(runtime.clone(), &request.input, cx);
                Ok(Value::Null)
            }
            "agent.consent" => {
                let effect = request.input["effect"].as_u64().unwrap_or_default();
                self.agent_consent_request(runtime.clone(), effect, cx);
                Ok(Value::Null)
            }
            "agent.attach" => {
                self.agent_attach_request(runtime.clone(), cx);
                Ok(Value::Null)
            }
            "agent.attachInput" => {
                self.agent_attach_input_request(runtime.clone(), &request.input, cx);
                Ok(Value::Null)
            }
            "agent.previewAttachment" => {
                self.agent_preview_request(request.input.clone(), cx);
                Ok(Value::Null)
            }
            "agent.media" => {
                self.agent_media_request(request.input.clone(), cx);
                Ok(Value::Null)
            }
            "agent.visual" => {
                Err("Agent visualizations are unavailable in the Linux workspace".into())
            }
            "agent.pickRegion" => {
                self.agent_pick_region_request(runtime.clone(), &request.input, cx)
            }
            "activatePanel" => {
                if let Some(id) = request.input.as_str()
                    && let Some(host) = &self.panels.host
                {
                    host.borrow()
                        .send_command(&format!("panel:show:{id}"), vec![]);
                }
                Ok(Value::Null)
            }
            "agentMenu" => {
                self.agent_menu(runtime, &request, cx);
                return;
            }
            "contextMenu" => {
                self.panel_context_menu(runtime, &request, cx);
                return;
            }
            "export.estimate" => Ok(Value::Null),
            "export.queue.list" => {
                self.publish_render_queue();
                Ok(Value::Null)
            }
            "export.reveal" => {
                if self.panel_view("export").is_some() {
                    self.open_panel_window("export", None, cx);
                }
                Ok(Value::Null)
            }
            "export.destination.choose" => {
                self.choose_export_destination(runtime.clone(), &request.input, cx);
                Ok(Value::Null)
            }
            "export.begin" => {
                self.begin_export(
                    runtime.clone(),
                    Some(request.input.clone()),
                    false,
                    false,
                    cx,
                );
                Ok(Value::Null)
            }
            "export.retry" | "export.without" => {
                self.begin_export(runtime.clone(), None, false, true, cx);
                Ok(Value::Null)
            }
            "export.queue.add" => {
                let input = if request.input["options"].is_object() {
                    request.input["options"].clone()
                } else {
                    request.input.clone()
                };
                self.begin_export(runtime.clone(), Some(input), true, false, cx);
                Ok(Value::Null)
            }
            "export.queue.render" => {
                self.render_pending_exports(runtime.clone(), cx);
                Ok(Value::Null)
            }
            "export.queue.action" => {
                self.export_queue_action(runtime.clone(), request.id, request.input.clone(), cx);
                return;
            }
            "export.queue.finder" => {
                self.reveal_queue_export(request.input.clone(), cx);
                Ok(Value::Null)
            }
            "export.cancel" => {
                if let Some(active) = &self.panels.export {
                    active.cancel.store(true, Ordering::Release);
                }
                Ok(Value::Null)
            }
            "export.showInFinder" => {
                if let Some(path) = self.panels.export_completed.clone() {
                    crate::project_actions::reveal(&crate::platform::linux::io(cx), &path);
                }
                Ok(Value::Null)
            }
            "export.dismiss" => {
                self.set_export_retry(None);
                if let Some(handle) = self.panels.windows.remove("export") {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
                Ok(Value::Null)
            }
            operation => Err(format!("{operation} is unavailable in the Linux workspace")),
        };
        runtime.platform_reply(request.id, result);
    }

    fn present_host_menu(
        &mut self,
        runtime: &Arc<Builtins>,
        request: &PlatformRequest,
        options: Vec<Value>,
        entries: Vec<pm_shell::menu::MenuEntry>,
        answer: PanelMenuAnswer,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = &self.panels.host else {
            runtime.platform_reply(request.id, Ok(Value::Null));
            return;
        };
        let token = format!("{}:{}:{}", request.panel, request.generation, request.id);
        self.panels.context_menus.insert(
            token.clone(),
            PanelContextMenu {
                runtime: runtime.clone(),
                request: request.id,
                options,
                panel: request.panel.clone(),
                token: token.clone(),
                entries: entries.clone(),
                answer,
            },
        );
        let (x, y) = host.borrow().mouse_position();
        let weak_host = std::rc::Rc::downgrade(host);
        let cancel_command = format!("linux.panel.menu.cancel.{token}");
        host.borrow().context_menu_with_cancel(
            &entries,
            x,
            y,
            Some(std::rc::Rc::new(move || {
                if let Some(host) = weak_host.upgrade() {
                    host.borrow().send_command(&cancel_command, Vec::new());
                }
            })),
        );
        cx.notify();
    }

    fn panel_context_menu(
        &mut self,
        runtime: &Arc<Builtins>,
        request: &PlatformRequest,
        cx: &mut Context<Self>,
    ) {
        let options = request.input.as_array().cloned().unwrap_or_default();
        let token = format!("{}:{}:{}", request.panel, request.generation, request.id);
        let mut index = 0;
        let entries = panel_menu_rows(&options, &token, &mut index);
        self.present_host_menu(runtime, request, options, entries, PanelMenuAnswer::Id, cx);
    }

    /// The Agent panel's chooser. Linux has no transient NSPopover equivalent;
    /// present the same flat choice list inside the Agent window and answer
    /// with the authored row's `value`. Model rows that keep a macOS menu open
    /// resolve here, after which the panel sends its `update` request as the
    /// next visible menu.
    fn agent_menu(
        &mut self,
        runtime: &Arc<Builtins>,
        request: &PlatformRequest,
        cx: &mut Context<Self>,
    ) {
        if request.input["refresh"] == true {
            // A refresh keeps the already pending choice on macOS while
            // replacing the visible rows (models often finish loading after
            // the menu opens). The original request id stays pending here too.
            if let Some(menu) = self
                .panels
                .context_menus
                .values_mut()
                .find(|menu| menu.panel == "agent")
            {
                let options = request.input["options"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                menu.entries = agent_menu_rows(&options, &menu.token.clone());
                menu.options = options;
                cx.notify();
            }
            runtime.platform_reply(request.id, Ok(Value::Null));
            return;
        }
        let options = request.input["options"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if options.is_empty() {
            runtime.platform_reply(request.id, Ok(Value::Null));
            return;
        }
        let token = format!("{}:{}:{}", request.panel, request.generation, request.id);
        let entries = agent_menu_rows(&options, &token);
        let stale: Vec<String> = self
            .panels
            .context_menus
            .iter()
            .filter(|(_, menu)| menu.panel == "agent")
            .map(|(token, _)| token.clone())
            .collect();
        for token in stale {
            if let Some(menu) = self.panels.context_menus.remove(&token) {
                menu.runtime.platform_reply(menu.request, Ok(Value::Null));
            }
        }
        let agent_window_open = self.panels.windows.get("agent").is_some_and(|handle| {
            let key = handle.window_id().as_u64();
            cx.windows()
                .into_iter()
                .any(|window| window.window_id().as_u64() == key)
        });
        if !agent_window_open {
            self.present_host_menu(
                runtime,
                request,
                options,
                entries,
                PanelMenuAnswer::AgentValue,
                cx,
            );
            return;
        }
        self.panels.context_menus.insert(
            token.clone(),
            PanelContextMenu {
                runtime: runtime.clone(),
                request: request.id,
                options,
                panel: request.panel.clone(),
                token,
                entries,
                answer: PanelMenuAnswer::AgentValue,
            },
        );
        cx.notify();
    }

    pub(super) fn cancel_panel_menus_for(&mut self, panel: &str, cx: &mut Context<Self>) {
        let tokens: Vec<String> = self
            .panels
            .context_menus
            .iter()
            .filter(|(_, menu)| menu.panel == panel)
            .map(|(token, _)| token.clone())
            .collect();
        for token in tokens {
            self.panel_menu_command(&format!("linux.panel.menu.cancel.{token}"), cx);
        }
    }

    /// Closing a floating panel refuses its unanswered question rather than
    /// leaving consent or deletion pending on a window that can never answer.
    pub(super) fn dismiss_alerts_for_window(&mut self, key: u64, cx: &mut Context<Self>) {
        self.alert_host.dismiss_active(&WindowRef::new(key), cx);
    }

    pub(super) fn panel_menu_command(&mut self, command: &str, cx: &mut Context<Self>) -> bool {
        if let Some(token) = command.strip_prefix("linux.panel.menu.cancel.") {
            if let Some(menu) = self.panels.context_menus.remove(token) {
                menu.runtime.platform_reply(menu.request, Ok(Value::Null));
            }
            return true;
        }
        let Some((token, index)) = command
            .strip_prefix("linux.panel.menu.")
            .and_then(|rest| rest.rsplit_once('.'))
            .and_then(|(token, index)| index.parse::<usize>().ok().map(|index| (token, index)))
        else {
            return false;
        };
        let Some(menu) = self.panels.context_menus.remove(token) else {
            return true;
        };
        let key = match menu.answer {
            PanelMenuAnswer::Id => "id",
            PanelMenuAnswer::AgentValue => "value",
        };
        let value = panel_menu_item(&menu.options, index)
            .and_then(|item| item.get(key))
            .cloned()
            .unwrap_or(Value::Null);
        menu.runtime.platform_reply(menu.request, Ok(value));
        cx.notify();
        true
    }

    pub(super) fn sync_panel_parking(&mut self, open: &[&str], cx: &mut Context<Self>) {
        self.panels.open = open.iter().map(|id| (*id).to_owned()).collect();
        let Some(runtime) = self
            .panels
            .project
            .as_ref()
            .map(|mounted| mounted.runtime.clone())
        else {
            return;
        };
        for id in [
            "assets",
            "inspector",
            "layer-effects",
            "fxbrowser",
            "color",
            "easing",
        ] {
            let shown = open.contains(&id);
            let parked = runtime.is_parked(id);
            if shown == parked {
                let mut parking = self.panels.parking.lock().unwrap();
                if parking.insert(id.to_owned()) {
                    let runtime = runtime.clone();
                    let operation = cx.background_executor().spawn(async move {
                        if shown {
                            if let Some(Ok(ticket)) = runtime.unpark(id)
                                && let Err(error) = ticket.await
                            {
                                eprintln!("Panel {id} unpark: {error}");
                            }
                        } else {
                            runtime.park(id);
                        }
                        id
                    });
                    cx.spawn(async move |editor, cx| {
                        let id = operation.await;
                        let _ = editor.update(cx, |editor, cx| {
                            editor.panels.parking.lock().unwrap().remove(id);
                            // Reconcile only a reopen/close that raced this operation;
                            // retrying an unchanged but failed park here would loop forever.
                            if editor.panels.open.contains(id) != shown {
                                let open: Vec<String> =
                                    editor.panels.open.iter().cloned().collect();
                                let open: Vec<&str> = open.iter().map(String::as_str).collect();
                                editor.sync_panel_parking(&open, cx);
                            }
                        });
                    })
                    .detach();
                }
            }
        }
    }

    fn panel_command(&self, value: &Value) {
        if let Some(name) = value["name"].as_str()
            && let Some(host) = &self.panels.host
        {
            host.borrow()
                .send_command(name, value["args"].as_array().cloned().unwrap_or_default());
        }
    }

    pub(super) fn effect_visible(&self, layer: &str, effect: &str) -> Option<bool> {
        self.panels
            .project
            .as_ref()?
            .runtime
            .viewer_effect_visible(layer, effect)
    }

    pub(super) fn place_project_drag(
        &mut self,
        time: f64,
        index: Option<usize>,
        as_image: bool,
        cx: &mut Context<Self>,
    ) {
        let (Some(mounted), Some(published)) = (&self.panels.project, self.published.clone())
        else {
            return;
        };
        let runtime = mounted.runtime.clone();
        let document = published.snapshot.doc_id;
        let revision = published.revision();
        let comp = published.snapshot.open_comp();
        let work = cx.background_spawn(async move {
            let drag = runtime.project_drag()?;
            let (assets, compositions) = match drag.primary {
                pm_panel_media::ItemId::Composition(id) => (vec![], vec![id]),
                _ => (drag.assets, vec![]),
            };
            let svg = pm_builtins::media_import::SvgPlacement {
                mode: if as_image {
                    pm_builtins::svg_import::SvgMode::Image
                } else {
                    pm_builtins::svg_import::SvgMode::Editable
                },
                ..Default::default()
            };
            Some(pm_builtins::media_import::place_items_with_svg(
                &published,
                &assets,
                &compositions,
                time,
                index,
                None,
                svg,
            ))
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |editor, cx| {
                if let Some(view) = editor.panel_view(pm_builtins::PROJECT_PANEL) {
                    view.update(cx, |view, cx| view.end_drag(cx));
                }
                let Some(published) = editor.published.as_ref().filter(|p| {
                    p.snapshot.doc_id == document
                        && p.snapshot.open_comp() == comp
                        && p.revision() == revision
                }) else {
                    return;
                };
                match result {
                    Some(Ok((layers, commands, _))) if !commands.is_empty() => editor.submit(
                        super::project::transaction(published, "Place Project Media", commands),
                        layers.into_iter().next(),
                        cx,
                    ),
                    Some(Err(error)) => editor.message(error, cx),
                    _ => {}
                }
            });
        })
        .detach();
    }

    pub(super) fn drop_timeline_effect(
        &mut self,
        drop: crate::timeline_surface::EffectDrop,
        cx: &mut Context<Self>,
    ) {
        let (Some(mounted), Some(published)) = (&self.panels.project, self.published.clone())
        else {
            return;
        };
        let Some(layer) = drop
            .layer
            .or_else(|| published.selection.layers().first().cloned())
        else {
            return;
        };
        let time = drop.at.unwrap_or(self.time);
        let label = format!("Add {}", drop.label);
        let runtime = mounted.runtime.clone();
        let work = cx.background_spawn({
            let layer = layer.clone();
            async move { runtime.effect_commands(&drop.panel, &layer, &drop.definition, time) }
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |editor, cx| {
                if !editor.published.as_ref().is_some_and(|current| {
                    current.snapshot.doc_id == published.snapshot.doc_id
                        && current.snapshot.open_comp() == published.snapshot.open_comp()
                        && current.revision() == published.revision()
                }) {
                    return;
                }
                match result {
                    Ok(commands) => editor.submit(
                        super::project::transaction(&published, &label, commands),
                        Some(layer),
                        cx,
                    ),
                    Err(message) => editor.message(message, cx),
                }
            });
        })
        .detach();
    }

    /// Import dropped or chosen media through the same catalog importer the
    /// panels use on macOS: several files together, SVG placement, recursive
    /// folders and media already known to the project. The importer blocks,
    /// so the whole batch runs on a worker.
    pub(super) fn import_files(
        &mut self,
        paths: Vec<PathBuf>,
        place: Option<(f64, Option<usize>)>,
        folder: Option<String>,
        alt: bool,
        svg: pm_builtins::media_import::SvgPlacement,
        sequence_only: bool,
        cx: &mut Context<Self>,
    ) {
        if self.panels.project.is_none() || self.published.is_none() {
            self.message("Open a project before importing media", cx);
            return;
        }
        if self.busy || paths.is_empty() {
            return;
        }
        if sequence_only {
            self.choose_sequence(paths, None, true, place, folder, cx);
            return;
        }
        let originals = self
            .media
            .clone()
            .filter(|media| {
                self.published
                    .as_ref()
                    .is_some_and(|p| viewer_media_matches(media, &p.media))
            })
            .map(|media| Self::viewer_original_paths(&media.paths()))
            .unwrap_or_default();
        // Hold a materialized drop for the whole plan/sheet/import path. A
        // stable filesystem path simply has no lease.
        let lease = crate::seams::file_drop::system_file_drops().lease_for_paths(&paths);
        self.busy = true;
        self.message("Importing media…", cx);
        cx.spawn(async move |this, cx| {
            let lease = lease;
            let plan = cx
                .background_executor()
                .spawn(async move { crate::media_import::plan_import(paths, alt) })
                .await;
            let _ = this.update(cx, |editor, cx| {
                editor.busy = false;
                let mut plan = plan;
                let sequence = plan.sequence.take();
                let received = lease.map(crate::seams::file_drop::lease_as_media);
                let requests = super::c11::import_requests_for_plan(
                    plan,
                    place,
                    folder.clone(),
                    originals,
                    svg,
                    received,
                );
                if let Some((frames, picked)) = sequence {
                    editor.choose_sequence(frames, Some(picked), false, place, folder, cx);
                }
                editor.run_import_requests(requests, cx);
            });
        })
        .detach();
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
                let owner = WindowRef::new(self.window_key);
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
                        let _ = this.update(cx, |editor, cx| editor.message(error, cx));
                    }
                })
                .detach();
                return;
            }
        };
        if let Err(error) = result {
            self.message(error, cx);
        }
        cx.notify();
    }

    pub(super) fn project_panel_effect(
        &mut self,
        value: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let request: pm_panel_media::HostRequest =
            serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
        if !self.published.as_ref().is_some_and(|p| {
            p.project == request.owner.project
                && p.snapshot.doc_id == request.owner.document
                && p.revision() == request.owner.revision
        }) {
            return Err("Project panel action belongs to an earlier publication".into());
        }
        match request.effect {
            pm_panel_media::Effect::Import {
                files,
                folder,
                as_folder,
            } => {
                if files.is_empty() {
                    self.pick(super::Pick::Media, cx)
                } else {
                    self.import_files(
                        files.into_iter().map(PathBuf::from).collect(),
                        None,
                        folder,
                        as_folder,
                        pm_builtins::media_import::SvgPlacement::default(),
                        false,
                        cx,
                    )
                }
            }
            pm_panel_media::Effect::Reveal { path, .. } => {
                crate::project_actions::reveal(&crate::platform::linux::io(cx), Path::new(&path));
            }
            pm_panel_media::Effect::PickFiles { replace } => {
                if let Some(asset) = replace {
                    self.pick_replacement(asset, cx);
                } else {
                    self.pick(super::Pick::Media, cx);
                }
            }
            pm_panel_media::Effect::PickFolder { folder } => {
                self.pick(super::Pick::Folder(folder), cx);
            }
            pm_panel_media::Effect::Deleted { message } => {
                self.show_delete_toast(request.owner.clone(), message, cx);
            }
            pm_panel_media::Effect::Renditions { action, assets } => {
                self.renditions(action, assets, cx);
            }
            pm_panel_media::Effect::ConfirmDelete {
                token,
                assets,
                references,
            } => self.confirm_delete_media(request.owner.clone(), token, &assets, references, cx),
            pm_panel_media::Effect::AddAsset(asset) => {
                self.add_project_items(std::slice::from_ref(&asset), &[], cx);
            }
            pm_panel_media::Effect::NestComposition(comp) => {
                self.add_project_items(&[], std::slice::from_ref(&comp), cx);
            }
            pm_panel_media::Effect::NewCompFromAsset(asset) => {
                self.new_comp_from_asset(&asset, cx);
            }
            pm_panel_media::Effect::OpenComposition(comp) => self.open_composition(comp, cx),
            pm_panel_media::Effect::ShowPreview(id) => {
                self.toggle_project_preview(id, false, cx);
            }
            pm_panel_media::Effect::TogglePreview(id) => {
                self.toggle_project_preview(id, true, cx);
            }
            pm_panel_media::Effect::ClearPreview => {
                self.project_preview = None;
                cx.notify();
            }
            pm_panel_media::Effect::NewComposition => {
                let owner = self.window_ref().key();
                self.show_composition_sheet_for(false, None, owner, cx);
            }
            pm_panel_media::Effect::CompositionSettings(id) => {
                let owner = self.window_ref().key();
                self.show_composition_sheet_for(true, Some(id), owner, cx);
            }
            pm_panel_media::Effect::InterpretFootage(id) => {
                let owner = self.window_ref().key();
                self.show_interpret_asset_sheet(id, owner, cx);
            }
            pm_panel_media::Effect::Focus(_) => {}
            _ => {
                return Err(
                    "This Project panel action is unavailable in the Linux workspace".into(),
                );
            }
        }
        Ok(Value::Null)
    }

    pub(super) fn open_panel_window(
        &mut self,
        id: &'static str,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if let Some(handle) = self.panels.windows.get(id)
            && handle.update(cx, |_, window, _| window.activate()).is_ok()
        {
            return;
        }
        let Some(tokens) = self.panel_tokens() else {
            return;
        };
        let Some(mounted) = self.mounted_panel(id) else {
            return;
        };
        let title = pm_builtins::builtin_panel(id)
            .expect("built-in panel")
            .title
            .clone();
        let metrics = tokens.metrics;
        let (width, height) = match id {
            "export" => (metrics.sheet_width_wide, metrics.settings_height),
            "agent" => (metrics.agent_width, metrics.agent_height),
            _ => (
                tokens.settings.window_width,
                tokens.settings.window_default_height,
            ),
        };
        let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
        let runtime = mounted.runtime.clone();
        let owner = cx.entity();
        let dialog = id == "export";
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            kind: if dialog {
                WindowKind::Dialog
            } else {
                WindowKind::Floating
            },
            parent: window.map(|window| window.window_handle()),
            window_decorations: Some(WindowDecorations::Client),
            app_id: Some(pm_shell::linux::APP_ID.into()),
            ..Default::default()
        };
        // GPUI draws the new window once inside open_window. Its root reads
        // the editor, so open it once the editor's command update has ended.
        cx.defer(move |cx| {
            let result = cx.open_window(options, |window, cx| {
                window.set_window_title(&title);
                if id == "settings" || id == "agent" {
                    let owner = owner.clone();
                    window.on_window_should_close(cx, move |window, cx| {
                        let key = window.window_handle().window_id().as_u64();
                        let _ = owner.update(cx, |editor, cx| {
                            if id == "settings" {
                                editor.cancel_shortcut_recording(cx);
                            }
                            if id == "agent" {
                                editor.cancel_panel_menus_for("agent", cx);
                                editor.dismiss_alerts_for_window(key, cx);
                            }
                        });
                        true
                    });
                }
                cx.new(|cx| {
                    cx.observe(&owner, |_, _, cx| cx.notify()).detach();
                    PanelWindow {
                        id,
                        owner: owner.downgrade(),
                        tokens,
                    }
                })
            });
            owner.update(cx, |editor, cx| match result {
                Ok(handle) => {
                    editor.panels.windows.insert(id, handle.into());
                    match runtime.show(id) {
                        Ok(ticket) => cx
                            .spawn(async move |_, _| {
                                if let Err(error) = ticket.await {
                                    eprintln!("Panel {id} show: {error}");
                                }
                            })
                            .detach(),
                        Err(error) => editor.message(error.to_string(), cx),
                    }
                }
                Err(error) => editor.message(error.to_string(), cx),
            });
        });
    }
}

fn agent_menu_overlay(
    token: String,
    entries: Vec<pm_shell::menu::MenuEntry>,
    owner: WeakEntity<Editor>,
    tokens: &Tokens,
) -> AnyElement {
    let cancel_owner = owner.clone();
    let cancel_command = format!("linux.panel.menu.cancel.{token}");
    let rows = entries
        .into_iter()
        .map(|entry| {
            if entry.label.is_empty() && entry.command.is_empty() {
                return div()
                    .h(px(1.))
                    .mx(px(tokens.space.sm))
                    .my(px(tokens.space.xs))
                    .bg(rgb(tokens.colors.hairline))
                    .into_any_element();
            }
            if entry.header {
                return div()
                    .px(px(tokens.space.md))
                    .pt(px(tokens.space.sm))
                    .pb(px(tokens.space.xs))
                    .text_size(px(tokens.typography.label))
                    .text_color(rgb(tokens.colors.secondary))
                    .child(entry.label)
                    .into_any_element();
            }
            let command = entry.command.clone();
            let row_owner = owner.clone();
            div()
                .id(command.clone())
                .px(px(tokens.space.md))
                .py(px(tokens.space.xs))
                .flex()
                .items_center()
                .gap(px(tokens.space.sm))
                .when(entry.enabled, |row| {
                    row.cursor_pointer()
                        .hover_style(|style| style.bg(rgb(tokens.colors.hover)))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            if let Some(editor) = row_owner.upgrade() {
                                let _ = editor.update(cx, |editor, cx| {
                                    editor.panel_menu_command(&command, cx);
                                });
                            }
                        })
                })
                .when(!entry.enabled, |row| row.opacity(0.45))
                .child(
                    div()
                        .w(px(tokens.metrics.control * 0.6))
                        .flex_shrink_0()
                        .child(if entry.checked { "✓" } else { "" }),
                )
                .child(div().flex_1().truncate().child(entry.label))
                .into_any_element()
        })
        .collect::<Vec<_>>();
    div()
        .id("linux-agent-menu-layer")
        .absolute()
        .inset_0()
        .occlude()
        .on_click(move |_, _, cx| {
            if let Some(editor) = cancel_owner.upgrade() {
                let _ = editor.update(cx, |editor, cx| {
                    editor.panel_menu_command(&cancel_command, cx);
                });
            }
        })
        .child(
            div()
                .id("linux-agent-menu")
                .absolute()
                .left(px(tokens.space.md))
                .right(px(tokens.space.md))
                .bottom(px(tokens.space.xl * 2.))
                .max_h(px(360.))
                .overflow_y_scroll()
                .rounded(px(tokens.radius.lg))
                .border_1()
                .border_color(rgb(tokens.colors.hairline))
                .bg(rgb(tokens.colors.panel_secondary))
                .text_color(rgb(tokens.colors.text))
                .text_size(px(tokens.typography.body))
                .shadow(pm_shell::kit::shadows(tokens, pm_design::Elevation::Menu))
                .on_click(|_, _, cx| cx.stop_propagation())
                .children(rows),
        )
        .into_any_element()
}

struct PanelWindow {
    id: &'static str,
    owner: WeakEntity<Editor>,
    tokens: Tokens,
}

impl Render for PanelWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = &self.tokens;
        let client = matches!(window.window_decorations(), Decorations::Client { .. });
        let editor = self.owner.upgrade();
        let view = editor
            .as_ref()
            .and_then(|editor| editor.read(cx).panel_view(self.id));
        let navigation = editor
            .as_ref()
            .filter(|_| self.id == "settings")
            .and_then(|editor| {
                editor.read(cx).mounted_panel("settings").map(|mounted| {
                    settings_navigation(
                        &editor.read(cx).panels.settings_sidebar,
                        mounted.runtime.clone(),
                        tokens,
                    )
                })
            });
        let menu = (self.id == "agent")
            .then(|| {
                editor.as_ref().and_then(|editor| {
                    let editor = editor.read(cx);
                    editor
                        .panels
                        .context_menus
                        .values()
                        .find(|menu| menu.panel == "agent")
                        .map(|menu| (menu.token.clone(), menu.entries.clone()))
                })
            })
            .flatten();
        let modal = (self.id == "agent")
            .then(|| {
                editor.as_ref().and_then(|editor| {
                    let editor = editor.read(cx);
                    let key = window.window_handle().window_id().as_u64();
                    editor.sheet_host.modal_element_for(&WindowRef::new(key))
                })
            })
            .flatten();
        let title = pm_builtins::builtin_panel(self.id)
            .expect("built-in panel")
            .title
            .clone();
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                if this.id == "agent" && event.keystroke.key == "escape" {
                    let handled = this.owner.upgrade().is_some_and(|editor| {
                        editor.update(cx, |editor, cx| {
                            let open = editor
                                .panels
                                .context_menus
                                .values()
                                .any(|menu| menu.panel == "agent");
                            if open {
                                editor.cancel_panel_menus_for("agent", cx);
                            }
                            open
                        })
                    });
                    if handled {
                        cx.stop_propagation();
                    }
                    return;
                }
                if this.id != "settings" {
                    return;
                }
                let handled = this.owner.upgrade().is_some_and(|editor| {
                    editor.update(cx, |editor, cx| editor.capture_shortcut_key(event, cx))
                });
                if handled {
                    cx.stop_propagation();
                }
            }))
            .bg(rgb(tokens.colors.window))
            .text_color(rgb(tokens.colors.text))
            .when(client, |root| {
                root.child(
                    div()
                        .h(px(tokens.metrics.menu_row))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .h_full()
                                .flex_1()
                                .flex()
                                .items_center()
                                .px(px(tokens.space.md))
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.start_window_move()
                                })
                                .child(title),
                        )
                        .child(
                            div()
                                .id("close-panel")
                                .role(Role::Button)
                                .aria_label("Close")
                                .w(px(tokens.metrics.menu_row))
                                .flex()
                                .items_center()
                                .justify_center()
                                .hover_style(|style| style.bg(rgb(tokens.colors.hover)))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if matches!(this.id, "settings" | "agent")
                                        && let Some(editor) = this.owner.upgrade()
                                    {
                                        let id = this.id;
                                        let _ = editor.update(cx, |editor, cx| {
                                            if id == "settings" {
                                                editor.cancel_shortcut_recording(cx);
                                            }
                                            if id == "agent" {
                                                editor.cancel_panel_menus_for("agent", cx);
                                                editor.dismiss_alerts_for_window(
                                                    window.window_handle().window_id().as_u64(),
                                                    cx,
                                                );
                                            }
                                        });
                                    }
                                    window.remove_window();
                                }))
                                .child("×"),
                        ),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .children(navigation)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .overflow_hidden()
                            .when(self.id == "settings", |body| {
                                body.px(px(tokens.settings.page_inset))
                            })
                            .children(view),
                    ),
            )
            .when_some(menu, |root, (token, entries)| {
                root.child(agent_menu_overlay(
                    token,
                    entries,
                    self.owner.clone(),
                    tokens,
                ))
            })
            .when_some(modal, |root, modal| root.child(modal))
    }
}

fn settings_navigation(
    sidebar: &Value,
    runtime: Arc<Builtins>,
    tokens: &Tokens,
) -> impl IntoElement {
    let active = sidebar["active"].as_str();
    let inset = tokens.settings.sidebar_inset;
    div()
        .id("settings-sections")
        .debug_selector(|| "settings-sections".into())
        .role(Role::TabList)
        .w(px(tokens.settings.sidebar))
        .flex_none()
        .h_full()
        .overflow_y_scroll()
        .p(px(inset))
        .bg(rgb(tokens.colors.panel))
        .children(
            sidebar["sections"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|section| {
                    let id = section["id"].as_str()?.to_owned();
                    let title = section["title"].as_str()?.to_owned();
                    let selected = active == Some(id.as_str());
                    let debug_id = id.clone();
                    let runtime = runtime.clone();
                    Some(
                        div()
                            .id(SharedString::from(id.clone()))
                            .debug_selector(move || debug_id.clone())
                            .role(Role::Tab)
                            .aria_selected(selected)
                            .h(px(tokens.settings.sidebar_row))
                            .px(px(tokens.space.sm))
                            .rounded(px(tokens.radius.sm))
                            .flex()
                            .items_center()
                            .text_size(px(tokens.typography.body))
                            .when(selected, |row| row.bg(rgb(tokens.colors.selected_fill)))
                            .hover_style(|style| style.bg(rgb(tokens.colors.hover)))
                            .cursor_pointer()
                            .focusable()
                            .tab_stop(true)
                            .child(title)
                            .on_click(move |_, _, cx| {
                                if let Ok(ticket) =
                                    runtime.panel_act("settings", &json!({"select":id}))
                                {
                                    cx.background_spawn(async move {
                                        let _ = ticket.await;
                                    })
                                    .detach();
                                }
                            }),
                    )
                }),
        )
}

#[cfg(test)]
mod tests {
    use super::{
        MediaPublication, POSTER_COMPLETIONS_BEFORE_UPDATE, Poster, PosterDone, PosterWorkers,
        PublisherInput, agent_menu_rows, finish_poster_state, media_with_posters, next_input,
        panel_menu_item, panel_menu_rows, panel_transport, pending_media_publication,
        publish_media_update, queue_poster_item, rendition_status, settings_navigation,
    };
    use gpui::{Bounds, Context, Pixels, Render, VisualTestContext, prelude::*, px, size};
    use pm_builtins::Builtins;
    use pm_kernel::KernelActor;
    use serde_json::{Value, json};
    use std::{path::Path, sync::Arc};

    fn write_png(path: &Path, width: u32, height: u32) {
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_image_data(&[0, 0, 0].repeat((width * height) as usize))
            .unwrap();
        writer.finish().unwrap();
    }

    fn write(path: &Path) {
        write_png(path, 1, 1);
    }

    #[test]
    fn pro_media_status_replaces_the_panel_rendition_state() {
        assert_eq!(
            rendition_status(crate::pro_media::Status::Absent),
            pm_panel_media::ProxyStatus::Absent
        );
        assert_eq!(
            rendition_status(crate::pro_media::Status::Queued),
            pm_panel_media::ProxyStatus::Queued
        );
        assert_eq!(
            rendition_status(crate::pro_media::Status::Creating { percent: 42 }),
            pm_panel_media::ProxyStatus::Generating { percent: 42 }
        );
        assert_eq!(
            rendition_status(crate::pro_media::Status::Ready),
            pm_panel_media::ProxyStatus::Ready {
                version: "generated".into()
            }
        );
    }

    #[test]
    fn panel_context_menu_rows_keep_the_macos_preorder_indices() {
        let options = serde_json::json!([
            null,
            {"id":"reset","label":"Reset"},
            {"id":"group","label":"Group","children":[{"id":"child","label":"Child"}]},
            {"header":true,"label":"Section"},
            {"id":"off","label":"Unavailable","disabled":true}
        ]);
        let mut index = 0;
        let rows = panel_menu_rows(&options.as_array().unwrap(), "token", &mut index);
        assert_eq!(rows[1].command, "linux.panel.menu.token.1");
        assert_eq!(rows[2].children[0].command, "linux.panel.menu.token.3");
        assert!(!rows.last().unwrap().enabled);
        assert_eq!(index, 6);
        assert_eq!(
            panel_menu_item(options.as_array().unwrap(), 3).unwrap()["id"],
            "child"
        );
    }

    #[test]
    fn agent_menu_rows_answer_authored_values_and_keep_option_indices() {
        let options = serde_json::json!([
            {"label":"Add Files…","value":"attach"},
            {"label":"Select Part of the Screen","value":"pickRegion","separatorAfter":true},
            {"label":"Full access","value":"full","checked":true},
            {"label":"Finding models…","value":"","informational":true}
        ]);
        let rows = agent_menu_rows(options.as_array().unwrap(), "agent");
        assert_eq!(rows[0].command, "linux.panel.menu.agent.0");
        assert_eq!(rows[1].command, "linux.panel.menu.agent.1");
        assert!(rows[2].label.is_empty(), "separatorAfter follows its row");
        assert_eq!(rows[3].command, "linux.panel.menu.agent.2");
        assert!(rows[3].checked);
        assert!(rows[4].header);
        assert!(!rows[4].enabled);

        let grouped = serde_json::json!([
            {"label":"Use Claude","category":"Claude","value":"provider:claude","stays":true},
            {"label":"Sonnet","category":"Claude","value":"model:sonnet"},
            {"label":"Use GPT","category":"GPT","value":"provider:openai","stays":true}
        ]);
        let rows = agent_menu_rows(grouped.as_array().unwrap(), "agent");
        assert!(rows[0].header);
        assert_eq!(rows[1].command, "linux.panel.menu.agent.0");
        assert_eq!(rows[2].command, "linux.panel.menu.agent.1");
        assert!(rows[3].header);
        assert_eq!(rows[4].command, "linux.panel.menu.agent.2");
        assert_eq!(
            panel_menu_item(options.as_array().unwrap(), 2).unwrap()["value"],
            "full"
        );
    }

    #[test]
    fn a_mixed_folder_stays_with_the_shared_importer() {
        let temporary = tempfile::tempdir().unwrap();
        let folder = temporary.path().join("drop");
        std::fs::create_dir(&folder).unwrap();
        write(&folder.join("frame0001.png"));
        write(&folder.join("frame0002.png"));
        write(&folder.join("clip.mov"));

        let plan = crate::media_import::plan_import(vec![folder.clone()], false);

        assert_eq!(plan.kept, vec![folder]);
        assert!(plan.sequence.is_none());
    }

    #[test]
    fn a_folder_of_one_numbered_run_is_offered_to_the_sequence_sheet() {
        let temporary = tempfile::tempdir().unwrap();
        let folder = temporary.path().join("drop");
        std::fs::create_dir(&folder).unwrap();
        write(&folder.join("frame0001.png"));
        write(&folder.join("frame0002.png"));

        let plan = crate::media_import::plan_import(vec![folder], false);

        assert!(plan.kept.is_empty());
        let (frames, picked) = plan.sequence.expect("one run is offered as a sequence");
        assert_eq!(frames.len(), 2);
        assert_eq!(picked, frames);
    }

    #[test]
    fn option_keeps_dropped_frames_as_individual_files() {
        let temporary = tempfile::tempdir().unwrap();
        let first = temporary.path().join("frame0001.png");
        let second = temporary.path().join("frame0002.png");
        write(&first);
        write(&second);

        let plan = crate::media_import::plan_import(vec![first.clone(), second.clone()], true);

        assert_eq!(plan.files, vec![first, second]);
        assert!(plan.sequence.is_none());
    }

    #[test]
    fn panel_updates_coalesce_while_poster_completions_are_reliable() {
        let (send_updates, updates, send_events, events) = panel_transport::<u8, u32>();

        for update in 0..32 {
            send_updates.force_send(update).unwrap();
        }
        for completion in 0..512u32 {
            send_events.try_send(completion).unwrap();
        }

        assert_eq!(updates.try_recv(), Ok(31));
        assert!(updates.try_recv().is_err());
        for completion in 0..512u32 {
            assert_eq!(events.try_recv(), Ok(completion));
        }
    }

    fn ready<T>(future: impl std::future::Future<Output = T>) -> T {
        use std::{future::Future, task::Poll};
        let mut future = std::pin::pin!(future);
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(waker);
        match Future::poll(future.as_mut(), &mut context) {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("input was not ready"),
        }
    }

    #[test]
    fn a_poster_completion_burst_yields_to_a_waiting_update() {
        let (send_updates, updates, send_events, events) = panel_transport::<u8, u32>();
        send_updates.force_send(31).unwrap();
        for completion in 0..=POSTER_COMPLETIONS_BEFORE_UPDATE as u32 {
            send_events.try_send(completion).unwrap();
        }

        for expected in 0..POSTER_COMPLETIONS_BEFORE_UPDATE as u32 {
            match ready(next_input(&updates, &events, false)) {
                PublisherInput::Event(Ok(actual)) => assert_eq!(actual, expected),
                _ => panic!("poster completion was not taken first"),
            }
        }
        assert!(matches!(
            ready(next_input(&updates, &events, true)),
            PublisherInput::Update(Ok(31))
        ));
    }

    #[test]
    fn a_replaced_source_supersedes_its_old_poster_completion() {
        let temporary = tempfile::tempdir().unwrap();
        let media = temporary.path().join("poster.png");
        write(&media);
        let item = crate::media_thumbs::Item {
            asset: "asset".into(),
            kind: "image".into(),
            path: media.clone(),
            at: None,
        };
        let first_source = crate::media_thumbs::item_source_key(&item).unwrap();
        let mut posters = std::collections::BTreeMap::new();
        let mut waiting = std::collections::VecDeque::new();
        let mut queued = std::collections::BTreeMap::new();
        let mut failed = std::collections::HashSet::new();
        let owner = std::sync::Arc::new(());
        let cache = temporary.path().join("cache");

        queue_poster_item(
            item.asset.clone(),
            crate::media_thumbs::Item {
                asset: item.asset.clone(),
                kind: item.kind.clone(),
                path: item.path.clone(),
                at: item.at,
            },
            first_source.clone(),
            1,
            &cache,
            &None,
            owner.clone(),
            &mut posters,
            &mut waiting,
            &mut queued,
            &mut failed,
        );
        assert_eq!(waiting.len(), 1);
        let first_job = waiting.pop_front().unwrap();
        assert_eq!(first_job.source, first_source);
        assert_eq!(queued.get("asset"), Some(&first_source));

        std::fs::write(&media, b"replacement").unwrap();
        let second_source = crate::media_thumbs::item_source_key(&item).unwrap();
        assert_ne!(first_source, second_source);
        queue_poster_item(
            item.asset.clone(),
            crate::media_thumbs::Item {
                asset: item.asset.clone(),
                kind: item.kind.clone(),
                path: item.path.clone(),
                at: item.at,
            },
            second_source.clone(),
            1,
            &cache,
            &None,
            owner,
            &mut posters,
            &mut waiting,
            &mut queued,
            &mut failed,
        );
        assert_eq!(waiting.len(), 1);
        assert_eq!(queued.get("asset"), Some(&second_source));

        let stale_file = temporary.path().join("stale.png");
        write(&stale_file);
        assert_eq!(
            finish_poster_state(
                &mut posters,
                &mut queued,
                &mut failed,
                PosterDone {
                    generation: 1,
                    asset: "asset".into(),
                    source: first_source,
                    made: Some(("thumb/stale".into(), stale_file)),
                },
            ),
            None,
        );
        assert!(posters.is_empty());
        assert_eq!(queued.get("asset"), Some(&second_source));

        let fresh_file = temporary.path().join("fresh.png");
        write(&fresh_file);
        let outcome = finish_poster_state(
            &mut posters,
            &mut queued,
            &mut failed,
            PosterDone {
                generation: 1,
                asset: "asset".into(),
                source: second_source.clone(),
                made: Some(("thumb/fresh".into(), fresh_file)),
            },
        );
        assert!(matches!(outcome, Some(Some(_))));
        assert_eq!(posters["asset"].source, second_source);
        assert_eq!(posters["asset"].key, "thumb/fresh");
    }

    #[test]
    fn a_changed_source_reports_its_poster_removal_before_decode() {
        let temporary = tempfile::tempdir().unwrap();
        let media = temporary.path().join("poster.png");
        write_png(&media, 1, 1);
        let item = crate::media_thumbs::Item {
            asset: "asset".into(),
            kind: "image".into(),
            path: media.clone(),
            at: None,
        };
        let first_source = crate::media_thumbs::item_source_key(&item).unwrap();
        let mut posters = std::collections::BTreeMap::from([(
            "asset".to_owned(),
            Poster {
                source: first_source,
                key: "thumb/old".into(),
            },
        )]);
        let mut waiting = std::collections::VecDeque::new();
        let mut queued = std::collections::BTreeMap::new();
        let mut failed = std::collections::HashSet::new();
        write_png(&media, 32, 32);
        let second_source = crate::media_thumbs::item_source_key(&item).unwrap();

        let changed = queue_poster_item(
            item.asset.clone(),
            item,
            second_source.clone(),
            1,
            &temporary.path().join("cache"),
            &None,
            std::sync::Arc::new(()),
            &mut posters,
            &mut waiting,
            &mut queued,
            &mut failed,
        );

        assert!(changed);
        assert!(posters.is_empty());
        assert_eq!(queued.get("asset"), Some(&second_source));
    }

    #[test]
    fn a_changed_sources_cache_hit_reports_immediately() {
        let temporary = tempfile::tempdir().unwrap();
        let media = temporary.path().join("poster.png");
        write_png(&media, 1, 1);
        let item = crate::media_thumbs::Item {
            asset: "asset".into(),
            kind: "image".into(),
            path: media.clone(),
            at: None,
        };
        let first_source = crate::media_thumbs::item_source_key(&item).unwrap();
        let cache = temporary.path().join("cache");
        write_png(&media, 32, 32);
        let second_source = crate::media_thumbs::item_source_key(&item).unwrap();
        crate::media_thumbs::make(&cache, &item, None).unwrap();
        let mut posters = std::collections::BTreeMap::from([(
            "asset".to_owned(),
            Poster {
                source: first_source,
                key: "thumb/old".into(),
            },
        )]);
        let mut waiting = std::collections::VecDeque::new();
        let mut queued = std::collections::BTreeMap::new();
        let mut failed = std::collections::HashSet::new();

        let changed = queue_poster_item(
            item.asset.clone(),
            item,
            second_source.clone(),
            1,
            &cache,
            &None,
            std::sync::Arc::new(()),
            &mut posters,
            &mut waiting,
            &mut queued,
            &mut failed,
        );

        assert!(changed);
        assert!(waiting.is_empty());
        assert_eq!(posters["asset"].source, second_source);
        assert_ne!(posters["asset"].key, "thumb/old");
    }

    #[test]
    fn a_poster_publication_omits_a_removed_source() {
        use pm_panel_media::MediaRuntime as _;
        let stamp = pm_panel_media::Stamp {
            project: "project".into(),
            document: 1,
            revision: 2,
        };
        let mut states = std::collections::BTreeMap::new();
        states.insert(
            "asset".to_owned(),
            pm_panel_media::RuntimeState {
                poster: Some("thumb/old".into()),
                ..Default::default()
            },
        );
        let publication = MediaPublication {
            stamp: stamp.clone(),
            originals: std::collections::BTreeMap::new(),
            observed: pm_panel_media::readiness::ObservedRuntime::new(stamp.clone(), states),
        };
        let posters = std::collections::BTreeMap::new();

        let pro_temp = tempfile::tempdir().unwrap();
        let pro_media = crate::pro_media::ProMedia::new(
            pro_temp.path().join("profile"),
            pro_temp.path().join("objects"),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let runtime = media_with_posters(&publication, &posters, &pro_media);

        assert_eq!(runtime.state(&stamp, "asset").poster, None);
    }

    #[test]
    fn a_new_stamp_publishes_before_a_delayed_probe() {
        assert!(publish_media_update(true, false, false));
        assert!(publish_media_update(true, true, false));
        assert!(publish_media_update(false, true, false));
        assert!(publish_media_update(false, false, true));
        assert!(!publish_media_update(false, false, false));
    }

    #[test]
    fn a_pending_probe_publication_carries_current_posters_on_the_incoming_stamp() {
        use pm_panel_media::MediaRuntime as _;
        let stamp = pm_panel_media::Stamp {
            project: "project".into(),
            document: 7,
            revision: 9,
        };
        let publication =
            pending_media_publication(stamp.clone(), std::collections::BTreeMap::new());
        let posters = std::collections::BTreeMap::from([(
            "asset".to_owned(),
            Poster {
                source: "source".into(),
                key: "thumb/current".into(),
            },
        )]);

        let pro_temp = tempfile::tempdir().unwrap();
        let pro_media = crate::pro_media::ProMedia::new(
            pro_temp.path().join("profile"),
            pro_temp.path().join("objects"),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let runtime = media_with_posters(&publication, &posters, &pro_media);

        assert_eq!(
            runtime.state(&stamp, "asset").poster.as_deref(),
            Some("thumb/current")
        );
        assert_eq!(
            runtime.state(&stamp, "asset").availability,
            pm_panel_media::Availability::default()
        );
    }

    #[test]
    fn dropping_poster_workers_kills_and_reaps_an_ffmpeg_child() {
        use std::os::unix::fs::PermissionsExt as _;
        let temporary = tempfile::tempdir().unwrap();
        let fake_ffmpeg = temporary.path().join("ffmpeg");
        let pid_file = temporary.path().join("ffmpeg.pid");
        std::fs::write(
            &fake_ffmpeg,
            format!(
                "#!/bin/sh\necho $$ > {}\nexec sleep 30\n",
                pid_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_ffmpeg, std::fs::Permissions::from_mode(0o755)).unwrap();
        let video = temporary.path().join("clip.mov");
        write(&video);
        let (events, _events) = async_channel::unbounded();
        let workers = PosterWorkers::new(events);
        workers
            .sender()
            .try_send(super::PosterJob {
                generation: 1,
                item: crate::media_thumbs::Item {
                    asset: "asset".into(),
                    kind: "video".into(),
                    path: video,
                    at: Some(0.),
                },
                source: "source".into(),
                dir: temporary.path().join("cache"),
                ffmpeg: Some(fake_ffmpeg),
                _media: std::sync::Arc::new(()),
            })
            .unwrap();

        let mut pid = None;
        for _ in 0..100 {
            if let Ok(text) = std::fs::read_to_string(&pid_file) {
                pid = text.trim().parse::<u32>().ok();
                if pid.is_some() {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let pid = pid.expect("fake ffmpeg did not start");
        drop(workers);

        let process = format!("/proc/{pid}");
        for _ in 0..100 {
            if !Path::new(&process).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            !Path::new(&process).exists(),
            "ffmpeg child survived poster worker teardown"
        );
    }

    struct NavigationProbe {
        sidebar: Value,
        runtime: Arc<Builtins>,
        tokens: pm_design::Tokens,
    }

    impl Render for NavigationProbe {
        fn render(
            &mut self,
            _window: &mut gpui::Window,
            _cx: &mut Context<Self>,
        ) -> impl gpui::IntoElement {
            gpui::div()
                .w(px(760.))
                .h(px(520.))
                .child(settings_navigation(
                    &self.sidebar,
                    self.runtime.clone(),
                    &self.tokens,
                ))
        }
    }

    fn repaint(vcx: &mut VisualTestContext) {
        vcx.run_until_parked();
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    }

    fn bounds(vcx: &mut VisualTestContext, id: &'static str) -> Bounds<Pixels> {
        vcx.debug_bounds(id)
            .unwrap_or_else(|| panic!("{id} was not painted"))
    }

    #[gpui::test]
    fn settings_host_sidebar_lays_out_sections_headlessly(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let actor = KernelActor::spawn(Default::default());
        let runtime = Arc::new(Builtins::application(actor.handle(), || {}, None).unwrap());
        let tokens = pm_shell::scale().clone();
        let probe = NavigationProbe {
            sidebar: json!({
                "active":"general",
                "sections":[
                    {"id":"general","title":"General"},
                    {"id":"shortcuts","title":"Shortcuts"},
                    {"id":"about","title":"About"}
                ]
            }),
            runtime: runtime.clone(),
            tokens: tokens.clone(),
        };
        let (_view, vcx) = cx.add_window_view(move |_, _| probe);
        let mut vcx = vcx.clone();
        vcx.update(|window, _| window.activate());
        vcx.simulate_resize(size(px(760.), px(520.)));
        repaint(&mut vcx);

        let sidebar = bounds(&mut vcx, "settings-sections");
        assert!(
            (f32::from(sidebar.size.width) - tokens.settings.sidebar).abs() < 1.,
            "sidebar keeps its settings width: {sidebar:?}"
        );
        let general = bounds(&mut vcx, "general");
        let shortcuts = bounds(&mut vcx, "shortcuts");
        let about = bounds(&mut vcx, "about");
        assert!(general.origin.y < shortcuts.origin.y);
        assert!(shortcuts.origin.y < about.origin.y);
        for row in [general, shortcuts, about] {
            assert!(
                row.origin.x >= sidebar.origin.x,
                "rows stay inside the sidebar: {row:?} {sidebar:?}"
            );
            assert!(
                f32::from(row.size.height) >= tokens.settings.sidebar_row - 1.,
                "rows keep their hit target: {row:?}"
            );
        }
        runtime.close();
        actor.shutdown();
    }
}
