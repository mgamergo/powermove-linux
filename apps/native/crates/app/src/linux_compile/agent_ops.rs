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

use crate::media::attachment_records;

fn preview_document(
    record: &Value,
    cache: &std::sync::Mutex<Option<tempfile::TempDir>>,
) -> Result<PathBuf, String> {
    let path = crate::media::attachment_preview_with_cache(record, cache)?;
    if let Ok(media) = media_document(&path) {
        return Ok(media);
    }
    use std::os::unix::fs::PermissionsExt;
    let resolved = path.canonicalize().map_err(|error| error.to_string())?;
    let metadata = resolved.metadata().map_err(|error| error.to_string())?;
    if metadata.is_file() && metadata.permissions().mode() & 0o111 == 0 && metadata.len() <= 20 * 1024 * 1024 {
        match resolved.extension().and_then(|ext| ext.to_str()) {
            Some("txt" | "json" | "md" | "csv") if std::fs::read_to_string(&resolved).is_ok() => return Ok(resolved),
            Some("pdf") if std::fs::read(&resolved).is_ok_and(|bytes| bytes.starts_with(b"%PDF-")) => return Ok(resolved),
            _ => {}
        }
    }
    Err("This attachment format cannot be previewed.".into())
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
            "agent.pickRegion" => {
                let project = input["project"].as_str().ok_or("The attachment's project is unavailable.")?;
                let thread = input["thread"].as_str().ok_or("The attachment's thread is unavailable.")?;
                let published = self.published.as_ref().ok_or("Open a composition before selecting a viewer region.")?;
                if self.builtins.viewer_place.is_none() || self.composition_frame().is_none() {
                    return Err("Open the Viewer before selecting a region.".into());
                }
                if !self.viewer.as_ref().is_some_and(|v| v.capabilities().settled_frame_capture) {
                    return Err("The viewer cannot capture a settled frame.".into());
                }
                self.builtins.region_pick = Some(RegionPick {
                    runtime, project: project.to_owned(), thread: thread.to_owned(),
                    document: published.snapshot.doc_id,
                    composition: published.snapshot.render_comp().as_str().to_owned(),
                    drag: None,
                });
                self.message = "Drag over the viewer or click for the whole frame. Right-click to cancel.".into();
                cx.notify();
                Ok(Value::Null)
            }
            "agent.previewAttachment" => {
                let item = input["previewItems"].as_array()
                    .and_then(|items| items.get(input["previewIndex"].as_u64().unwrap_or(0) as usize))
                    .unwrap_or(input);
                let record = item.clone();
                let cache = self.builtins.agent_previews.clone();
                let resolved = cx.background_spawn(async move { preview_document(&record, &cache) });
                cx.spawn(async move |this, cx| {
                    let result = resolved.await;
                    let _ = this.update(cx, |controller, cx| match result {
                        Ok(file) => {
                            if crate::platform::linux::io(cx).open_document(&file) != OpenOutcome::HandedOff {
                                report(controller, "No application opens this attachment.".into(), cx);
                            }
                        }
                        Err(message) => report(controller, message, cx),
                    });
                }).detach();
                Ok(Value::Null)
            }
            "agent.subscribe" => Err("Subscriptions are unavailable in the Linux workspace".into()),
            _ => Err(format!("Native service unavailable: {operation}")),
        }
    }
}

type Selection = (f64, f64, f64, f64);
type Position = gpui::Point<gpui::Pixels>;

pub(crate) struct RegionPick {
    runtime: Arc<Builtins>,
    project: String,
    thread: String,
    document: u64,
    composition: String,
    drag: Option<(Position, Position)>,
}

fn selection(start: Position, end: Position) -> Selection {
    let [x, y, dx, dy] = [start.x, start.y, end.x - start.x, end.y - start.y]
        .map(|n| f64::from(f32::from(n)));
    if dx.abs().max(dy.abs()) < 3. {
        return (x, y, 0., 0.);
    }
    (x + dx.min(0.), y + dy.min(0.), dx.abs(), dy.abs())
}

impl Controller {
    pub(crate) fn cancel_region_pick(&mut self, cx: &mut Context<Self>) {
        self.builtins.region_pick = None;
        self.message = "Region selection cancelled.".into();
        cx.notify();
    }

    pub(crate) fn region_overlay(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        use gpui::{prelude::*, *};
        let pick = self.builtins.region_pick.as_ref()?;
        let drag = pick.drag;
        let finish = |controller: &mut Controller, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Controller>| {
            if let Some((start, _)) = controller.builtins.region_pick.as_ref().and_then(|p| p.drag) {
                let rect = selection(start, event.position);
                if let Err(message) = controller.attach_viewer_region(rect, cx) {
                    report(controller, message, cx);
                }
                cx.stop_propagation();
                cx.notify();
            }
        };
        Some(div().id("agent-region").absolute().inset_0().occlude().cursor_crosshair()
            .on_mouse_down(MouseButton::Right, cx.listener(|v, _, _, cx| {
                v.cancel_region_pick(cx);
                cx.stop_propagation();
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|v, e: &MouseDownEvent, _, cx| {
                if let Some(pick) = &mut v.builtins.region_pick {
                    pick.drag = Some((e.position, e.position));
                    cx.notify();
                }
                cx.stop_propagation();
            }))
            .on_mouse_move(cx.listener(|v, e: &MouseMoveEvent, _, cx| {
                if let Some((_, current)) = v.builtins.region_pick.as_mut().and_then(|p| p.drag.as_mut()) {
                    *current = e.position;
                    cx.notify();
                }
                cx.stop_propagation();
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(finish))
            .on_mouse_up_out(MouseButton::Left, cx.listener(finish))
            .child(canvas(|_, _, _| (), move |bounds, _, window, _| {
                let selected = drag.map(|(a, b)| {
                    let (x, y, w, h) = selection(a,b);
                    Bounds::new(point(px(x as f32), px(y as f32)), size(px(w as f32), px(h as f32)))
                }).unwrap_or(bounds);
                window.paint_quad(PaintQuad::new(selected).border_widths(2f32)
                    .border_color(rgb(0xffffff)).background(rgba(0x80bbff22)));
            }).size_full())
            .into_any_element())
    }

    fn attach_viewer_region(&mut self, rect: Selection, cx: &mut Context<Self>) -> Result<(), String> {
        use crate::region_attach as capture;
        let pick = self.builtins.region_pick.take().ok_or("The region selection ended.")?;
        let published = self.published.clone().filter(|p| {
            p.snapshot.doc_id == pick.document && p.snapshot.render_comp().as_str() == pick.composition
        }).ok_or("The composition changed. Select the region again.")?;
        let frame = self.composition_frame().ok_or("The viewer is unavailable.")?;
        let slot = self.host.borrow().viewer_rect.get().or(self.builtins.viewer_place)
            .ok_or("The viewer is unavailable.")?;
        let visible = (slot.x as f64, slot.y as f64, slot.w as f64, slot.h as f64);
        let region = capture::composition_region_in_visible(rect,
            (f32::from(frame.origin.x) as f64, f32::from(frame.origin.y) as f64),
            frame.scale, frame.size, visible).ok_or("Select a region of the viewer picture.")?;
        let dimensions = frame.size;
        let size = capture::composition_capture_size(dimensions).ok_or("The composition size is invalid.")?;
        let viewer = self.viewer.clone().ok_or("The viewer is unavailable.")?;
        let time = viewer.status().time;
        let seconds = time.get() as f64 / pm_protocol::common::TICKS_PER_SECOND as f64;
        let kernel = self.kernel.clone();
        let window_key = self.window_key;
        self.message = "Capturing viewer region…".into();
        let task = cx.background_spawn(async move {
            let current = || kernel.published(&published.project).is_some_and(|p| {
                p.snapshot.doc_id == published.snapshot.doc_id && p.revision() == published.revision()
                    && p.snapshot.render_comp() == published.snapshot.render_comp()
            });
            if !current() {
                return Err("The composition changed before capture. Select the region again.".to_string());
            }
            let picture = viewer.capture_settled_frame(pm_engine_service::runtime::SettledFrameRequest {
                time, size, timeout: std::time::Duration::from_secs(5),
            }).map_err(|error| error.to_string())?;
            let (layers, unavailable) = capture::region_layers(&published, Some(region), seconds);
            let target = json!({
                "projectId":published.project, "documentId":published.snapshot.doc_id,
                "revision":published.revision(), "windowId":window_key,
                "compositionId":pick.composition, "time":seconds, "compositionTime":seconds,
                "panelId":"viewer", "coordinateSpace":"composition-pixels",
                "area":region, "windowArea":rect,
                "panels":[{"panelId":"viewer","title":"Viewer","area":visible}],
                "selection":published.selection.layers(), "layersUnderBox":layers,
                "layerHitMethod":"transformed-bounds intersection", "unavailableLayerBounds":unavailable
            });
            let caption = format!("Viewer · {}", capture::clock(seconds));
            let record = capture::captured_region_record(&picture, dimensions, region, target, &caption, seconds)?;
            if !current() {
                return Err("The composition changed during capture. Select the region again.".to_string());
            }
            pick.runtime.agent_attach_for(&pick.project, &pick.thread, vec![record])
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |v, cx| {
                match result {
                    Ok(_) => v.message = "Viewer region attached.".into(),
                    Err(message) => report(v, message, cx),
                }
                cx.notify();
            });
        }).detach();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn region_pick_accepts_clicks_and_reverse_drags() {
        let at = |x, y| gpui::point(gpui::px(x), gpui::px(y));
        assert_eq!(selection(at(5., 8.), at(6., 7.)), (5., 8., 0., 0.));
        assert_eq!(selection(at(5., 8.), at(1., 2.)), (1., 2., 4., 6.));
    }

    #[::core::prelude::v1::test]
    fn previews_keep_bytes_reject_launchers_and_drop_scratch() {
        let cache = std::sync::Mutex::default();
        let file = preview_document(&json!({"type":"text/plain", "content":"notes"}), &cache).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"notes");
        assert!(preview_document(&json!({"name":"app.desktop", "content":"[Desktop Entry]"}), &cache).is_err());
        assert!(preview_document(&json!({"name":"fake.png", "content":"not a picture"}), &cache).is_err());
        drop(cache);
        assert!(!file.exists());
    }
}
