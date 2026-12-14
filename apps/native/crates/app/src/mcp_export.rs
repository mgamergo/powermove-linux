//! One export implementation for the editor and headless MCP, including
//! the Export sheet's planner and verification against the delivered file.
#[cfg(target_os = "macos")]
use super::EngineJobs;
#[cfg(target_os = "linux")]
use super::LinuxEngine as EngineJobs;
use pm_engine_service::jobs::{ExportHandle, ExportRequest, JobSession};
use pm_kernel::Published;
use pm_mcp::{
    Error, Result,
    export_jobs::Progress,
    services::{ExportChild, VideoExportRequest},
};
use pm_protocol::{
    common::SessionId,
    priority::{ExportSettings, JobSpec, JobState},
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

type Resources = Arc<pm_engine_service::resources::ResourceSnapshot>;

impl EngineJobs {
    pub(super) fn export_profile(&self) -> &Path {
        #[cfg(target_os = "macos")]
        return &self.profile;
        #[cfg(target_os = "linux")]
        &self.host.profile
    }
    pub(super) fn start(
        &self,
        published: &Arc<Published>,
        settings: ExportSettings,
        destination: PathBuf,
        replace: bool,
        look: bool,
        preview: bool,
        offline_as_nothing: bool,
        studio_quality: Option<serde_json::Value>,
        studio_render_scale: Option<f32>,
        resources: Resources,
    ) -> anyhow::Result<ExportHandle> {
        let media = crate::media::for_session(
            &published.snapshot,
            &published.media,
            published.path.as_deref(),
            &crate::media::cache_root(self.export_profile()),
        )?
        .catalog;
        let mut request = ExportRequest::new(
            pm_kernel::new_id("export").as_str().into(),
            &published.snapshot,
            JobSpec::Export {
                session: SessionId::new(published.snapshot.doc_id)?,
                composition: published.snapshot.render_comp().as_str().into(),
                settings,
            },
            media,
            destination,
        )?;
        request.preview = preview;
        request.replace = replace;
        request.studio_quality = studio_quality;
        request.studio_render_scale = studio_render_scale;
        // The definitions its caller pinned (`Self::resources`): the
        // window's, or with no window the same host run without a page.
        request.resources = (*resources).clone();
        // A capture shows the project as the viewer does; a video is a delivery.
        #[cfg(target_os = "macos")]
        {
            request.bypass_missing_effects = super::bypasses_missing(look, &request.resources);
        }
        // As the shipped app's agent exports: silent offline clips are left
        // out, not asked about; missing audio still fails by name. Captures
        // refuse offline media unless they draw the card (agent stills).
        request.without_offline = !look || offline_as_nothing;
        let session = JobSession::new(request);
        #[cfg(target_os = "linux")]
        {
            let activity = self.desktop.as_ref().map(|engine| engine.export_activity()).unwrap_or_default();
            ExportHandle::start_scheduled(&std::env::current_exe()?, session, activity)
        }
        #[cfg(target_os = "macos")]
        {
            let mut session = session;
            if let Some(overrides) = self.overrides.of(published.snapshot.doc_id) {
                // A look at the window's project now may ask its realm; a frame of
                // a frozen publication (an export realm's capture) is that realm's.
                let current = self
                    .kernel
                    .published(&published.project)
                    .is_some_and(|now| Arc::ptr_eq(&now, published));
                overrides.pin(&mut session, published, look && current);
            }
            ExportHandle::start_scheduled(&self.executable, session, self.activity.clone())
        }
    }
}
/// An agent's export as the Export sheet's options
/// ([`pm_builtins::delivery::agent_options`]): the composition's size and
/// rate, with the sheet's options the agent gave laid over them.
pub(super) fn sheet_options(
    project: &serde_json::Value,
    agent: &pm_mcp::services::VideoOptions,
) -> Result<pm_promedia::export_panel::Options> {
    let mut asked = serde_json::Map::new();
    for (key, value) in [
        // A still of either kind is the sheet's Still Frame (a jpeg is
        // converted once written).
        ("format", json!(if matches!(agent.format.as_str(), "png" | "jpeg") { "still" } else { agent.format.as_str() })),
        ("width", project["w"].clone()),
        ("height", project["h"].clone()),
        ("fps", project["fps"].clone()),
        ("range", json!(agent.range)),
        ("mblur", json!(agent.motion_blur)),
        ("audio", json!(agent.audio)),
        ("alpha", json!(agent.alpha)),
    ] {
        asked.insert(key.into(), value);
    }
    asked.extend(agent.sheet.clone());
    pm_builtins::delivery::agent_options(&asked).map_err(Error::invalid)
}
pub(super) fn failed(error: impl std::fmt::Display) -> Error {
    Error {
        code: "export_failed".into(),
        message: error.to_string(),
        backing: Some("pm-engine-service".into()),
    }
}
/// A finished export's file and what the person is told with it.
pub(super) fn finished(handle: ExportHandle) -> Result<(PathBuf, Vec<String>)> {
    let status = handle.wait().map_err(failed)?;
    let notes = status.notes;
    match status.state {
        JobState::Done => status
            .path
            .map(|path| (PathBuf::from(path), notes))
            .ok_or_else(|| failed("Export completed without an output path")),
        _ => Err(failed(status.error.map(|e| e.message).unwrap_or_else(
            || "Powermove lost contact with the export engine. Try again.".into(),
        ))),
    }
}
impl EngineJobs {
    /// The mix as sound alone (wav: 24-bit 48 kHz; m4a: AAC through the
    /// system's encoder), and with `stems` each track alone (its clips as
    /// they play, gain, fades and keys applied; master and limiter off).
    fn audio_export(
        &self,
        request: &VideoExportRequest,
        published: &Arc<Published>,
    ) -> Result<pm_mcp::services::VideoDelivered> {
        const RATE: u32 = 48_000;
        let project = &request.snapshot.project;
        let options = &request.options;
        let m4a = options.format == "m4a";
        let work = project["work"]
            .as_array()
            .and_then(|w| Some((w.first()?.as_f64()?, w.get(1)?.as_f64()?)))
            .filter(|(a, b)| b > a);
        let (start, end) = match (options.range.as_str(), work) {
            ("work", Some(span)) => span,
            _ => (0., project["dur"].as_f64().unwrap_or(0.)),
        };
        if end <= start {
            return Err(Error::invalid("The composition is empty: nothing to export."));
        }
        let comp_id = published.snapshot.render_comp();
        let media = crate::media::for_session(
            &published.snapshot,
            &published.media,
            published.path.as_deref(),
            &crate::media::cache_root(self.export_profile()),
        )
        .map_err(failed)?;
        let originals = media.catalog.originals;
        let resolver = move |asset_id: &str| originals.get(asset_id).cloned();
        std::fs::create_dir_all(&request.directory)?;
        let name = options
            .name
            .clone()
            .or_else(|| project["name"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "Untitled".into());
        let ext = if m4a { "m4a" } else { "wav" };
        let kbps = options.bitrate_kbps.unwrap_or(256).clamp(64, 320);
        let (first, last) = (
            (start * f64::from(RATE)).round() as i64,
            (end * f64::from(RATE)).round() as i64,
        );
        let cache = pm_audio::SourceCache::new(64 << 20, 0);
        let document = published.snapshot.document.clone();
        // One file from one graph: a wav, or a wav made into AAC.
        let write = |graph: pm_audio::MixGraph, out: &Path| -> Result<u64> {
            let output = atomic_output(out, options.replace)?;
            let scratch = m4a.then(|| tempfile::tempdir_in(&request.directory)).transpose()?;
            let wav = scratch.as_ref().map_or_else(
                || output.temp_path().to_owned(), |dir| dir.path().join("mix.wav")
            );
            let mut mixer = pm_audio::Mixer::new(
                pm_audio::MixFormat::stereo(RATE),
                document.clone(),
                Arc::new(graph),
                pm_eval::Evaluator::new(),
                cache.clone(),
            );
            let mut writer = pm_audio::offline::WavWriter::new(
                std::io::BufWriter::new(std::fs::File::create_new(&wav)?),
                pm_audio::offline::PcmFormat::S24,
                2,
                RATE,
            )
            .map_err(failed)?;
            pm_audio::offline::render(&mut mixer, first, last, 4096, |at, samples| {
                if request.cancel.load(Ordering::Acquire) {
                    return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
                }
                writer.write(at, samples)
            }).map_err(|e| if request.cancel.load(Ordering::Acquire) { cancelled() } else { failed(e) })?;
            let (_, _, clipped) = writer.finish().map_err(failed)?;
            if m4a {
                #[cfg(target_os = "macos")]
                let made = std::process::Command::new("/usr/bin/afconvert")
                    .args(["-f", "m4af", "-d", "aac", "-b", &(kbps * 1000).to_string()])
                    .arg(&wav)
                    .arg(output.temp_path())
                    .output();
                #[cfg(target_os = "linux")]
                let made = std::process::Command::new(crate::pro_media::ffmpeg()
                    .ok_or_else(|| failed("FFmpeg is required for M4A exports."))?.0)
                    .args(["-nostdin", "-v", "error", "-n", "-i"])
                    .arg(&wav)
                    .args(["-c:a", "aac", "-b:a", &format!("{kbps}k")])
                    .arg(output.temp_path())
                    .output();
                match made {
                    Ok(o) if o.status.success() => {}
                    Ok(o) => return Err(failed(format!("AAC encoding failed: {}", String::from_utf8_lossy(&o.stderr).trim()))),
                    Err(e) => return Err(failed(format!("AAC encoding failed: {e}"))),
                }
            }
            if request.cancel.load(Ordering::Acquire) {
                return Err(cancelled());
            }
            output.commit().map_err(failed)?;
            Ok(clipped)
        };
        let result = (|| -> Result<pm_mcp::services::VideoDelivered> {
            let graph = pm_audio::MixGraph::build(&document, &comp_id, &mut pm_eval::Evaluator::new(), &cache, &resolver)
                .map_err(failed)?;
            let mut notes: Vec<String> = graph
                .problems
                .iter()
                .map(|(layer, _, why)| format!("{layer} is silent in the file: {why}"))
                .collect();
            let mix = request.directory.join(pm_mcp::services::export_file_name(&request.directory, &name, ext, options.replace));
            let clipped = write(graph.clone(), &mix)?;
            if clipped > 0 {
                notes.push(format!("{clipped} samples clipped: lower the mix or turn on the limiter (pm.audio.mixLoudness)."));
            }
            if options.stems {
                let mut stems = vec![];
                for strip in &graph.strips {
                    let voices: Vec<_> = graph.voices.iter().filter(|v| &v.strip == strip).cloned().collect();
                    if voices.is_empty() {
                        continue;
                    }
                    let track = project["layers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|l| l["id"] == strip.as_str())
                        .and_then(|l| l["name"].as_str())
                        .map(str::to_owned)
                        .unwrap_or_else(|| voices[0].name.clone());
                    // A clip named after its file ("recorder.wav") names
                    // the stem without the extension.
                    let track = match std::path::Path::new(&track).extension().and_then(|e| e.to_str()) {
                        Some(e) if ["wav", "aif", "aiff", "mp3", "m4a", "aac", "flac", "caf", "mp4", "mov", "m4v", "mkv", "webm", "mxf"].contains(&e.to_ascii_lowercase().as_str()) => {
                            track[..track.len() - e.len() - 1].to_owned()
                        }
                        _ => track,
                    };
                    let alone = pm_audio::MixGraph { voices, master: 1., limit: None, ..graph.clone() };
                    let path = request.directory.join(pm_mcp::services::export_file_name(
                        &request.directory,
                        &format!("{name} - {track}"),
                        ext,
                        options.replace,
                    ));
                    write(alone, &path)?;
                    stems.push(path.display().to_string());
                }
                notes.push(format!("Stems: {}", stems.join(" | ")));
            }
            Ok(pm_mcp::services::VideoDelivered {
                path: mix,
                size: None,
                fps: None,
                notes,
                codec: Some(if m4a { format!("AAC {kbps} kb/s, 48 kHz stereo") } else { "WAV PCM 24-bit, 48 kHz stereo".into() }),
                seconds: Some(end - start),
                captions: None,
                verified: None,
            })
        })();
        cache.shutdown();
        result
    }
}
fn cancelled() -> Error {
    Error {
        code: "export_cancelled".into(),
        message: "Export cancelled.".into(),
        backing: None,
    }
}

fn atomic_output(path: &Path, replace: bool) -> Result<pm_export::atomic::AtomicOutput> {
    let overwrite = if replace { pm_export::Overwrite::Replace } else { pm_export::Overwrite::Fail };
    pm_export::atomic::AtomicOutput::new(path, overwrite, None).map_err(failed)
}

impl ExportChild for EngineJobs {
    fn video(&self, request: &VideoExportRequest) -> Result<pm_mcp::services::VideoDelivered> {
        let frozen = &request.snapshot;
        if request.cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Err(cancelled());
        }
        let published = match &request.publication {
            Some(publication) => publication.clone(),
            None => self.published(frozen)?,
        };
        #[cfg(target_os = "linux")]
        {
            use crate::seams::extensions::{ExtensionCapabilityGate, LinuxExtensionCapability, delivery_preflight};
            let snapshot = &published.snapshot;
            let hosting = LinuxExtensionCapability.hosting();
            let preflight = delivery_preflight(&snapshot.document, &snapshot.render_comp(), &hosting);
            if let Some(refusal) = preflight.delivery_refusal() {
                return Err(Error::invalid(refusal));
            }
        }
        let project = &frozen.project;
        if pm_mcp::services::AUDIO_FORMATS.contains(&request.options.format.as_str()) {
            return self.audio_export(request, &published);
        }
        let options = sheet_options(project, &request.options)?;
        let time = request.options.at.unwrap_or_else(|| project["time"].as_f64().unwrap_or(0.));
        let plan = pm_builtins::delivery::plan(&published.snapshot, &options, time)
            .map_err(Error::invalid)?;
        let mut settings = plan
            .settings
            .clone()
            .ok_or_else(|| Error::invalid("Missing render settings"))?;
        // A data rate asked for, or one that keeps the file under a size.
        let compressed = matches!(
            settings.format,
            pm_protocol::priority::ExportFormat::H264 | pm_protocol::priority::ExportFormat::Hevc { .. } | pm_protocol::priority::ExportFormat::Webm { .. }
        );
        if compressed {
            let seconds = plan.frames as f64 * f64::from(settings.frame_rate.den) / f64::from(settings.frame_rate.num).max(1.);
            // The sound's own rate: AAC at 128 kb/s a channel (stereo), a
            // webm's 160 (w262: 192 assumed, a 20 MB copy came out 21.3).
            let sound_kbps = match settings.format {
                _ if !settings.audio => 0.,
                pm_protocol::priority::ExportFormat::Webm { .. } => 160.,
                _ => 256.,
            };
            let sized = request.options.target_megabytes.map(|mb| {
                // 6% for the container and the encoder's overshoot.
                ((mb * 8000. / seconds.max(0.1)) * 0.94 - sound_kbps).max(150.) as u32
            });
            settings.delivery.bitrate_kbps = match (request.options.bitrate_kbps, sized) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        }
        // What the file is: the agent may have chosen its size and rate.
        let (settings_size, settings_rate) = (settings.size, settings.frame_rate);
        let codec_name = match &settings.format {
            pm_protocol::priority::ExportFormat::ProRes { profile } => format!("ProRes {profile:?}"),
            pm_protocol::priority::ExportFormat::H264 => "H.264".to_owned(),
            pm_protocol::priority::ExportFormat::Hevc { ten_bit, .. } => format!("HEVC {}-bit", if *ten_bit { 10 } else { 8 }),
            _ if request.options.format == "jpeg" => "JPEG".to_owned(),
            _ if request.options.format == "png" => "PNG".to_owned(),
            other => format!("{other:?}"),
        };
        // The captions the file should show, read back once it is written
        // (w243: a reel came out bare while every check read the project).
        // What the file should hold, read back once it is written (w257):
        // the words the edit keeps, its joins and every cue.
        let verify_plan = {
            use pm_promedia::export_panel::Format;
            let tick = pm_protocol::common::TICKS_PER_SECOND as f64;
            let (start, end) = (settings.range.start.get() as f64 / tick, settings.range.end.get() as f64 / tick);
            let snapshot = &published.snapshot;
            matches!(options.format, Format::Mp4 | Format::Prores | Format::Webm)
                .then(|| snapshot.root())
                .flatten()
                .and_then(|root| pm_kernel::model::comp_node(root, snapshot.open_comp().as_deref()))
                .and_then(|comp| {
                    serde_json::from_str::<Value>(&pm_model::json::to_canonical_string(comp)).ok()
                })
                .map(|comp| {
                    crate::verified::plan(&published, self.export_profile(), &comp, start, end)
                })
        };
        let burn_captions = {
            use pm_promedia::export_panel::Format;
            matches!(options.format, Format::Mp4 | Format::Prores | Format::Webm) && options.captions_burn && plan.captions > 0
        };
        let burned = {
            use pm_promedia::export_panel::Format;
            let video = matches!(options.format, Format::Mp4 | Format::Prores | Format::Webm);
            let tick = pm_protocol::common::TICKS_PER_SECOND as f64;
            let (start, end) = (
                settings.range.start.get() as f64 / tick,
                settings.range.end.get() as f64 / tick,
            );
            let rate = f64::from(settings_rate.num) / f64::from(settings_rate.den);
            let snapshot = &published.snapshot;
            snapshot
                .root()
                .filter(|_| video && options.captions_burn && plan.captions > 0)
                .and_then(|root| pm_kernel::model::comp_node(root, snapshot.open_comp().as_deref()))
                .and_then(|comp| {
                    serde_json::from_str::<Value>(&pm_model::json::to_canonical_string(
                        &comp.to_value(),
                    ))
                    .ok()
                })
                .map(|comp| crate::captions_seen::expected(&comp, start, end, rate))
                .unwrap_or_default()
        };
        std::fs::create_dir_all(&request.directory)?;
        let name = request
            .options
            .name
            .clone()
            .or_else(|| project["name"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "Untitled".into());
        let replace = request.options.replace;
        // A jpeg still is written as png beside it, then converted.
        let jpeg = request.options.format == "jpeg";
        let shown = pm_mcp::services::export_file_name(
            &request.directory,
            &name,
            if jpeg { "jpg" } else { options.format.extension() },
            replace,
        );
        let scratch = jpeg.then(|| tempfile::tempdir_in(&request.directory)).transpose()?;
        let output = request.directory.join(&shown);
        let destination = scratch.as_ref().map_or_else(|| output.clone(), |dir| dir.path().join("frame.png"));
        // Caption files beside the video, as a person's export writes them.
        let sidecar = match options.captions_sidecar.as_str() {
            "srt" => Some(pm_captions::CaptionFormat::Srt),
            "vtt" => Some(pm_captions::CaptionFormat::Vtt),
            _ => None,
        };
        let sidecars = sidecar
            .filter(|_| plan.captions > 0)
            .map(|format| {
                crate::export_coordinator::sidecar_files(
                    &published,
                    &options.range,
                    format,
                    &output,
                )
            })
            .unwrap_or_default();
        // Told before the encode: nothing already there is replaced unless
        // the agent asked to.
        let existing = crate::export_coordinator::existing_outputs(&output, &sidecars);
        if !replace && let Some(first) = existing.first() {
            return Err(Error::invalid(format!(
                "“{}” is already in the export folder, and nothing there is replaced without replace true.",
                crate::export_coordinator::shown_name(first)
            )));
        }
        // Listed in Background Tasks beside the person's exports, where it can
        // be watched and cancelled.
        let task = crate::export_coordinator::AgentExport::start_with_cancel(
            &name, &frozen.project_id, plan.frames, request.cancel.clone(),
        )
        .map_err(failed)?;
        // Cancel in Background Tasks ends the wait for extensions too.
        #[cfg(target_os = "linux")]
        let resources = Resources::default();
        #[cfg(target_os = "macos")]
        let resources = match self.resources(&published, true, &|| task.cancelled()) {
            Ok(resources) => resources,
            Err(_) if task.cancelled() => {
                task.finish(Err("cancelled".into()));
                return Err(cancelled());
            }
            Err(error) => {
                task.finish(Err(error.to_string()));
                return Err(failed(error));
            }
        };
        if task.cancelled() {
            task.finish(Err("cancelled".into()));
            return Err(cancelled());
        }
        let handle = match self.start(
            &published,
            settings,
            destination,
            replace,
            false,
            false,
            false,
            request.options.studio_quality.clone(),
            request.options.studio_render_scale,
            resources,
        ) {
            Ok(handle) => handle,
            Err(error) => {
                task.finish(Err(error.to_string()));
                return Err(failed(error));
            }
        };
        let started = Instant::now();
        while !matches!(
            handle.status().state,
            JobState::Done | JobState::Failed | JobState::Cancelled
        ) {
            if task.cancelled() {
                handle.cancel();
                break;
            }
            let frames = (handle.status().progress * plan.frames as f64).round() as u64;
            task.progress(frames, plan.frames);
            self.progress.lock().unwrap().insert(
                frozen.document_id,
                Progress {
                    frames,
                    total: Some(plan.frames),
                    encoder: None,
                    seconds: started.elapsed().as_secs_f64(),
                },
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        self.progress.lock().unwrap().remove(&frozen.document_id);
        if task.cancelled() && handle.status().state != JobState::Done {
            let _ = handle.wait();
            task.finish(Err("cancelled".into()));
            return Err(cancelled());
        }
        let size = (settings_size.width, settings_size.height);
        let fps = settings_rate.num as f64 / settings_rate.den as f64;
        let seconds = plan.frames as f64 / fps.max(1e-6);
        let result = finished(handle).and_then(|(path, notes)| {
            if !jpeg {
                return Ok((path, notes));
            }
            let picture = image::open(&path).map_err(failed)?.to_rgb8();
            let out = atomic_output(&output, replace)?;
            let file = std::fs::File::create_new(out.temp_path())?;
            image::codecs::jpeg::JpegEncoder::new_with_quality(file, 92)
                .encode_image(&picture)
                .map_err(failed)?;
            Ok((out.commit().map_err(failed)?, notes))
        }).and_then(|(path, mut notes)| {
            crate::export_coordinator::write_sidecars(&sidecars, replace).map_err(failed)?;
            // The file read back: its words heard against the edit's, every
            // cue against when its words are said and what the frames show
            // (w257). Without a plan, the six-cue look of w243.
            let verified = verify_plan.as_ref().map(|p| crate::verified::check(&path, p, size, fps, burn_captions));
            let captions = match &verified {
                Some(v) if burn_captions => Some(v["captions"].clone()),
                Some(_) => None,
                None => crate::captions_seen::check(&path, &burned, size),
            };
            match &verified {
                Some(v) => notes.extend(crate::verified::note(v)),
                None => notes.extend(captions.as_ref().and_then(crate::captions_seen::note)),
            }
            Ok(pm_mcp::services::VideoDelivered {
                path,
                size: Some(size),
                fps: Some(fps),
                notes,
                codec: Some(codec_name),
                seconds: Some(seconds),
                captions,
                verified,
            })
        });
        task.finish(result.as_ref().map(|_| ()).map_err(|e| e.message.clone()));
        result
    }
    fn video_progress(&self, document: u64) -> Option<Progress> {
        self.progress
            .lock()
            .unwrap()
            .get(&document)
            .cloned()
    }
}
