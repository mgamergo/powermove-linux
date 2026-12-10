//! Portable file, URL, clipboard and process-activity platform services.
//!
//! Platform implementations live behind this contract so product code does not
//! name AppKit or a portal backend. Raw clipboard entries intentionally remain
//! GPUI's existing envelope until the A5x clipboard work replaces them.
//! `OpenOutcome::HandedOff` means only that the operating system accepted the
//! handoff request, never that another application opened the URL or document.

use std::path::{Path, PathBuf};

pub(crate) use crate::seams::window::WindowRef;

/// A file-picker request independent of the platform's panel implementation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickKind {
    Project {
        save: bool,
        suggested_name: String,
        start: Option<PathBuf>,
    },
    Files {
        extensions: Vec<String>,
        multiple: bool,
        folders: bool,
    },
    Media {
        extensions: Vec<String>,
    },
    /// A save panel for one ordinary exported file.
    Save {
        suggested_name: String,
        start: Option<PathBuf>,
    },
    Lut,
    Cdl,
}

/// Why a platform picker could not produce an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickError {
    /// The platform picker service itself is absent (for example, no file
    /// portal implementation is installed).
    Unavailable,
    Failed(String),
}

impl std::fmt::Display for PickError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable => formatter.write_str("the platform file picker is unavailable"),
            Self::Failed(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for PickError {}

/// The result of asking the operating system to open a URL or document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenOutcome {
    /// The request was handed to the desktop/portal. This is not proof that
    /// another application opened it.
    HandedOff,
    Refused,
    Unavailable,
}

/// Media a platform clipboard can supply to import and paste flows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardMedia {
    Files(Vec<PathBuf>),
    Image { data: Vec<u8>, png: bool },
    Svg(String),
    Text(String),
}

/// File, clipboard, URL, document and process-activity services.
pub trait PlatformIo {
    fn pick(
        &mut self,
        owner: &WindowRef,
        kind: PickKind,
    ) -> async_channel::Receiver<Result<Option<Vec<PathBuf>>, PickError>>;
    fn clipboard_text(&self) -> Option<String>;
    fn write_clipboard_text(&self, text: &str);
    fn clipboard_media(&self) -> Option<ClipboardMedia>;
    // Raw entries preserve string metadata/custom JSON payloads. Async reads
    // are part of the contract because some platforms cannot answer synchronously.
    fn read_clipboard_async(
        &self,
    ) -> gpui::Task<Result<Option<gpui::ClipboardItem>, gpui::ClipboardReadError>>;
    fn write_clipboard_item(&self, item: gpui::ClipboardItem);
    fn owns_clipboard(&self) -> bool;
    fn open_url(&self, url: &str) -> OpenOutcome;
    fn reveal(&self, path: &Path);
    fn open_document(&self, path: &Path) -> OpenOutcome;
    fn begin_activity(&self, reason: &'static str) -> Box<dyn ProcessActivity>;
}

/// A process-activity token. Dropping it ends the activity.
pub trait ProcessActivity: Send {}

/// Launched by a lane (`pm-gui` and the lane launchers set this on every lane
/// app), whatever the build. This is the only lane policy the ordinary URL
/// opener needs; extension/cloud origin policy remains in `pm-compat-runner`.
pub(crate) fn lane_launch() -> bool {
    std::env::var_os("PM_NATIVE_NO_ORIGINAL").is_some()
}

/// Only a release build that no lane launched opens URLs.
pub(crate) fn opens_urls(debug: bool, lane: bool) -> bool {
    !debug && !lane
}

/// Reports the URL a development or lane build would have opened and returns
/// whether the real handoff is blocked. Keeping this policy beside the
/// contract makes the macOS and Linux openers byte-for-byte equivalent here.
pub(crate) fn blocked_url_open(url: &str, debug: bool, lane: bool) -> bool {
    if opens_urls(debug, lane) {
        return false;
    }
    eprintln!("Powermove (development build) would open: {url}");
    // The fake URL opener: reviews read what would have opened here.
    if let Some(log) = std::env::var_os("PM_FAKE_URL_LOG") {
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
        {
            let _ = writeln!(file, "{url}");
        }
    }
    true
}

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) use macos::*;

#[cfg(target_os = "linux")]
pub(crate) mod linux;

#[cfg(target_os = "linux")]
pub(crate) fn open_url(url: &str) -> bool {
    if blocked_url_open(url, cfg!(debug_assertions), lane_launch()) {
        return true;
    }
    std::process::Command::new("xdg-open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

/// Agent paste on Linux is not yet connected to the compile-shell composer.
/// Returning no paste is a truthful unavailable result; no attachment is
/// silently dropped after the composer reports Paste handled.
#[cfg(target_os = "linux")]
pub(crate) enum AgentPaste {
    Files(Vec<PathBuf>),
}

#[cfg(target_os = "linux")]
impl AgentPaste {
    pub(crate) fn into_media(self) -> Result<PastedMedia, String> {
        match self {
            Self::Files(paths) => Ok(PastedMedia::Files(paths)),
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn agent_pasteboard() -> Option<AgentPaste> {
    None
}

#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq)]
pub enum PastedMedia {
    Files(Vec<PathBuf>),
    Image { data: Vec<u8>, png: bool },
}

#[cfg(all(target_os = "linux", feature = "linux-compile-shell"))]
pub(crate) fn history_labels(_undo: Option<&str>, _redo: Option<&str>) {
    // linux_compile_shell_history_labels: the converged menu seam owns this later.
}

/// Process-activity token on Linux. GPUI/desktop portals expose no direct
/// equivalent of AppKit's activity token in this compile closure; the value
/// is explicit state rather than a pretend OS assertion.
#[cfg(target_os = "linux")]
pub(crate) struct Busy {
    #[allow(dead_code)]
    reason: &'static str,
}

#[cfg(target_os = "linux")]
impl Busy {
    pub fn begin(reason: &'static str) -> Self {
        Self { reason }
    }
}

/// Reveal a file in the desktop file manager when the handoff is available.
#[cfg(target_os = "linux")]
pub(crate) fn reveal(path: &std::path::Path) {
    let target = if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    let _ = std::process::Command::new("xdg-open")
        .arg(target)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

fn unavailable_path_answer() -> async_channel::Receiver<Option<PathBuf>> {
    let (tx, rx) = async_channel::bounded(1);
    let _ = tx.try_send(None);
    rx
}

/// The compile shell cannot present a portal picker without an `App` borrow at
/// this legacy call boundary. `None` is a cancelled/unavailable answer, never
/// a chosen path.
#[cfg(target_os = "linux")]
pub(crate) fn paths(
    _window: &Option<gpui::AnyWindowHandle>,
    _save: bool,
) -> async_channel::Receiver<Option<PathBuf>> {
    unavailable_path_answer()
}

#[cfg(target_os = "linux")]
pub(crate) fn paths_named_in(
    _window: &Option<gpui::AnyWindowHandle>,
    _save: bool,
    _name: &str,
    _folder: Option<&std::path::Path>,
) -> async_channel::Receiver<Option<PathBuf>> {
    unavailable_path_answer()
}
