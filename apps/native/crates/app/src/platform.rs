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
    if opens_urls(debug, lane) || std::env::var_os("PM_NATIVE_ALLOW_BROWSER").as_deref() == Some(std::ffi::OsStr::new("1")) {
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
pub(crate) use linux::media_document;

/// Folder results can only be revealed. Recheck the folder and its direct
/// children on the file worker in case a link replaced either since listing.
pub(crate) fn reply_document(
    path: &Path,
    folder: bool,
    parent: Option<&Path>,
) -> Result<PathBuf, &'static str> {
    const MOVED: &str = "That file or folder couldn’t be found. It may have moved.";
    let directory = |p: &Path| {
        if !p.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Err(MOVED);
        }
        p.canonicalize().map_err(|_| MOVED)
    };
    if folder {
        return directory(path);
    }
    let file = media_document(path)?;
    if let Some(parent) = parent
        && (file.parent() != Some(directory(parent)?.as_path())
            || !path.symlink_metadata().is_ok_and(|m| m.is_file()))
    {
        return Err(MOVED);
    }
    Ok(file)
}

#[cfg(target_os = "linux")]
pub(crate) fn open_url(url: &str) -> bool {
    if blocked_url_open(url, cfg!(debug_assertions), lane_launch()) {
        return true;
    }
    let normalized = url::Url::parse(url).map(|u| u.to_string()).unwrap_or_else(|_| url.to_owned());
    std::process::Command::new("xdg-open")
        .arg(normalized)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

#[cfg(target_os = "linux")]
impl PastedMedia {
    pub(crate) fn into_media(self) -> Result<Self, String> {
        Ok(self)
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn agent_pasteboard(item: &gpui::ClipboardItem) -> Option<PastedMedia> {
    use gpui::ClipboardEntry;
    let files: Vec<_> = item.entries().iter().filter_map(|entry| match entry {
        ClipboardEntry::ExternalPaths(paths) => Some(paths.paths()),
        _ => None,
    }).flatten().cloned().collect();
    if !files.is_empty() {
        return Some(PastedMedia::Files(files));
    }
    for entry in item.entries() {
        if let ClipboardEntry::Image(image) = entry {
            return Some(PastedMedia::Image {
                data: image.bytes.clone(),
                png: image.format == gpui::ImageFormat::Png,
            });
        }
    }
    let text = item.text()?;
    if let Some(files) = clipboard_file_urls(&text) {
        return Some(PastedMedia::Files(files));
    }
    crate::media::agent_pasted_path(&text).map(|path| PastedMedia::Files(vec![path]))
}

/// File managers can offer a URI list as plain text. Require the entire list
/// to contain local files, so prose and remote URLs remain normal text.
#[cfg(target_os = "linux")]
pub(crate) fn clipboard_file_urls(text: &str) -> Option<Vec<PathBuf>> {
    let files: Vec<_> = text.lines().map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            if !line.starts_with("file://") {
                return None;
            }
            url::Url::parse(line).ok()?.to_file_path().ok()
        })
        .collect::<Option<_>>()?;
    (!files.is_empty()).then_some(files)
}

#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq)]
pub enum PastedMedia {
    Files(Vec<PathBuf>),
    Image { data: Vec<u8>, png: bool },
}

#[cfg(target_os = "linux")]
pub(crate) type AttachmentPaste = PastedMedia;

#[cfg(target_os = "linux")]
pub(crate) fn comment_pasteboard(item: &gpui::ClipboardItem) -> Option<AttachmentPaste> {
    use gpui::ClipboardEntry;
    let files: Vec<_> = item
        .entries()
        .iter()
        .filter_map(|entry| match entry {
            ClipboardEntry::ExternalPaths(paths) => Some(paths.paths()),
            _ => None,
        })
        .flatten()
        .cloned()
        .collect();
    if !files.is_empty() {
        return Some(PastedMedia::Files(files));
    }
    for entry in item.entries() {
        if let ClipboardEntry::Image(image) = entry {
            return Some(PastedMedia::Image {
                data: image.bytes.clone(),
                png: image.format == gpui::ImageFormat::Png,
            });
        }
    }
    None
}

#[cfg(target_os = "linux")]
pub(crate) fn tiff_to_png(data: &[u8]) -> Option<Vec<u8>> {
    let rgba = image::load_from_memory(data).ok()?.to_rgba8();
    crate::comment_attach::encode_png(rgba.width(), rgba.height(), rgba.as_raw()).ok()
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

/// Development builds only: `PM_NATIVE_REVIEW_SAVE_DIR` answers the export
/// destination with `<dir>/<suggested name>` and shows no panel, as on macOS.
#[cfg(target_os = "linux")]
fn review_destination(name: &str) -> Option<PathBuf> {
    let dir = std::env::var_os("PM_NATIVE_REVIEW_SAVE_DIR").filter(|_| cfg!(debug_assertions))?;
    let name = PathBuf::from(name).file_name()?.to_owned();
    Some(PathBuf::from(dir).join(name))
}

#[cfg(target_os = "linux")]
pub(crate) fn reviewing_saves() -> bool {
    review_destination("x").is_some()
}

#[cfg(target_os = "linux")]
thread_local! {
    static LAST_EXPORT_FOLDER: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(target_os = "linux")]
pub(crate) fn last_export_folder() -> Option<PathBuf> {
    LAST_EXPORT_FOLDER.with(|last| last.borrow().clone())
}

#[cfg(target_os = "linux")]
pub(crate) fn exported_to(destination: &std::path::Path) {
    if let Some(folder) = destination.parent() {
        LAST_EXPORT_FOLDER.with(|l| *l.borrow_mut() = Some(folder.to_path_buf()));
    }
}

/// The export destination picker through the Linux `PlatformIo` portal seam.
/// A sequence export chooses an existing folder and receives `<folder>/<name>`.
#[cfg(target_os = "linux")]
pub(crate) fn export_destination_in(
    app: &gpui::App,
    owner: WindowRef,
    folder: bool,
    name: &str,
    directory: Option<&std::path::Path>,
) -> async_channel::Receiver<Option<PathBuf>> {
    if let Some(path) = review_destination(name) {
        let (tx, rx) = async_channel::bounded(1);
        let _ = tx.try_send(Some(path));
        return rx;
    }
    let kind = if folder {
        PickKind::Files {
            extensions: vec![],
            multiple: false,
            folders: true,
        }
    } else {
        PickKind::Save {
            suggested_name: name.to_owned(),
            start: directory.map(Path::to_path_buf),
        }
    };
    let picked = linux::io(app).pick(&owner, kind);
    let (tx, rx) = async_channel::bounded(1);
    let leaf = folder
        .then(|| PathBuf::from(name).file_name().map(|n| n.to_owned()))
        .flatten();
    std::thread::spawn(move || {
        let path = picked
            .recv_blocking()
            .ok()
            .and_then(|result| result.ok())
            .flatten()
            .and_then(|mut paths| (!paths.is_empty()).then(|| paths.remove(0)));
        let path = match (path, leaf) {
            (Some(parent), Some(name)) => Some(parent.join(name)),
            (path, None) => path,
            _ => None,
        };
        let _ = tx.send_blocking(path);
    });
    rx
}

/// Linux has no Dock attention request in this shell; completion still uses
/// the window notification and status line.
#[cfg(target_os = "linux")]
pub(crate) fn request_attention() {}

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

/// Strips a trailing `:line` or `:line:col` suffix from a path string.
fn strip_line_col_suffix(raw: &str) -> Option<&str> {
    let (prefix, last) = raw.rsplit_once(':')?;
    if last.is_empty() || !last.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if let Some((earlier, prev)) = prefix.rsplit_once(':') {
        if !prev.is_empty() && prev.bytes().all(|b| b.is_ascii_digit()) && !earlier.is_empty() {
            return Some(earlier);
        }
    }
    (!prefix.is_empty()).then_some(prefix)
}

/// Resolves a `file://` URL, absolute path, or `~/…` path (with optional
/// `#L10-L20` fragment or `:line[:col]` suffix) to a filesystem path.
pub(crate) fn resolve_local_link_path(raw: &str, home: Option<&std::path::Path>) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let candidate = if let Ok(parsed) = url::Url::parse(trimmed) {
        if parsed.scheme() != "file" {
            return None;
        }
        parsed.to_file_path().ok()?
    } else {
        let without_fragment = trimmed.split('#').next().unwrap_or(trimmed);
        if let Some(rest) = without_fragment.strip_prefix("~/") {
            home?.join(rest)
        } else if without_fragment.starts_with('/') && !without_fragment.starts_with("//") {
            PathBuf::from(without_fragment)
        } else {
            return None;
        }
    };
    if candidate.exists() {
        return Some(candidate);
    }
    if let Some(as_str) = candidate.to_str() {
        if let Some(stripped) = strip_line_col_suffix(as_str) {
            let trimmed_path = PathBuf::from(stripped);
            if trimmed_path.exists() {
                return Some(trimmed_path);
            }
        }
    }
    Some(candidate)
}

/// True when `path` is an executable file, script, or macOS bundle/installer
/// that must never be launched directly from an agent prose link.
pub(crate) fn is_bundle_or_executable(path: &std::path::Path, metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    if metadata.is_file() && metadata.permissions().mode() & 0o111 != 0 {
        return true;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some(
            "app"
                | "desktop"
                | "appimage"
                | "command"
                | "tool"
                | "workflow"
                | "action"
                | "pkg"
                | "mpkg"
                | "dmg"
                | "scpt"
                | "applescript"
                | "osascript"
                | "prefpane"
                | "qlgenerator"
                | "kext"
                | "plugin"
                | "bundle"
                | "xpc"
                | "framework"
                | "sh"
                | "zsh"
                | "bash"
                | "csh"
                | "ksh"
                | "fish"
                | "py"
                | "rb"
                | "pl"
                | "jar"
                | "exe"
                | "bat"
                | "cmd"
                | "msi"
        )
    )
}

/// Safely opens a local file or folder linked from agent prose.
/// A `.pmv` project is returned (`Ok(Some(path))`) for the app to open directly.
/// Safe regular documents/media open in their registered viewer (never as an app),
/// plain directories open in the file manager, and executables/bundles/unknown types are
/// revealed without executing. Run off the main thread.
pub fn open_local_link(raw: &str) -> Result<Option<PathBuf>, &'static str> {
    if lane_launch() {
        eprintln!("Powermove (lane build) would open local link: {raw}");
        if let Some(log) = std::env::var_os("PM_FAKE_URL_LOG") {
            use std::io::Write;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log)
            {
                let _ = writeln!(file, "{raw}");
            }
        }
        return Ok(None);
    }
    const MOVED: &str = "That file couldn’t be found. It may have moved.";
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let candidate = resolve_local_link_path(raw, home.as_deref()).ok_or(MOVED)?;
    let resolved = std::fs::canonicalize(&candidate).map_err(|_| MOVED)?;
    let metadata = std::fs::symlink_metadata(&resolved).map_err(|_| MOVED)?;
    if is_bundle_or_executable(&resolved, &metadata) {
        reveal(&resolved);
        return Ok(None);
    }
    if metadata.is_file()
        && resolved
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pmv"))
    {
        return Ok(Some(resolved));
    }
    #[cfg(target_os = "linux")]
    {
        // There is no Launch Services document-only handoff on Linux.
        // Reveal an unknown type instead of letting a desktop handler run it.
        let document = resolved.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| {
            matches!(ext.to_ascii_lowercase().as_str(),
                "pdf" | "txt" | "md" | "csv" | "json" | "srt" | "vtt"
                | "png" | "jpg" | "jpeg" | "gif" | "bmp" | "tiff" | "tif" | "svg"
                | "webp" | "heic" | "avif" | "exr" | "mp4" | "mov" | "mkv" | "m4v"
                | "webm" | "avi" | "wav" | "aac" | "flac" | "ogg" | "mp3" | "m4a")
        });
        if metadata.is_dir() || (metadata.is_file() && document) {
            let uri = url::Url::from_file_path(&resolved).map_err(|_| MOVED)?;
            if std::process::Command::new("xdg-open")
                .arg(uri.as_str())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
            {
                return Ok(None);
            }
        }
        reveal(&resolved);
    }
    #[cfg(target_os = "macos")]
    if metadata.is_dir() {
        objc2::rc::autoreleasepool(|_| {
            if let Some(url) = objc2_foundation::NSURL::from_file_path(&resolved) {
                if !objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&url) {
                    reveal(&resolved);
                }
            }
        });
        return Ok(None);
    }
    #[cfg(target_os = "macos")]
    if !open_document(&resolved) {
        reveal(&resolved);
    }
    Ok(None)
}

#[cfg(test)]
mod local_link_tests {
    #[test]
    fn local_link_resolution_handles_file_urls_tilde_and_line_suffixes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Do anything.txt");
        std::fs::write(&file, "hello").unwrap();

        let with_line = format!("{}:42:7", file.display());
        assert_eq!(
            super::resolve_local_link_path(&with_line, Some(dir.path())),
            Some(file.clone())
        );

        let with_hash = format!("{}#L10-L20", file.display());
        assert_eq!(
            super::resolve_local_link_path(&with_hash, Some(dir.path())),
            Some(file.clone())
        );

        let file_url = url::Url::from_file_path(&file).unwrap().to_string();
        assert_eq!(
            super::resolve_local_link_path(&format!("{file_url}#L5"), Some(dir.path())),
            Some(file.clone())
        );

        assert_eq!(
            super::resolve_local_link_path("~/Do anything.txt", Some(dir.path())),
            Some(file.clone())
        );

        let meta = std::fs::symlink_metadata(&file).unwrap();
        assert!(!super::is_bundle_or_executable(&file, &meta));

        let script = dir.path().join("run.sh");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        let script_meta = std::fs::symlink_metadata(&script).unwrap();
        assert!(super::is_bundle_or_executable(&script, &script_meta));

        let app_dir = dir.path().join("Fake.app");
        std::fs::create_dir(&app_dir).unwrap();
        let app_meta = std::fs::symlink_metadata(&app_dir).unwrap();
        assert!(super::is_bundle_or_executable(&app_dir, &app_meta));
    }
}
