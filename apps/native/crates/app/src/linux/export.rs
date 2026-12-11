//! Linux export delivery: destinations, the render queue and frozen retries.
use super::{Editor, engine};
use crate::platform::{PickKind, PlatformIo, WindowRef};
use crate::seams::extensions::{ExtensionCapabilityGate, LinuxExtensionCapability};
use gpui::{Context, PromptButton, PromptLevel};
use pm_builtins::Builtins;
use pm_export::{Overwrite, atomic::AtomicOutput};
use pm_kernel::{
    Published,
    project_io::{FileVersion, MediaEntry, MediaSource, MediaTable},
};
use pm_promedia::export_panel::{Format, Options};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    future::Future,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone)]
pub(super) struct ActiveExport {
    pub cancel: Arc<AtomicBool>,
    queue: Arc<OnceLock<u64>>,
}

impl ActiveExport {
    fn new() -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            queue: Arc::new(OnceLock::new()),
        }
    }

    fn set_queue(&self, id: u64) {
        if self.queue.set(id).is_ok() {
            register_active_export(id, &self.cancel);
        }
    }
}

static ACTIVE_EXPORTS: OnceLock<std::sync::Mutex<std::collections::HashMap<u64, Arc<AtomicBool>>>> =
    OnceLock::new();
static RUNNING_EXPORTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct RunningExport;
impl Drop for RunningExport {
    fn drop(&mut self) {
        RUNNING_EXPORTS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A foreground export is preparing, rendering or encoding in this process.
pub(crate) fn exports_running() -> bool {
    RUNNING_EXPORTS.load(Ordering::Acquire) != 0
}

fn active_exports() -> &'static std::sync::Mutex<std::collections::HashMap<u64, Arc<AtomicBool>>> {
    ACTIVE_EXPORTS.get_or_init(Default::default)
}

fn register_active_export(id: u64, cancel: &Arc<AtomicBool>) {
    active_exports().lock().unwrap().insert(id, cancel.clone());
}

fn forget_active_export(id: u64) {
    active_exports().lock().unwrap().remove(&id);
}

/// Cancellation for the rendering job a freestanding tasks surface can see.
/// The queue row alone is only a persistent request; this is the renderer's
/// ID-checked live cancellation flag.
pub(crate) fn cancel_running_export(id: u64) -> bool {
    active_exports()
        .lock()
        .unwrap()
        .get(&id)
        .is_some_and(|cancel| {
            cancel.store(true, Ordering::Release);
            true
        })
}

fn cancel_active_queue_job(active: &ActiveExport, id: u64) -> bool {
    if active.queue.get().is_some_and(|active| *active == id) {
        active.cancel.store(true, Ordering::Release);
        return true;
    }
    false
}

#[derive(Clone)]
pub(super) struct ExportDestination {
    pub path: PathBuf,
}

#[derive(Clone)]
pub(super) struct FrozenExport {
    publication: Arc<Published>,
    queue: Option<u64>,
    options: Options,
    media_table: MediaTable,
    proxies: std::collections::BTreeMap<String, PathBuf>,
    playhead: f64,
    destination: PathBuf,
    replace: bool,
    name: String,
    pin_directory: Option<PathBuf>,
}

impl FrozenExport {
    fn record(&self) -> Result<Value, String> {
        let root = self
            .publication
            .snapshot
            .root()
            .ok_or("Missing queued composition")?;
        let mut record = json!({
            "name": self.name,
            "project": self.publication.project,
            "document": pm_model::json::to_canonical_string(root),
            "options": self.options,
            "media": media_entries_record(&self.media_table)?,
            "proxies": self.proxies.iter().map(|(id, path)| json!({
                "id": id,
                "path": path.to_string_lossy(),
                "pathBytes": path_bytes_value(path),
            })).collect::<Vec<_>>(),
            "playhead": self.playhead,
            "destination": self.destination.to_string_lossy(),
            "destinationBytes": path_bytes_value(&self.destination),
            "replace": self.replace,
        });
        if let Some(directory) = &self.pin_directory {
            record["pinDirectory"] = json!(directory.to_string_lossy());
            record["pinDirectoryBytes"] = path_bytes_value(directory);
        }
        Ok(record)
    }

    fn restore(record: &Value, template: &Published, id: u64) -> Result<Self, String> {
        let mut publication = template.clone();
        let document = pm_model::json::parse(
            record["document"]
                .as_str()
                .ok_or("Missing queued composition")?,
        )
        .map_err(|error| error.to_string())?;
        publication.snapshot.document = Arc::new(pm_model::Document::from_root(
            Some(pm_model::Node::from_value(document, 0)),
            0,
        ));
        publication.snapshot.revision = 0;
        publication.project = record["project"].as_str().unwrap_or_default().into();
        let name = record["name"].as_str().unwrap_or("Untitled").to_owned();
        let pin_directory =
            if record.get("pinDirectory").is_some() || record.get("pinDirectoryBytes").is_some() {
                Some(path_from_bytes(
                    &record["pinDirectoryBytes"],
                    &record["pinDirectory"],
                )?)
            } else {
                None
            };
        Ok(Self {
            publication: Arc::new(publication),
            queue: Some(id),
            options: serde_json::from_value(record["options"].clone())
                .map_err(|error| error.to_string())?,
            media_table: restore_media_entries(&record["media"])?,
            proxies: restore_path_map(&record["proxies"])?,
            playhead: record["playhead"].as_f64().unwrap_or(0.),
            destination: path_from_bytes(&record["destinationBytes"], &record["destination"])?,
            replace: record["replace"] == true,
            name,
            pin_directory,
        })
    }
}

#[derive(Clone)]
pub(super) struct ExportRequest {
    publication: Arc<Published>,
    options: Options,
    media_table: MediaTable,
    proxies: std::collections::BTreeMap<String, PathBuf>,
    playhead: f64,
    name: String,
    enqueue: bool,
}

impl ExportRequest {
    fn retry(frozen: &FrozenExport) -> Self {
        Self {
            publication: frozen.publication.clone(),
            options: frozen.options.clone(),
            media_table: frozen.media_table.clone(),
            proxies: frozen.proxies.clone(),
            playhead: frozen.playhead,
            name: frozen.name.clone(),
            enqueue: false,
        }
    }
}

#[derive(Clone)]
pub(super) enum ExportRetry {
    Request(ExportRequest),
    Frozen(FrozenExport),
}

impl ExportRetry {
    fn pin_directory(&self) -> Option<&Path> {
        match self {
            Self::Frozen(frozen) => frozen.pin_directory.as_deref(),
            Self::Request(_) => None,
        }
    }
}

fn media_entries_record(table: &MediaTable) -> Result<Value, String> {
    let mut entries = Vec::new();
    for entry in table.iter() {
        let source = match &entry.source {
            MediaSource::Embedded {
                file,
                offset,
                length,
                sha256,
            } => json!({
                "kind": "embedded",
                "path": {
                    "display": file.path.to_string_lossy(),
                    "bytes": file.path.as_os_str().as_bytes(),
                },
                "hash": file.hash,
                "offset": offset,
                "length": length,
                "sha256": sha256,
            }),
            MediaSource::File {
                path,
                length,
                sha256,
            } => json!({
                "kind": "file",
                "path": {
                    "display": path.to_string_lossy(),
                    "bytes": path.as_os_str().as_bytes(),
                },
                "length": length,
                "sha256": sha256,
            }),
            MediaSource::Memory(bytes) => json!({
                "kind": "memory",
                "bytes": bytes.as_ref(),
            }),
        };
        entries.push(json!({
            "id": entry.id.to_string(),
            "type": entry.media_type.to_string(),
            "revision": entry.revision.to_string(),
            "source": source,
        }));
    }
    Ok(Value::Array(entries))
}

fn path_from_record(value: &Value, missing: &str) -> Result<PathBuf, String> {
    if let Some(bytes) = value.get("bytes") {
        let bytes: Vec<u8> =
            serde_json::from_value(bytes.clone()).map_err(|error| error.to_string())?;
        return Ok(PathBuf::from(OsString::from_vec(bytes)));
    }
    // Queue snapshots written before lossless paths carried the path as a
    // plain string.
    value
        .get("display")
        .and_then(Value::as_str)
        .or_else(|| value.as_str())
        .map(PathBuf::from)
        .ok_or_else(|| missing.into())
}

fn path_bytes_value(path: &Path) -> Value {
    json!(path.as_os_str().as_bytes())
}

fn path_from_bytes(bytes: &Value, display: &Value) -> Result<PathBuf, String> {
    if !bytes.is_null() {
        let bytes: Vec<u8> =
            serde_json::from_value(bytes.clone()).map_err(|error| error.to_string())?;
        return Ok(PathBuf::from(OsString::from_vec(bytes)));
    }
    display
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| "Missing queued destination".into())
}

fn restore_path_map(value: &Value) -> Result<std::collections::BTreeMap<String, PathBuf>, String> {
    let mut paths = std::collections::BTreeMap::new();
    for item in value.as_array().into_iter().flatten() {
        let Some(id) = item["id"].as_str() else {
            continue;
        };
        paths.insert(
            id.to_owned(),
            path_from_bytes(&item["pathBytes"], &item["path"])?,
        );
    }
    Ok(paths)
}

fn restore_media_entries(value: &Value) -> Result<MediaTable, String> {
    let mut table = MediaTable::default();
    let entries = value.as_array().ok_or("Queued export media is missing")?;
    for item in entries {
        let source = item
            .get("source")
            .ok_or("Queued export media source is missing")?;
        let source = match source["kind"].as_str() {
            Some("embedded") => {
                let path = path_from_record(&source["path"], "Queued embedded media has no file")?;
                let version = FileVersion::read(&path)
                    .map_err(|error| error.to_string())?
                    .ok_or("Queued embedded media project is missing")?;
                let hash = source["hash"].as_str().unwrap_or_default();
                if version.hash != hash {
                    return Err("The project containing queued media changed on disk".into());
                }
                MediaSource::Embedded {
                    file: Arc::new(version),
                    offset: source["offset"].as_u64().ok_or("Invalid media offset")?,
                    length: source["length"].as_u64().ok_or("Invalid media length")?,
                    sha256: source["sha256"].as_str().map(str::to_owned),
                }
            }
            Some("file") => MediaSource::File {
                path: path_from_record(&source["path"], "Queued media has no file")?,
                length: source["length"].as_u64().ok_or("Invalid media length")?,
                sha256: source["sha256"].as_str().map(str::to_owned),
            },
            Some("memory") => {
                let bytes: Vec<u8> = serde_json::from_value(source["bytes"].clone())
                    .map_err(|error| error.to_string())?;
                MediaSource::Memory(Arc::from(bytes.into_boxed_slice()))
            }
            _ => return Err("Unknown queued media source".into()),
        };
        table.insert(MediaEntry {
            id: item["id"].as_str().unwrap_or_default().into(),
            media_type: item["type"].as_str().unwrap_or_default().into(),
            revision: item["revision"].as_str().unwrap_or_default().into(),
            source,
        });
    }
    Ok(table)
}

fn format_key(format: Format) -> &'static str {
    match format {
        Format::Prores => "prores",
        Format::Mp4 => "mp4",
        Format::Webm => "webm",
        Format::Png => "png",
        Format::Still => "still",
        Format::Json => "json",
    }
}

fn project_name(published: &Published) -> String {
    published
        .snapshot
        .root()
        .and_then(|root| root.get("name"))
        .and_then(|name| name.to_value().as_str().map(str::to_owned))
        .unwrap_or_else(|| "Untitled".into())
        .replace(['/', '\0'], "_")
}

fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    }
}

fn fixed_destination(mut path: PathBuf, format: Format) -> PathBuf {
    path = absolute_path(&path);
    let extension = format.extension();
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
    {
        let mut name = path.file_name().unwrap_or_default().to_owned();
        name.push(format!(".{extension}"));
        path.set_file_name(name);
    }
    path
}

/// The export path picker. PNG sequences choose their parent folder, then
/// use the suggested sequence folder inside it, matching the desktop export.
fn export_destination_prompt(
    owner: &WindowRef,
    directory: &Path,
    suggested: &str,
    folder: bool,
    cx: &mut Context<Editor>,
) -> Pin<Box<dyn Future<Output = Result<Option<PathBuf>, String>>>> {
    let kind = if folder {
        PickKind::Files {
            extensions: vec![],
            multiple: false,
            folders: true,
        }
    } else {
        PickKind::Project {
            save: true,
            suggested_name: suggested.into(),
            start: Some(directory.to_path_buf()),
        }
    };
    let picked = {
        let mut platform = crate::platform::linux::io(cx);
        platform.pick(owner, kind)
    };
    let suggested = suggested.to_owned();
    let missing = if folder {
        "The folder picker closed"
    } else {
        "The save dialog closed"
    };
    Box::pin(async move {
        let picked = picked
            .recv()
            .await
            .unwrap_or_else(|_| Err(crate::platform::PickError::Failed(missing.into())));
        picked
            .map(|paths| {
                paths.and_then(|paths| {
                    paths.into_iter().next().map(
                        |path| {
                            if folder { path.join(suggested) } else { path }
                        },
                    )
                })
            })
            .map_err(|error| error.to_string())
    })
}

/// The destination itself, whether file or PNG-sequence folder. Linux does
/// not yet write caption sidecars, so there is nothing else to reserve here.
fn existing_outputs(destination: &Path) -> Vec<PathBuf> {
    std::fs::symlink_metadata(destination)
        .ok()
        .map(|_| vec![destination.to_path_buf()])
        .unwrap_or_default()
}

fn shown_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn replace_question_copy(existing: &[PathBuf]) -> (String, String) {
    let names: Vec<String> = existing
        .iter()
        .map(|path| format!("“{}”", shown_name(path)))
        .collect();
    let (title, list) = match names.as_slice() {
        [one] => (format!("Replace {one}?"), format!("{one} already exists.")),
        [rest @ .., last] => (
            format!("Replace {} files?", names.len()),
            format!("{} and {last} already exist.", rest.join(", ")),
        ),
        [] => (String::new(), String::new()),
    };
    (
        title,
        format!("{list} The ones replaced are kept in the folder’s export archive."),
    )
}

fn source_sha256(source: &MediaSource) -> Option<String> {
    match source {
        MediaSource::Embedded { sha256, .. } | MediaSource::File { sha256, .. } => sha256.clone(),
        MediaSource::Memory(_) => None,
    }
}

/// Copy one asset into the pin directory. An image sequence manifest is
/// small, but its frames are the media: copy them beside it and rewrite a
/// rendering manifest so rendering never returns to the source folder. The
/// unmodified copy stays beside it: a portable project export embeds that
/// manifest, never the pin folder's temporary layout.
fn pin_media_entry(
    entry: &MediaEntry,
    directory: &Path,
    index: usize,
) -> Result<MediaSource, String> {
    let copy = directory.join(index.to_string());
    entry.copy_to(&copy).map_err(|error| error.to_string())?;
    if let Ok(Some(sequence)) = pm_media::image::sequence::Manifest::read(&copy) {
        let frames = directory.join(format!("{index}-frames"));
        std::fs::create_dir_all(&frames).map_err(|error| error.to_string())?;
        let never = AtomicBool::new(false);
        let numbers = sequence
            .present_numbers(&never)
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
        for number in numbers {
            let source = sequence.file(number);
            let target = frames.join(
                source
                    .file_name()
                    .ok_or("Image sequence frame has no file name")?,
            );
            std::fs::copy(&source, &target).map_err(|error| {
                format!(
                    "Could not pin image sequence frame {}: {error}",
                    source.display()
                )
            })?;
        }
        let mut pinned_sequence = sequence;
        pinned_sequence.dir = frames;
        let pinned = directory.join(format!("{index}-pinned"));
        std::fs::write(&pinned, pinned_sequence.to_bytes()).map_err(|error| error.to_string())?;
        return Ok(MediaSource::File {
            length: std::fs::metadata(&pinned)
                .map_err(|error| error.to_string())?
                .len(),
            sha256: Some(
                pm_kernel::project_io::hash_file(&pinned).map_err(|error| error.to_string())?,
            ),
            path: pinned,
        });
    }
    Ok(MediaSource::File {
        path: copy,
        length: entry.length(),
        sha256: source_sha256(&entry.source),
    })
}

/// The immutable sequence manifest a portable export embeds when `path` is
/// the rendering manifest written by [`pin_media_entry`].
fn portable_sequence_manifest(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let index = name.strip_suffix("-pinned")?;
    if index.is_empty() || !index.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let original = path.with_file_name(index);
    original.is_file().then_some(original)
}

fn portable_originals(
    originals: &std::collections::BTreeMap<String, PathBuf>,
) -> std::collections::BTreeMap<String, PathBuf> {
    originals
        .iter()
        .map(|(id, path)| {
            (
                id.clone(),
                portable_sequence_manifest(path).unwrap_or_else(|| path.clone()),
            )
        })
        .collect()
}

/// Copy every asset the frozen document references into the queue's frozen
/// job folder. The render later uses those immutable copies, so saving,
/// moving or replacing the source project cannot change the queued job.
fn pin_media_entries(
    table: &MediaTable,
    document: &pm_model::Document,
    profile: &Path,
    proxies: &std::collections::BTreeMap<String, PathBuf>,
) -> Result<
    (
        MediaTable,
        std::collections::BTreeMap<String, PathBuf>,
        Option<PathBuf>,
    ),
    String,
> {
    let needed: std::collections::HashSet<_> =
        pm_export::render::asset_ids(document).into_iter().collect();
    let directory = profile
        .join("render-jobs")
        .join(pm_kernel::new_id("export-media-"));
    let mut pinned = MediaTable::default();
    let mut pinned_proxies = std::collections::BTreeMap::new();
    let mut created = false;
    let result = (|| {
        for entry in table.iter() {
            if !needed.contains(&entry.id.to_string_lossy()) {
                continue;
            }
            if !created {
                std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
                created = true;
            }
            let index = pinned.len();
            let id = entry.id.to_string();
            // A draft export renders this asset's proxy: an original that
            // cannot be read now (an offline volume) must not keep the job
            // from queueing. The entry keeps its source record for
            // interpretation; the renderer only reads it when no proxy
            // substitution happens, where the failure is honest.
            let source = match pin_media_entry(entry, &directory, index) {
                Ok(source) => source,
                Err(_) if proxies.get(&id).is_some_and(|path| path.is_file()) => {
                    entry.source.clone()
                }
                Err(error) => return Err(error),
            };
            if let Some(proxy) = proxies.get(&id).filter(|path| path.is_file()) {
                let mut copy = directory.join(format!("proxy-{index}"));
                if let Some(extension) = proxy.extension() {
                    copy.add_extension(extension);
                }
                std::fs::copy(proxy, &copy).map_err(|error| {
                    format!("Could not pin proxy media {}: {error}", proxy.display())
                })?;
                pinned_proxies.insert(id, copy);
            }
            pinned.insert(MediaEntry {
                id: entry.id.clone(),
                media_type: entry.media_type.clone(),
                revision: entry.revision.clone(),
                source,
            });
        }
        Ok::<(), String>(())
    })();
    if let Err(error) = result {
        if created {
            let _ = std::fs::remove_dir_all(&directory);
        }
        return Err(error);
    }
    Ok((pinned, pinned_proxies, created.then_some(directory)))
}

fn pin_frozen_media(
    frozen: &FrozenExport,
    profile: &Path,
) -> Result<(FrozenExport, Option<PathBuf>), String> {
    let (media_table, pinned_proxies, directory) = pin_media_entries(
        &frozen.media_table,
        &frozen.publication.snapshot.document,
        profile,
        &frozen.proxies,
    )?;
    let mut pinned = frozen.clone();
    pinned.media_table = media_table;
    pinned.proxies = pinned_proxies;
    pinned.pin_directory = directory.clone();
    Ok((pinned, directory))
}

/// Publish a portable project. A replaced original stays at the destination
/// while it is archived; the temporary output then replaces it with one rename.
fn commit_portable_output(
    output: AtomicOutput,
    destination: &Path,
    replace: bool,
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    if !replace {
        return output.commit().map_err(|error| error.to_string());
    }
    pm_export::atomic::archive_existing(destination).map_err(|error| error.to_string())?;
    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    let temporary = output.temp_path().to_path_buf();
    let metadata = std::fs::metadata(&temporary)
        .map_err(|error| format!("{}: {error}", temporary.display()))?;
    if metadata.len() == 0 {
        return Err("the export wrote an empty file".into());
    }
    std::fs::rename(&temporary, destination)
        .map_err(|error| format!("moving into {}: {error}", destination.display()))?;
    drop(output);
    Ok(destination.to_path_buf())
}

/// Stage a portable project through the export's atomic temporary. The final
/// rename is the commit point: cancellation before it leaves no output, while
/// a committed output is reported Done even if Cancel arrives just afterwards.
fn portable_staged_with_options(
    snapshot: &pm_kernel::Snapshot,
    originals: &std::collections::BTreeMap<String, PathBuf>,
    destination: &Path,
    replace: bool,
    cancel: &AtomicBool,
    options: pm_kernel::project_io::SaveOptions,
) -> Result<PathBuf, String> {
    use pm_kernel::{
        DocumentStore,
        project_io::{MediaEntry, MediaSource, SaveTarget},
    };
    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    let root = snapshot.root().ok_or("Project closed")?;
    let mut store = DocumentStore::new_untitled(root.to_value());
    if let Some(assets) = root.get("assets")
        && let pm_model::NodeKind::Object(assets) = assets.kind()
    {
        for (id, record) in assets.iter() {
            if cancel.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }
            let key = id.to_string_lossy();
            let path = originals
                .get(&key)
                .ok_or_else(|| format!("Original media is unavailable: {key}"))?;
            let metadata = std::fs::metadata(path).map_err(|error| error.to_string())?;
            if !metadata.is_file() {
                return Err(format!("Original media is not a file: {key}"));
            }
            let mime = record
                .get("mimeType")
                .or_else(|| record.get("mime"))
                .map(|node| node.to_value())
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_else(|| "application/octet-stream".into());
            store.media_mut().insert(MediaEntry {
                id: id.clone(),
                media_type: mime.into(),
                revision: pm_kernel::new_id("media").into(),
                source: MediaSource::File {
                    path: path.clone(),
                    length: metadata.len(),
                    sha256: Some(
                        pm_kernel::project_io::hash_file(path)
                            .map_err(|error| error.to_string())?,
                    ),
                },
            });
        }
    }
    let overwrite = if replace {
        Overwrite::Replace
    } else {
        Overwrite::Fail
    };
    let output =
        AtomicOutput::new(destination, overwrite, None).map_err(|error| error.to_string())?;
    let staged = output.temp_path().to_path_buf();
    let mut plan = store
        .prepare_save(
            SaveTarget::SaveAs {
                path: staged,
                replace: false,
            },
            options,
        )
        .map_err(|error| error.to_string())?;
    // The untitled store has no envelope, so a portable copy would lose the
    // source project's inert extension records without this.
    if !snapshot.extension_bundle.is_empty() {
        let manifest = snapshot
            .extension_bundle
            .get("extensions/manifest")
            .cloned();
        let files = snapshot.extension_bundle.get("extensions/files").cloned();
        plan.set_export_extension_bundle(manifest, files);
    }
    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    plan.run().map_err(|error| error.to_string())?;
    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    commit_portable_output(output, destination, replace, cancel)
}

fn portable_staged(
    snapshot: &pm_kernel::Snapshot,
    originals: &std::collections::BTreeMap<String, PathBuf>,
    destination: &Path,
    replace: bool,
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    portable_staged_with_options(
        snapshot,
        originals,
        destination,
        replace,
        cancel,
        pm_kernel::project_io::SaveOptions::default(),
    )
}

fn rendered_delivery_preflight(
    snapshot: &pm_kernel::Snapshot,
    options: &Options,
) -> Result<(), String> {
    if options.format == Format::Json {
        // A portable project copies inert data; it renders no frames.
        return Ok(());
    }
    let hosting = LinuxExtensionCapability.hosting();
    let preflight = crate::seams::extensions::delivery_preflight(
        &snapshot.document,
        &snapshot.render_comp(),
        &hosting,
    );
    match preflight.delivery_refusal() {
        Some(message) => Err(message),
        None => Ok(()),
    }
}

/// Export media is original-first: proxies enter the renderer's file map
/// only for an explicit draft export, while each displaced original remains
/// available to interpretation and diagnostics.
fn render_media_paths(
    media: &pm_export::render::MediaPaths,
    proxies: &std::collections::BTreeMap<String, PathBuf>,
    draft_from_proxies: bool,
) -> pm_export::render::MediaPaths {
    let mut render_media = media.clone();
    if draft_from_proxies {
        for (asset, proxy) in proxies {
            if let Some(original) = render_media.paths.get(asset).cloned() {
                render_media
                    .originals
                    .entry(asset.clone())
                    .or_insert(original);
            }
            render_media.paths.insert(asset.clone(), proxy.clone());
        }
    }
    render_media
}

fn run_frozen_export(
    frozen: &FrozenExport,
    fonts: pm_render::text::host::RenderFonts,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(pm_export::render::Progress) + Send),
) -> Result<PathBuf, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    rendered_delivery_preflight(&frozen.publication.snapshot, &frozen.options)?;
    let media = engine::Media::resolve(&frozen.publication.snapshot, frozen.media_table.clone())
        .map_err(|error| format!("{error:#}"))?;
    if frozen.options.format == Format::Json {
        return portable_staged(
            &frozen.publication.snapshot,
            &portable_originals(&media.paths.paths),
            &frozen.destination,
            frozen.replace,
            cancel,
        );
    }
    let planned = pm_builtins::delivery::plan(
        &frozen.publication.snapshot,
        &frozen.options,
        frozen.playhead,
    )?;
    let settings = planned.settings.ok_or("Missing render settings")?;
    let render_media =
        render_media_paths(&media.paths, &frozen.proxies, settings.draft_from_proxies);
    let overwrite = if frozen.replace {
        Overwrite::Replace
    } else {
        Overwrite::Fail
    };
    engine::render_delivery(
        frozen.publication.snapshot.clone(),
        &render_media,
        frozen.destination.clone(),
        settings,
        fonts,
        overwrite,
        cancel,
        progress,
    )
    .map_err(|error| format!("{error:#}"))
}

impl Editor {
    pub(super) fn set_export_retry(&mut self, retry: Option<ExportRetry>) {
        let old_pin = self
            .panels
            .export_retry
            .as_ref()
            .and_then(ExportRetry::pin_directory)
            .map(Path::to_path_buf);
        let new_pin = retry
            .as_ref()
            .and_then(ExportRetry::pin_directory)
            .map(Path::to_path_buf);
        self.panels.export_retry = retry;
        if old_pin != new_pin {
            if let Some(path) = new_pin {
                crate::render_queue::store(&self.profile)
                    .submit(move |queue| queue.retain_failed_pin(&path));
            }
            if let Some(path) = old_pin {
                crate::render_queue::store(&self.profile)
                    .submit(move |queue| queue.release_failed_pin(&path));
            }
        }
    }

    fn active_export_is(&self, active: &ActiveExport) -> bool {
        self.panels
            .export
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(&current.cancel, &active.cancel))
    }

    pub(super) fn publish_render_queue(&self) {
        let queue_runtime = self.panels.queue_runtime.clone();
        let store = crate::render_queue::store(&self.profile);
        store.submit(move |queue| {
            queue_runtime.publish(queue);
            Ok(())
        });
    }

    fn take_export_busy(&mut self) -> bool {
        if self.busy {
            return false;
        }
        self.busy = true;
        self.panels.export_busy = true;
        true
    }

    fn release_export_busy(&mut self) {
        if self.panels.export_busy {
            self.panels.export_busy = false;
            self.panels.export_starting = false;
            self.busy = false;
        }
    }

    fn cache_export_destination(&mut self, document: u64, format: Format, path: &Path) {
        if self
            .published
            .as_ref()
            .is_some_and(|current| current.snapshot.doc_id == document)
        {
            self.panels.export_destinations.insert(
                (document, format_key(format).into()),
                ExportDestination {
                    path: path.to_path_buf(),
                },
            );
        }
    }

    fn export_destination_directory(&self, published: &Published) -> PathBuf {
        published
            .path
            .as_deref()
            .map(absolute_path)
            .as_deref()
            .and_then(Path::parent)
            .or_else(|| {
                self.panels
                    .export_destinations
                    .values()
                    .next_back()
                    .and_then(|destination| destination.path.parent())
            })
            .map(Path::to_owned)
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_else(|| self.profile.clone())
    }

    pub(super) fn choose_export_destination(
        &mut self,
        runtime: Arc<Builtins>,
        value: &Value,
        cx: &mut Context<Self>,
    ) {
        let Some(published) = self.published.clone() else {
            let _ = runtime.observe_export_destination(Value::Null);
            return;
        };
        if self.busy {
            let _ = runtime.observe_export_destination(Value::Null);
            return;
        }
        let options = match pm_builtins::delivery::options(value) {
            Ok(options) => options,
            Err(_) => {
                let _ = runtime.observe_export_destination(Value::Null);
                return;
            }
        };
        let extension = options.format.extension();
        let suggested = format!("{}.{extension}", project_name(&published));
        let directory = self.export_destination_directory(&published);
        let prompt = export_destination_prompt(
            &self.window_ref(),
            &directory,
            &suggested,
            options.format == Format::Png,
            cx,
        );
        if !self.take_export_busy() {
            let _ = runtime.observe_export_destination(Value::Null);
            return;
        }
        cx.notify();
        let document = published.snapshot.doc_id;
        let format = options.format;
        cx.spawn(async move |editor, cx| {
            let chosen = prompt.await;
            let path = chosen
                .as_ref()
                .ok()
                .and_then(|path| path.clone())
                .map(|path| fixed_destination(path, format));
            let selection = if let Some(path) = &path {
                json!({"path":path.to_string_lossy(),"format":format_key(format)})
            } else {
                Value::Null
            };
            let _ = runtime.observe_export_destination(selection);
            let _ = editor.update(cx, |editor, cx| {
                editor.release_export_busy();
                if let Some(path) = path {
                    editor.cache_export_destination(document, format, &path);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn begin_export(
        &mut self,
        runtime: Arc<Builtins>,
        value: Option<Value>,
        enqueue: bool,
        retry: bool,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.panels.export.is_some() {
            let _ = runtime.observe_export(json!({"phase":"idle"}));
            return;
        }
        self.panels.export_completed = None;
        let saved = retry.then(|| self.panels.export_retry.clone()).flatten();
        let (request, saved_frozen, force_picker) = match saved {
            Some(ExportRetry::Frozen(frozen)) => {
                (ExportRequest::retry(&frozen), Some(frozen), false)
            }
            Some(ExportRetry::Request(request)) => (request, None, true),
            None => {
                let Some(published) = self.published.clone() else {
                    let _ = runtime.observe_export(json!({"phase":"idle"}));
                    return;
                };
                let Some(value) = value else {
                    let _ = runtime.observe_export(json!({"phase":"idle"}));
                    return;
                };
                let options = match pm_builtins::delivery::options(&value) {
                    Ok(options) => options,
                    Err(message) => {
                        let _ = runtime.observe_export(json!({"phase":"failed","message":message}));
                        return;
                    }
                };
                (
                    ExportRequest {
                        publication: published.clone(),
                        options: options.clone(),
                        media_table: published.media.clone(),
                        proxies: if options.use_proxies {
                            self.decorated_media_catalog().proxies
                        } else {
                            Default::default()
                        },
                        playhead: self.time,
                        name: project_name(&published),
                        enqueue,
                    },
                    None,
                    false,
                )
            }
        };
        if let Err(message) =
            rendered_delivery_preflight(&request.publication.snapshot, &request.options)
        {
            let _ = runtime.observe_export(json!({"phase":"failed","message":message}));
            self.message(message, cx);
            return;
        }
        let enqueue = request.enqueue;
        let format = request.options.format;
        let document = request.publication.snapshot.doc_id;
        let chosen = if let Some(frozen) = &saved_frozen {
            Some(frozen.destination.clone())
        } else if force_picker {
            None
        } else {
            self.panels
                .export_destinations
                .get(&(document, format_key(format).into()))
                .map(|destination| destination.path.clone())
        };
        let remember_destination = saved_frozen.is_none();
        let needs_picker = chosen.is_none();
        let prompt = needs_picker.then(|| {
            let suggested = format!("{}.{}", request.name, format.extension());
            let directory = self.export_destination_directory(&request.publication);
            export_destination_prompt(
                &self.window_ref(),
                &directory,
                &suggested,
                format == Format::Png,
                cx,
            )
        });
        self.pause();
        if !self.take_export_busy() {
            let _ = runtime.observe_export(json!({"phase":"idle"}));
            return;
        }
        self.panels.export_starting = !enqueue;
        cx.notify();
        let profile = self.profile.clone();
        let queue_runtime = self.panels.queue_runtime.clone();
        cx.spawn(async move |editor, cx| {
            let picked = match prompt {
                Some(prompt) => prompt.await,
                None => Ok(chosen),
            };
            let picker_failed = picked.is_err();
            let destination = picked
                .as_ref()
                .ok()
                .and_then(|path| path.clone())
                .map(|path| fixed_destination(path, format));
            if let Some(path) = &destination {
                let selection = json!({"path":path.to_string_lossy(),"format":format_key(format)});
                let _ = runtime.observe_export_destination(selection);
            }
            let Some(destination) = destination else {
                if let Err(message) = picked {
                    let _ = runtime.observe_export(json!({"phase":"failed","message":message}));
                } else {
                    let _ = runtime.observe_export(json!({"phase":"idle"}));
                }
                let retry_request = request.clone();
                let _ = editor.update(cx, |editor, cx| {
                    if picker_failed {
                        editor.set_export_retry(Some(ExportRetry::Request(retry_request)));
                    }
                    editor.release_export_busy();
                    cx.notify();
                });
                return;
            };
            let existing = existing_outputs(&destination);
            let replace = if existing.is_empty() {
                false
            } else {
                let question = editor.update(cx, |editor, cx| editor.replace_prompt(&existing, cx));
                let answer = match question.ok().flatten() {
                    Some(answer) => answer.await,
                    None => None,
                };
                answer == Some(1)
            };
            if !existing.is_empty() && !replace {
                let _ = runtime.observe_export(json!({"phase":"idle"}));
                let _ = editor.update(cx, |editor, cx| {
                    editor.release_export_busy();
                    cx.notify();
                });
                return;
            }
            let frozen_destination = destination.clone();
            let frozen = if let Some(mut frozen) = saved_frozen {
                frozen.destination = destination;
                frozen.replace = replace;
                frozen
            } else {
                FrozenExport {
                    publication: request.publication,
                    queue: None,
                    options: request.options,
                    media_table: request.media_table,
                    proxies: request.proxies,
                    playhead: request.playhead,
                    destination,
                    replace,
                    name: request.name,
                    pin_directory: None,
                }
            };
            if enqueue {
                let store = crate::render_queue::store(&profile);
                let queue_runtime = queue_runtime.clone();
                let pin_profile = profile.clone();
                let added = store
                    .run(move |queue| {
                        let result = pin_frozen_media(&frozen, &pin_profile).and_then(
                            |(pinned, pin_directory)| {
                                let result = pinned.record().and_then(|input| queue.add(input));
                                if result.is_err()
                                    && let Some(directory) = pin_directory
                                {
                                    let _ = std::fs::remove_dir_all(directory);
                                }
                                result
                            },
                        );
                        queue_runtime.publish(queue);
                        result
                    })
                    .await;
                let _ = runtime.observe_export(json!({"phase":"idle"}));
                let _ = editor.update(cx, |editor, cx| {
                    editor.release_export_busy();
                    if remember_destination {
                        editor.cache_export_destination(document, format, &frozen_destination);
                    }
                    if let Err(error) = added {
                        editor.message(error, cx);
                    }
                    cx.notify();
                });
                return;
            }
            let _ = editor.update(cx, |editor, cx| {
                editor.release_export_busy();
                if remember_destination {
                    editor.cache_export_destination(
                        frozen.publication.snapshot.doc_id,
                        frozen.options.format,
                        &frozen.destination,
                    );
                }
                editor.start_frozen_export(runtime.clone(), frozen, cx, ActiveExport::new());
                cx.notify();
            });
        })
        .detach();
    }

    fn replace_prompt(
        &mut self,
        existing: &[PathBuf],
        cx: &mut Context<Self>,
    ) -> Option<Pin<Box<dyn Future<Output = Option<usize>> + Send>>> {
        let handle = self
            .panels
            .windows
            .get("export")
            .copied()
            .or_else(|| cx.windows().into_iter().next())?;
        let (title, detail) = replace_question_copy(existing);
        handle
            .update(cx, |_, window, cx| {
                window.prompt(
                    PromptLevel::Warning,
                    &title,
                    Some(&detail),
                    &[PromptButton::cancel("Cancel"), PromptButton::ok("Replace")],
                    cx,
                )
            })
            .ok()
            .map(|receiver| {
                Box::pin(async move { receiver.await.ok() })
                    as Pin<Box<dyn Future<Output = Option<usize>> + Send>>
            })
    }

    fn start_frozen_export(
        &mut self,
        runtime: Arc<Builtins>,
        frozen: FrozenExport,
        cx: &mut Context<Self>,
        active: ActiveExport,
    ) {
        if self.panels.export.is_some() && !self.active_export_is(&active) {
            return;
        }
        if let Some(id) = frozen.queue {
            active.set_queue(id);
        }
        let mut retry_export = frozen.clone();
        retry_export.queue = None;
        self.set_export_retry(Some(ExportRetry::Frozen(retry_export)));
        self.panels.export = Some(active.clone());
        cx.notify();
        let fonts = self.fonts.sibling();
        let profile = self.profile.clone();
        let queue_runtime = self.panels.queue_runtime.clone();
        RUNNING_EXPORTS.fetch_add(1, Ordering::AcqRel);
        let running = RunningExport;
        cx.spawn(async move |editor, cx| {
            let running = running;
            let store = crate::render_queue::store(&profile);
            let mut queue_id = frozen.queue;
            if queue_id.is_none() {
                let input = frozen.record();
                let added = match input {
                    Ok(input) => {
                        let queue_runtime = queue_runtime.clone();
                        let active_queue = active.queue.clone();
                        store
                            .run(move |queue| {
                                let result = queue.add_rendering(input);
                                if let Ok(id) = result.as_ref() {
                                    let _ = active_queue.set(*id);
                                }
                                queue_runtime.publish(queue);
                                result
                            })
                            .await
                    }
                    Err(error) => Err(error),
                };
                if let Ok(id) = added {
                    active.set_queue(id);
                    queue_id = Some(id);
                }
            }
            if let Some(id) = queue_id
                && let Ok(true) = store
                    .run(move |queue| Ok(queue.cancelled(id)))
                    .await
            {
                active.cancel.store(true, Ordering::Release);
            }
            let _ = runtime.observe_export(json!({"phase":"preparing"}));
            let updates = runtime.clone();
            let queue_updates = store.clone();
            let cancel = active.cancel.clone();
            let progress_id = queue_id;
            let render_frozen = frozen.clone();
            let progress_queue_runtime = queue_runtime.clone();
            let work = cx.background_executor().spawn(async move {
                let started = Instant::now();
                let mut updated = None::<Instant>;
                run_frozen_export(&render_frozen, fonts, &cancel, &mut |progress| {
                    let now = Instant::now();
                    if updated.is_some_and(|last| now - last < Duration::from_millis(150)) {
                        return;
                    }
                    updated = Some(now);
                    let elapsed = started.elapsed().as_secs_f64();
                    let mut run = if let Some(checked) = progress.checked {
                        json!({"phase":"checking","frame":checked,"total":progress.frames,"elapsed":elapsed})
                    } else {
                        let frame = progress.frames_done;
                        let eta = (frame > 0 && frame < progress.frames).then(|| {
                            elapsed * (progress.frames - frame) as f64 / frame as f64
                        });
                        let mut run = json!({"phase":"rendering","frame":frame,"total":progress.frames,"elapsed":elapsed});
                        if let Some(eta) = eta {
                            run["eta"] = json!(eta);
                        }
                        run
                    };
                    let _ = updates.observe_export(run);
                    if let Some(id) = progress_id {
                        let queue_runtime = progress_queue_runtime.clone();
                        let fraction = progress.fraction();
                        queue_updates.submit(move |queue| {
                            queue.progress(id, fraction);
                            queue_runtime.publish(queue);
                            Ok(())
                        });
                    }
                })
            });
            let result = work.await;
            drop(running);
            if let Some(id) = queue_id {
                forget_active_export(id);
            }
            let cancelled = active.cancel.load(Ordering::Acquire) && result.is_err();
            let queued = frozen.queue.is_some();
            let completed_path = result.as_ref().ok().cloned();
            let outcome = match &result {
                Ok(path) => json!({"phase":"done","path":path.to_string_lossy()}),
                Err(_) if cancelled => json!({"phase":if queued { "idle" } else { "cancelled" }}),
                Err(error) => json!({"phase":"failed","message":error}),
            };
            if let Some(id) = queue_id {
                let queue_runtime = queue_runtime.clone();
                let status = if result.is_ok() {
                    "Done"
                } else if cancelled {
                    "Cancelled"
                } else {
                    "Failed"
                };
                let error = result.as_ref().err().cloned().unwrap_or_default();
                let _ = store
                    .run(move |queue| {
                        let result = queue.finish(id, status, error);
                        queue_runtime.publish(queue);
                        result
                    })
                    .await;
            }
            let _ = runtime.observe_export(outcome);
            let _ = editor.update(cx, |editor, cx| {
                if editor.active_export_is(&active) {
                    editor.panels.export = None;
                    if result.is_ok() {
                        editor.panels.export_completed = completed_path.clone();
                    }
                    if result.is_ok() || cancelled {
                        editor.set_export_retry(None);
                    }
                    if cancelled && !queued
                        && let Some(handle) = editor.panels.windows.remove("export")
                    {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                }
                cx.notify();
                if queued {
                    editor.render_pending_exports(runtime.clone(), cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn render_pending_exports(
        &mut self,
        runtime: Arc<Builtins>,
        cx: &mut Context<Self>,
    ) {
        if self.panels.export.is_some() {
            return;
        }
        if self.panels.export_starting {
            self.message(
                "An export is being prepared. Render Pending will be available when it starts or is cancelled.",
                cx,
            );
            return;
        }
        let (Some(template),) = (self.published.clone(),) else {
            return;
        };
        let reservation = ActiveExport::new();
        self.panels.export = Some(reservation.clone());
        cx.notify();
        let store = crate::render_queue::store(&self.profile);
        let queue_runtime = self.panels.queue_runtime.clone();
        cx.spawn(async move |editor, cx| {
            let taken = store
                .run(move |queue| {
                    let result = (|| {
                        let Some((id, record)) = queue.take_pending()? else {
                            return Ok(None);
                        };
                        match FrozenExport::restore(&record, &template, id) {
                            Ok(frozen) => Ok(Some((id, frozen))),
                            Err(error) => {
                                queue.finish(id, "Failed", error.clone())?;
                                Err(error)
                            }
                        }
                    })();
                    queue_runtime.publish(queue);
                    result
                })
                .await;
            let _ = editor.update(cx, |editor, cx| {
                if !editor.active_export_is(&reservation) {
                    return;
                }
                match taken {
                    Ok(Some((id, frozen))) if !reservation.cancel.load(Ordering::Acquire) => {
                        reservation.set_queue(id);
                        editor.start_frozen_export(runtime.clone(), frozen, cx, reservation);
                    }
                    Ok(Some((id, _))) => {
                        editor.panels.export = None;
                        let queue_runtime = editor.panels.queue_runtime.clone();
                        cx.spawn(async move |_, _| {
                            let _ = store
                                .run(move |queue| {
                                    let result = queue.finish(id, "Cancelled", String::new());
                                    queue_runtime.publish(queue);
                                    result
                                })
                                .await;
                        })
                        .detach();
                    }
                    Ok(None) => {
                        editor.panels.export = None;
                    }
                    Err(error) => {
                        editor.panels.export = None;
                        editor.message(error, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn export_queue_action(
        &mut self,
        runtime: Arc<Builtins>,
        request: u64,
        input: Value,
        cx: &mut Context<Self>,
    ) {
        let id = input["id"].as_u64().unwrap_or(0);
        let action = input["action"].as_str().unwrap_or("").to_owned();
        if action == "cancel"
            && let Some(active) = &self.panels.export
        {
            cancel_active_queue_job(active, id);
        }
        let retry = action == "retry";
        let store = crate::render_queue::store(&self.profile);
        let queue_runtime = self.panels.queue_runtime.clone();
        let reply = store.submit(move |queue| {
            let result = queue.action(id, &action);
            queue_runtime.publish(queue);
            result
        });
        cx.spawn(async move |editor, cx| {
            let result = reply
                .recv()
                .await
                .unwrap_or_else(|_| Err("Render queue worker stopped".into()));
            if retry && result.is_ok() {
                let _ = editor.update(cx, |editor, cx| {
                    editor.render_pending_exports(runtime.clone(), cx)
                });
            }
            runtime.platform_reply(request, result.map(|_| Value::Null));
        })
        .detach();
    }

    pub(super) fn reveal_queue_export(&mut self, input: Value, cx: &mut Context<Self>) {
        let id = input["id"].as_u64().unwrap_or(0);
        let store = crate::render_queue::store(&self.profile);
        cx.spawn(async move |editor, cx| {
            if let Ok(Some(path)) = store.run(move |queue| Ok(queue.completed_path(id))).await {
                let _ = editor.update(cx, |_, cx| crate::platform::linux::io(cx).reveal(&path));
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pm_kernel::project_io::{FileVersion, MediaEntry, MediaSource, MediaTable};
    use std::io::Write;

    fn captured_c24_exact_queue_record() -> Value {
        serde_json::from_str(include_str!("../fixtures/c24-linux-queue/record.json")).unwrap()
    }

    fn captured_c24_queue_record() -> Value {
        serde_json::from_str(include_str!(
            "../fixtures/c24-linux-queue/record-renderable.json"
        ))
        .unwrap()
    }

    fn captured_c24_template() -> (pm_kernel::KernelActor, Arc<Published>) {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../acceptance/data/fixtures/portable-media.pmv");
        let opened = pm_kernel::open_project(&fixture, Default::default()).unwrap();
        let actor = pm_kernel::KernelActor::spawn(Default::default());
        let kernel = actor.handle();
        kernel
            .open("c24-fixture", pm_kernel::OpenSource::File(opened))
            .wait()
            .unwrap()
            .unwrap();
        let publication = kernel.published("c24-fixture").unwrap();
        (actor, publication)
    }

    fn materialize_captured_c24_pin(record: &mut Value, directory: &Path) -> PathBuf {
        let path = directory.join("pinned-image-0");
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src/fixtures/c24-linux-queue/pinned-image-0"),
            &path,
        )
        .unwrap();
        record["media"][0]["source"]["path"]["bytes"] = json!(path.as_os_str().as_bytes());
        record["media"][0]["source"]["path"]["display"] = json!(path.to_string_lossy());
        path
    }

    #[test]
    fn exact_captured_linux_queue_fixture_keeps_its_prior_delivery_reason() {
        let mut record = captured_c24_exact_queue_record();
        let pin_dir = tempfile::tempdir().unwrap();
        materialize_captured_c24_pin(&mut record, pin_dir.path());
        let (_actor, template) = captured_c24_template();
        let frozen = FrozenExport::restore(&record, &template, 24).unwrap();
        let output = tempfile::tempdir().unwrap();
        let mut render = frozen;
        render.destination = output.path().join("c24-exact.mp4");
        let fonts = pm_render::text::host::RenderFonts::new(pm_text::host::FontBroker::new());
        let error =
            run_frozen_export(&render, fonts, &AtomicBool::new(false), &mut |_| {}).unwrap_err();
        assert_eq!(error, "Work area is not set");
    }

    // This record uses the queue format captured from the current Linux writer;
    // its renderable copy adds only the composition work area needed by mp4 delivery.
    #[test]
    #[ignore = "requires a usable GPU adapter"]
    fn current_linux_queue_fixture_restores_and_renders_offscreen() {
        let mut record = captured_c24_queue_record();
        let pin_dir = tempfile::tempdir().unwrap();
        let pinned = materialize_captured_c24_pin(&mut record, pin_dir.path());
        assert_eq!(
            std::fs::read(&pinned).unwrap(),
            std::fs::read(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("src/fixtures/c24-linux-queue/pinned-image-0")
            )
            .unwrap(),
        );
        let (_actor, template) = captured_c24_template();
        let frozen = FrozenExport::restore(&record, &template, 24).unwrap();
        assert_eq!(frozen.queue, Some(24));
        assert_eq!(
            frozen.destination,
            PathBuf::from("/tmp/powermove-c24-linux-queue-capture-output.mp4")
        );
        assert!(frozen.pin_directory.is_some());
        let output = tempfile::tempdir().unwrap();
        let mut render = frozen;
        render.destination = output.path().join("c24-fixture.mp4");
        let fonts = pm_render::text::host::RenderFonts::new(pm_text::host::FontBroker::new());
        let mut progressed = false;
        let rendered = run_frozen_export(&render, fonts, &AtomicBool::new(false), &mut |_| {
            progressed = true
        })
        .unwrap_or_else(|error| panic!("captured Linux queue render failed: {error}"));
        assert_eq!(rendered, output.path().join("c24-fixture.mp4"));
        assert!(progressed);
        assert!(std::fs::metadata(rendered).unwrap().len() > 0);
    }

    fn preflight_snapshot(layer: &str) -> pm_kernel::Snapshot {
        let project = pm_model::json::parse(&format!(
            r##"{{"id":"P","name":"Film","compId":"main","w":64,"h":64,"fps":30,"dur":10,"work":[0,10],"layers":[{layer}],"assets":{{}}}}"##
        ))
        .unwrap();
        pm_kernel::DocumentStore::new_untitled(project).snapshot()
    }

    #[test]
    fn portable_export_preserves_the_source_projects_extension_bundle() {
        use pm_kernel::project_io::{OpenOptions, SaveTarget, open_project};
        let dir = tempfile::tempdir().unwrap();
        let manifest = pm_model::json::parse(
            r#"{"version":1,"entries":[{"id":"toy","name":"Toy","version":"1.0","author":"Example","source":"store","storeId":"store-toy","hash":null,"bytes":0,"items":[],"status":"unavailable"}]}"#,
        )
        .unwrap();
        let files = pm_model::json::parse(r#"{"toy":{"manifest.json":"e30="}}"#).unwrap();
        let project = pm_model::json::parse(
            r##"{"id":"P","name":"Film","compId":"main","w":64,"h":64,"fps":30,"dur":10,"work":[0,10],"layers":[],"assets":{}}"##,
        )
        .unwrap();
        let mut authoring = pm_kernel::DocumentStore::new_untitled(project);
        let authored = dir.path().join("authored.pmv");
        let mut plan = authoring
            .prepare_save(
                SaveTarget::SaveAs {
                    path: authored.clone(),
                    replace: true,
                },
                pm_kernel::project_io::SaveOptions::default(),
            )
            .unwrap();
        plan.set_export_extension_bundle(Some(manifest.clone()), Some(files.clone()));
        authoring.finish_save(plan.run().unwrap()).unwrap();

        // Opening the way a Linux session does, the snapshot carries the records.
        let opened = open_project(&authored, OpenOptions::default()).unwrap();
        let snapshot = pm_kernel::DocumentStore::open(opened).snapshot();
        assert!(!snapshot.extension_bundle.is_empty());

        // A portable copy keeps them instead of dropping them with the envelope.
        let copy = dir.path().join("copy.pmv");
        portable_staged(
            &snapshot,
            &Default::default(),
            &copy,
            true,
            &AtomicBool::new(false),
        )
        .unwrap();
        let reopened = open_project(&copy, OpenOptions::default()).unwrap();
        assert_eq!(
            reopened.file.envelope.extra.get("extensions/manifest"),
            Some(&manifest)
        );
        assert_eq!(
            reopened.file.envelope.extra.get("extensions/files"),
            Some(&files)
        );
    }

    // Immediate and queued exports both enter through this preflight; frozen
    // retries pass through it again inside run_frozen_export.
    #[test]
    fn delivery_preflight_refuses_extension_rendering_and_allows_the_rest() {
        let with_extension = preflight_snapshot(
            r##"{"id":"A","type":"shape","from":0,"dur":10,"fx":[{"type":"toy.effect","on":true,"p":{}}],"d":{}}"##,
        );
        let options = Options::new(64, 64, 30.);
        let refusal = rendered_delivery_preflight(&with_extension, &options).unwrap_err();
        assert!(refusal.contains("toy.effect"), "{refusal}");
        assert!(refusal.contains("extension behavior"), "{refusal}");
        assert!(refusal.contains("preserved"), "{refusal}");

        // A portable copy renders no frames: inert data is exported, never refused.
        let mut portable = Options::new(64, 64, 30.);
        portable.format = Format::Json;
        assert!(rendered_delivery_preflight(&with_extension, &portable).is_ok());

        // The renderer's capability check is composition-wide: it routes a
        // layer's enabled effects wherever the layer sits. So an extension
        // reference outside the render range must refuse too — preflighting
        // it through would only move the failure inside the render worker.
        let outside = preflight_snapshot(
            r##"{"id":"A","type":"shape","from":20,"dur":2,"fx":[{"type":"toy.effect","on":true,"p":{}}],"d":{}}"##,
        );
        let refusal = rendered_delivery_preflight(&outside, &options).unwrap_err();
        assert!(refusal.contains("toy.effect"), "{refusal}");

        // No extension reference, no refusal.
        let clean = preflight_snapshot(
            r##"{"id":"A","type":"shape","from":0,"dur":10,"fx":[{"type":"blur","on":true,"p":{}}],"d":{}}"##,
        );
        assert!(rendered_delivery_preflight(&clean, &options).is_ok());
    }

    #[test]
    fn overwrite_question_names_every_existing_output() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("Film.mp4");
        let captions = dir.path().join("Film.srt");
        std::fs::write(&video, b"video").unwrap();
        std::fs::write(&captions, b"captions").unwrap();
        let existing = [video.clone(), captions.clone()];
        let (title, detail) = replace_question_copy(&existing);
        assert_eq!(title, "Replace 2 files?");
        assert!(detail.contains("“Film.mp4”"));
        assert!(detail.contains("“Film.srt”"));
        assert!(detail.contains("export archive"));
    }

    #[test]
    fn existing_output_detection_covers_files_and_sequence_folders() {
        let dir = tempfile::tempdir().unwrap();
        assert!(existing_outputs(&dir.path().join("new.mp4")).is_empty());
        let file = dir.path().join("Film.mp4");
        std::fs::write(&file, b"video").unwrap();
        assert_eq!(existing_outputs(&file), vec![file]);
        let sequence = dir.path().join("Frames.png");
        std::fs::create_dir(&sequence).unwrap();
        assert_eq!(existing_outputs(&sequence), vec![sequence]);
    }

    #[test]
    fn an_uncommitted_output_removes_its_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("clip.mp4");
        let temporary;
        {
            let output = AtomicOutput::new(&destination, Overwrite::Fail, None).unwrap();
            temporary = output.temp_path().to_path_buf();
            std::fs::write(&temporary, b"partial").unwrap();
            assert!(temporary.exists());
        }
        assert!(!temporary.exists());
        assert!(!destination.exists());
    }

    #[test]
    fn portable_project_export_writes_a_pmv() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../acceptance/data/fixtures/portable-media.pmv");
        let opened = pm_kernel::open_project(&fixture, Default::default()).unwrap();
        let store = pm_kernel::DocumentStore::open(opened);
        let snapshot = store.snapshot();
        let media = engine::Media::resolve(&snapshot, store.media().clone()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("portable.pmv");
        let written = portable_staged(
            &snapshot,
            &media.paths.paths,
            &destination,
            false,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(written, destination);
        let bytes = std::fs::read(destination).unwrap();
        assert_eq!(&bytes[..5], b"PMV4\n");
        assert!(bytes.len() > 5);
    }

    #[test]
    fn queued_memory_media_round_trips() {
        let mut table = MediaTable::default();
        table.insert(MediaEntry {
            id: "asset".into(),
            media_type: "image/png".into(),
            revision: "revision".into(),
            source: MediaSource::Memory(Arc::from(&b"png bytes"[..])),
        });
        let record = media_entries_record(&table).unwrap();
        let restored = restore_media_entries(&record).unwrap();
        let entry = restored.get("asset").unwrap();
        assert_eq!(entry.length(), 9);
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("copy");
        entry.copy_to(&copy).unwrap();
        assert_eq!(std::fs::read(copy).unwrap(), b"png bytes");
    }

    #[test]
    fn fixed_destination_makes_relative_paths_absolute_and_extends_names() {
        let path = fixed_destination(Path::new("clip").to_path_buf(), Format::Mp4);
        assert!(path.is_absolute());
        assert_eq!(path.extension().and_then(|ext| ext.to_str()), Some("mp4"));
        let path = fixed_destination(Path::new("clip.MP4").to_path_buf(), Format::Mp4);
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("clip.MP4")
        );
    }

    #[test]
    fn queued_embedded_media_round_trips_while_the_project_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project.pmv");
        let mut file = std::fs::File::create(&project).unwrap();
        file.write_all(b"0123456789media bytes").unwrap();
        file.sync_all().unwrap();
        drop(file);
        let version = FileVersion::read(&project).unwrap().unwrap();
        let mut table = MediaTable::default();
        table.insert(MediaEntry {
            id: "asset".into(),
            media_type: "video/mp4".into(),
            revision: "revision".into(),
            source: MediaSource::Embedded {
                file: Arc::new(version),
                offset: 10,
                length: 11,
                sha256: None,
            },
        });
        let record = media_entries_record(&table).unwrap();
        let restored = restore_media_entries(&record).unwrap();
        let copy = dir.path().join("copy");
        restored.get("asset").unwrap().copy_to(&copy).unwrap();
        assert_eq!(std::fs::read(copy).unwrap(), b"media bytes");
    }

    #[test]
    fn export_media_stays_original_by_default_and_draft_substitution_records_originals() {
        let original = PathBuf::from("original.mov");
        let proxy = PathBuf::from("proxy.mov");
        let media = pm_export::render::MediaPaths {
            paths: std::collections::BTreeMap::from([("asset".to_owned(), original.clone())]),
            ..Default::default()
        };
        let proxies = std::collections::BTreeMap::from([("asset".to_owned(), proxy.clone())]);

        let normal = render_media_paths(&media, &proxies, false);
        assert_eq!(normal, media);
        assert_eq!(normal.paths["asset"], original);

        let draft = render_media_paths(&media, &proxies, true);
        assert_eq!(draft.paths["asset"], proxy);
        assert_eq!(draft.originals["asset"], original);

        let resolved_original = PathBuf::from("resolved-original.mov");
        let mut converted = media.clone();
        converted
            .originals
            .insert("asset".into(), resolved_original.clone());
        let draft = render_media_paths(&converted, &proxies, true);
        assert_eq!(
            draft.originals["asset"], resolved_original,
            "an already materialized original remains authoritative"
        );
    }

    #[test]
    fn queued_proxy_media_is_pinned_with_the_job() {
        let dir = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir().unwrap();
        let linked = dir.path().join("linked.mov");
        std::fs::write(&linked, b"original bytes").unwrap();
        let proxy = dir.path().join("proxy.mov");
        std::fs::write(&proxy, b"proxy bytes").unwrap();
        let mut table = MediaTable::default();
        table.insert(MediaEntry {
            id: "linked".into(),
            media_type: "video/mp4".into(),
            revision: "revision".into(),
            source: MediaSource::File {
                path: linked.clone(),
                length: 14,
                sha256: None,
            },
        });
        let document = pm_model::Document::new(
            Some(
                pm_model::json::parse(r#"{"assets":{"linked":{}},"layers":[],"w":1,"h":1}"#)
                    .unwrap(),
            ),
            0,
        );
        let proxies = std::collections::BTreeMap::from([("linked".to_owned(), proxy.clone())]);
        let (_pinned, pinned_proxies, pin_directory) =
            pin_media_entries(&table, &document, profile.path(), &proxies).unwrap();
        assert!(pin_directory.is_some());
        let pinned_proxy = pinned_proxies.get("linked").expect("the proxy was pinned");
        assert_eq!(std::fs::read(pinned_proxy).unwrap(), b"proxy bytes");
        assert_ne!(pinned_proxy, &proxy);
        assert_eq!(
            pinned_proxy.extension().and_then(|ext| ext.to_str()),
            Some("mov")
        );
    }

    #[test]
    fn draft_pinning_tolerates_an_offline_original_but_plain_export_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir().unwrap();
        let missing = dir.path().join("offline.mov");
        let proxy = dir.path().join("proxy.mov");
        std::fs::write(&proxy, b"proxy bytes").unwrap();
        let mut table = MediaTable::default();
        table.insert(MediaEntry {
            id: "offline".into(),
            media_type: "video/mp4".into(),
            revision: "revision".into(),
            source: MediaSource::File {
                path: missing.clone(),
                length: 14,
                sha256: None,
            },
        });
        let document = pm_model::Document::new(
            Some(
                pm_model::json::parse(r#"{"assets":{"offline":{}},"layers":[],"w":1,"h":1}"#)
                    .unwrap(),
            ),
            0,
        );

        let no_proxies = std::collections::BTreeMap::new();
        assert!(
            pin_media_entries(&table, &document, profile.path(), &no_proxies).is_err(),
            "an unreadable original fails a job with nothing to play instead"
        );

        let proxies = std::collections::BTreeMap::from([("offline".to_owned(), proxy.clone())]);
        let (pinned, pinned_proxies, _) =
            pin_media_entries(&table, &document, profile.path(), &proxies)
                .expect("the draft job queues on its proxy");
        let entry = pinned
            .get("offline")
            .expect("the entry survives for interpretation");
        match &entry.source {
            MediaSource::File { path, .. } => assert_eq!(path, &missing),
            _ => panic!("the original source record is kept"),
        }
        assert_eq!(
            std::fs::read(pinned_proxies.get("offline").unwrap()).unwrap(),
            b"proxy bytes"
        );
    }

    #[test]
    fn queued_media_is_pinned_before_the_job_is_frozen() {
        let dir = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir().unwrap();
        let project = dir.path().join("project.pmv");
        let mut file = std::fs::File::create(&project).unwrap();
        file.write_all(b"0123456789embedded bytes").unwrap();
        file.sync_all().unwrap();
        drop(file);
        let linked = dir.path().join("linked media.bin");
        std::fs::write(&linked, b"linked bytes").unwrap();
        let version = FileVersion::read(&project).unwrap().unwrap();
        let mut table = MediaTable::default();
        table.insert(MediaEntry {
            id: "embedded".into(),
            media_type: "video/mp4".into(),
            revision: "revision".into(),
            source: MediaSource::Embedded {
                file: Arc::new(version),
                offset: 10,
                length: 14,
                sha256: None,
            },
        });
        table.insert(MediaEntry {
            id: "linked".into(),
            media_type: "video/mp4".into(),
            revision: "revision".into(),
            source: MediaSource::File {
                path: linked.clone(),
                length: 12,
                sha256: None,
            },
        });
        let document = pm_model::Document::new(
            Some(
                pm_model::json::parse(
                    r#"{"assets":{"embedded":{},"linked":{}},"layers":[],"w":1,"h":1}"#,
                )
                .unwrap(),
            ),
            0,
        );
        let (pinned, _, pin_directory) =
            pin_media_entries(&table, &document, profile.path(), &Default::default()).unwrap();
        assert!(pin_directory.is_some());
        std::fs::rename(&project, dir.path().join("saved elsewhere.pmv")).unwrap();
        std::fs::remove_file(&linked).unwrap();
        let restored = restore_media_entries(&media_entries_record(&pinned).unwrap()).unwrap();
        let embedded_copy = dir.path().join("embedded copy");
        restored
            .get("embedded")
            .unwrap()
            .copy_to(&embedded_copy)
            .unwrap();
        assert_eq!(std::fs::read(embedded_copy).unwrap(), b"embedded bytes");
        let linked_copy = dir.path().join("linked copy");
        restored
            .get("linked")
            .unwrap()
            .copy_to(&linked_copy)
            .unwrap();
        assert_eq!(std::fs::read(linked_copy).unwrap(), b"linked bytes");
    }

    #[test]
    fn queued_image_sequence_pins_its_frames_and_repoints_the_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir().unwrap();
        let frames = dir.path().join("frames");
        std::fs::create_dir(&frames).unwrap();
        std::fs::write(frames.join("frame_0001.png"), b"first original").unwrap();
        std::fs::write(frames.join("frame_0002.png"), b"second original").unwrap();
        let sequence = pm_media::image::sequence::Manifest {
            powermove_image_sequence: 1,
            dir: frames.clone(),
            prefix: "frame_".into(),
            suffix: ".png".into(),
            padding: 4,
            first: 1,
            last: 2,
            rate: [24, 1],
        };
        let original_manifest = dir.path().join("sequence.json");
        std::fs::write(&original_manifest, sequence.to_bytes()).unwrap();
        let mut table = MediaTable::default();
        table.insert(MediaEntry {
            id: "sequence".into(),
            media_type: "video/mp4".into(),
            revision: "revision".into(),
            source: MediaSource::File {
                length: std::fs::metadata(&original_manifest).unwrap().len(),
                path: original_manifest,
                sha256: None,
            },
        });
        let document = pm_model::Document::new(
            Some(
                pm_model::json::parse(r#"{"assets":{"sequence":{}},"layers":[],"w":1,"h":1}"#)
                    .unwrap(),
            ),
            0,
        );
        let (pinned, _, pin_directory) =
            pin_media_entries(&table, &document, profile.path(), &Default::default()).unwrap();
        std::fs::write(frames.join("frame_0001.png"), b"replacement").unwrap();
        std::fs::remove_dir_all(&frames).unwrap();

        let MediaSource::File { path, .. } = &pinned.get("sequence").unwrap().source else {
            panic!("sequence manifest was not pinned as a file");
        };
        let pinned_sequence = pm_media::image::sequence::Manifest::read(path)
            .unwrap()
            .expect("pinned sequence manifest");
        let pin_directory = pin_directory.expect("sequence pin directory");
        assert!(pinned_sequence.dir.starts_with(&pin_directory));
        assert_eq!(
            std::fs::read(pinned_sequence.file(1)).unwrap(),
            b"first original"
        );
        assert_eq!(
            std::fs::read(pinned_sequence.file(2)).unwrap(),
            b"second original"
        );
    }

    #[test]
    fn queued_memory_image_sequence_pins_frames_and_keeps_the_original_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir().unwrap();
        let frames = dir.path().join("frames");
        std::fs::create_dir(&frames).unwrap();
        std::fs::write(frames.join("frame_0001.png"), b"first original").unwrap();
        std::fs::write(frames.join("frame_0002.png"), b"second original").unwrap();
        let sequence = pm_media::image::sequence::Manifest {
            powermove_image_sequence: 1,
            dir: frames.clone(),
            prefix: "frame_".into(),
            suffix: ".png".into(),
            padding: 4,
            first: 1,
            last: 2,
            rate: [24, 1],
        };
        let mut table = MediaTable::default();
        table.insert(MediaEntry {
            id: "sequence".into(),
            media_type: "video/mp4".into(),
            revision: "revision".into(),
            source: MediaSource::Memory(Arc::from(sequence.to_bytes().into_boxed_slice())),
        });
        let document = pm_model::Document::new(
            Some(
                pm_model::json::parse(r#"{"assets":{"sequence":{}},"layers":[],"w":1,"h":1}"#)
                    .unwrap(),
            ),
            0,
        );
        let (pinned, _, pin_directory) =
            pin_media_entries(&table, &document, profile.path(), &Default::default()).unwrap();
        std::fs::remove_dir_all(&frames).unwrap();

        let pin_directory = pin_directory.expect("sequence pin directory");
        let MediaSource::File { path, .. } = &pinned.get("sequence").unwrap().source else {
            panic!("sequence manifest was not pinned as a file");
        };
        let pinned_sequence = pm_media::image::sequence::Manifest::read(path)
            .unwrap()
            .expect("pinned sequence manifest");
        assert!(pinned_sequence.dir.starts_with(&pin_directory));
        assert_eq!(
            std::fs::read(pinned_sequence.file(1)).unwrap(),
            b"first original"
        );

        let portable = portable_originals(&std::collections::BTreeMap::from([(
            "sequence".to_owned(),
            path.clone(),
        )]));
        let packaged = pm_media::image::sequence::Manifest::read(&portable["sequence"])
            .unwrap()
            .expect("portable sequence manifest");
        assert_eq!(packaged.dir, frames);
        assert!(!packaged.dir.starts_with(&pin_directory));
    }

    #[test]
    fn cancelling_a_pending_queue_row_does_not_cancel_the_active_job() {
        let active = ActiveExport::new();
        assert!(!cancel_active_queue_job(&active, 7));
        assert!(!active.cancel.load(Ordering::Acquire));
        active.queue.set(7).unwrap();
        assert!(!cancel_active_queue_job(&active, 8));
        assert!(!active.cancel.load(Ordering::Acquire));
        assert!(cancel_active_queue_job(&active, 7));
        assert!(active.cancel.load(Ordering::Acquire));
    }

    #[test]
    fn queued_paths_round_trip_non_utf8_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let name = OsString::from_vec(b"export-\xff.pmv".to_vec());
        let path = dir.path().join(name);
        let bytes = path_bytes_value(&path);
        let display = json!(path.to_string_lossy());
        assert_eq!(path_from_bytes(&bytes, &display).unwrap(), path);

        let mut table = MediaTable::default();
        table.insert(MediaEntry {
            id: "asset".into(),
            media_type: "video/mp4".into(),
            revision: "revision".into(),
            source: MediaSource::File {
                path: path.clone(),
                length: 0,
                sha256: None,
            },
        });
        let restored = restore_media_entries(&media_entries_record(&table).unwrap()).unwrap();
        match &restored.get("asset").unwrap().source {
            MediaSource::File { path: restored, .. } => assert_eq!(*restored, path),
            _ => panic!("file media did not round-trip"),
        }
    }

    #[test]
    fn portable_cancelled_before_publish_leaves_no_output() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../acceptance/data/fixtures/portable-media.pmv");
        let opened = pm_kernel::open_project(&fixture, Default::default()).unwrap();
        let store = pm_kernel::DocumentStore::open(opened);
        let snapshot = store.snapshot();
        let media = engine::Media::resolve(&snapshot, store.media().clone()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("cancelled.pmv");
        let cancel = Arc::new(AtomicBool::new(false));
        let hook_cancel = cancel.clone();
        let mut options = pm_kernel::project_io::SaveOptions::default();
        options.hooks.step = Some(Arc::new(move |step, _| {
            if step == "install" || step == "exchanged" {
                hook_cancel.store(true, Ordering::Release);
            }
        }));
        let result = portable_staged_with_options(
            &snapshot,
            &media.paths.paths,
            &destination,
            false,
            &cancel,
            options,
        );
        assert_eq!(result.unwrap_err(), "cancelled");
        assert!(!destination.exists());
        assert!(!std::fs::read_dir(dir.path()).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".partial")
        }));
    }
}
