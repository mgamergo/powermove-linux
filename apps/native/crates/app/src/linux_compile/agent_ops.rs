//! Linux compile-controller host operations for the shared Agent panel.
//! Consent, deletion and attachment admission stay in pm-builtins; this file
//! owns only the Linux pickers, alerts and desktop-open validation.
use crate::platform::{OpenOutcome, PickKind, PlatformIo};
use crate::seams::alert::{Alert, AlertHost, Button};
use crate::seams::window::WindowRef;
use crate::session::Controller;
use gpui::{AppContext, Context};
use pm_builtins::Builtins;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

fn report(controller: &mut Controller, message: String, cx: &mut Context<Controller>) {
    controller.message = format!("Agent: {message}");
    cx.notify();
}

/// The Agent panel's attachment records: images as data URLs, UTF-8 text as
/// content, other bytes as base64; at most six files, each at most 20 MB.
fn attachment_records(paths: &[PathBuf]) -> Result<Vec<Value>, String> {
    use base64::Engine;
    const LIMIT: u64 = 20 * 1024 * 1024;
    if paths.len() > 6 {
        return Err("A message can carry six attachments.".into());
    }
    let mut records = vec![];
    for path in paths {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Attachment".into());
        let size = std::fs::metadata(path)
            .map_err(|e| format!("“{name}” can’t be read: {e}"))?
            .len();
        if size > LIMIT {
            return Err(format!("“{name}” is larger than 20 MB, too large to attach."));
        }
        let bytes = std::fs::read(path).map_err(|e| format!("“{name}” can’t be read: {e}"))?;
        let extension = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let image = match extension.as_str() {
            "png" => Some("image/png"),
            "jpg" | "jpeg" => Some("image/jpeg"),
            "gif" => Some("image/gif"),
            "webp" => Some("image/webp"),
            "heic" => Some("image/heic"),
            "svg" => Some("image/svg+xml"),
            _ => None,
        };
        let mut record = json!({"id":pm_kernel::new_id("attachment"),"name":name,"size":size});
        let encoded = || base64::engine::general_purpose::STANDARD.encode(&bytes);
        match (image, std::str::from_utf8(&bytes)) {
            (Some(mime), _) => {
                record["type"] = mime.into();
                record["dataUrl"] = format!("data:{mime};base64,{}", encoded()).into();
            }
            (None, Ok(text)) => {
                record["type"] = "text/plain".into();
                record["content"] = text.into();
            }
            (None, Err(_)) => {
                record["type"] = "application/octet-stream".into();
                record["dataBase64"] = encoded().into();
            }
        }
        let kind = if image.is_some() {
            "image"
        } else if matches!(extension.as_str(), "mov" | "mp4" | "webm" | "m4v") {
            "video"
        } else if matches!(extension.as_str(), "wav" | "mp3" | "m4a" | "aiff" | "flac") {
            "audio"
        } else {
            "document"
        };
        let mime = match extension.as_str() {
            "mov" => Some("video/quicktime"),
            "mp4" | "m4v" => Some("video/mp4"),
            "webm" => Some("video/webm"),
            "mp3" => Some("audio/mpeg"),
            "wav" => Some("audio/wav"),
            "m4a" => Some("audio/mp4"),
            "aiff" => Some("audio/aiff"),
            "flac" => Some("audio/flac"),
            "pdf" => Some("application/pdf"),
            _ => None,
        };
        if let Some(mime) = mime {
            record["type"] = mime.into();
        }
        if kind == "audio" || kind == "video" {
            if let Some(us) = pm_media::probe::probe(path)
                .ok()
                .and_then(|p| p.probe.duration_us)
            {
                let seconds = us.max(0) / 1_000_000;
                record["duration"] = format!("{}:{:02}", seconds / 60, seconds % 60).into();
            }
        }
        records.push(record);
    }
    Ok(records)
}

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
fn media_document(path: &Path) -> Result<PathBuf, &'static str> {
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
    let media = matches!(
        extension.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "svg" | "mp4"
            | "mov" | "m4v" | "webm" | "mkv" | "wav" | "mp3" | "m4a" | "aac" | "flac" | "ogg"
    );
    (media && media_content_matches(&resolved, &extension))
        .then_some(resolved)
        .ok_or(REFUSED)
}

impl Controller {
    pub(crate) fn agent_platform(
        &mut self,
        runtime: Arc<Builtins>,
        operation: &str,
        input: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        match operation {
            "agent.open" | "agent.pin" => {
                self.host.borrow().send_command("panel:show:agent", vec![]);
                Ok(Value::Null)
            }
            "agent.close" => {
                self.host.borrow().send_command("panel:close:agent", vec![]);
                Ok(Value::Null)
            }
            "agent.blur" => {
                if let Some(view) = self.builtins.views.get("agent").cloned() {
                    view.update(cx, |view, cx| view.blur_semantic("agent-composer-text", cx));
                }
                Ok(Value::Null)
            }
            "agent.settings" => {
                let plans = runtime
                    .agent_accounts()
                    .is_some_and(|accounts| match accounts.aero() {
                        pm_agents::inference::Standing::Free(_) => true,
                        pm_agents::inference::Standing::Ready { billing, .. } => {
                            billing.out_of_credits()
                        }
                        _ => false,
                    });
                let section = if plans { "account" } else { "providers" };
                self.builtins.settings_page = Some(section.into());
                self.host.borrow().send_command("settings", vec![]);
                Ok(Value::Null)
            }
            "agent.delete" => {
                let thread = input["thread"].as_str().unwrap_or_default().to_owned();
                let title = input["title"].as_str().unwrap_or("this thread");
                let detail = if input["busy"] == true {
                    "This stops its run and removes the thread’s history. This cannot be undone."
                } else {
                    "This removes the thread’s history. This cannot be undone."
                };
                let detail = if input["subthreads"].as_u64().unwrap_or(0) > 0 {
                    format!("{detail} This includes its subthreads.")
                } else {
                    detail.to_owned()
                };
                let alert = Alert::new(
                    format!("Delete “{title}”?"),
                    detail,
                    vec![
                        Button::new("Delete Thread", true).default().destructive(),
                        Button::new("Cancel", false).cancel(),
                    ],
                );
                let owner = WindowRef::new(self.shell_window_id(cx));
                let answer = self.compile_alert_host.borrow_mut().show(&owner, alert, cx).answer;
                cx.spawn(async move |this, cx| {
                    if answer
                        .recv()
                        .await
                        .ok()
                        .flatten()
                        .is_none_or(|outcome| !outcome.action)
                    {
                        return;
                    }
                    let outcome = cx
                        .background_executor()
                        .spawn(async move { runtime.agent_delete_thread(&thread) })
                        .await;
                    if let Err(message) = outcome {
                        let _ = this.update(cx, |controller, cx| report(controller, message, cx));
                    }
                })
                .detach();
                Ok(Value::Null)
            }
            "agent.consent" => {
                let effect = input["effect"].as_u64().unwrap_or_default();
                let alert = Alert::new(
                    "Give the agent full access?",
                    "It can run commands and edit files anywhere on this computer without asking. Choose this only for work you trust.",
                    vec![
                        Button::new("Allow Full Access", true).default(),
                        Button::new("Cancel", false).cancel(),
                    ],
                )
                .critical();
                let owner = WindowRef::new(self.shell_window_id(cx));
                let answer = self.compile_alert_host.borrow_mut().show(&owner, alert, cx).answer;
                cx.spawn(async move |this, cx| {
                    let accepted = answer
                        .recv()
                        .await
                        .ok()
                        .flatten()
                        .is_some_and(|outcome| outcome.action);
                    let result = cx
                        .background_executor()
                        .spawn(async move { runtime.agent_consent(effect, accepted) })
                        .await;
                    if let Err(message) = result {
                        let _ = this.update(cx, |controller, cx| report(controller, message, cx));
                    }
                })
                .detach();
                Ok(Value::Null)
            }
            "agent.attach" => {
                let target = self
                    .session
                    .as_ref()
                    .map(|session| session.project.clone())
                    .zip(runtime.agent_current_thread());
                let Some((project, thread)) = target else {
                    return Err("The attachment's thread is unavailable.".into());
                };
                let owner = WindowRef::new(self.shell_window_id(cx));
                let chosen = crate::platform::linux::io(cx).pick(
                    &owner,
                    PickKind::Files {
                        extensions: vec![],
                        multiple: true,
                        folders: false,
                    },
                );
                cx.spawn(async move |this, cx| {
                    let Ok(Ok(Some(paths))) = chosen.recv().await else {
                        return;
                    };
                    if paths.is_empty() {
                        return;
                    }
                    let outcome = cx
                        .background_executor()
                        .spawn(async move {
                            let records = attachment_records(&paths)?;
                            runtime.agent_attach_for(&project, &thread, records)
                        })
                        .await;
                    if let Err(message) = outcome {
                        let _ = this.update(cx, |controller, cx| report(controller, message, cx));
                    }
                })
                .detach();
                Ok(Value::Null)
            }
            "agent.attachInput" => {
                let paths: Vec<PathBuf> = input["paths"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(Into::into)
                    .collect();
                let project = input["project"].as_str().unwrap_or_default().to_owned();
                let thread = input["thread"].as_str().unwrap_or_default().to_owned();
                cx.spawn(async move |this, cx| {
                    let outcome = cx
                        .background_executor()
                        .spawn(async move {
                            let records = attachment_records(&paths)?;
                            runtime.agent_attach_for(&project, &thread, records)
                        })
                        .await;
                    if let Err(message) = outcome {
                        let _ = this.update(cx, |controller, cx| report(controller, message, cx));
                    }
                })
                .detach();
                Ok(Value::Null)
            }
            "agent.media" => {
                let path = input["path"].as_str().unwrap_or_default().to_owned();
                let reveal = input["reveal"] == true;
                if input["remote"] == true {
                    if !(pm_services::surfaces::agent_reply::safe_link(&path)
                        && crate::platform::linux::io(cx).open_url(&path) == OpenOutcome::HandedOff)
                    {
                        return Err("That address couldn’t be opened.".into());
                    }
                    return Ok(Value::Null);
                }
                let resolved = cx.background_spawn(async move { media_document(Path::new(&path)) });
                cx.spawn(async move |this, cx| {
                    let outcome = match resolved.await {
                        Ok(file) => this
                            .update(cx, |_, cx| {
                                let platform = crate::platform::linux::io(cx);
                                if reveal {
                                    platform.reveal(&file);
                                    Ok(())
                                } else if platform.open_document(&file) != OpenOutcome::HandedOff {
                                    Err("No application on this computer opens that file.")
                                } else {
                                    Ok(())
                                }
                            })
                            .unwrap_or(Err("The workspace closed.")),
                        Err(message) => Err(message),
                    };
                    if let Err(message) = outcome {
                        let _ = this.update(cx, |controller, cx| {
                            report(controller, message.to_owned(), cx)
                        });
                    }
                })
                .detach();
                Ok(Value::Null)
            }
            "agent.visual" => Err("Agent visualizations are unavailable in the Linux workspace".into()),
            "agent.pickRegion" => Err(
                "Viewer region attachment is unavailable while Linux viewer readback is unfinished"
                    .into(),
            ),
            "agent.previewAttachment" => Err(
                "Attachment preview is unavailable in the Linux workspace".into(),
            ),
            "agent.subscribe" => Err("Subscriptions are unavailable in the Linux workspace".into()),
            _ => Err(format!("Native service unavailable: {operation}")),
        }
    }
}
