//! Linux wiring for the engine service's disk render cache: one process-wide
//! cache, XDG/profile storage setup, render-bar notifications and background
//! rendering ownership.

use crate::pro_media::ProMedia;
use pm_engine_service::render_cache::{BackgroundHost, DiskFrames};
#[cfg(test)]
use std::cell::RefCell;
#[cfg(not(test))]
use std::sync::Mutex;
use std::sync::OnceLock;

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
}

fn new_disk() -> DiskFrames {
    let disk = DiskFrames::default();
    disk.set_notify(Some(std::sync::Arc::new(notify_watchers)));
    disk
}

fn notify_watchers() {
    let wake = |tx: &async_channel::Sender<()>| {
        !tx.is_closed() && (tx.try_send(()).is_ok() || tx.is_full())
    };
    #[cfg(not(test))]
    WATCHERS.lock().unwrap().retain(wake);
    #[cfg(test)]
    WATCHERS.with(|watchers| watchers.borrow_mut().retain(wake));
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
pub(crate) fn sync_storage(pro_media: &ProMedia) {
    let disk = disk();
    let objects = pro_media.objects().to_owned();
    let root = pro_media.render_frames();
    std::thread::Builder::new()
        .name("pm-render-storage".into())
        .spawn(move || {
            disk.set_content_named(Some(objects));
            if let Err(error) = disk.set_storage(root) {
                eprintln!("render cache storage unavailable: {error}");
            }
        })
        .ok();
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
        busy: std::sync::Arc::new(pm_engine_service::jobs::exports_running),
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
pub(crate) fn bars(composition: Option<&str>) -> Vec<pm_panel_timeline::render::Bar> {
    use pm_panel_timeline::render::{Bar, BarState};
    let Some(bars) = existing_disk().map(|d| d.bars()) else {
        return vec![];
    };
    if composition.is_some() && bars.composition.as_deref() != composition {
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
