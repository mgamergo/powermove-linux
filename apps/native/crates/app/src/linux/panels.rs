//! Mount the authored panel bundles in the shared dock host.
use super::{
    Editor, engine,
    export::{ActiveExport, ExportDestination, ExportRetry},
    panel_view::PanelView,
};
use gpui::{prelude::*, *};
use pm_builtins::{Builtins, PlatformRequest};
use pm_design::Tokens;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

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

pub(super) struct PanelContextMenu {
    pub runtime: Arc<Builtins>,
    pub request: u64,
    pub options: Vec<Value>,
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
    media: Option<Arc<engine::Media>>,
    profile: PathBuf,
}

struct DroppedImport {
    kept: Vec<PathBuf>,
    files: Vec<PathBuf>,
    sequence: Option<Vec<PathBuf>>,
}

/// A small Linux version of the drop planner: folders keep their structure
/// for Project-panel drops, their media expands for timeline/viewer drops,
/// and a complete numbered image run becomes one sequence unless Option/Alt
/// asks for the files to stay apart.
fn plan_dropped_import(paths: Vec<PathBuf>, alt: bool) -> DroppedImport {
    let (folders, files): (Vec<_>, Vec<_>) = paths.into_iter().partition(|path| path.is_dir());
    let mut plan = DroppedImport {
        kept: vec![],
        files,
        sequence: None,
    };
    for folder in folders {
        let frames = pm_builtins::media_import::expand(vec![folder.clone()]);
        let importable: Vec<_> = frames
            .iter()
            .filter(|path| path.is_file() && pm_builtins::media_import::classify(path).is_some())
            .cloned()
            .collect();
        let candidates = sequence_candidates(&importable);
        if !alt
            && plan.sequence.is_none()
            && candidates.len() >= 2
            && candidates.len() == importable.len()
            && let Some(sequence) = valid_sequence(&candidates)
        {
            plan.sequence = Some(sequence_frames(&sequence));
        } else {
            plan.kept.push(folder);
        }
    }
    let candidates = sequence_candidates(&plan.files);
    if !alt
        && plan.sequence.is_none()
        && candidates.len() >= 2
        && let Some(sequence) = valid_sequence(&candidates)
    {
        let frames = sequence_frames(&sequence);
        plan.sequence = Some(frames.clone());
        plan.files.retain(|path| !frames.contains(path));
    }
    plan
}

fn valid_sequence(paths: &[PathBuf]) -> Option<pm_media::image::sequence::ImageSequence> {
    use pm_media::image::sequence::{ImageSequence, Manifest};
    let parent = paths.first()?.parent()?;
    if !paths.iter().all(|path| path.parent() == Some(parent)) {
        return None;
    }
    let sequence = ImageSequence::from_paths(paths).ok()?;
    Manifest::of(&sequence, pm_time::Rate::new(30, 1).ok()?).ok()?;
    let cancel = AtomicBool::new(false);
    pm_builtins::media_import::validate_image_sequence(&sequence, &cancel)
        .ok()?
        .then_some(sequence)
}

fn sequence_candidates(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter(|path| {
            path.is_file()
                && pm_builtins::media_import::classify(path).is_some_and(|(kind, _)| {
                    kind == "image" && !pm_builtins::media_import::is_svg_path(path)
                })
        })
        .cloned()
        .collect()
}

fn sequence_frames(sequence: &pm_media::image::sequence::ImageSequence) -> Vec<PathBuf> {
    sequence
        .frames
        .iter()
        .map(|(_, path)| path.clone())
        .collect()
}

fn linux_ffmpeg() -> Option<PathBuf> {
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

fn media_with_posters(
    media: &MediaPublication,
    posters: &BTreeMap<String, Poster>,
) -> pm_panel_media::readiness::ObservedRuntime {
    media
        .observed
        .clone()
        .with_states(|asset, state| {
            if !posters.contains_key(asset) {
                state.poster = None;
            }
        })
        .with_posters(media.stamp.clone(), poster_list(posters))
}

fn publish_posters(
    runtime: &Builtins,
    media: &MediaPublication,
    posters: &BTreeMap<String, Poster>,
) {
    runtime.update_media(media.originals.clone(), media_with_posters(media, posters));
}

fn publish_media_update(changed: bool, posters_changed: bool) -> bool {
    changed || posters_changed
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
    publish_posters(runtime, media, posters);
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
    media: &Arc<engine::Media>,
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
    let thumbnails = update.profile.join("media-cache/media-thumbnails");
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
    let mut latest_media: Option<Arc<engine::Media>> = None;
    let mut latest_revision = None;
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
                runtime.update_facts(json!({
                    "time": update.time, "playhead": update.time, "playing": update.playing,
                    "looping": update.looping, "stage": update.stage,
                    "frameLoading": update.frame_loading, "frameFailed": update.frame_failed,
                    "channels": update.channels,
                    "effectiveQuality": update.effective_quality,
                }));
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
                    }
                    let originals = &media.paths.paths;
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
                    if publish_media_update(changed, posters_changed)
                        && let Some(publication) = media_publication.as_ref()
                    {
                        publish_posters(&runtime, publication, &posters);
                    }
                }
                publish = true;
            }
            PublisherInput::Event(Ok(PublisherEvent::Poster(done))) => {
                poster_completions += 1;
                let (update_media, finished) = finish_poster(
                    &runtime,
                    generation,
                    &mut media_publication,
                    &mut posters,
                    &mut queued,
                    &mut failed,
                    done,
                );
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
                            publish_posters(&runtime, &publication, &posters);
                            media_publication = Some(publication);
                            publish = true;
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
        let ids = if project {
            PROJECT_PANELS
        } else {
            APPLICATION_PANELS
        };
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
        if !project {
            runtime.refuse_extension_hosting(crate::seams::extensions::LINUX_UNAVAILABLE);
        }
        let (environment, open) = super::agents::environment(self.profile.clone());
        runtime.set_agent_environment(environment, open);
        for &id in ids {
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
            self.panels.project = Some(mounted);
            self.publish_panels();
            self.publish_render_queue();
        } else {
            self.panels.application = Some(mounted);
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

    pub(super) fn panel_view(&self, id: &str) -> Option<Entity<PanelView>> {
        let panels = if APPLICATION_PANELS.contains(&id) {
            self.panels.application.as_ref()
        } else {
            self.panels.project.as_ref()
        };
        panels?.views.get(id).cloned()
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
            media: self
                .media
                .clone()
                .filter(|media| media.matches(&published.media)),
            profile: self.profile.clone(),
        });
    }

    fn drain_panels(
        &mut self,
        project: bool,
        runtime: &Arc<Builtins>,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) {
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
                if let Some(handle) = self.panels.windows.remove("settings") {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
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
            "activatePanel" => {
                if let Some(id) = request.input.as_str()
                    && let Some(host) = &self.panels.host
                {
                    host.borrow()
                        .send_command(&format!("panel:show:{id}"), vec![]);
                }
                Ok(Value::Null)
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
                    cx.reveal_path(&path);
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

    fn panel_context_menu(
        &mut self,
        runtime: &Arc<Builtins>,
        request: &PlatformRequest,
        cx: &mut Context<Self>,
    ) {
        let options = request.input.as_array().cloned().unwrap_or_default();
        let Some(host) = &self.panels.host else {
            runtime.platform_reply(request.id, Ok(Value::Null));
            return;
        };
        let token = format!("{}:{}:{}", request.panel, request.generation, request.id);
        let mut index = 0;
        let entries = panel_menu_rows(&options, &token, &mut index);
        self.panels.context_menus.insert(
            token.clone(),
            PanelContextMenu {
                runtime: runtime.clone(),
                request: request.id,
                options,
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
        let value = panel_menu_item(&menu.options, index)
            .and_then(|item| item.get("id"))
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
        cx: &mut Context<Self>,
    ) {
        let (Some(mounted), Some(published)) = (&self.panels.project, self.published.clone())
        else {
            self.message("Open a project before importing media", cx);
            return;
        };
        if self.busy || paths.is_empty() {
            return;
        }
        let runtime = mounted.runtime.clone();
        self.pause();
        self.busy = true;
        self.message("Importing media…", cx);
        let document = published.snapshot.doc_id;
        let profile = self.profile.clone();
        let originals = self
            .media
            .clone()
            .filter(|media| media.matches(&published.media))
            .map(|media| media.paths.paths.clone())
            .unwrap_or_default();
        let fps = published
            .snapshot
            .root()
            .and_then(|root| root.get("fps"))
            .and_then(|fps| fps.to_value().as_f64())
            .filter(|fps| fps.is_finite() && *fps > 0.)
            .unwrap_or(30.);
        let cancel = Arc::new(AtomicBool::new(false));
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let plan = plan_dropped_import(paths, alt);
                    let mut requests = Vec::new();
                    if !plan.kept.is_empty() {
                        requests.push(pm_builtins::media_import::ImportRequest {
                            paths: plan.kept,
                            folder: folder.clone(),
                            keep_folders: true,
                            originals: originals.clone(),
                            ..Default::default()
                        });
                    }
                    if !plan.files.is_empty() {
                        requests.push(pm_builtins::media_import::ImportRequest {
                            paths: plan.files,
                            folder: folder.clone(),
                            place_at: place.map(|(at, _)| at),
                            place_index: place.and_then(|(_, index)| index),
                            originals: originals.clone(),
                            svg,
                            ..Default::default()
                        });
                    }
                    if let Some(frames) = plan.sequence {
                        requests.push(pm_builtins::media_import::ImportRequest {
                            paths: frames,
                            folder,
                            place_at: place.map(|(at, _)| at),
                            place_index: place.and_then(|(_, index)| index),
                            sequence: Some(pm_builtins::media_import::SequenceImport {
                                fps,
                                ..Default::default()
                            }),
                            originals,
                            svg,
                            ..Default::default()
                        });
                    }
                    let mut summaries = Vec::new();
                    for request in requests {
                        match runtime.import_media(document, &profile, request, &cancel) {
                            Ok(outcome) => {
                                if !outcome.summary().is_empty() {
                                    summaries.push(outcome.summary());
                                }
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    Ok(summaries.join(" · "))
                })
                .await;
            let _ = this.update(cx, |editor, cx| {
                editor.busy = false;
                match result {
                    Ok(summary) => editor.message(summary, cx),
                    Err(error) => editor.message(error, cx),
                }
                editor.refresh(cx);
            });
        })
        .detach();
    }

    fn project_panel_effect(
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
                        cx,
                    )
                }
            }
            pm_panel_media::Effect::Focus(_) | pm_panel_media::Effect::ClearPreview => {}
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
        let Some(mounted) = (if APPLICATION_PANELS.contains(&id) {
            self.panels.application.as_ref()
        } else {
            self.panels.project.as_ref()
        }) else {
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
                editor.read(cx).panels.application.as_ref().map(|mounted| {
                    settings_navigation(
                        &editor.read(cx).panels.settings_sidebar,
                        mounted.runtime.clone(),
                        tokens,
                        cx,
                    )
                })
            });
        let title = pm_builtins::builtin_panel(self.id)
            .expect("built-in panel")
            .title
            .clone();
        div()
            .size_full()
            .flex()
            .flex_col()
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
                                .on_click(|_, window, _| window.remove_window())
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
    }
}

fn settings_navigation(
    sidebar: &Value,
    runtime: Arc<Builtins>,
    tokens: &Tokens,
    cx: &Context<PanelWindow>,
) -> impl IntoElement {
    let active = sidebar["active"].as_str();
    let inset = tokens.settings.sidebar_inset;
    div()
        .id("settings-sections")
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
                    let runtime = runtime.clone();
                    Some(
                        div()
                            .id(SharedString::from(id.clone()))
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
                            .on_click(cx.listener(move |_, _, _, cx| {
                                if let Ok(ticket) =
                                    runtime.panel_act("settings", &json!({"select":id}))
                                {
                                    cx.spawn(async move |_, _| {
                                        let _ = ticket.await;
                                    })
                                    .detach();
                                }
                            })),
                    )
                }),
        )
}

#[cfg(test)]
mod tests {
    use super::{
        MediaPublication, POSTER_COMPLETIONS_BEFORE_UPDATE, Poster, PosterDone, PosterWorkers,
        PublisherInput, finish_poster_state, media_with_posters, next_input, panel_menu_item,
        panel_menu_rows, panel_transport, pending_media_publication, plan_dropped_import,
        publish_media_update, queue_poster_item,
    };
    use std::path::Path;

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
    fn a_mixed_folder_stays_with_the_shared_importer() {
        let temporary = tempfile::tempdir().unwrap();
        let folder = temporary.path().join("drop");
        std::fs::create_dir(&folder).unwrap();
        write(&folder.join("frame0001.png"));
        write(&folder.join("frame0002.png"));
        write(&folder.join("clip.mp4"));

        let plan = plan_dropped_import(vec![folder.clone()], false);

        assert_eq!(plan.kept, vec![folder]);
        assert!(plan.sequence.is_none());
    }

    #[test]
    fn a_folder_whose_importable_files_are_all_frames_becomes_a_sequence() {
        let temporary = tempfile::tempdir().unwrap();
        let folder = temporary.path().join("drop");
        std::fs::create_dir(&folder).unwrap();
        write(&folder.join("frame0001.png"));
        write(&folder.join("frame0002.png"));

        let plan = plan_dropped_import(vec![folder.clone()], false);

        assert!(plan.kept.is_empty());
        assert_eq!(plan.sequence.unwrap().len(), 2);
    }

    #[test]
    fn frames_in_different_directories_stay_in_the_ordinary_import_batch() {
        let temporary = tempfile::tempdir().unwrap();
        let a = temporary.path().join("a");
        let b = temporary.path().join("b");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let first = a.join("frame0001.png");
        let second = b.join("frame0002.png");
        write(&first);
        write(&second);

        let plan = plan_dropped_import(vec![first.clone(), second.clone()], false);

        assert_eq!(plan.files, vec![first, second]);
        assert!(plan.sequence.is_none());
    }

    #[test]
    fn inconsistently_padded_frames_stay_in_the_ordinary_import_batch() {
        let temporary = tempfile::tempdir().unwrap();
        let first = temporary.path().join("frame001.png");
        let second = temporary.path().join("frame0002.png");
        write(&first);
        write(&second);

        let plan = plan_dropped_import(vec![first.clone(), second.clone()], false);

        assert_eq!(plan.files, vec![first, second]);
        assert!(plan.sequence.is_none());
    }

    #[test]
    fn differently_sized_frames_stay_in_the_ordinary_import_batch() {
        let temporary = tempfile::tempdir().unwrap();
        let first = temporary.path().join("frame0001.png");
        let second = temporary.path().join("frame0002.png");
        write_png(&first, 4, 4);
        write_png(&second, 8, 4);

        let plan = plan_dropped_import(vec![first.clone(), second.clone()], false);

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

        let runtime = media_with_posters(&publication, &posters);

        assert_eq!(runtime.state(&stamp, "asset").poster, None);
    }

    #[test]
    fn a_new_stamp_publishes_before_a_delayed_probe() {
        assert!(publish_media_update(true, false));
        assert!(publish_media_update(true, true));
        assert!(publish_media_update(false, true));
        assert!(!publish_media_update(false, false));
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

        let runtime = media_with_posters(&publication, &posters);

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

    #[test]
    fn missing_frames_stay_in_the_ordinary_import_batch() {
        let temporary = tempfile::tempdir().unwrap();
        let missing = temporary.path().join("frame0001.png");
        let second = temporary.path().join("frame0002.png");
        let third = temporary.path().join("frame0003.png");
        write(&second);
        write(&third);

        let plan = plan_dropped_import(vec![missing.clone(), second.clone(), third.clone()], false);

        assert_eq!(plan.files, vec![missing]);
        assert_eq!(plan.sequence.unwrap(), vec![second, third]);
    }
}
