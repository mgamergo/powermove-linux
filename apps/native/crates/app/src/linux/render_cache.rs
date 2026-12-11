//! Linux wiring for the engine service's disk render cache: one process-wide
//! cache, XDG/profile storage setup, render-bar notifications and background
//! rendering ownership.

use crate::pro_media::ProMedia;
use pm_engine_service::render_cache::{BackgroundHost, DiskFrames, RenderBars};
#[cfg(test)]
use std::cell::RefCell;
use std::sync::Arc;
#[cfg(not(test))]
use std::sync::Mutex;
use std::sync::{OnceLock, Weak, mpsc};

/// The Linux editor's shared cache. Playback observations, commands,
/// background fills and every viewer must use this one identity space.
#[cfg(not(test))]
static DISK: OnceLock<DiskFrames> = OnceLock::new();
/// Timelines waiting for render-bar changes.
#[cfg(not(test))]
static WATCHERS: Mutex<Vec<async_channel::Sender<()>>> = Mutex::new(Vec::new());

/// GPUI's test scheduler is one object per test thread. A process-wide test
/// cache would wake another test's scheduler whenever a parallel test changed
/// its render bar, so tests get the same single-owner wiring per test thread.
#[cfg(test)]
thread_local! {
    static DISK: RefCell<Option<DiskFrames>> = const { RefCell::new(None) };
    static WATCHERS: RefCell<Vec<async_channel::Sender<()>>> = const { RefCell::new(Vec::new()) };
    #[cfg(test)]
    static RENDER_WATCH: RefCell<RenderWatch> = const { RefCell::new(RenderWatch::new()) };
}

/// Process-wide render-watch state in the shipping editor; per-test-thread
/// state in tests, matching the cache above.
#[cfg(not(test))]
static RENDER_WATCH: Mutex<RenderWatch> = Mutex::new(RenderWatch::new());

struct RenderWatch {
    usage: Option<Weak<ProMedia>>,
    last_fill: (u64, bool),
    announced_background: u64,
}
impl RenderWatch {
    const fn new() -> Self {
        Self {
            usage: None,
            last_fill: (0, false),
            announced_background: 0,
        }
    }
}

fn render_watch<R>(f: impl FnOnce(&mut RenderWatch) -> R) -> R {
    #[cfg(not(test))]
    return f(&mut RENDER_WATCH.lock().unwrap());
    #[cfg(test)]
    return RENDER_WATCH.with(|watch| f(&mut watch.borrow_mut()));
}

fn new_disk() -> DiskFrames {
    let disk = DiskFrames::default();
    disk.set_notify(Some(std::sync::Arc::new(notify_watchers)));
    disk
}

/// What one published render-bar change means for task rows and usage
/// measurement. Kept pure so the row/usage lifecycle is testable without a
/// render child.
fn watch_actions(
    watch: &mut RenderWatch,
    bars: &RenderBars,
) -> (Option<(String, u64, u64)>, Option<Weak<ProMedia>>) {
    let background_fill = (bars.running
        && bars.background
        && bars.fill != 0
        && watch.announced_background != bars.fill)
        .then(|| {
            watch.announced_background = bars.fill;
            (
                bars.fill_composition
                    .clone()
                    .unwrap_or_else(|| "composition".into()),
                bars.queued,
                bars.fill,
            )
        });
    let ended = watch.last_fill == (bars.fill, true) && !bars.running;
    watch.last_fill = (bars.fill, bars.running);
    (
        background_fill,
        ended.then(|| watch.usage.clone()).flatten(),
    )
}

fn notify_watchers() {
    let wake = |tx: &async_channel::Sender<()>| {
        !tx.is_closed() && (tx.try_send(()).is_ok() || tx.is_full())
    };
    #[cfg(not(test))]
    WATCHERS.lock().unwrap().retain(wake);
    #[cfg(test)]
    WATCHERS.with(|watchers| watchers.borrow_mut().retain(wake));

    let Some(disk) = existing_disk() else { return };
    let bars = disk.bars();
    let (background_fill, usage) = render_watch(|watch| watch_actions(watch, &bars));
    if let Some((composition, total, fill)) = background_fill {
        super::render_tasks::follow(
            disk,
            composition.clone(),
            format!("Render {composition}"),
            total,
            fill,
        );
    }
    if let Some(usage) = usage.and_then(|usage| usage.upgrade()) {
        // Frame writes and limit evictions finish with the fill. Measure off
        // the UI thread; the media Changed event republishes Settings.
        usage.refresh_usage();
    }
}

fn existing_disk() -> Option<DiskFrames> {
    #[cfg(not(test))]
    return DISK.get().cloned();
    #[cfg(test)]
    return DISK.with(|disk| disk.borrow().clone());
}

/// Viewer playback/drawing activity is process-wide like the cache: every
/// project window must hold background rendering off, not only the window
/// that last shared its flag.
pub(crate) fn activity() -> pm_engine_service::ExportActivity {
    static ACTIVITY: OnceLock<pm_engine_service::ExportActivity> = OnceLock::new();
    ACTIVITY.get_or_init(Default::default).clone()
}

pub(crate) fn disk() -> DiskFrames {
    #[cfg(not(test))]
    return DISK.get_or_init(new_disk).clone();
    #[cfg(test)]
    return DISK.with(|disk| {
        let mut disk = disk.borrow_mut();
        disk.get_or_insert_with(new_disk).clone()
    });
}

/// Point the cache at the media settings' current render storage. The open
/// is disk work, so it runs on a small thread; the cache refuses a foreign
/// folder rather than adopting it.
type StorageUpdate = (
    DiskFrames,
    std::path::PathBuf,
    Option<(std::path::PathBuf, u64)>,
);

/// One worker applies storage updates in request order. A slow open of an
/// older location can no longer finish after a newer update and overwrite it.
fn storage_updates() -> &'static mpsc::Sender<StorageUpdate> {
    static UPDATES: OnceLock<mpsc::Sender<StorageUpdate>> = OnceLock::new();
    UPDATES.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<StorageUpdate>();
        std::thread::Builder::new()
            .name("pm-render-storage".into())
            .spawn(move || {
                while let Ok((disk, objects, root)) = rx.recv() {
                    disk.set_content_named(Some(objects));
                    if let Err(error) = disk.set_storage(root) {
                        eprintln!("render cache storage unavailable: {error}");
                    }
                }
            })
            .ok();
        tx
    })
}

pub(crate) fn sync_storage(pro_media: &Arc<ProMedia>) {
    render_watch(|watch| watch.usage = Some(Arc::downgrade(pro_media)));
    let update = (
        disk(),
        pro_media.objects().to_owned(),
        pro_media.render_frames(),
    );
    let _ = storage_updates().send(update);
}

/// An agent-driven export owns its inputs before its encoder starts. The
/// coordinator is part of the compile-shell build only.
#[cfg(feature = "linux-compile-shell")]
fn holding_export_inputs() -> bool {
    crate::export_coordinator::holding_export_inputs()
}
#[cfg(not(feature = "linux-compile-shell"))]
fn holding_export_inputs() -> bool {
    false
}

/// Apply Settings › General › Playback's background-rendering rows.
pub(crate) fn sync_background(pro_media: &ProMedia) {
    disk().set_background(pro_media.preferences().background());
}

/// Give background rendering a child executable and export-activity rule.
/// Raster extension overrides do not exist in the Linux editor yet; projects
/// using them are already unavailable rather than silently rendered wrong.
pub(crate) fn serve_background() {
    if cfg!(test) {
        return;
    }
    let Ok(executable) = std::env::current_exe() else {
        return;
    };
    disk().set_background_host(Some(BackgroundHost {
        executable,
        pin: std::sync::Arc::new(|_, _| {}),
        busy: std::sync::Arc::new(|| {
            pm_engine_service::jobs::exports_running()
                || super::export::exports_running()
                || holding_export_inputs()
        }),
    }));
}

/// Wakes when the render bar changes.
pub(crate) fn watch() -> async_channel::Receiver<()> {
    let (tx, rx) = async_channel::bounded(1);
    #[cfg(not(test))]
    WATCHERS.lock().unwrap().push(tx.clone());
    #[cfg(test)]
    WATCHERS.with(|watchers| watchers.borrow_mut().push(tx.clone()));
    rx
}

/// Why background rendering is not rendering, when the disk is why.
pub(crate) fn background_paused_note() -> Option<String> {
    let bars = existing_disk()?.bars();
    (bars.background && bars.disk_full)
        .then(|| bars.error.clone())
        .flatten()
}

/// The render bar of `composition` (`None`: the open root composition), as
/// the timeline paints it.
pub(crate) fn bars(
    document: u64,
    composition: Option<&str>,
) -> Vec<pm_panel_timeline::render::Bar> {
    use pm_panel_timeline::render::{Bar, BarState};
    let Some(bars) = existing_disk().map(|d| d.bars()) else {
        return vec![];
    };
    if bars.document != Some(document)
        || (composition.is_some() && bars.composition.as_deref() != composition)
    {
        return vec![];
    }
    bars.bars
        .iter()
        .map(|&(from, to, state)| Bar {
            from,
            to,
            state: match state {
                pm_promedia::cache::BarState::Missing => BarState::Missing,
                pm_promedia::cache::BarState::Rendering => BarState::Rendering,
                pm_promedia::cache::BarState::Rendered => BarState::Rendered,
                pm_promedia::cache::BarState::Kept => BarState::Kept,
            },
        })
        .collect()
}

pub(crate) fn delete_all() -> Result<u64, String> {
    disk().delete_all().map_err(|e| e.to_string())
}

/// A closed project's fills and read-ahead end off the main thread; the
/// cache keeps the frames already on disk for the next open.
pub(crate) fn forget_document(doc_id: u64) {
    let disk = disk();
    std::thread::Builder::new()
        .name("pm-render-forget".into())
        .spawn(move || disk.forget_document(doc_id))
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn background_fills_are_announced_once_and_foreground_fills_are_not() {
        let mut watch = RenderWatch::new();
        let fill = RenderBars {
            fill: 9,
            fill_composition: Some("main".into()),
            queued: 12,
            running: true,
            background: true,
            ..Default::default()
        };
        assert_eq!(
            watch_actions(&mut watch, &fill).0,
            Some(("main".to_owned(), 12, 9))
        );
        assert_eq!(watch_actions(&mut watch, &fill).0, None, "announced once");

        let foreground = RenderBars {
            fill: 10,
            running: true,
            background: false,
            ..Default::default()
        };
        assert_eq!(watch_actions(&mut watch, &foreground).0, None);

        let ended = RenderBars {
            running: false,
            ..fill
        };
        assert!(watch_actions(&mut watch, &ended).1.is_none());
        assert!(watch.last_fill == (9, false));
    }

    #[test]
    fn usage_refresh_is_reported_for_a_running_to_terminal_transition() {
        let profile = tempfile::tempdir().unwrap();
        let objects = tempfile::tempdir().unwrap();
        let media = Arc::new(ProMedia::new(
            profile.path().to_owned(),
            objects.path().to_owned(),
            Arc::new(AtomicBool::new(false)),
        ));
        let mut watch = RenderWatch::new();
        watch.usage = Some(Arc::downgrade(&media));
        let terminal = RenderBars {
            fill: 3,
            running: false,
            ..Default::default()
        };
        assert!(watch_actions(&mut watch, &terminal).1.is_none());
        let running = RenderBars {
            running: true,
            ..terminal.clone()
        };
        assert!(watch_actions(&mut watch, &running).1.is_none());
        assert!(watch_actions(&mut watch, &terminal).1.is_some());
        assert!(
            watch_actions(&mut watch, &terminal).1.is_none(),
            "reported once"
        );
    }
}
