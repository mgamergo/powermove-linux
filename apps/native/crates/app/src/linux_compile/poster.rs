//! Linux poster work runs on the background executor. One isolated viewer
//! serves all sampled times for a card, without seeking the editor's viewer.
use super::*;
use crate::{session::Controller, surfaces::library::model::Row};
use gpui::{Context, Image, ImageFormat};
use pm_engine_service::{
    policy::Output,
    resources::{ResourceFeed, ResourceSnapshot},
    runtime::{EngineHost, SettledFrame, SettledFrameRequest, ViewerRequest, ViewerRuntime},
};
use pm_protocol::common::{TICKS_PER_SECOND, Ticks};
use std::time::{Duration, Instant};

pub(crate) struct FrameRequest {
    pub time: f64,
    pub width: u32,
    pub height: u32,
}
pub(crate) type FrameRenderer = Arc<dyn Fn(&FrameRequest) -> Result<Vec<u8>, String> + Send + Sync>;

// A second Home window and the editor's save callback share the same cache
// and GPU. Keep at most one poster viewer alive across them.
static POSTERS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn encode(mut frame: SettledFrame) -> Result<Vec<u8>, String> {
    frame.validate().map_err(|e| e.to_string())?;
    for rgba in frame.pixels.chunks_exact_mut(4) {
        let alpha = u32::from(rgba[3]);
        if alpha != 0 && alpha != 255 {
            for c in &mut rgba[..3] {
                *c = ((u32::from(*c) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    crate::comment_attach::encode_png(frame.size[0], frame.size[1], &frame.pixels)
}

fn capture(
    viewer: &dyn ViewerRuntime,
    time: Ticks,
    size: [u32; 2],
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let frame = viewer
        .capture_settled_frame(SettledFrameRequest {
            time,
            size,
            timeout,
        })
        .map_err(|e| e.to_string())?;
    encode(frame)
}

fn open_capture(
    engine: &dyn EngineHost,
    profile: &Path,
    p: &pm_kernel::Published,
    resources: Arc<ResourceSnapshot>,
    size: [u32; 2],
    require_online: bool,
) -> anyhow::Result<Arc<dyn ViewerRuntime>> {
    let media = crate::media::for_session(
        &p.snapshot,
        &p.media,
        p.path.as_deref(),
        &crate::media::cache_root(profile),
    )?;
    if require_online && (!media.failed.is_empty() || !media.cloud.is_empty()) {
        anyhow::bail!("The project has unavailable media");
    }
    let feed = ResourceFeed::new(resources);
    let request = ViewerRequest {
        composition: p.snapshot.render_comp(),
        snapshot: p.snapshot.clone(),
        media: media.catalog,
        output: Output {
            width: size[0],
            height: size[1],
            display: 60,
            headroom: 1.,
            crop: None,
        },
        surface: None,
        rate: crate::session::published_rate(p),
        end: None,
        audio: false,
    };
    Ok(engine.open_viewer_fed(request, feed)?.1)
}

/// Give a frozen agent request its own viewer. Its seeks cannot move the editor,
/// and an unsaved document is rendered without publishing a Home thumbnail.
pub(crate) fn capture_frames(
    engine: &dyn EngineHost,
    profile: &Path,
    p: &pm_kernel::Published,
    times: &[f64],
    size: [u32; 2],
    deadline: Option<Duration>,
) -> anyhow::Result<Vec<Vec<u8>>> {
    let viewer = open_capture(engine, profile, p, Default::default(), size, false)?;
    let start = Instant::now();
    let frames = (|| {
        let mut images = Vec::with_capacity(times.len());
        for &time in times {
            let mut timeout = Duration::from_secs(15);
            if let Some(deadline) = deadline {
                if !images.is_empty() && start.elapsed() >= deadline {
                    break;
                }
                timeout = timeout.min(deadline.saturating_sub(start.elapsed()));
            }
            match capture(viewer.as_ref(), crate::linux::engine::ticks(time), size, timeout) {
                Ok(png) => images.push(png),
                Err(_) if deadline.is_some_and(|d| start.elapsed() >= d) && !images.is_empty() => break,
                Err(error) => return Err(anyhow::Error::msg(error)),
            }
        }
        Ok(images)
    })();
    let _ = viewer.retire();
    frames
}

pub(crate) fn render(
    engine: &dyn EngineHost,
    profile: &Path,
    p: Arc<pm_kernel::Published>,
    resources: Arc<ResourceSnapshot>,
) -> Option<Vec<u8>> {
    if p.dirty || p.fault.is_some() {
        return None;
    }
    let id = p.project.clone();
    let dir = profile.join("caches/thumbnails");
    let taken = now_ms();
    let (size, duration) = frame_of(&p);
    let height = ((WIDTH as f64 * size.1 as f64 / size.0 as f64).round() as u32)
        .clamp(90, 2 * WIDTH);
    let viewer = open_capture(engine, profile, &p, resources, [WIDTH, height], true).ok()?;
    let reader = viewer.clone();
    let start = Instant::now();
    let renderer: FrameRenderer = Arc::new(move |r| {
        let time =
            Ticks::new((r.time * TICKS_PER_SECOND as f64).round() as i64).unwrap_or(Ticks::ZERO);
        let timeout = Duration::from_secs(5)
            .checked_sub(start.elapsed())
            .ok_or("poster timeout")?;
        capture(reader.as_ref(), time, [r.width, r.height], timeout)
    });
    let png = viewer
        .capabilities()
        .settled_frame_capture
        .then(|| write(&renderer, Some(p), &dir, &id, taken, size, duration))
        .flatten();
    let _ = viewer.retire();
    png
}

fn embedded(source: &str) -> Option<Image> {
    use base64::Engine as _;
    let (kind, data) = source.strip_prefix("data:image/")?.split_once(";base64,")?;
    let format = match kind {
        "jpeg" | "jpg" => ImageFormat::Jpeg,
        "png" => ImageFormat::Png,
        "webp" => ImageFormat::Webp,
        _ => return None,
    };
    Some(Image::from_bytes(
        format,
        base64::engine::general_purpose::STANDARD
            .decode(data)
            .ok()?,
    ))
}

fn cached(dir: &Path, id: &str, modified: i64) -> Option<Vec<u8>> {
    let (file, mark) = files(dir, id);
    if stamp(&mark)?.0 < modified || missing_file(dir, id).exists() {
        return None;
    }
    let png = std::fs::read(file).ok()?;
    crate::comment_attach::decode_png(&png).ok()?;
    Some(png)
}

pub(crate) fn thumbnail(
    engine: &dyn EngineHost,
    kernel: &pm_kernel::KernelHandle,
    profile: &Path,
    row: &Row,
) -> Option<Arc<Image>> {
    if let Some(image) = row
        .summary
        .as_ref()
        .and_then(|s| s.thumbnail.as_deref())
        .and_then(embedded)
    {
        return Some(Arc::new(image));
    }
    let _guard = POSTERS.lock().unwrap_or_else(|e| e.into_inner());
    let dir = profile.join("caches/thumbnails");
    let png = cached(&dir, &row.id, row.modified_ms.unwrap_or_default()).or_else(|| {
        let p = if let Some(live) = kernel.published(&row.id).filter(|p| !p.dirty) {
            live
        } else if let Some(path) = &row.file {
            let opened = pm_kernel::project_io::open_project(path, Default::default()).ok()?;
            let mut p = pm_kernel::detached_publication(&row.id, opened.document.to_value()?);
            p.media = opened.file.media;
            p.path = opened.file.path;
            Arc::new(p)
        } else {
            let stored = pm_kernel::LibraryStore::open(profile)
                .load(&row.id)
                .ok()??;
            Arc::new(pm_kernel::detached_publication(&row.id, stored.project))
        };
        render(engine, profile, p, Arc::default())
    })?;
    Some(Arc::new(Image::from_bytes(ImageFormat::Png, png)))
}

impl Controller {
    pub(crate) fn write_poster(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let Some(p) = self.kernel.published(&session.project).filter(|p| !p.dirty) else {
            return;
        };
        if self
            .viewer
            .as_ref()
            .is_some_and(|viewer| !viewer.capabilities().settled_frame_capture)
        {
            return;
        }
        let resources = self.resource_feed.current();
        let project = p.project.clone();
        let revision = (project.clone(), p.revision());
        if self
            .poster_revision
            .as_ref()
            .is_some_and(|(prior, _)| prior == &revision)
        {
            return;
        }
        self.poster_revision = Some((revision.clone(), Instant::now()));
        let (engine, profile, kernel) = (
            self.engine.clone(),
            self.profile.clone(),
            self.kernel.clone(),
        );
        cx.spawn(async move |this, cx| {
            let written = cx
                .background_executor()
                .spawn(async move {
                    let _guard = POSTERS.lock().unwrap_or_else(|e| e.into_inner());
                    if !kernel.published(&p.project).is_some_and(|current| {
                        current.snapshot.doc_id == p.snapshot.doc_id
                            && current.revision() == p.revision()
                    }) {
                        return false;
                    }
                    render(engine.as_ref(), &profile, p, resources).is_some()
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                if written {
                    if let Some(home) = &v.library {
                        home.update(cx, |home, cx| home.poster_written(&project, cx));
                    }
                } else if v
                    .poster_revision
                    .as_ref()
                    .is_some_and(|(prior, _)| prior == &revision)
                {
                    v.poster_revision = None;
                }
            });
        })
        .detach();
    }

    pub(crate) fn keep_last_frame(
        &mut self,
        deadline: Option<Duration>,
        cx: &mut Context<Self>,
    ) -> Option<async_channel::Receiver<()>> {
        if self.settling.is_some()
            || self.awaiting_extension_effects()
            || self.last_frame_watch.writing
        {
            return None;
        }
        let viewer = self
            .viewer
            .clone()
            .filter(|v| v.capabilities().settled_frame_capture)?;
        let p = self.kernel.published(&self.session.as_ref()?.project)?;
        if p.dirty {
            return None;
        }
        let time = viewer.status().time;
        let (size, _) = frame_of(&p);
        let size = {
            let (w, h) = (size.0 as f64, size.1 as f64);
            if !(w.is_finite() && h.is_finite() && w > 0. && h > 0.) {
                return None;
            }
            let s = (1600.0 / w.max(h)).min(1.0);
            [((w * s).round() as u32).max(2), ((h * s).round() as u32).max(2)]
        };
        let mark = last_frame_mark_for(
            p.revision(),
            time.get() as f64 / TICKS_PER_SECOND as f64,
            false,
        );
        let (profile, kernel) = (self.profile.clone(), self.kernel.clone());
        let (tx, rx) = async_channel::bounded(1);
        self.last_frame_watch.writing = true;
        cx.spawn(async move |this, cx| {
            let stored = cx
                .background_executor()
                .spawn(async move {
                    if last_frame_current(&profile, &p.project, &mark) {
                        return true;
                    }
                    let Ok(png) = capture(
                        viewer.as_ref(),
                        time,
                        size,
                        deadline.unwrap_or(Duration::from_secs(4)),
                    ) else {
                        return false;
                    };
                    kernel.published(&p.project).is_some_and(|current| {
                        !current.dirty
                            && current.snapshot.doc_id == p.snapshot.doc_id
                            && current.revision() == p.revision()
                    }) && store_last_png(&profile, &p.project, &mark, &png)
                })
                .await;
            let _ = tx.try_send(());
            let _ = this.update(cx, |v, _| {
                v.last_frame_watch.writing = false;
                if stored {
                    v.last_frame_watch.stored = Some(Instant::now());
                }
            });
        })
        .detach();
        Some(rx)
    }

    pub(crate) fn keep_or_watch_last_frame(&mut self, cx: &mut Context<Self>) {
        self.keep_last_frame(None, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_poster_readback_is_straight_alpha_and_respects_cache_age() {
        let png = encode(SettledFrame {
            time: Ticks::ZERO,
            size: [1, 1],
            format: pm_engine_service::runtime::SettledPixelFormat::Srgb8RgbaPremultiplied,
            pixels: vec![64, 32, 0, 128],
        })
        .unwrap();
        assert_eq!(
            crate::comment_attach::decode_png(&png).unwrap().2,
            [128, 64, 0, 128]
        );
        let dir = tempfile::tempdir().unwrap();
        let (file, mark) = files(dir.path(), "P");
        std::fs::write(file, &png).unwrap();
        std::fs::write(mark, format!("42\n0\n{}\nlayers", identity())).unwrap();
        assert_eq!(cached(dir.path(), "P", 42), Some(png));
        assert!(cached(dir.path(), "P", 43).is_none());
        std::fs::write(missing_file(dir.path(), "P"), "").unwrap();
        assert!(cached(dir.path(), "P", 42).is_none());
    }
}
