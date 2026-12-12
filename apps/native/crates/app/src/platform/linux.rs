//! Linux `PlatformIo` over GPUI's portal, clipboard and document handoffs.
//!
//! The backend boundary exists so tests can drive picker and clipboard behavior
//! without opening a portal dialog or replacing the person's real clipboard.

use super::{
    ClipboardMedia, OpenOutcome, PickError, PickKind, PlatformIo, ProcessActivity, WindowRef,
    blocked_url_open, lane_launch,
};
use gpui::{ClipboardItem, ClipboardReadError};
use std::path::{Path, PathBuf};

fn iso_media_header(head: &[u8]) -> bool {
    let Some(atom) = head.get(4..8) else {
        return false;
    };
    if atom != b"ftyp" {
        return matches!(atom, b"moov" | b"mdat" | b"wide" | b"free");
    }
    !matches!(
        head.get(8..12),
        Some(
            b"avif" | b"avis" | b"mif1" | b"mif2" | b"msf1" | b"heic" | b"heix" | b"heim"
                | b"heis" | b"hevc" | b"hevx" | b"hevm" | b"hevs"
        )
    )
}

fn media_content_matches(path: &Path, extension: &str) -> bool {
    use std::io::Read as _;
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = Vec::new();
    if file.take(64 * 1024).read_to_end(&mut head).is_err() {
        return false;
    }
    let head = &head[..];
    use pm_media::image::ImageFormat;
    match extension {
        "png" => pm_media::image::sniff(head) == ImageFormat::Png,
        "jpg" | "jpeg" => pm_media::image::sniff(head) == ImageFormat::Jpeg,
        "gif" => pm_media::image::sniff(head) == ImageFormat::Gif,
        "webp" => pm_media::image::sniff(head) == ImageFormat::WebP,
        "bmp" => pm_media::image::sniff(head) == ImageFormat::Bmp,
        "avif" => pm_media::image::sniff(head) == ImageFormat::Avif,
        "tif" | "tiff" => pm_media::image::sniff(head) == ImageFormat::Tiff,
        "svg" => pm_media::image::svg::sniff(head),
        "mp4" | "mov" | "m4v" | "m4a" => iso_media_header(head),
        "webm" | "mkv" => head.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]),
        "wav" => head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WAVE"),
        "mp3" => {
            head.starts_with(b"ID3")
                || head
                    .get(..2)
                    .is_some_and(|b| b[0] == 0xff && (b[1] & 0xe0) == 0xe0)
        }
        "aac" => head
            .get(..2)
            .is_some_and(|b| b[0] == 0xff && (b[1] & 0xf6) == 0xf0),
        "flac" => head.starts_with(b"fLaC"),
        "ogg" => head.starts_with(b"OggS"),
        _ => false,
    }
}

/// A canonical regular file with no execute bit and media bytes matching its
/// extension. The shared model proves a reply named the path; this rechecks it
/// immediately before handing anything to the desktop opener.
pub(crate) fn media_document(path: &Path) -> Result<PathBuf, &'static str> {
    use std::os::unix::fs::PermissionsExt;
    const MOVED: &str = "That file couldn’t be found. It may have moved.";
    const REFUSED: &str = "That file isn’t an image, video or sound, so it wasn’t opened.";
    let resolved = std::fs::canonicalize(path).map_err(|_| MOVED)?;
    let metadata = std::fs::symlink_metadata(&resolved).map_err(|_| MOVED)?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 != 0 {
        return Err(REFUSED);
    }
    let extension = resolved
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let media = pm_services::surfaces::agent_reply::media_type(&resolved).is_some()
        || matches!(extension.as_str(), "tif" | "tiff" | "mkv");
    (media && media_content_matches(&resolved, &extension))
        .then_some(resolved)
        .ok_or(REFUSED)
}

const FILE_PICKER_PORTAL_MISSING: &str =
    "Couldn't open file picker due to missing xdg-desktop-portal implementation.";

type PickReceiver = async_channel::Receiver<Result<Option<Vec<PathBuf>>, PickError>>;

const FOLLOWUP_DIRECTORIES_CHOICE: &str = "powermove-followup-directories";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenPickSpec {
    files: bool,
    directories: bool,
    multiple: bool,
    prompt: Option<String>,
    extensions: Vec<String>,
    choices: Vec<gpui::PathPromptChoice>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavePickSpec {
    start: Option<PathBuf>,
    suggested_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PickSpec {
    Open(Vec<OpenPickSpec>),
    Save(SavePickSpec),
}

pub(crate) trait LinuxBackend {
    fn pick_open_sequence(&mut self, specs: Vec<OpenPickSpec>) -> PickReceiver;
    fn pick_save(&mut self, spec: SavePickSpec) -> PickReceiver;
    fn can_select_mixed_files_and_dirs(&self) -> bool;
    fn read_clipboard_item(&self) -> Option<ClipboardItem>;
    fn read_clipboard_item_async(
        &self,
    ) -> gpui::Task<Result<Option<ClipboardItem>, ClipboardReadError>>;
    fn write_clipboard_item(&self, item: ClipboardItem);
    fn owns_clipboard(&self) -> bool;
    fn open_url(&self, url: &str);
    fn reveal(&self, path: &Path);
    fn open_document(&self, path: &Path);
}

#[cfg(test)]
pub(crate) static SYNC_CLIPBOARD_PROBES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// The production backend: a temporary view of GPUI's application platform.
/// It is constructed at a call site rather than stored, so the `App` borrow
/// never crosses an await point.
pub(crate) struct GpuiBackend<'a> {
    app: &'a gpui::App,
}

/// A Linux platform adapter with an injectable backend.
pub(crate) struct LinuxPlatformIo<B> {
    backend: B,
}

pub(crate) fn io(app: &gpui::App) -> LinuxPlatformIo<GpuiBackend<'_>> {
    LinuxPlatformIo {
        backend: GpuiBackend { app },
    }
}

fn open_spec(
    files: bool,
    directories: bool,
    multiple: bool,
    prompt: &str,
    extensions: Vec<String>,
) -> OpenPickSpec {
    OpenPickSpec {
        files,
        directories,
        multiple,
        prompt: Some(prompt.into()),
        extensions,
        choices: vec![],
    }
}

fn normalized_extensions(extensions: &[String]) -> Vec<String> {
    extensions
        .iter()
        .map(|extension| extension.trim_start_matches('.').to_owned())
        .filter(|extension| !extension.is_empty())
        .collect()
}

/// The portal-independent mapping. `Media` is one mixed pick where the platform
/// supports it; otherwise it is a file pick with an explicit folder follow-up.
fn pick_spec(kind: &PickKind, mixed_supported: bool) -> PickSpec {
    match kind {
        PickKind::Project {
            save,
            suggested_name,
            start,
        } if *save => PickSpec::Save(SavePickSpec {
            start: start.clone(),
            suggested_name: suggested_name.clone(),
        }),
        PickKind::Project { .. } => {
            PickSpec::Open(vec![open_spec(true, false, false, "Open Project", vec![])])
        }
        PickKind::Files {
            extensions,
            multiple,
            folders,
        } => PickSpec::Open(vec![open_spec(
            !folders,
            *folders,
            *multiple,
            "Choose",
            normalized_extensions(extensions),
        )]),
        PickKind::Save {
            suggested_name,
            start,
        } => PickSpec::Save(SavePickSpec {
            start: start.clone(),
            suggested_name: suggested_name.clone(),
        }),
        PickKind::Media { extensions } => {
            let extensions = normalized_extensions(extensions);
            if mixed_supported {
                PickSpec::Open(vec![open_spec(true, true, true, "Import", extensions)])
            } else {
                let mut files = open_spec(true, false, true, "Import", extensions);
                files.choices.push(gpui::PathPromptChoice::boolean(
                    FOLLOWUP_DIRECTORIES_CHOICE,
                    "Also choose folders",
                    false,
                ));
                PickSpec::Open(vec![files, open_spec(false, true, true, "Import", vec![])])
            }
        }
        PickKind::Lut => PickSpec::Open(vec![open_spec(
            true,
            false,
            false,
            "Choose",
            vec!["cube".into(), "3dl".into()],
        )]),
        PickKind::Cdl => PickSpec::Open(vec![open_spec(
            true,
            false,
            false,
            "Choose",
            vec!["cc".into(), "cdl".into(), "ccc".into()],
        )]),
    }
}

fn prompt_options(spec: &OpenPickSpec) -> gpui::PathPromptOptions {
    gpui::PathPromptOptions {
        files: spec.files,
        directories: spec.directories,
        multiple: spec.multiple,
        prompt: spec.prompt.clone().map(Into::into),
        extensions: spec.extensions.clone(),
        choices: spec.choices.clone(),
    }
}

fn portal_service_missing(error: &anyhow::Error) -> bool {
    if error.to_string() == FILE_PICKER_PORTAL_MISSING {
        return true;
    }
    let Some(error) = error.downcast_ref::<ashpd::Error>() else {
        return false;
    };
    match error {
        ashpd::Error::PortalNotFound(_) => true,
        ashpd::Error::Zbus(ashpd::zbus::Error::FDO(error)) => matches!(
            error.as_ref(),
            ashpd::zbus::fdo::Error::ServiceUnknown(_) | ashpd::zbus::fdo::Error::NameHasNoOwner(_)
        ),
        ashpd::Error::Zbus(ashpd::zbus::Error::MethodError(name, _, _)) => matches!(
            name.as_str(),
            "org.freedesktop.DBus.Error.ServiceUnknown"
                | "org.freedesktop.DBus.Error.NameHasNoOwner"
        ),
        _ => false,
    }
}

fn map_prompt_error(error: &anyhow::Error) -> PickError {
    if portal_service_missing(error) {
        PickError::Unavailable
    } else {
        PickError::Failed(error.to_string())
    }
}

fn combine_split_results(
    first: Result<Option<Vec<PathBuf>>, PickError>,
    second: Result<Option<Vec<PathBuf>>, PickError>,
) -> Result<Option<Vec<PathBuf>>, PickError> {
    let first = first?;
    let second = second?;
    let selected = first.is_some() || second.is_some();
    let mut paths = first.unwrap_or_default();
    paths.extend(second.unwrap_or_default());
    Ok(selected.then_some(paths))
}

fn finished<T: Send + 'static>(
    result: Result<T, PickError>,
) -> async_channel::Receiver<Result<T, PickError>> {
    let (tx, rx) = async_channel::bounded(1);
    let _ = tx.try_send(result);
    rx
}

impl<'a> GpuiBackend<'a> {
    fn spawn_open_conversion(
        &self,
        first: OpenPickSpec,
        second: Option<OpenPickSpec>,
        tx: async_channel::Sender<Result<Option<Vec<PathBuf>>, PickError>>,
    ) {
        let first_receiver = self.app.prompt_for_paths(prompt_options(&first));
        self.app
            .spawn(async move |cx| {
                let receive = |receiver| async move {
                    match receiver.await {
                        Ok(Ok(paths)) => Ok(paths),
                        Ok(Err(error)) => Err(map_prompt_error(&error)),
                        Err(_) => Err(PickError::Failed("The file picker closed".into())),
                    }
                };
                let first_result = receive(first_receiver).await;
                let followup_selected = first.choices.iter().any(|choice| choice.selected());
                let result = match (first_result, second) {
                    (Err(error), _) => Err(error),
                    (first_result, Some(second)) if followup_selected => {
                        let second_receiver =
                            cx.update(|app| app.prompt_for_paths(prompt_options(&second)));
                        let second_result = receive(second_receiver).await;
                        combine_split_results(first_result, second_result)
                    }
                    (first_result, _) => first_result,
                };
                let _ = tx.try_send(result);
            })
            .detach();
    }
}

impl<'a> LinuxBackend for GpuiBackend<'a> {
    fn pick_open_sequence(&mut self, specs: Vec<OpenPickSpec>) -> PickReceiver {
        let (tx, rx) = async_channel::bounded(1);
        let mut specs = specs.into_iter();
        let Some(first) = specs.next() else {
            let _ = tx.try_send(Ok(None));
            return rx;
        };
        self.spawn_open_conversion(first, specs.next(), tx);
        rx
    }

    fn pick_save(&mut self, spec: SavePickSpec) -> PickReceiver {
        let (tx, rx) = async_channel::bounded(1);
        let directory = spec.start.clone().unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/"))
        });
        let picked = self
            .app
            .prompt_for_new_path(&directory, Some(&spec.suggested_name));
        self.app
            .spawn(async move |_| {
                let result = match picked.await {
                    Ok(Ok(path)) => Ok(path.map(|path| vec![path])),
                    Ok(Err(error)) => Err(map_prompt_error(&error)),
                    Err(_) => Err(PickError::Failed("The save dialog closed".into())),
                };
                let _ = tx.try_send(result);
            })
            .detach();
        rx
    }

    fn can_select_mixed_files_and_dirs(&self) -> bool {
        self.app.can_select_mixed_files_and_dirs()
    }

    fn read_clipboard_item(&self) -> Option<ClipboardItem> {
        #[cfg(test)]
        SYNC_CLIPBOARD_PROBES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.app.read_from_clipboard()
    }

    fn read_clipboard_item_async(
        &self,
    ) -> gpui::Task<Result<Option<ClipboardItem>, ClipboardReadError>> {
        self.app.read_from_clipboard_async()
    }

    fn write_clipboard_item(&self, item: ClipboardItem) {
        self.app.write_to_clipboard(item)
    }

    fn owns_clipboard(&self) -> bool {
        self.app.owns_clipboard()
    }

    fn open_url(&self, url: &str) {
        self.app.open_url(url)
    }

    fn reveal(&self, path: &Path) {
        self.app.reveal_path(path)
    }

    fn open_document(&self, path: &Path) {
        self.app.open_with_system(path)
    }
}

fn validate_extension(path: &Path, extensions: &[String]) -> bool {
    extensions.is_empty()
        || path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| {
                extensions
                    .iter()
                    .any(|wanted| ext.eq_ignore_ascii_case(wanted))
            })
}

fn validate_picked_paths(kind: &PickKind, paths: Vec<PathBuf>) -> Result<Vec<PathBuf>, PickError> {
    let (extensions, multiple, files, folders) = match kind {
        PickKind::Project { .. } | PickKind::Save { .. } => (vec![], false, true, false),
        PickKind::Files {
            extensions,
            multiple,
            folders,
        } => (
            normalized_extensions(extensions),
            *multiple,
            !folders,
            *folders,
        ),
        PickKind::Media { extensions } => (normalized_extensions(extensions), true, true, true),
        PickKind::Lut => (vec!["cube".into(), "3dl".into()], false, true, false),
        PickKind::Cdl => (
            vec!["cc".into(), "cdl".into(), "ccc".into()],
            false,
            true,
            false,
        ),
    };
    if !multiple && paths.len() > 1 {
        return Err(PickError::Failed(
            "The file picker returned more than one path".into(),
        ));
    }
    for path in &paths {
        let metadata = std::fs::metadata(path).map_err(|_| {
            PickError::Failed(format!(
                "The file picker returned {}, which does not exist",
                path.display()
            ))
        })?;
        if metadata.is_dir() {
            if !folders {
                return Err(PickError::Failed(format!(
                    "The file picker returned the folder {} where a file was expected",
                    path.display()
                )));
            }
        } else if metadata.is_file() {
            if !files {
                return Err(PickError::Failed(format!(
                    "The file picker returned the file {} where a folder was expected",
                    path.display()
                )));
            }
            if !validate_extension(path, &extensions) {
                return Err(PickError::Failed(format!(
                    "The file picker returned {}, which is not a supported file type",
                    path.display()
                )));
            }
        } else {
            return Err(PickError::Failed(format!(
                "The file picker returned {}, which is not a file or folder",
                path.display()
            )));
        }
    }
    Ok(paths)
}

fn validate_pick(
    kind: PickKind,
    rx: async_channel::Receiver<Result<Option<Vec<PathBuf>>, PickError>>,
) -> PickReceiver {
    let (tx, validated) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let result = rx
            .recv_blocking()
            .unwrap_or_else(|_| Err(PickError::Failed("The file picker closed".into())));
        let result = result.and_then(|paths| {
            paths
                .map(|paths| validate_picked_paths(&kind, paths))
                .transpose()
        });
        let _ = tx.send_blocking(result);
    });
    validated
}

pub(crate) fn clipboard_media(item: ClipboardItem) -> Option<ClipboardMedia> {
    let mut files = Vec::new();
    for entry in item.entries() {
        if let gpui::ClipboardEntry::ExternalPaths(paths) = entry {
            files.extend(paths.paths().iter().cloned());
        }
    }
    if !files.is_empty() {
        return Some(ClipboardMedia::Files(files));
    }
    for entry in item.entries() {
        if let gpui::ClipboardEntry::Image(image) = entry {
            if image.format == gpui::ImageFormat::Svg {
                return String::from_utf8(image.bytes.clone())
                    .ok()
                    .map(ClipboardMedia::Svg);
            }
            return Some(ClipboardMedia::Image {
                data: image.bytes.clone(),
                png: image.format == gpui::ImageFormat::Png,
            });
        }
    }
    let text = item.text()?;
    if pm_builtins::svg_import::is_markup(&text) {
        Some(ClipboardMedia::Svg(text))
    } else {
        Some(ClipboardMedia::Text(text))
    }
}

/// Linux process activity is explicitly a no-op until a real power or
/// scheduler inhibition backend is added.
pub(crate) struct NoopProcessActivity;
impl ProcessActivity for NoopProcessActivity {}

impl<B: LinuxBackend> LinuxPlatformIo<B> {
    /// The raw item when the platform can answer synchronously. Menu state uses
    /// this only to discover typed metadata; payload paste reads stay async.
    pub(crate) fn clipboard_item(&self) -> Option<ClipboardItem> {
        self.backend.read_clipboard_item()
    }

    fn open_url_with_policy(&self, url: &str, debug: bool, lane: bool) -> OpenOutcome {
        if blocked_url_open(url, debug, lane) {
            return OpenOutcome::Refused;
        }
        if url::Url::parse(url).is_err() {
            return OpenOutcome::Refused;
        }
        self.backend.open_url(url);
        OpenOutcome::HandedOff
    }
}

impl<B: LinuxBackend> PlatformIo for LinuxPlatformIo<B> {
    fn pick(&mut self, _owner: &WindowRef, kind: PickKind) -> PickReceiver {
        match pick_spec(&kind, self.backend.can_select_mixed_files_and_dirs()) {
            PickSpec::Open(specs) => validate_pick(kind, self.backend.pick_open_sequence(specs)),
            PickSpec::Save(spec) => self.backend.pick_save(spec),
        }
    }

    fn clipboard_text(&self) -> Option<String> {
        self.backend
            .read_clipboard_item()
            .and_then(|item| item.text())
    }

    fn write_clipboard_text(&self, text: &str) {
        self.backend
            .write_clipboard_item(ClipboardItem::new_string(text.into()));
    }

    fn clipboard_media(&self) -> Option<ClipboardMedia> {
        self.backend.read_clipboard_item().and_then(clipboard_media)
    }

    fn read_clipboard_async(
        &self,
    ) -> gpui::Task<Result<Option<ClipboardItem>, ClipboardReadError>> {
        self.backend.read_clipboard_item_async()
    }

    fn write_clipboard_item(&self, item: ClipboardItem) {
        self.backend.write_clipboard_item(item);
    }

    fn owns_clipboard(&self) -> bool {
        self.backend.owns_clipboard()
    }

    fn open_url(&self, url: &str) -> OpenOutcome {
        self.open_url_with_policy(url, cfg!(debug_assertions), lane_launch())
    }

    fn reveal(&self, path: &Path) {
        if std::fs::symlink_metadata(path).is_ok() {
            self.backend.reveal(path);
        }
    }

    fn open_document(&self, path: &Path) -> OpenOutcome {
        if std::fs::symlink_metadata(path).is_err() {
            return OpenOutcome::Refused;
        }
        self.backend.open_document(path);
        OpenOutcome::HandedOff
    }

    fn begin_activity(&self, reason: &'static str) -> Box<dyn ProcessActivity> {
        let _ = reason;
        Box::new(NoopProcessActivity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::ClipboardEntry;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex, MutexGuard};

    #[derive(Default)]
    struct FakeState {
        open_specs: Vec<Vec<OpenPickSpec>>,
        open_results: VecDeque<Result<Option<Vec<PathBuf>>, PickError>>,
        open_followups: VecDeque<bool>,
        save_specs: Vec<SavePickSpec>,
        save_results: VecDeque<Result<Option<PathBuf>, PickError>>,
        clipboard: Option<ClipboardItem>,
        clipboard_owner: Option<usize>,
        sync_clipboard_empty: bool,
        sync_reads: usize,
        async_reads: usize,
        urls: Vec<String>,
        documents: Vec<PathBuf>,
        reveals: Vec<PathBuf>,
    }

    #[derive(Clone)]
    struct FakeBackend {
        mixed: bool,
        id: usize,
        executor: Option<gpui::BackgroundExecutor>,
        clipboard_delay: Option<std::time::Duration>,
        state: Arc<Mutex<FakeState>>,
    }

    impl FakeBackend {
        fn new(mixed: bool) -> Self {
            Self {
                mixed,
                id: 1,
                executor: None,
                clipboard_delay: None,
                state: Arc::new(Mutex::new(FakeState::default())),
            }
        }

        fn state(&self) -> MutexGuard<'_, FakeState> {
            self.state.lock().unwrap()
        }

        fn push_open(&self, result: Result<Option<Vec<PathBuf>>, PickError>, followup: bool) {
            let mut state = self.state();
            state.open_results.push_back(result);
            state.open_followups.push_back(followup);
        }

        fn queue_open(&self, result: Result<Option<Vec<PathBuf>>, PickError>) {
            self.push_open(result, false);
        }

        fn queue_open_with_followup(&self, result: Result<Option<Vec<PathBuf>>, PickError>) {
            self.push_open(result, true);
        }

        fn queue_save(&self, result: Result<Option<PathBuf>, PickError>) {
            self.state().save_results.push_back(result);
        }

        fn set_clipboard(&self, item: ClipboardItem, sync_empty: bool) {
            let mut state = self.state();
            state.clipboard = Some(item);
            state.sync_clipboard_empty = sync_empty;
        }

        fn foreign_clipboard(&self, item: ClipboardItem) {
            let mut state = self.state();
            state.clipboard = Some(item);
            state.clipboard_owner = None;
        }

        fn clipboard_counts(&self) -> (usize, usize) {
            let state = self.state();
            (state.sync_reads, state.async_reads)
        }
    }

    impl LinuxBackend for FakeBackend {
        fn pick_open_sequence(&mut self, specs: Vec<OpenPickSpec>) -> PickReceiver {
            let count = specs.len();
            let followup = self.state().open_followups.pop_front().unwrap_or(false);
            if followup {
                for choice in specs.first().into_iter().flat_map(|spec| &spec.choices) {
                    choice.set_selected(true);
                }
            }
            self.state().open_specs.push(specs);
            let first = self.state().open_results.pop_front().unwrap_or(Ok(None));
            let result = if count > 1 && followup && !matches!(first, Err(_)) {
                let second = self.state().open_results.pop_front().unwrap_or(Ok(None));
                let _ = self.state().open_followups.pop_front();
                combine_split_results(first, second)
            } else {
                first
            };
            finished(result)
        }

        fn pick_save(&mut self, spec: SavePickSpec) -> PickReceiver {
            self.state().save_specs.push(spec);
            let result = self.state().save_results.pop_front().unwrap_or(Ok(None));
            finished(result.map(|path| path.map(|path| vec![path])))
        }

        fn can_select_mixed_files_and_dirs(&self) -> bool {
            self.mixed
        }

        fn read_clipboard_item(&self) -> Option<ClipboardItem> {
            let mut state = self.state();
            state.sync_reads += 1;
            (!state.sync_clipboard_empty)
                .then(|| state.clipboard.clone())
                .flatten()
        }

        fn read_clipboard_item_async(
            &self,
        ) -> gpui::Task<Result<Option<ClipboardItem>, ClipboardReadError>> {
            let (item, delay, executor) = {
                let mut state = self.state();
                state.async_reads += 1;
                (
                    state.clipboard.clone(),
                    self.clipboard_delay,
                    self.executor.clone(),
                )
            };
            if let (Some(delay), Some(executor)) = (delay, executor) {
                let timer_executor = executor.clone();
                executor.spawn(async move {
                    timer_executor.timer(delay).await;
                    Ok(item)
                })
            } else {
                gpui::Task::ready(Ok(item))
            }
        }

        fn write_clipboard_item(&self, item: ClipboardItem) {
            let mut state = self.state();
            state.clipboard = Some(item);
            state.clipboard_owner = Some(self.id);
        }

        fn owns_clipboard(&self) -> bool {
            self.state().clipboard_owner == Some(self.id)
        }

        fn open_url(&self, url: &str) {
            self.state().urls.push(url.into());
        }

        fn reveal(&self, path: &Path) {
            self.state().reveals.push(path.to_path_buf());
        }

        fn open_document(&self, path: &Path) {
            self.state().documents.push(path.to_path_buf());
        }
    }

    fn fake(mixed: bool) -> (LinuxPlatformIo<FakeBackend>, FakeBackend) {
        let backend = FakeBackend::new(mixed);
        (
            LinuxPlatformIo {
                backend: backend.clone(),
            },
            backend,
        )
    }

    fn shared_clipboard_pair() -> (
        LinuxPlatformIo<FakeBackend>,
        LinuxPlatformIo<FakeBackend>,
        FakeBackend,
        FakeBackend,
    ) {
        let state = Arc::new(Mutex::new(FakeState::default()));
        let first = FakeBackend {
            mixed: false,
            id: 1,
            executor: None,
            clipboard_delay: None,
            state: state.clone(),
        };
        let second = FakeBackend {
            mixed: false,
            id: 2,
            executor: None,
            clipboard_delay: None,
            state,
        };
        (
            LinuxPlatformIo {
                backend: first.clone(),
            },
            LinuxPlatformIo {
                backend: second.clone(),
            },
            first,
            second,
        )
    }

    #[test]
    fn pick_kinds_map_to_portal_specs_and_extension_filters() {
        let (mut io, backend) = fake(false);
        let owner = WindowRef::new(0);
        let _ = io.pick(
            &owner,
            PickKind::Files {
                extensions: vec![".png".into(), "mov".into()],
                multiple: true,
                folders: false,
            },
        );
        let specs = backend.state().open_specs.last().unwrap().clone();
        let spec = &specs[0];
        assert_eq!(
            spec,
            &OpenPickSpec {
                files: true,
                directories: false,
                multiple: true,
                prompt: Some("Choose".into()),
                extensions: vec!["png".into(), "mov".into()],
                choices: vec![],
            }
        );
        assert_eq!(
            prompt_options(spec).extensions,
            vec!["png".to_owned(), "mov".to_owned()]
        );

        let _ = io.pick(&owner, PickKind::Lut);
        assert_eq!(
            backend.state().open_specs.last().unwrap()[0].extensions,
            vec!["cube", "3dl"]
        );
        let _ = io.pick(&owner, PickKind::Cdl);
        assert_eq!(
            backend.state().open_specs.last().unwrap()[0].extensions,
            vec!["cc", "cdl", "ccc"]
        );

        let start = PathBuf::from("/tmp");
        let _ = io.pick(
            &owner,
            PickKind::Project {
                save: true,
                suggested_name: "Film.pmv".into(),
                start: Some(start.clone()),
            },
        );
        assert_eq!(
            backend.state().save_specs.last().unwrap(),
            &SavePickSpec {
                start: Some(start.clone()),
                suggested_name: "Film.pmv".into(),
            }
        );

        let _ = io.pick(
            &owner,
            PickKind::Save {
                suggested_name: "Grade.cc".into(),
                start: Some(start.clone()),
            },
        );
        assert_eq!(
            backend.state().save_specs.last().unwrap(),
            &SavePickSpec {
                start: Some(start),
                suggested_name: "Grade.cc".into(),
            }
        );
    }

    #[test]
    fn a_save_pick_may_name_a_file_that_does_not_exist_yet() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Grade.cc");
        let (mut io, backend) = fake(false);
        backend.queue_save(Ok(Some(path.clone())));
        let rx = io.pick(
            &WindowRef::new(0),
            PickKind::Save {
                suggested_name: "Grade.cc".into(),
                start: Some(dir.path().to_path_buf()),
            },
        );
        assert_eq!(rx.recv_blocking().unwrap(), Ok(Some(vec![path])));
    }

    #[test]
    fn mixed_media_picks_split_only_when_the_platform_cannot_mix() {
        let owner = WindowRef::new(0);
        let (mut split_io, split_backend) = fake(false);
        let _ = split_io.pick(
            &owner,
            PickKind::Media {
                extensions: vec!["png".into()],
            },
        );
        let split = split_backend.state().open_specs.last().unwrap().clone();
        assert_eq!(split.len(), 2);
        assert!((split[0].files, split[0].directories) == (true, false));
        assert!((split[1].files, split[1].directories) == (false, true));
        assert_eq!(split[0].extensions, vec!["png"]);
        assert_eq!(split[0].choices.len(), 1);
        assert_eq!(split[0].choices[0].id.as_str(), FOLLOWUP_DIRECTORIES_CHOICE);
        assert!(!split[0].choices[0].selected());
        assert!(split[1].extensions.is_empty());
        assert!(split[1].choices.is_empty());

        let (mut mixed_io, mixed_backend) = fake(true);
        let _ = mixed_io.pick(
            &owner,
            PickKind::Media {
                extensions: vec!["png".into()],
            },
        );
        let mixed = mixed_backend.state().open_specs.last().unwrap().clone();
        assert_eq!(mixed.len(), 1);
        assert!((mixed[0].files, mixed[0].directories) == (true, true));
    }

    #[test]
    fn split_file_and_folder_results_merge_and_double_cancellation_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("frame.png");
        std::fs::write(&file, b"png").unwrap();
        let folder = dir.path().join("frames");
        std::fs::create_dir(&folder).unwrap();
        let (mut io, backend) = fake(false);
        backend.queue_open_with_followup(Ok(Some(vec![file.clone()])));
        backend.queue_open(Ok(Some(vec![folder.clone()])));
        let rx = io.pick(
            &WindowRef::new(0),
            PickKind::Media {
                extensions: vec!["png".into()],
            },
        );
        assert_eq!(
            rx.recv_blocking().unwrap(),
            Ok(Some(vec![file.clone(), folder.clone()]))
        );

        backend.queue_open_with_followup(Ok(None));
        backend.queue_open(Ok(None));
        let rx = io.pick(&WindowRef::new(0), PickKind::Media { extensions: vec![] });
        assert_eq!(rx.recv_blocking().unwrap(), Ok(None));
    }

    #[test]
    fn split_file_pick_without_the_folder_choice_finishes_after_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("frame.png");
        std::fs::write(&file, b"png").unwrap();
        let folder = dir.path().join("frames");
        std::fs::create_dir(&folder).unwrap();
        let (mut io, backend) = fake(false);
        backend.queue_open(Ok(Some(vec![file.clone()])));
        backend.queue_open(Ok(Some(vec![folder])));
        let rx = io.pick(
            &WindowRef::new(0),
            PickKind::Media {
                extensions: vec!["png".into()],
            },
        );
        assert_eq!(rx.recv_blocking().unwrap(), Ok(Some(vec![file])));
        assert_eq!(backend.state().open_results.len(), 1);

        let (mut io, backend) = fake(false);
        backend.queue_open(Ok(None));
        backend.queue_open(Ok(Some(vec![dir.path().join("unused")])));
        let rx = io.pick(&WindowRef::new(0), PickKind::Media { extensions: vec![] });
        assert_eq!(rx.recv_blocking().unwrap(), Ok(None));
        assert_eq!(backend.state().open_results.len(), 1);
    }

    #[test]
    fn cancellation_maps_to_none_and_missing_portal_maps_to_unavailable() {
        let (mut io, backend) = fake(false);
        backend.queue_open(Ok(None));
        let rx = io.pick(
            &WindowRef::new(0),
            PickKind::Files {
                extensions: vec![],
                multiple: false,
                folders: false,
            },
        );
        assert_eq!(rx.recv_blocking().unwrap(), Ok(None));

        backend.queue_save(Ok(None));
        let rx = io.pick(
            &WindowRef::new(0),
            PickKind::Project {
                save: true,
                suggested_name: "Film.pmv".into(),
                start: None,
            },
        );
        assert_eq!(rx.recv_blocking().unwrap(), Ok(None));

        backend.queue_open(Err(PickError::Unavailable));
        let rx = io.pick(
            &WindowRef::new(0),
            PickKind::Files {
                extensions: vec![],
                multiple: false,
                folders: false,
            },
        );
        assert_eq!(rx.recv_blocking().unwrap(), Err(PickError::Unavailable));
        assert_eq!(
            map_prompt_error(&anyhow::anyhow!(FILE_PICKER_PORTAL_MISSING)),
            PickError::Unavailable
        );
        let service_unknown = ashpd::Error::Zbus(ashpd::zbus::Error::FDO(Box::new(
            ashpd::zbus::fdo::Error::ServiceUnknown("portal service is absent".into()),
        )));
        assert_eq!(
            map_prompt_error(&anyhow::Error::new(service_unknown)),
            PickError::Unavailable
        );
    }

    #[test]
    fn post_selection_validation_rejects_wrong_kinds_and_extensions() {
        let dir = tempfile::tempdir().unwrap();
        let text = dir.path().join("notes.txt");
        std::fs::write(&text, b"notes").unwrap();
        let folder = dir.path().join("folder.png");
        std::fs::create_dir(&folder).unwrap();
        let (mut io, backend) = fake(false);
        backend.queue_open(Ok(Some(vec![text.clone()])));
        let rx = io.pick(
            &WindowRef::new(0),
            PickKind::Files {
                extensions: vec!["png".into()],
                multiple: false,
                folders: false,
            },
        );
        let error = rx.recv_blocking().unwrap().unwrap_err();
        assert!(
            matches!(error, PickError::Failed(message) if message.contains("supported file type"))
        );

        backend.queue_open(Ok(Some(vec![folder.clone()])));
        let rx = io.pick(
            &WindowRef::new(0),
            PickKind::Files {
                extensions: vec!["png".into()],
                multiple: false,
                folders: false,
            },
        );
        let error = rx.recv_blocking().unwrap().unwrap_err();
        assert!(matches!(error, PickError::Failed(message) if message.contains("folder")));
    }

    #[test]
    fn lut_and_cdl_picks_cancel_and_refuse_wrong_types() {
        let dir = tempfile::tempdir().unwrap();
        let wrong = dir.path().join("notes.txt");
        std::fs::write(&wrong, b"notes").unwrap();
        for kind in [PickKind::Lut, PickKind::Cdl] {
            let (mut io, backend) = fake(false);
            backend.queue_open(Ok(None));
            let rx = io.pick(&WindowRef::new(0), kind.clone());
            assert_eq!(rx.recv_blocking().unwrap(), Ok(None));

            backend.queue_open(Ok(Some(vec![wrong.clone()])));
            let rx = io.pick(&WindowRef::new(0), kind);
            let error = rx.recv_blocking().unwrap().unwrap_err();
            assert!(
                matches!(error, PickError::Failed(ref message) if message.contains("supported file type")),
                "{error:?}"
            );
        }
    }

    #[test]
    fn url_and_document_outcomes_mean_handoff_only() {
        let (io, backend) = fake(false);
        let dir = tempfile::tempdir().unwrap();
        let document = dir.path().join("clip.mp4");
        std::fs::write(&document, b"movie").unwrap();

        assert_eq!(
            io.open_url_with_policy("https://example.com/docs", false, false),
            OpenOutcome::HandedOff
        );
        assert_eq!(
            backend.state().urls.as_slice(),
            ["https://example.com/docs"]
        );
        assert_eq!(
            io.open_url_with_policy("https://example.com/blocked", true, false),
            OpenOutcome::Refused
        );
        assert_eq!(
            io.open_url_with_policy("https://example.com/lane", false, true),
            OpenOutcome::Refused
        );
        assert_eq!(backend.state().urls.len(), 1);
        assert_eq!(
            io.open_url_with_policy("not a url", false, false),
            OpenOutcome::Refused
        );

        assert_eq!(io.open_document(&document), OpenOutcome::HandedOff);
        assert_eq!(backend.state().documents.as_slice(), [document]);
        assert_eq!(
            io.open_document(&dir.path().join("missing.mp4")),
            OpenOutcome::Refused
        );
        assert_eq!(backend.state().documents.len(), 1);
    }

    #[test]
    fn reveal_reaches_the_desktop_only_for_existing_paths() {
        let (io, backend) = fake(false);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Export.mp4");
        std::fs::write(&file, b"movie").unwrap();
        crate::project_actions::reveal(&io, &file);
        crate::project_actions::reveal(&io, &dir.path().join("missing.mp4"));
        assert_eq!(backend.state().reveals.as_slice(), [file]);
    }

    #[test]
    fn synchronous_empty_clipboard_can_resolve_asynchronously_with_metadata() {
        let (io, backend) = fake(false);
        let item = ClipboardItem::new_string_with_metadata(
            "layer text".into(),
            "{\"layers\":true}".into(),
        );
        io.write_clipboard_item(item.clone());
        backend.set_clipboard(item.clone(), true);

        assert_eq!(io.clipboard_text(), None);
        assert_eq!(io.clipboard_media(), None);
        let read = pollster::block_on(io.read_clipboard_async())
            .unwrap()
            .unwrap();
        assert_eq!(read, item);
        assert_eq!(read.metadata(), Some(&"{\"layers\":true}".to_owned()));
        assert!(io.owns_clipboard());
    }

    #[test]
    fn two_clipboard_clients_round_trip_until_a_foreign_write() {
        let key = pm_model::json::parse(r#"{"t":1,"v":2}"#).unwrap();
        let tracks = vec![pm_panel_timeline::ClipboardTrack {
            layer_id: "L1".into(),
            channel: "transform.opacity".into(),
            keys: vec![pm_kernel::commands::keyframes::CopiedKey { at: 0., key }],
        }];
        let encoded = crate::layer_commands::encode_keys_clipboard(&tracks).unwrap();
        let metadata = format!("{}\n{}", pm_shell::linux::KEYS_CLIPBOARD_METADATA, encoded);
        let item = ClipboardItem::new_string_with_metadata("Powermove keyframes".into(), metadata);
        let (first_io, second_io, first, second) = shared_clipboard_pair();
        first_io.write_clipboard_item(item.clone());
        assert!(first_io.owns_clipboard());
        assert!(!second_io.owns_clipboard());

        let received = pollster::block_on(second_io.read_clipboard_async())
            .unwrap()
            .unwrap();
        let payload = received.metadata().unwrap();
        let payload = payload
            .strip_prefix(pm_shell::linux::KEYS_CLIPBOARD_METADATA)
            .and_then(|payload| payload.strip_prefix('\n'))
            .unwrap();
        assert_eq!(
            crate::layer_commands::decode_keys_clipboard(payload).unwrap(),
            tracks
        );

        second.foreign_clipboard(ClipboardItem::new_string("external".into()));
        assert!(!first_io.owns_clipboard());
        assert!(!second_io.owns_clipboard());
        let foreign = pollster::block_on(second_io.read_clipboard_async())
            .unwrap()
            .unwrap();
        assert_eq!(foreign.metadata(), None);
        assert_eq!(first.clipboard_counts().0, 0);
        assert!(second.clipboard_counts().1 >= 2);
    }

    #[test]
    fn clipboard_media_reads_files_images_svg_and_text_in_priority_order() {
        let mut external = gpui::ExternalPaths::default();
        let path = PathBuf::from("/tmp/clip.mov");
        external.0.push(path.clone());
        let item = ClipboardItem {
            entries: vec![
                ClipboardEntry::ExternalPaths(external),
                ClipboardEntry::String("plain".to_owned().into()),
            ],
        };
        assert_eq!(
            clipboard_media(item),
            Some(ClipboardMedia::Files(vec![path]))
        );

        let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, b"png".to_vec());
        assert_eq!(
            clipboard_media(ClipboardItem::new_image(&image)),
            Some(ClipboardMedia::Image {
                data: b"png".to_vec(),
                png: true
            })
        );
        let svg = "<svg width=\"1\" height=\"1\"/>".to_owned();
        assert_eq!(
            clipboard_media(ClipboardItem::new_string(svg.clone())),
            Some(ClipboardMedia::Svg(svg))
        );
        assert_eq!(
            clipboard_media(ClipboardItem::new_string("plain".into())),
            Some(ClipboardMedia::Text("plain".into()))
        );
    }

    #[test]
    fn linux_process_activity_is_an_explicit_send_noop() {
        fn assert_send<T: Send + ?Sized>(_: &T) {}
        let activity = NoopProcessActivity;
        assert_send(&activity);
        let boxed: Box<dyn ProcessActivity> = Box::new(activity);
        assert_send(&*boxed);
        drop(boxed);
    }

    #[test]
    fn release_non_lane_policy_is_the_only_real_url_opening_case() {
        assert!(!crate::platform::opens_urls(true, false));
        assert!(!crate::platform::opens_urls(false, true));
        assert!(!crate::platform::opens_urls(true, true));
        assert!(crate::platform::opens_urls(false, false));
    }
}
