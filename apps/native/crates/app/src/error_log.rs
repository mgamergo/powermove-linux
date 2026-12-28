//! Window ▸ Error Log (S053). Rows are what the app told the person, newest
//! first, on the recovery lane's table recipe. Nothing here leaves this Mac
//! unless the person saves a diagnostics bundle, which holds no free text.
//!
//! Rows persist through pm-services `diagnostics` on one worker thread that
//! owns the profile's `diagnostics` store; the main thread only sends to it.
//! The same worker records an unexpected quit as a crash at the next launch.
use gpui::{prelude::*, *};
use pm_services::{
    diagnostics::{CrashRecord, Diagnostics, Level, LogRedactor},
    storage::ServiceStorage,
};
#[cfg(target_os = "macos")]
use pm_shell::tokens;
use pm_shell::{
    kit::{Button, Kit, Recipes},
    motion::Motion,
};
#[cfg(target_os = "linux")]
fn tokens() -> pm_design::Tokens {
    pm_shell::scale().clone()
}
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const LOG_TITLE: &str = "Error Log";
const LOG_EMPTY_TITLE: &str = "No Errors";
const LOG_EMPTY_LINE: &str = "Problems Powermove notices appear here.";
const UNEXPECTED_QUIT: &str = "Powermove quit unexpectedly last time.";
/// Rows brought back from earlier launches.
const KEPT_ROWS: usize = 500;
const RUNNING: &str = "app.session.running";

#[derive(Clone, Debug)]
pub struct Entry {
    pub at: SystemTime,
    pub source: String,
    pub message: String,
}
#[derive(Default)]
pub struct Log {
    pub entries: Vec<Entry>,
    /// Waiting for the status bar of the next project to open.
    notice: Option<String>,
}
impl Log {
    /// A row, plus one status bar line: for failures nothing else would show.
    pub fn tell(&mut self, source: &str, message: &str) {
        self.push(source, message);
        self.notice = Some(message.into());
    }
    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }
    /// Repeats of the newest row collapse: a stuck failure is one row.
    pub fn push(&mut self, source: &str, message: &str) {
        if self
            .entries
            .last()
            .is_some_and(|e| e.source == source && e.message == message)
        {
            return;
        }
        self.entries.push(Entry {
            at: SystemTime::now(),
            source: source.into(),
            message: message.into(),
        });
        send(Persist::Log {
            code: code(source),
            text: message.into(),
        });
    }
    /// Rows from earlier launches go before this launch's.
    fn restore(&mut self, earlier: Vec<Entry>) {
        let now = std::mem::take(&mut self.entries);
        self.entries = earlier;
        self.entries.extend(now);
    }
    fn clear(&mut self) {
        self.entries.clear();
        send(Persist::Clear);
    }
}
/// The stored code for a source name (`Extension`, `Open`): letters and digits.
fn code(source: &str) -> String {
    source
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .take(128)
        .collect()
}

enum Persist {
    Log {
        code: String,
        text: String,
    },
    StorageCleanup(u64),
    Clear,
    Bundle(PathBuf, async_channel::Sender<Result<(), String>>),
    /// A clean quit; `true` when a quit signal (logout, shutdown, a script)
    /// asked for it.
    Ended(async_channel::Sender<()>, bool),
}
static WORKER: OnceLock<mpsc::Sender<Persist>> = OnceLock::new();
/// Left in the diagnostics folder by a quit a signal asked for, and taken
/// back at the next launch: unsaved work it left is offered as a quit's,
/// not a crash's.
const SIGNAL_QUIT: &str = "quit-signal";
static LAST_QUIT_BY_SIGNAL: AtomicBool = AtomicBool::new(false);
/// The last session ended by a quit signal (unsaved work stayed in its
/// journal on purpose), not by a crash.
pub fn last_quit_by_signal() -> bool {
    LAST_QUIT_BY_SIGNAL.load(Ordering::Relaxed)
}
pub(crate) fn storage_cleanup(bytes: u64) {
    send(Persist::StorageCleanup(bytes));
}

/// Decimal byte size for a stored storage-cleanup row. Kept local so the
/// persistent log does not depend on the desktop media service compiling.
#[cfg(target_os = "linux")]
fn byte_size(n: u64) -> String {
    let n = n as f64;
    if n >= 1e9 {
        format!("{:.1} GB", n / 1e9)
    } else if n >= 1e6 {
        format!("{:.0} MB", n / 1e6)
    } else if n >= 1e3 {
        format!("{:.0} KB", n / 1e3)
    } else {
        format!("{n} bytes")
    }
}

#[cfg(target_os = "macos")]
fn byte_size(n: u64) -> String {
    crate::pro_media::bytes(n)
}

fn send(request: Persist) {
    if let Some(worker) = WORKER.get() {
        let _ = worker.send(request);
    }
}
/// The person's home folder reads as `~` in stored rows.
struct Home(Option<String>);
impl LogRedactor for Home {
    fn redact(&mut self, text: &str) -> String {
        match &self.0 {
            Some(home) if !home.is_empty() => text.replace(home.as_str(), "~"),
            _ => text.into(),
        }
    }
}
/// Starts the store worker once per process and brings back earlier rows.
pub fn persist(profile: &Path, cx: &mut App) {
    if WORKER.get().is_some() {
        return;
    }
    #[cfg(target_os = "macos")]
    crate::quit_limit::set_log_dir(profile.join("diagnostics"));
    let marker = profile.join("diagnostics").join(SIGNAL_QUIT);
    LAST_QUIT_BY_SIGNAL.store(std::fs::remove_file(&marker).is_ok(), Ordering::Relaxed);
    let (tx, rx) = mpsc::channel();
    let _ = WORKER.set(tx);
    let (rows_tx, rows_rx) = async_channel::bounded(1);
    let profile = profile.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("diagnostics".into())
        .spawn(move || worker(&profile, rx, rows_tx));
    if let Err(error) = spawned {
        eprintln!("Error Log can't be kept: {error}");
        return;
    }
    let log = shared(cx);
    cx.spawn(async move |cx| {
        if let Ok(rows) = rows_rx.recv().await {
            log.borrow_mut().restore(rows);
            cx.update(|cx| cx.refresh_windows());
        }
    })
    .detach();
}
fn worker(profile: &Path, rx: mpsc::Receiver<Persist>, rows: async_channel::Sender<Vec<Entry>>) {
    let mut storage = match ServiceStorage::open(profile.join("diagnostics")) {
        Ok(storage) => storage,
        Err(error) => {
            eprintln!("Error Log can't be kept: {error}");
            let _ = rows.try_send(vec![]);
            // Still answer quit and bundle requests.
            for request in rx {
                match request {
                    Persist::Bundle(_, reply) => {
                        let _ = reply.try_send(Err(error.to_string()));
                    }
                    Persist::Ended(reply, signal) => {
                        mark_signal_quit(profile, signal);
                        let _ = reply.try_send(());
                    }
                    _ => {}
                }
            }
            return;
        }
    };
    let mut redactor = Home(std::env::var("HOME").ok());
    launch(&mut storage, profile, &mut redactor);
    let earlier = Diagnostics::recent(&storage, KEPT_ROWS)
        .unwrap_or_default()
        .into_iter()
        .map(|row| Entry {
            at: UNIX_EPOCH + Duration::from_millis(row.at_ms),
            source: row.code.replace('-', " "),
            message: row.text,
        })
        .collect();
    let _ = rows.try_send(earlier);
    for request in rx {
        match request {
            Persist::Log { code, text } => {
                let _ = Diagnostics::log(&mut storage, &mut redactor, Level::Error, &code, &text);
            }
            Persist::StorageCleanup(bytes) => {
                let text = format!("Storage cleanup freed {}.", byte_size(bytes));
                let _ = Diagnostics::log(
                    &mut storage,
                    &mut redactor,
                    Level::Info,
                    "storage-cleanup",
                    &text,
                );
            }
            Persist::Clear => {
                let _ = Diagnostics::clear(&mut storage);
            }
            Persist::Bundle(path, reply) => {
                let result = Diagnostics::crashes(&storage)
                    .and_then(|ids| Diagnostics::bundle(&storage, &ids))
                    .map_err(|e| e.to_string())
                    .and_then(|bytes| std::fs::write(&path, bytes).map_err(|e| e.to_string()));
                let _ = reply.try_send(result);
            }
            Persist::Ended(reply, signal) => {
                let _ = storage.archive_setting(RUNNING);
                mark_signal_quit(profile, signal);
                let _ = reply.try_send(());
            }
        }
    }
}
/// A launch while the last one's marker is still set follows an unexpected
/// quit: record it as a crash, say so once in the log, and set the marker.
fn launch(storage: &mut ServiceStorage, profile: &Path, redactor: &mut Home) {
    if let Ok(Some(previous)) = storage.setting(RUNNING) {
        let crash = CrashRecord {
            id: format!("shell-{}", previous.as_u64().unwrap_or(0)),
            process: "shell".into(),
            reason: "unknown".into(),
            recovered: unsaved_work(profile),
            recovered_document: None,
        };
        if Diagnostics::crash(storage, crash).is_ok() {
            let _ = Diagnostics::log(
                storage,
                redactor,
                Level::Error,
                "Powermove",
                UNEXPECTED_QUIT,
            );
        }
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let _ = storage.set(RUNNING, serde_json::json!(now));
}
/// Journals holding unsaved sessions: the next open offers that work back.
fn unsaved_work(profile: &Path) -> bool {
    std::fs::read_dir(profile.join("journals")).is_ok_and(|dirs| {
        dirs.flatten()
            .any(|d| !pm_kernel::journal::sessions(&d.path()).is_empty())
    })
}
fn mark_signal_quit(profile: &Path, signal: bool) {
    if signal {
        let _ = std::fs::create_dir_all(profile.join("diagnostics"));
        let _ = std::fs::write(profile.join("diagnostics").join(SIGNAL_QUIT), b"");
    }
}
/// A clean quit clears the running marker; `signal`: a quit signal asked for
/// it (`last_quit_by_signal` at the next launch). A worker that died drops
/// the reply, so this never waits on it.
pub async fn session_ended(signal: bool) {
    if WORKER.get().is_none() {
        return;
    }
    let (tx, rx) = async_channel::bounded(1);
    send(Persist::Ended(tx, signal));
    let _ = rx.recv().await;
}
/// System-relative time, in the column's short form.
fn age(at: SystemTime) -> String {
    let minutes = at.elapsed().map_or(0, |e| e.as_secs() / 60);
    match minutes {
        0 => "Now".into(),
        1..=59 => format!("{minutes} min ago"),
        60..1440 => format!("{} hr ago", minutes / 60),
        1440..2880 => "Yesterday".into(),
        _ => format!("{} days ago", minutes / 1440),
    }
}
pub type Shared = Rc<RefCell<Log>>;
#[derive(Default)]
struct AppLog(Shared);
impl Global for AppLog {}
/// One log per app: failures before any editor window opens are in it too.
pub fn shared(cx: &mut App) -> Shared {
    cx.default_global::<AppLog>().0.clone()
}
struct ErrorLogWindow(Shared, Motion<u64>);
impl ErrorLogWindow {
    fn motion(&mut self) -> &mut Motion<u64> {
        &mut self.1
    }
    /// A diagnostics bundle: levels, codes and crash kinds, never row text.
    #[cfg(target_os = "macos")]
    fn save_diagnostics(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ns) = pm_shell::appkit::ns_window(window) else {
            return;
        };
        let chosen = crate::platform::paths_named(&ns, true, "Powermove Diagnostics.json");
        cx.spawn(async move |_, _| {
            let Ok(Some(path)) = chosen.recv().await else {
                return;
            };
            let (tx, rx) = async_channel::bounded(1);
            send(Persist::Bundle(path, tx));
            if let Ok(Err(_)) | Err(_) = rx.recv().await {
                crate::alert::note(
                    "The diagnostics couldn’t be saved.",
                    "Try again, or choose another location.",
                );
            }
        })
        .detach();
    }

    /// Linux's save dialog is the PlatformIo seam. A failed bundle is said in
    /// the log itself; the freestanding utility window has no sheet host.
    #[cfg(target_os = "linux")]
    fn save_diagnostics(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::platform::PlatformIo;
        let owner = crate::platform::WindowRef::new(window.window_handle().window_id().as_u64());
        let chosen = {
            let mut platform = crate::platform::linux::io(cx);
            platform.pick(
                &owner,
                crate::platform::PickKind::Project {
                    save: true,
                    suggested_name: "Powermove Diagnostics.json".into(),
                    start: None,
                },
            )
        };
        cx.spawn(async move |_, cx| {
            let paths = match chosen.recv().await {
                Ok(Ok(paths)) => paths,
                Ok(Err(error)) => {
                    let _ = cx.update(|cx| {
                        shared(cx).borrow_mut().push(
                            "Diagnostics",
                            &format!("The save dialog could not be shown: {error}"),
                        );
                        cx.refresh_windows();
                    });
                    return;
                }
                Err(_) => {
                    let _ = cx.update(|cx| {
                        shared(cx)
                            .borrow_mut()
                            .push("Diagnostics", "The save dialog is unavailable.");
                        cx.refresh_windows();
                    });
                    return;
                }
            };
            let Some(paths) = paths else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let (tx, rx) = async_channel::bounded(1);
            send(Persist::Bundle(path, tx));
            if matches!(rx.recv().await, Ok(Err(_)) | Err(_)) {
                let _ = cx.update(|cx| {
                    shared(cx).borrow_mut().push(
                        "Diagnostics",
                        "The diagnostics couldn’t be saved. Try again, or choose another location.",
                    );
                    cx.refresh_windows();
                });
            }
        })
        .detach();
    }
}
impl Render for ErrorLogWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.1.frame(window);
        let t = tokens();
        let kit = Kit::new(&t, &self.1, Self::motion, window, cx);
        let mut footer = vec![
            kit.button(
                "save-diagnostics",
                "Save Diagnostics…",
                Button::Neutral,
                None,
                None,
            )
            .on_click(cx.listener(|v, _, window, cx| v.save_diagnostics(window, cx)))
            .into_any_element(),
        ];
        let log = self.0.borrow();
        if !log.entries.is_empty() {
            footer.push(
                kit.button("clear-log", "Clear Log", Button::Destructive, None, None)
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.0.borrow_mut().clear();
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        #[cfg(target_os = "linux")]
        {
            let hover = t.colors.hover;
            let count = log.entries.len();
            let mut rows = Vec::new();
            for (idx, entry) in log.entries.iter().rev().enumerate() {
                if idx > 0 {
                    rows.push(
                        div()
                            .h(px(t.metrics.border))
                            .mx(px(t.space.lg))
                            .bg(rgb(t.colors.hairline))
                            .into_any_element(),
                    );
                }
                rows.push(
                    div()
                        .id(SharedString::from(format!("error-row-{idx}")))
                        .flex()
                        .items_start()
                        .gap(px(t.space.md))
                        .px(px(t.space.lg))
                        .py(px(t.space.md))
                        .hover_style(move |s| s.bg(rgb(hover)))
                        .child(
                            div().pt(px(t.space.hair)).child(kit.symbol(
                                "exclamationmark.triangle.fill",
                                t.metrics.symbol_panel,
                                pm_shell::symbol::Weight::Regular,
                                t.colors.warning,
                            )),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(t.space.xs))
                                .child(
                                    div()
                                        .text_role(&t, pm_design::Text::Reading)
                                        .text_color(rgb(t.colors.text))
                                        .child(entry.message.clone()),
                                )
                                .child(
                                    div()
                                        .text_role(&t, pm_design::Text::Caption)
                                        .text_color(rgb(t.colors.muted))
                                        .child(format!("{} · {}", entry.source, age(entry.at))),
                                ),
                        )
                        .into_any_element(),
                );
            }
            footer.push(
                kit.button("close-log", "Close", Button::Neutral, None, None)
                    .on_click(|_, window, _| window.remove_window())
                    .into_any_element(),
            );
            let body = div()
                .id("error-log")
                .debug_selector(|| "error-log".into())
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .px(px(t.space.xl))
                .when(rows.is_empty(), |d| {
                    d.items_center().justify_center().child(kit.empty_state(
                        "checkmark.shield",
                        LOG_EMPTY_TITLE,
                        LOG_EMPTY_LINE,
                    ))
                })
                .when(!rows.is_empty(), |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .rounded(px(t.radius.lg))
                            .bg(rgb(t.colors.fill))
                            .border_1()
                            .border_color(rgb(t.colors.hairline))
                            .overflow_hidden()
                            .children(rows),
                    )
                });
            let header = div()
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .gap(px(t.space.md))
                .px(px(t.space.xl))
                .pt(px(t.space.xl))
                .pb(px(t.space.lg))
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap(px(t.space.md))
                        .child(
                            div()
                                .text_role(&t, pm_design::Text::Heading)
                                .text_color(rgb(t.colors.text))
                                .child(LOG_TITLE),
                        )
                        .when(count > 0, |d| {
                            d.child(
                                div()
                                    .text_role(&t, pm_design::Text::Caption)
                                    .text_color(rgb(t.colors.muted))
                                    .font_features(pm_shell::kit::tabular())
                                    .child(format!(
                                        "{count} {}",
                                        if count == 1 { "entry" } else { "entries" }
                                    )),
                            )
                        }),
                )
                .child(
                    kit.icon_button("error-log-close-top", "xmark", "Close", false)
                        .on_click(|_, window, _| window.remove_window()),
                );
            let footer_bar = div()
                .flex()
                .flex_none()
                .justify_end()
                .items_center()
                .gap(px(t.space.md))
                .px(px(t.space.xl))
                .py(px(t.space.lg))
                .border_t_1()
                .border_color(rgb(t.colors.hairline))
                .children(footer);
            div()
                .size_full()
                .flex()
                .flex_col()
                .bg(rgb(t.colors.panel))
                .text_color(rgb(t.colors.text))
                .text_role(&t, pm_design::Text::Body)
                .font_family(pm_design::TEXT_FONT)
                .child(header)
                .child(body)
                .child(footer_bar)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let mut body = div()
                .id("error-log")
                .debug_selector(|| "error-log".into())
                .size_full()
                .flex()
                .flex_col()
                .overflow_y_scroll();
            if log.entries.is_empty() {
                body = body.items_center().justify_center().child(kit.empty_state(
                    "checkmark.seal",
                    LOG_EMPTY_TITLE,
                    LOG_EMPTY_LINE,
                ));
            }
            for entry in log.entries.iter().rev() {
                body = body.child(
                    div().flex().gap(px(t.space.md)).py(px(t.space.md)).child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(t.space.xs))
                            .child(
                                div()
                                    .text_role(&t, pm_design::Text::Body)
                                    .child(entry.message.clone()),
                            )
                            .child(
                                div()
                                    .text_role(&t, pm_design::Text::Caption)
                                    .text_color(rgb(t.colors.muted))
                                    .child(format!("{} · {}", entry.source, age(entry.at))),
                            ),
                    ),
                );
            }
            kit.utility_window(LOG_TITLE, body.into_any_element(), footer)
        }
    }
}

pub fn open(log: Shared, cx: &mut App) {
    if let Some(window) = cx
        .windows()
        .into_iter()
        .find(|w| w.downcast::<ErrorLogWindow>().is_some())
    {
        let _ = window.update(cx, |_, w, _| w.activate());
        return;
    }
    let t = tokens();
    #[cfg(target_os = "linux")]
    let options = WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some(LOG_TITLE.into()),
            appears_transparent: true,
            ..Default::default()
        }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(t.metrics.toolbar), px(t.metrics.toolbar)),
            size(px(t.metrics.settings_width), px(t.metrics.settings_height)),
        ))),
        app_id: Some(pm_shell::linux::APP_ID.into()),
        ..Default::default()
    };
    #[cfg(not(target_os = "linux"))]
    let options = WindowOptions::new()
        .titlebar(Some(TitlebarOptions {
            title: Some(LOG_TITLE.into()),
            appears_transparent: true,
            ..Default::default()
        }))
        .window_bounds(Some(WindowBounds::Windowed(Bounds::new(
            point(px(t.metrics.toolbar), px(t.metrics.toolbar)),
            size(px(t.metrics.settings_width), px(t.metrics.settings_height)),
        ))));
    let _ = cx.open_window(options, |_, cx| {
        cx.new(|_| ErrorLogWindow(log, Motion::default()))
    });
}
#[cfg(test)]
mod tests {
    use super::{
        Home, Log, LogRedactor, Persist, SIGNAL_QUIT, age, code, mark_signal_quit, worker,
    };
    use pm_services::{diagnostics::Diagnostics, storage::ServiceStorage};
    use std::{
        sync::mpsc,
        time::{Duration, SystemTime},
    };

    /// The diagnostics worker writes rows in the temp profile, ends the
    /// session cleanly, and a later launch restores the row from storage.
    #[test]
    fn persisted_rows_survive_a_clean_session_in_the_profile() {
        let temporary = tempfile::tempdir().unwrap();
        let profile = temporary.path().join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        let (tx, rx) = mpsc::channel();
        let (rows_tx, rows_rx) = async_channel::bounded(1);
        let worker_profile = profile.clone();
        let first = std::thread::spawn(move || worker(&worker_profile, rx, rows_tx));
        tx.send(Persist::Log {
            code: "Media-Offline".into(),
            text: "Locate the original file.".into(),
        })
        .unwrap();
        let (ended_tx, ended_rx) = async_channel::bounded(1);
        tx.send(Persist::Ended(ended_tx, false)).unwrap();
        pollster::block_on(ended_rx.recv()).unwrap();
        drop(tx);
        first.join().unwrap();
        assert!(pollster::block_on(rows_rx.recv()).unwrap().is_empty());

        let storage = ServiceStorage::open(profile.join("diagnostics")).unwrap();
        let rows = Diagnostics::recent(&storage, 10).unwrap();
        drop(storage);
        assert!(
            rows.iter().any(|row| {
                row.code == "Media-Offline" && row.text == "Locate the original file."
            }),
            "stored rows missing: {rows:?}"
        );

        let (tx, rx) = mpsc::channel();
        let (rows_tx, rows_rx) = async_channel::bounded(1);
        let worker_profile = profile.clone();
        let second = std::thread::spawn(move || worker(&worker_profile, rx, rows_tx));
        let restored = pollster::block_on(rows_rx.recv()).unwrap();
        assert!(
            restored.iter().any(|row| {
                row.source == "Media Offline" && row.message == "Locate the original file."
            }),
            "restored rows missing: {restored:?}"
        );
        let (ended_tx, ended_rx) = async_channel::bounded(1);
        tx.send(Persist::Ended(ended_tx, false)).unwrap();
        pollster::block_on(ended_rx.recv()).unwrap();
        drop(tx);
        second.join().unwrap();
    }

    /// The Linux GPUI presentation paints the utility surface headlessly.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn error_log_window_paints_rows_headlessly(cx: &mut gpui::TestAppContext) {
        let log = super::Shared::default();
        log.borrow_mut()
            .push("Open", "The project could not be opened.");
        let (_view, vcx) =
            cx.add_window_view(move |_, _| super::ErrorLogWindow(log, super::Motion::default()));
        let mut vcx = vcx.clone();
        vcx.simulate_resize(gpui::size(gpui::px(720.), gpui::px(520.)));
        vcx.simulate_frame();
        assert!(
            vcx.debug_bounds("error-log").is_some(),
            "error log surface was not painted"
        );
    }

    /// A quit a signal asked for leaves its marker for the next launch's
    /// recovery offer to read; a plain quit leaves none.
    #[test]
    fn a_signal_quit_leaves_its_marker_and_a_plain_quit_none() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("diagnostics").join(SIGNAL_QUIT);
        mark_signal_quit(dir.path(), false);
        assert!(!marker.exists());
        mark_signal_quit(dir.path(), true);
        assert!(marker.exists());
    }
    #[test]
    fn stored_rows_use_codes_and_hide_the_home_folder() {
        assert_eq!(code("Media Offline"), "Media-Offline");
        assert_eq!(code("Open"), "Open");
        let mut log = Log::default();
        log.push("Media Offline", "Locate the original file.");
        assert_eq!(log.entries[0].source, "Media Offline");
        let mut home = Home(Some("/Users/someone".into()));
        assert_eq!(
            home.redact("“/Users/someone/Film.pmv” couldn’t be opened."),
            "“~/Film.pmv” couldn’t be opened."
        );
        assert_eq!(Home(None).redact("/Users/x"), "/Users/x");
    }
    #[test]
    fn rows_from_earlier_days_say_so() {
        let ago = |minutes: u64| SystemTime::now() - Duration::from_secs(minutes * 60);
        assert_eq!(age(ago(0)), "Now");
        assert_eq!(age(ago(5)), "5 min ago");
        assert_eq!(age(ago(180)), "3 hr ago");
        assert_eq!(age(ago(1500)), "Yesterday");
        assert_eq!(age(ago(3 * 1440 + 5)), "3 days ago");
    }
    #[test]
    fn repeats_collapse_and_order_is_kept() {
        let mut log = Log::default();
        log.push("Editor", "One");
        log.push("Editor", "One");
        log.push("Editor", "Two");
        log.push("Editor", "One");
        assert_eq!(log.entries.len(), 3);
    }
}

#[cfg(target_os = "macos")]
#[::core::prelude::v1::test]
#[ignore = "writes synthetic review captures"]
fn capture_utility_error_log() {
    for empty in [false, true] {
        crate::utility_capture_tests::capture(
            if empty {
                "error-log-empty"
            } else {
                "error-log"
            },
            |_, cx| {
                cx.new(|_| {
                    let mut log = Log::default();
                    if !empty {
                        log.push(
                            "Media Offline",
                            "An original file couldn’t be found. Locate it to continue.",
                        );
                    }
                    ErrorLogWindow(Rc::new(RefCell::new(log)), Motion::default())
                })
            },
        );
    }
}
