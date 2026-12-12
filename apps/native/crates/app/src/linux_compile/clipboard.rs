//! Structured Linux clipboard integration for the compile-shell controller.
//! Layer and keyframe payloads travel as clipboard-string metadata so another
//! Powermove process can paste them; the rich value is kept in memory only for
//! the exact write this process still owns.
use crate::platform::PlatformIo;
use crate::session::Controller;
use gpui::{Context, FutureExt, prelude::*};
use pm_kernel::{Caller, Request};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Default)]
enum LinuxClipboard {
    #[default]
    Empty,
    Layers(Arc<crate::layer_commands::CopiedLayers>),
    Keys(Vec<pm_panel_timeline::ClipboardTrack>),
}

const LAYERS_CLIPBOARD_METADATA: &str = pm_shell::linux::LAYERS_CLIPBOARD_METADATA;
const KEYS_CLIPBOARD_METADATA: &str = pm_shell::linux::KEYS_CLIPBOARD_METADATA;
const CLIPBOARD_AVAILABILITY_REFRESH: Duration = Duration::from_millis(100);
const CLIPBOARD_AVAILABILITY_TIMEOUT: Duration = Duration::from_secs(5);
const COMMAND_CANCELLED: &str = "The project changed, so the paste was cancelled.";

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

enum ClipboardPaste {
    Layers(Arc<crate::layer_commands::CopiedLayers>),
    Keys(Vec<pm_panel_timeline::ClipboardTrack>),
    Media(crate::platform::PastedMedia),
    Svg(String),
    Figma(String, Option<Vec<u8>>),
}

fn external_paste(item: gpui::ClipboardItem) -> Option<ClipboardPaste> {
    use crate::platform::{ClipboardMedia, PastedMedia};
    if let Some(html) = item.entries().iter().find_map(|entry| match entry {
        gpui::ClipboardEntry::String(text) => {
            let html = text
                .metadata
                .as_deref()
                .and_then(|metadata| metadata.strip_prefix(pm_shell::linux::HTML_METADATA))
                .unwrap_or(&text.text);
            (html.contains("(figma)") && html.contains("(/figma)")).then_some(html)
        }
        _ => None,
    }) {
        let png = item.entries().iter().find_map(|entry| match entry {
            gpui::ClipboardEntry::Image(image) if image.format == gpui::ImageFormat::Png => {
                Some(image.bytes.clone())
            }
            _ => None,
        });
        return Some(ClipboardPaste::Figma(html.to_owned(), png));
    }
    let paths = match crate::platform::linux::clipboard_media(item)? {
        ClipboardMedia::Files(paths) => paths,
        ClipboardMedia::Text(text) => crate::platform::clipboard_file_urls(&text)
            .or_else(|| crate::media::agent_pasted_path(&text).map(|path| vec![path]))?,
        ClipboardMedia::Image { data, png } => {
            return Some(ClipboardPaste::Media(PastedMedia::Image { data, png }));
        }
        ClipboardMedia::Svg(text) => return Some(ClipboardPaste::Svg(text)),
    };
    crate::media_import::pasted_files_hold_media(&paths)
        .then_some(ClipboardPaste::Media(PastedMedia::Files(paths)))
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
        let structured = executor
            .spawn(async move {
                item.is_some_and(|item| {
                    clipboard_metadata(&item)
                        .and_then(structured_clipboard_payload)
                        .is_some()
                        || external_paste(item).is_some()
                })
            })
            .await;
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

/// The last probe answer, without starting platform clipboard I/O. Menu state
/// asks this every frame; `paste_clipboard_available` starts the probe when a
/// command is actually offered.
pub(crate) fn cached_paste_available() -> bool {
    CLIPBOARD_AVAILABILITY
        .lock()
        .map(|cache| cache.structured)
        .unwrap_or(false)
}

pub(crate) fn copy_key_tracks(keys: Vec<pm_panel_timeline::ClipboardTrack>, cx: &gpui::App) {
    let metadata = crate::layer_commands::encode_keys_clipboard(&keys)
        .map(|payload| keys_clipboard_metadata(&payload))
        .unwrap_or_else(|_| KEYS_CLIPBOARD_METADATA.to_owned());
    crate::layer_commands::set_clipboard(crate::layer_commands::Clipboard::Keys(keys.clone()));
    write_powermove_clipboard(
        cx,
        "Powermove keyframes".into(),
        &metadata,
        LinuxClipboard::Keys(keys),
    );
}

fn layer_plan_request(
    plan: &crate::layer_commands::Plan,
    published: &pm_kernel::Published,
) -> Option<Request> {
    if let Some(call) = crate::layer_commands::transaction(plan, Some(published.revision())) {
        return Some(Request::new(Caller::native(), call).with_document(published.snapshot.doc_id));
    }
    let ids = plan.select.clone()?;
    let call: pm_kernel::Call =
        pm_kernel::SelectionCall::User(Box::new(pm_kernel::SelectionCall::Layers {
            ids,
            add: false,
        }))
        .into();
    Some(Request::new(Caller::native(), call).with_document(published.snapshot.doc_id))
}

impl Controller {
    /// Copy the timeline's selected keys when it has any, otherwise the
    /// selected layers. Layer copies use the shared capture, including nested
    /// compositions and media references, and the system clipboard's string
    /// metadata carries that payload for another Powermove process.
    pub(crate) fn compile_copy_selection(
        &mut self,
        cut: bool,
        pressed: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(published) = self.published.clone() else {
            return false;
        };
        if pressed.is_none()
            && let Some(timeline) = self.builtins.timeline.clone()
        {
            let keys = timeline.read(cx).copied_keys();
            if !keys.is_empty() {
                copy_key_tracks(keys, cx);
                self.message = if cut {
                    "Cut keyframes"
                } else {
                    "Copied keyframes"
                }
                .into();
                if cut {
                    let time = self.time();
                    timeline.update(cx, |timeline, cx| {
                        timeline.command("delete", time, None, false, cx)
                    });
                }
                cx.notify();
                return true;
            }
        }
        let Some((copied, captured_ids)) =
            crate::layer_commands::copy_layers(&published, pressed, cut, &self.media.originals)
        else {
            return false;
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
        crate::layer_commands::set_clipboard(crate::layer_commands::Clipboard::Layers(
            copied.clone(),
        ));
        write_powermove_clipboard(cx, text, &metadata, LinuxClipboard::Layers(copied));
        self.message = if cut { "Cut layers" } else { "Copied layers" }.into();
        if cut && !captured_ids.is_empty() {
            let time = self.time();
            self.run_layer_plan(
                crate::layer_commands::Plan {
                    label: "Cut".into(),
                    commands: vec![
                        pm_kernel::LayerCommand::DeleteAt {
                            layer_ids: captured_ids,
                            time,
                        }
                        .into(),
                    ],
                    select: Some(Vec::new()),
                    count_keys: None,
                },
                cx,
            );
        }
        cx.notify();
        true
    }

    fn paste_copied_layers(
        &mut self,
        copied: Arc<crate::layer_commands::CopiedLayers>,
        cx: &mut Context<Self>,
    ) {
        let Some(published) = self.published.clone() else {
            return;
        };
        if self.paste_shape_as_morph(&copied.layers, cx) {
            return;
        }
        let Some(plan) = copied.paste(&published, self.time()) else {
            return;
        };
        let Some(request) = layer_plan_request(&plan, &published) else {
            return;
        };
        self.compile_kernel_request(request, cx);
    }

    /// Paste the process-local payload only while this process still owns the
    /// exact write that carried it. Otherwise read the system clipboard through
    /// the async platform contract and decode a layer payload from its string
    /// metadata off the UI thread, so another Powermove process can paste here.
    pub(crate) fn compile_paste_clipboard(&mut self, cx: &mut Context<Self>) -> bool {
        if self.published.is_none() {
            return false;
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
                if let Some(timeline) = self.builtins.timeline.clone() {
                    let time = self.time();
                    timeline.update(cx, |timeline, cx| timeline.paste_keys(tracks, time, cx));
                }
                return true;
            }
            LinuxClipboard::Layers(copied) => {
                self.paste_copied_layers(copied, cx);
                return true;
            }
            LinuxClipboard::Empty => {}
        }

        let Some(published) = self.published.clone() else {
            return false;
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
                .map(|(kind, payload)| (kind, payload.to_string()));
            let copied = if let Some((kind, payload)) = payload {
                cx.background_executor()
                    .spawn(async move {
                        match kind {
                            StructuredClipboardKind::Layers => {
                                crate::layer_commands::decode_layers_clipboard(&payload)
                                    .ok()
                                    .map(|copied| ClipboardPaste::Layers(Arc::new(copied)))
                            }
                            StructuredClipboardKind::Keys => {
                                crate::layer_commands::decode_keys_clipboard(&payload)
                                    .ok()
                                    .map(ClipboardPaste::Keys)
                            }
                        }
                    })
                    .await
            } else {
                executor
                    .spawn(async move { item.and_then(external_paste) })
                    .await
            };
            let _ = this.update(cx, |controller, cx| {
                let current = controller
                    .published
                    .as_ref()
                    .map(|published| (published.snapshot.doc_id, published.snapshot.open_comp()));
                if current != Some((target_document, target_comp))
                    || cx.clipboard_write_generation() != read_generation
                {
                    controller.message = COMMAND_CANCELLED.into();
                    cx.notify();
                    return;
                }
                match copied {
                    Some(ClipboardPaste::Layers(copied)) => {
                        controller.paste_copied_layers(copied, cx);
                    }
                    Some(ClipboardPaste::Keys(tracks)) => {
                        if let Some(timeline) = controller.builtins.timeline.clone() {
                            let time = controller.time();
                            timeline
                                .update(cx, |timeline, cx| timeline.paste_keys(tracks, time, cx));
                        }
                    }
                    Some(ClipboardPaste::Media(media)) => {
                        controller.paste_pasted(media, cx);
                    }
                    Some(ClipboardPaste::Svg(text)) => {
                        controller.paste_svg(text, cx);
                    }
                    Some(ClipboardPaste::Figma(html, png)) => {
                        controller.paste_figma_html(html, png, cx);
                    }
                    None => {
                        controller
                            .note("The clipboard has no supported layers or media.".into(), cx);
                    }
                }
            });
        })
        .detach();
        true
    }

    pub(crate) fn compile_paste_available(&self, cx: &gpui::App) -> bool {
        self.published.is_some() && paste_clipboard_available(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_envelope_detection_is_bounded_and_kind_specific() {
        let payload = r#"{"format":"powermove-linux-clipboard","version":1,"kind":"layers","payload":{"layers":[]}}"#;
        let metadata = layers_clipboard_metadata(&payload);
        assert_eq!(
            structured_clipboard_payload(&metadata),
            Some((StructuredClipboardKind::Layers, payload))
        );
        assert!(potential_clipboard_envelope(&payload, "keyframes").is_none());
        assert!(potential_clipboard_envelope("{}", "layers").is_none());
    }

    #[test]
    fn external_paste_distinguishes_artwork_files_and_ordinary_prose() {
        let paste = |s: &str| external_paste(gpui::ClipboardItem::new_string(s.into()));
        assert!(matches!(
            paste("<svg xmlns='http://www.w3.org/2000/svg'/>"),
            Some(ClipboardPaste::Svg(_))
        ));
        assert!(matches!(
            paste("<!--(figma)abc(/figma)-->"),
            Some(ClipboardPaste::Figma(_, None))
        ));
        assert!(
            matches!(paste("file:///tmp/one%20photo.png\r\nfile:///tmp/two.png"),
                Some(ClipboardPaste::Media(crate::platform::PastedMedia::Files(paths)))
                if paths == [std::path::Path::new("/tmp/one photo.png"), std::path::Path::new("/tmp/two.png")]
            )
        );
        let rich = gpui::ClipboardItem::new_string_with_metadata(
            "selection".into(),
            "text/html\n<!--(figma)abc(/figma)-->".into(),
        );
        assert!(matches!(
            external_paste(rich),
            Some(ClipboardPaste::Figma(_, None))
        ));
        assert!(paste("look at file:///tmp/image.png").is_none());
        assert!(paste("https://example.org/image.png").is_none());
    }

    #[test]
    fn in_memory_payload_requires_the_same_owned_generation() {
        let stored = LinuxClipboard::Keys(Vec::new());
        assert!(matches!(
            current_clipboard_payload(stored.clone(), true, 7, 7),
            LinuxClipboard::Keys(_)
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
}
