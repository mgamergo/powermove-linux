//! MCP reads frozen source media through the same renderer and mixer on both desktops.
#[cfg(target_os = "macos")]
use super::EngineJobs;
#[cfg(target_os = "linux")]
use super::LinuxEngine as EngineJobs;
use super::export::failed;
use crate::audio_fixes::loudness::{measure_mix, span_loudness};
use anyhow::{Context, Result as AnyResult};
use pm_mcp::{
    CaptureRequest, EngineHook, Error, Result,
    media_tools::{
        FrameRequest, MediaSource, Probe, SheetOutput, SheetPlan, SheetRequest, Waveform,
        WaveformRequest,
    },
    services::{FrozenProject, Image, MediaRequest},
};
use pm_protocol::common::{Size, Ticks};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// A media file's peak envelope and loudness blocks, decoded once and kept
/// (the last few files, keyed by file, size, change time, streams and
/// timing): every waveform read of the same media slices them instead of
/// decoding the whole file again (w227: up to 4.6 s a read in a reel pass).
type Measured = Arc<(Vec<f64>, f64, pm_audio::loudness::Blocks)>;
fn measured_audio(
    path: &std::path::Path,
    streams: &[Option<usize>],
    timing: pm_media::clip::ClipTiming,
    buckets: f64,
) -> Result<Measured> {
    static KEPT: Mutex<Vec<(String, Measured)>> = Mutex::new(Vec::new());
    let stamp = std::fs::metadata(path)
        .ok()
        .map(|m| (m.len(), m.modified().ok()));
    let key = format!("{path:?}|{stamp:?}|{streams:?}|{timing:?}|{buckets}");
    if let Some((_, hit)) = KEPT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(k, _)| *k == key)
    {
        return Ok(hit.clone());
    }
    let (envelope, rate) = pm_audio::waveform::clip_envelope(path, streams, timing, buckets)
        .map_err(|_| Error::invalid("This media has no audio."))?;
    let blocks = pm_audio::loudness::clip_blocks(path, streams, timing)
        .map_err(|_| Error::invalid("This media has no audio."))?;
    let measured: Measured =
        Arc::new((envelope.into_iter().map(f64::from).collect(), rate, blocks));
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    kept.retain(|(k, _)| *k != key);
    if kept.len() >= 6 {
        kept.remove(0);
    }
    kept.push((key, measured.clone()));
    Ok(measured)
}

/// The file a media request plays and the streams and timing its clip
/// hears.
fn heard(
    jobs: &EngineJobs,
    request: &MediaRequest,
) -> Result<(PathBuf, Vec<Option<usize>>, pm_media::clip::ClipTiming)> {
    let path = jobs.original(request)?;
    let published = jobs.published(&request.snapshot)?;
    let record = request
        .asset
        .as_ref()
        .and_then(|asset| asset["id"].as_str())
        .and_then(|id| published.snapshot.root()?.get("assets")?.get(id));
    let streams = pm_audio::graph::selected_streams(record);
    if streams.is_empty() {
        return Err(Error::invalid("This media's audio streams are all off."));
    }
    // A file read by path is heard as it would play once imported (w262:
    // a camera whose picture starts a frame after its sound aligned a frame
    // apart by path and by asset).
    let timing = match record {
        Some(_) => pm_audio::graph::clip_timing(record),
        None => pm_media::clip::ClipTiming::of_asset(Some(
            pm_media::clip::ClipTiming::imported() as f64
        )),
    };
    Ok((path, streams, timing))
}

impl EngineHook for EngineJobs {
    fn capture(&self, _: &CaptureRequest) -> Result<Value> {
        Err(Error::invalid("Frame capture needs a frozen project"))
    }
    #[cfg(target_os = "macos")]
    fn prepare_definitions(&self, project: &str, document: u64, revision: u64) -> Result<()> {
        self.prepare_definitions_on_host(project, document, revision)
    }
    #[cfg(target_os = "macos")]
    fn eval_registrations(&self, project: &str, document: u64, revision: u64) -> Result<Value> {
        self.eval_registrations_on_host(project, document, revision)
    }
    #[cfg(target_os = "macos")]
    fn extension_probe(
        &self,
        project: &str,
        document: u64,
        revision: u64,
        ids: &[String],
    ) -> Result<Value> {
        self.extension_probe_on_host(project, document, revision, ids)
    }
    #[cfg(target_os = "macos")]
    fn measure_frame_time(
        &self,
        project: &str,
        document: u64,
        revision: u64,
        args: &Value,
    ) -> Result<Value> {
        self.measure_frame_time_on_host(project, document, revision, args)
    }
    fn render_effect_lab(
        &self,
        request: &pm_mcp::effect_lab::Request,
        context: &pm_mcp::effect_lab::Context,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<pm_mcp::services::ToolOutput> {
        use pm_mcp::effect_lab::Backdrop;
        use std::time::Instant;
        #[cfg(target_os = "macos")]
        use super::{Capture, EXTENSIONS_WAIT, MCP_LOOK, frame};
        #[cfg(target_os = "linux")]
        const EXTENSIONS_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

        let deadline = Instant::now() + EXTENSIONS_WAIT;
        let stop = || cancelled() || Instant::now() >= deadline;
        if stop() {
            return Err(Error::invalid("The effect lab render was cancelled."));
        }
        let definition = self.lab_definition(request, context, &stop)?;
        #[cfg(target_os = "linux")]
        let mut notice = None;

        let backdrop = if let Backdrop::Composition {
            composition_id,
            time,
        } = &request.backdrop
        {
            let frozen = context
                .project
                .as_ref()
                .ok_or_else(|| Error::invalid("Open the backdrop's project first."))?;
            let mut published =
                (*self.published_at(&frozen.id, frozen.document, frozen.revision)?).clone();
            published.snapshot =
                pm_mcp::automation::composition_snapshot(&published.snapshot, composition_id)?;
            let published = Arc::new(published);
            let root = published
                .snapshot
                .root()
                .ok_or_else(|| Error::invalid("No open project"))?;
            let comp = pm_kernel::model::comp_node(root, Some(composition_id)).unwrap_or(root);
            let number = |key| comp.get(key).and_then(pm_model::Node::as_f64);
            let duration = number("dur").unwrap_or(10.);
            if *time >= duration {
                return Err(Error::invalid(
                    "Choose a time within the backdrop composition.",
                ));
            }
            #[cfg(target_os = "macos")]
            {
                let resources = self.resources(&published, true, &stop).map_err(failed)?;
                std::fs::create_dir_all(&self.cache)?;
                Some(
                    frame(
                        self,
                        &published,
                        number("fps").unwrap_or(30.),
                        *time,
                        Size::new(request.width, request.height),
                        MCP_LOOK,
                        &stop,
                        Capture::AgentStill,
                        resources,
                    )
                    .map_err(failed)?,
                )
            }
            #[cfg(target_os = "linux")]
            {
                use crate::seams::extensions::{
                    ExtensionCapabilityGate, LinuxExtensionCapability, preview_preflight,
                };
                notice = preview_preflight(
                    &published.snapshot.document,
                    composition_id,
                    &LinuxExtensionCapability.hosting(),
                )
                .preview_notice();
                let frames = self.capture_frames(
                    &published,
                    &[*time],
                    [request.width, request.height],
                    Some(deadline.saturating_duration_since(Instant::now())),
                ).map_err(failed)?;
                frames.into_iter().next()
            }
        } else {
            None
        };
        let output = crate::effect_lab::render(request, context, &definition, backdrop.as_deref(), &stop)
            .map_err(|error| Error::invalid(error.to_string()))?;
        #[cfg(target_os = "linux")]
        if let Some(notice) = notice {
            let mut output = output;
            output.value["backdropWarning"] = json!(notice);
            return Ok(output);
        }
        Ok(output)
    }
    fn scene3d_assets(
        &self,
        frozen: &FrozenProject,
    ) -> Result<Arc<dyn pm_scene3d::geometry::AssetGeometry>> {
        let published = self.published(frozen)?;
        let media = crate::media::for_session(
            &published.snapshot,
            &published.media,
            published.path.as_deref(),
            &crate::media::cache_root(self.export_profile()),
        )
        .map_err(failed)?;
        Ok(Arc::new(pm_scene3d::geometry::FileAssets::new(
            media.catalog.originals.into_iter().collect(),
        )))
    }
    fn capture_snapshot(&self, request: &CaptureRequest, frozen: &FrozenProject) -> Result<Value> {
        use base64::Engine as _;
        let images: Vec<_> = self
            .snapshot_frames(request, frozen)?
            .into_iter()
            .map(|bytes| {
                format!(
                    "data:image/png;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(bytes)
                )
            })
            .collect();
        Ok(json!({"times": request.times, "images": images}))
    }
    #[cfg(target_os = "macos")]
    fn layout(&self, request: &FrameRequest) -> Result<pm_mcp::media_tools::Layout> {
        self.layout_on_host(request)
    }
    #[cfg(target_os = "macos")]
    fn faces(&self, request: &FrameRequest) -> Result<Vec<[f64; 4]>> {
        self.faces_on_host(request)
    }
    fn composition_sheets(&self, sheets: &[SheetRequest]) -> Result<Vec<SheetOutput>> {
        let mut out = Vec::with_capacity(sheets.len());
        for request in sheets {
            let times: Vec<_> = request.cells.iter().map(|cell| cell.source).collect();
            let cells = self
                .sheet_frames(request, &times)?
                .into_iter()
                .map(|bytes| decode_png(&bytes))
                .collect::<AnyResult<Vec<_>>>()
                .map_err(failed)?;
            if cells.is_empty() {
                break;
            }
            let aspect = request.plan.cell_width as f64 / request.plan.cell_height as f64;
            let plan = pm_mcp::media_tools::plan_sheet(
                cells.len(),
                aspect,
                Some(request.plan.columns).filter(|_| cells.len() == request.cells.len()),
            );
            out.push(SheetOutput {
                image: sheet(&cells, &plan, &cell_labels(request))?,
                completed: cells.len(),
                left_out: Vec::new(),
            });
        }
        Ok(out)
    }
    fn resolve_media(&self, request: &MediaRequest) -> Result<MediaSource> {
        let path = self.original(request)?;
        let timing = pm_media::probe::probe_timing(&path).map_err(failed)?;
        Ok(MediaSource {
            asset: request.asset.clone().unwrap_or_default(),
            duration: seconds(timing.duration_us),
            proxy: false,
            layer: None,
        })
    }
    fn probe(&self, request: &MediaRequest, _: &MediaSource) -> Result<Probe> {
        let probe = pm_media::probe::probe(&self.original(request)?)
            .map_err(failed)?
            .probe;
        let fps = probe.video.as_ref().and_then(|video| {
            video
                .nominal_rate
                .as_ref()
                .map(|rate| rate.rate.num() as f64 / rate.rate.den() as f64)
        });
        let video = probe
            .video
            .iter()
            .map(|video| {
                // How the picture is encoded (log curves included) and turned.
                let colour = &video.color.interpreted;
                // The picture's own frames and span (w262: agents worked the
                // frame count out from the container's length and came out a
                // frame or two short at 29.97).
                let [num, den] = video.timebase;
                let at = |pts: i64| (den != 0).then(|| (pts as f64 * num as f64 / den as f64 * 1e6).round() / 1e6);
                json!({"index":probe.video_stream,"codec":video.codec.codec,"width":video.width,
                    "height":video.height,"fps":fps,"frames":video.frames,
                    "pictureStart":at(video.start_pts),"pictureEnd":at(video.end_pts),"alpha":video.alpha.is_some(),
                    "rotation":video.rotation.unwrap_or(0.),"variableRate":video.variable_rate,
                    "color":{"primaries":colour.primaries,"transfer":colour.transfer,
                        "matrix":colour.matrix,"range":colour.range,"bitDepth":colour.bit_depth,
                        "hdr":video.color.hdr.as_ref().map(|h| h.label())}})
            })
            .collect();
        let mut audio = vec![];
        let mut other = 0;
        for stream in &probe.streams {
            match &stream.audio {
                Some(a) => audio.push(json!({"index":stream.index,"codec":a.codec,
                    "sampleRate":a.sample_rate,"channels":a.channels})),
                None if Some(stream.index) != probe.video_stream => other += 1,
                None => {}
            }
        }
        let duration = seconds(probe.duration_us);
        Ok(Probe {
            format: Some(probe.container.clone()),
            duration,
            start: seconds(probe.start_us).unwrap_or(0.),
            bitrate_kbps: duration
                .filter(|d| *d > 0.)
                .map(|d| probe.size as f64 * 8. / d / 1000.),
            video,
            audio,
            other_streams: other,
        })
    }
    /// Scene changes in a window of source footage: small frames at two a
    /// second (fewer on long windows) compared by a coarse luma grid and
    /// histogram; a sharp change starts a new visual state. Picks the longest
    /// states (up to `maximum`), each at its middle, with when it began.
    fn scan(&self, r: &pm_mcp::media_tools::ScanRequest) -> Result<pm_mcp::media_tools::Scan> {
        use pm_mcp::media_tools::{Scan, ScanPick};
        let span = (r.end - r.start).max(0.);
        let step = (span / 240.).max(0.5);
        let times: Vec<f64> = (0..)
            .map(|i| r.start + i as f64 * step)
            .take_while(|t| *t < r.end - 1e-3)
            .collect();
        if times.is_empty() {
            return Ok(Scan {
                picks: vec![],
                distinct_states: 0,
            });
        }
        let frames = self.source_frames(&r.request, &times, (64, 36))?;
        // A frame's look: the mean luma of a 4×4 grid and a 16-bin histogram.
        let look = |(pixels, w, h): &Rgba| -> Vec<f64> {
            let (w, h) = (*w as usize, *h as usize);
            let mut grid = vec![0f64; 16];
            let mut bins = vec![0f64; 16];
            let mut counts = vec![0f64; 16];
            for y in 0..h {
                for x in 0..w {
                    let at = (y * w + x) * 4;
                    let Some(p) = pixels.get(at..at + 3) else {
                        continue;
                    };
                    let luma =
                        (0.2126 * p[0] as f64 + 0.7152 * p[1] as f64 + 0.0722 * p[2] as f64) / 255.;
                    let cell = (y * 4 / h.max(1)) * 4 + x * 4 / w.max(1);
                    grid[cell] += luma;
                    counts[cell] += 1.;
                    bins[((luma * 16.) as usize).min(15)] += 1.;
                }
            }
            let total = (w * h).max(1) as f64;
            grid.iter()
                .zip(&counts)
                .map(|(sum, n)| sum / n.max(1.))
                .chain(bins.iter().map(|b| b / total))
                .collect()
        };
        let looks: Vec<Vec<f64>> = frames.iter().map(look).collect();
        let distance = |a: &[f64], b: &[f64]| {
            a.iter().zip(b).map(|(x, y)| (x - y).abs()).sum::<f64>() / a.len() as f64
        };
        let diffs: Vec<f64> = looks
            .windows(2)
            .map(|pair| distance(&pair[0], &pair[1]))
            .collect();
        let mean = diffs.iter().sum::<f64>() / diffs.len().max(1) as f64;
        let spread = (diffs.iter().map(|d| (d - mean).powi(2)).sum::<f64>()
            / diffs.len().max(1) as f64)
            .sqrt();
        let threshold = (mean + 3. * spread).max(0.06);
        // States between sharp changes: (first frame, last frame).
        let mut states = vec![];
        let mut first = 0;
        for (i, d) in diffs.iter().enumerate() {
            if *d > threshold {
                states.push((first, i));
                first = i + 1;
            }
        }
        states.push((first, times.len() - 1));
        let starts = |s: usize| {
            if s == 0 {
                r.start
            } else {
                (times[s - 1] + times[s]) / 2.
            }
        };
        let mut longest: Vec<(usize, usize)> = states.clone();
        longest.sort_by(|a, b| (b.1 - b.0).cmp(&(a.1 - a.0)).then(a.0.cmp(&b.0)));
        longest.truncate(r.maximum.max(1));
        longest.sort();
        let picks = longest
            .iter()
            .map(|&(a, b)| ScanPick {
                time: (times[a] + times[b]) / 2.,
                since: (a > 0).then(|| starts(a)),
            })
            .collect();
        Ok(Scan {
            picks,
            distinct_states: states.len(),
        })
    }
    /// Shots and transitions over a window of source footage (w251): small
    /// frames at about four a second (fewer on long windows) read by
    /// `pm_mcp::structure`, then the faces and text on each shot from two
    /// larger frames inside it. Kept per file and window: a programme read
    /// once serves every script after it.
    fn structure(
        &self,
        r: &pm_mcp::media_tools::StructureRequest,
    ) -> Result<pm_mcp::media_tools::Structure> {
        use pm_mcp::media_tools::{Structure, StructureShot};
        type Key = (Footage, u64, Option<std::time::SystemTime>, u64, u64);
        static KEPT: Mutex<Vec<(Key, Structure)>> = Mutex::new(vec![]);
        let footage = self.footage(&r.request)?;
        let file = std::fs::metadata(&footage.path)?;
        let key = (
            footage,
            file.len(),
            file.modified().ok(),
            r.start.to_bits(),
            r.end.to_bits(),
        );
        if let Some(s) = KEPT
            .lock()
            .ok()
            .and_then(|k| k.iter().find(|(k, _)| *k == key).map(|(_, s)| s.clone()))
        {
            return Ok(s);
        }
        let span = (r.end - r.start).max(0.);
        let step = (span / 720.).max(0.25);
        let times: Vec<f64> = (0..)
            .map(|i| r.start + i as f64 * step)
            .take_while(|t| *t < r.end - 1e-3)
            .collect();
        if times.len() < 2 {
            return Err(Error::invalid(
                "The window is too short to read its structure.",
            ));
        }
        // Refine each cut on the same decoder and device as the first pass.
        let mut renderer = pm_render::Renderer::headless().map_err(failed)?;
        let footage = &key.0;
        let small = footage.frames(&mut renderer, &times, (64, 36))?;
        if small.len() != times.len() {
            return Err(Error::invalid(
                "Engine did not return every requested media frame",
            ));
        }
        let looks: Vec<pm_mcp::structure::Look> = small
            .iter()
            .map(|(p, w, h)| pm_mcp::structure::look(p, *w, *h))
            .collect();
        let probe = self.probe(&r.request, &r.source).ok();
        let fps = probe
            .as_ref()
            .and_then(|p| p.video.first().and_then(|v| v["fps"].as_f64()))
            .filter(|f| *f > 1.)
            .unwrap_or(30.);
        // Each hard cut narrowed to the frame (a card's first frame is the
        // card's, never the shot before): a few more small frames per cut.
        let mut boundaries = pm_mcp::structure::boundaries(&times, &looks);
        for b in boundaries
            .iter_mut()
            .filter(|b| b.kind == pm_mcp::structure::Transition::Cut)
            .take(400)
        {
            *b = pm_mcp::structure::refine_cut(b, 1. / fps, |t| {
                footage
                    .frames(&mut renderer, &[t], (64, 36))
                    .ok()?
                    .first()
                    .map(|(p, w, h)| pm_mcp::structure::look(p, *w, *h))
            });
            // On the frame grid, at the new shot's first frame: the old shot
            // ends where the new one starts (w263: the old shot's end was its
            // last frame's start, a frame before the next shot, so a split
            // between the two, or at their midpoint, landed a frame early).
            let frame = |t: f64| (t * fps + 1e-6).floor() / fps;
            let (a, z) = (frame(b.start), frame(b.end));
            let at = if z > a { z } else { a + 1. / fps };
            *b = pm_mcp::structure::Boundary {
                kind: b.kind,
                start: at,
                end: at,
            };
        }
        let shots = pm_mcp::structure::assemble(&times, &looks, &boundaries, r.start, r.end);
        #[cfg(target_os = "macos")]
        let shots = {
            // Faces and text on each shot, from frames at a third and two thirds
            // of it, at the picture's aspect (the first 120 shots).
            // At the picture's shape as it plays (a phone clip turned 90° reads
            // taller than wide; squashed, Vision finds no face in it).
            let (w, h) = probe
                .as_ref()
                .and_then(|p| {
                    p.video.first().and_then(|v| {
                        let (w, h) = (v["width"].as_f64()?, v["height"].as_f64()?);
                        Some(
                            if (v["rotation"].as_f64().unwrap_or(0.).abs() % 180. - 90.).abs() < 1.
                            {
                                (h, w)
                            } else {
                                (w, h)
                            },
                        )
                    })
                })
                .unwrap_or((16., 9.));
            let k = (384f64.powi(2) / (w * h).max(1.)).sqrt();
            let size = (
                ((w * k / 2.).round().max(8.) as u32) * 2,
                ((h * k / 2.).round().max(8.) as u32) * 2,
            );
            const READ: usize = 120;
            let probes: Vec<f64> = shots
                .iter()
                .take(READ)
                .flat_map(|s| {
                    [
                        s.start + (s.end - s.start) / 3.,
                        s.start + 2. * (s.end - s.start) / 3.,
                    ]
                })
                .collect();
            let big = if probes.is_empty() {
                vec![]
            } else {
                footage
                    .frames(&mut renderer, &probes, size)
                    .unwrap_or_default()
            };
            let read = big.len() == probes.len();
            let texts = if read {
                crate::faces::text(&big)
            } else {
                vec![]
            };
            shots
                .into_iter()
                .enumerate()
                .map(|(i, shot)| {
                    let here = read && i < READ;
                    StructureShot {
                        faces: here.then(|| crate::faces::detect(&big[2 * i..2 * i + 2])),
                        // The text both frames show (a card holds still; a
                        // caption over moving footage changes): the frame
                        // with less of it.
                        text: here.then(|| {
                            let (a, b) = (&texts[2 * i], &texts[2 * i + 1]);
                            let area = |v: &Vec<[f64; 4]>| {
                                v.iter().map(|r| (r[2] - r[0]) * (r[3] - r[1])).sum::<f64>()
                            };
                            if area(a) <= area(b) {
                                a.clone()
                            } else {
                                b.clone()
                            }
                        }),
                        shot,
                    }
                })
                .collect()
        };
        #[cfg(target_os = "linux")]
        let shots = shots
            .into_iter()
            .map(|shot| StructureShot {
                shot,
                faces: None,
                text: None,
            })
            .collect();
        let out = Structure {
            step,
            boundaries,
            shots,
        };
        if let Ok(mut k) = KEPT.lock() {
            if k.len() >= 16 {
                k.remove(0);
            }
            k.push((key, out.clone()));
        }
        Ok(out)
    }
    /// The picture's change between two source moments: small frames, the
    /// mean absolute difference of their 8×8 luma grids (0–1). A still shot
    /// (a ceiling, a slide) reads near 0; a face or subject that moved, more.
    fn compare_frames(&self, r: &pm_mcp::media_tools::CompareRequest) -> Result<Vec<f64>> {
        let times: Vec<f64> = r.pairs.iter().flat_map(|&(a, b)| [a, b]).collect();
        let frames = self.source_frames(&r.request, &times, (64, 36))?;
        if frames.len() != times.len() {
            return Err(Error::invalid(
                "Engine did not return every requested media frame",
            ));
        }
        Ok(frames.chunks_exact(2).map(picture_change).collect())
    }
    /// Each pair in full (w236): the change as `compare_frames` reads it,
    /// the slide that best lines the two small pictures up (within 4 px of
    /// 64×36), and each side's faces read at the source's aspect.
    fn compare_pictures(
        &self,
        r: &pm_mcp::media_tools::CompareRequest,
    ) -> Result<Vec<pm_mcp::media_tools::PictureCompare>> {
        let times: Vec<f64> = r.pairs.iter().flat_map(|&(a, b)| [a, b]).collect();
        let small = self.source_frames(&r.request, &times, (64, 36))?;
        #[cfg(target_os = "macos")]
        let big = {
            let (w, h) = r.size.unwrap_or((16., 9.));
            let k = (384f64.powi(2) / (w * h).max(1.)).sqrt();
            let face_size = (
                ((w * k / 2.).round().max(8.) as u32) * 2,
                ((h * k / 2.).round().max(8.) as u32) * 2,
            );
            let big = self.source_frames(&r.request, &times, face_size)?;
            if big.len() != times.len() {
                return Err(Error::invalid(
                    "Engine did not return every requested media frame",
                ));
            }
            big
        };
        if small.len() != times.len() {
            return Err(Error::invalid(
                "Engine did not return every requested media frame",
            ));
        }
        Ok(small
            .chunks_exact(2)
            .enumerate()
            .map(|(_i, pair)| pm_mcp::media_tools::PictureCompare {
                change: picture_change(pair),
                shift: Some(picture_shift(&pair[0], &pair[1])),
                #[cfg(target_os = "linux")]
                faces: Default::default(),
                #[cfg(target_os = "macos")]
                faces: [
                    crate::faces::detect(std::slice::from_ref(&big[2 * _i])),
                    crate::faces::detect(std::slice::from_ref(&big[2 * _i + 1])),
                ],
            })
            .collect())
    }
    fn sample(&self, request: &FrameRequest) -> Result<Vec<Image>> {
        let times: Vec<f64> = request.frames.iter().map(|f| f.source).collect();
        self.source_frames(&request.request, &times, (request.width, request.height))?
            .iter()
            .map(|(pixels, w, h)| image(pixels, *w, *h))
            .collect()
    }
    fn insets(&self, request: &FrameRequest) -> Result<Vec<[f64; 4]>> {
        let times: Vec<f64> = request.frames.iter().map(|f| f.source).collect();
        let frames =
            self.source_frames(&request.request, &times, (request.width, request.height))?;
        Ok(crate::insets::detect(&frames))
    }
    fn luma(&self, request: &FrameRequest, regions: &[[f64; 4]]) -> Result<Vec<Vec<[f64; 4]>>> {
        let times: Vec<f64> = request.frames.iter().map(|f| f.source).collect();
        let frames =
            self.source_frames(&request.request, &times, (request.width, request.height))?;
        Ok(crate::backdrop::regions(&frames, regions))
    }
    fn sheet(&self, request: &SheetRequest) -> Result<Image> {
        let times: Vec<f64> = request.cells.iter().map(|c| c.source).collect();
        let size = (request.plan.cell_width, request.plan.cell_height);
        let cells = self.source_frames(&request.request, &times, size)?;
        sheet(&cells, &request.plan, &cell_labels(request))
    }
    /// Where b sounds against a: cross-correlation of their loudness
    /// contours (`pm_audio::align`), at 1 ms.
    fn align(&self, request: &pm_mcp::media_tools::AlignRequest) -> Result<Value> {
        let contour = |l: &pm_mcp::media_tools::Listen| -> Result<(Vec<f32>, f64)> {
            let (path, streams, timing) = heard(self, &l.request)?;
            let levels = pm_audio::waveform::clip_levels(&path, &streams, timing, 1000.)
                .map_err(|_| Error::invalid("This media has no audio."))?;
            let at = |t: f64| ((t.max(0.) * levels.rate) as usize).min(levels.rms.len());
            let rms = levels.rms[at(l.start)..at(l.end)]
                .iter()
                .map(|[x, y]| (x + y) / 2.)
                .collect();
            Ok((rms, levels.rate))
        };
        let ((a, rate), (b, b_rate)) = (contour(&request.a)?, contour(&request.b)?);
        // Both at a's rate (rates differ by a hair across sample rates).
        let b: Vec<f32> = if (b_rate - rate).abs() > 1e-6 {
            (0..((b.len() as f64) * rate / b_rate) as usize)
                .map(|i| b[((i as f64 * b_rate / rate) as usize).min(b.len() - 1)])
                .collect()
        } else {
            b
        };
        let Some(found) = pm_audio::align::align(&a, &b, rate, request.search) else {
            return Err(Error::invalid(
                "The two recordings share too little sound to line up (each needs a few seconds of it).",
            ));
        };
        let r = |v: f64, d: i32| (v * 10f64.powi(d)).round() / 10f64.powi(d);
        // Offsets between the windows, back to the full sources' seconds.
        let shift = request.b.start - request.a.start;
        Ok(json!({
            "offset": r(found.offset + shift, 4),
            "confidence": r(found.confidence, 2),
            "correlation": r(found.correlation, 3),
            "runnerUp": found.runner_up.map(|(o, c)| json!({"offset": r(o + shift, 2), "correlation": r(c, 3)})),
            "driftPpm": found.drift_ppm.map(|d| r(d, 1)),
            "overlap": [r(found.overlap.0 + request.a.start, 3), r(found.overlap.1 + request.a.start, 3)],
            "windows": found.windows.iter().map(|(t, o, c)| json!([r(t + request.a.start, 2), r(o + shift, 4), r(*c, 3)])).collect::<Vec<_>>(),
        }))
    }
    /// Tempo, beats, bars and onsets of what the source plays
    /// (`pm_audio::beats`), from its sound at about 11 kHz.
    fn beats(&self, request: &pm_mcp::media_tools::BeatsRequest) -> Result<Value> {
        let l = &request.listen;
        if l.end - l.start > 1200. {
            return Err(Error::invalid(
                "Beats read at most 20 minutes at a time: pass start and end.",
            ));
        }
        let (path, streams, timing) = heard(self, &l.request)?;
        let (samples, rate) =
            pm_audio::waveform::clip_mono(&path, &streams, timing, l.start, l.end, 11025.)
                .map_err(|_| Error::invalid("This media has no audio."))?;
        let b = pm_audio::beats::beats(&samples, rate, request.tempo_hint);
        let r = |v: f64, d: i32| (v * 10f64.powi(d)).round() / 10f64.powi(d);
        let at = |t: f64| r(t + l.start, 3);
        Ok(json!({
            "tempo": r(b.tempo, 2),
            "tempoConfidence": r(b.tempo_confidence, 2),
            "alternatives": b.alternatives.iter().map(|(bpm, s)| json!({"tempo": bpm, "score": s})).collect::<Vec<_>>(),
            "meter": b.meter,
            "beats": b.beats.iter().map(|t| at(*t)).collect::<Vec<_>>(),
            "beatStrength": b.beat_strength,
            "downbeats": b.downbeats.iter().map(|t| at(*t)).collect::<Vec<_>>(),
            "downbeatConfidence": r(b.downbeat_confidence, 2),
            "onsets": b.onsets.iter().map(|(t, s)| json!([at(*t), r(*s, 2)])).collect::<Vec<_>>(),
        }))
    }
    /// Loudness and silences of what the mix plays from the asset: its heard
    /// streams on its clip's timeline (`pm_audio::waveform::clip_envelope`).
    fn waveform(&self, request: &WaveformRequest) -> Result<Waveform> {
        const BUCKETS_PER_SECOND: f64 = 100.;
        let (path, streams, timing) = heard(self, &request.request)?;
        let measured = measured_audio(&path, &streams, timing, BUCKETS_PER_SECOND)?;
        let (envelope, rate, blocks) = (&measured.0, measured.1, &measured.2);
        let bucket_at = |time: f64| ((time * rate) as usize).min(envelope.len());
        let span = &envelope[bucket_at(request.start)..bucket_at(request.end)];
        let peak = span.iter().copied().fold(0., f64::max);
        let threshold = 10f64.powf(request.threshold_db / 20.);
        let mut silences = vec![];
        let mut quiet = None;
        for (index, level) in span.iter().chain([&f64::MAX]).enumerate() {
            let time = request.start + index as f64 / rate;
            match (quiet, *level < threshold) {
                (None, true) => quiet = Some(time),
                (Some(start), false) => {
                    if time - start >= request.min_silence {
                        silences.push([start, time.min(request.end)]);
                    }
                    quiet = None;
                }
                _ => {}
            }
        }
        let picture = if request.image && !span.is_empty() {
            const HEIGHT: u32 = 120;
            let mut pixels = vec![0u8; (request.width * HEIGHT * 4) as usize];
            for x in 0..request.width as usize {
                let level = span[x * span.len() / request.width as usize].min(1.);
                let reach = (level * HEIGHT as f64 / 2.) as i64;
                for offset in -reach..=reach {
                    let y = (HEIGHT as i64 / 2 + offset).clamp(0, HEIGHT as i64 - 1) as usize;
                    let at = (y * request.width as usize + x) * 4;
                    pixels[at..at + 4].copy_from_slice(&[255; 4]);
                }
            }
            Some(image(&pixels, request.width, HEIGHT)?)
        } else {
            None
        };
        // Programme loudness of the same window, as a mixer reads it
        // (BS.1770 gated integrated loudness and loudness range).
        let measured = blocks.loudness(
            (request.start * 10.).floor().max(0.) as usize,
            (request.end * 10.).ceil().max(0.) as usize,
        );
        let round1 = |v: f64| (v * 10.).round() / 10.;
        let mut loudness = json!({"peakDb":decibels(peak),"clipping":peak >= 1.,
            "integratedLufs":measured.integrated.map(round1),
            "loudnessRangeLu":measured.range.map(round1)});
        if measured.integrated.is_none() {
            loudness["note"] = json!("Every 400 ms block is under the −70 LUFS gate: silence.");
        }
        if !request.spans.is_empty() {
            let read = span_loudness(blocks, 0., envelope, rate, "peakDb", &request.spans);
            loudness["spans"] = read["spans"].clone();
            loudness["groups"] = read["groups"].clone();
        }
        // The peak envelope itself, dBFS per 10 ms (the loudest bucket in
        // each), for edge placement.
        let levels = request.levels.then(|| {
            let slots = ((request.end - request.start) * 100.).round().max(0.) as usize;
            (0..slots)
                .map(|i| {
                    let t = request.start + i as f64 / 100.;
                    let (a, b) = (bucket_at(t), bucket_at(t + 0.01).max(bucket_at(t) + 1));
                    let peak = envelope[a.min(envelope.len())..b.min(envelope.len())]
                        .iter()
                        .copied()
                        .fold(0., f64::max);
                    ((20. * peak.max(1e-5).log10()) * 10.).round() as f32 / 10.
                })
                .collect()
        });
        Ok(Waveform {
            loudness,
            silences,
            image: picture,
            levels,
        })
    }
    /// Measures the composition's rendered audio mix (`measure_mix`).
    fn mix_loudness(
        &self,
        request: &pm_mcp::media_tools::MixLoudnessRequest,
    ) -> Result<pm_mcp::media_tools::MixLoudness> {
        let published = self.published(&request.request.snapshot)?;
        measure_mix(
            &published,
            self.export_profile(),
            request.start,
            request.end,
            &request.spans,
        )
    }
}

pub(crate) type Rgba = (Vec<u8>, u32, u32);

fn picture_change(pair: &[Rgba]) -> f64 {
    let grid = |(pixels, w, h): &Rgba| {
        let (w, h) = (*w as usize, *h as usize);
        let mut sum = [0f64; 64];
        let mut n = [0f64; 64];
        for y in 0..h {
            for x in 0..w {
                let at = (y * w + x) * 4;
                let Some(p) = pixels.get(at..at + 3) else {
                    continue;
                };
                let cell = (y * 8 / h.max(1)) * 8 + x * 8 / w.max(1);
                sum[cell] +=
                    (0.2126 * p[0] as f64 + 0.7152 * p[1] as f64 + 0.0722 * p[2] as f64) / 255.;
                n[cell] += 1.;
            }
        }
        for (level, count) in sum.iter_mut().zip(n) {
            *level /= count.max(1.);
        }
        sum
    };
    let (a, b) = (grid(&pair[0]), grid(&pair[1]));
    a.iter().zip(&b).map(|(x, y)| (x - y).abs()).sum::<f64>() / 64.
}

/// How far one small picture slid to the next: the whole-pixel slide (within
/// 4 px) with the least mean luma difference over the overlap, as a share of
/// the frame (w236). A still shot reads 0; a jump cut on a handheld or a
/// lean, more.
pub(crate) fn picture_shift(a: &Rgba, b: &Rgba) -> f64 {
    let (w, h) = (a.1 as i64, a.2 as i64);
    if w == 0 || h == 0 || (b.1, b.2) != (a.1, a.2) {
        return 0.;
    }
    let luma = |p: &[u8], x: i64, y: i64| -> f64 {
        let at = ((y * w + x) * 4) as usize;
        p.get(at..at + 3).map_or(0., |c| {
            0.2126 * c[0] as f64 + 0.7152 * c[1] as f64 + 0.0722 * c[2] as f64
        })
    };
    let mut best = (f64::INFINITY, 0.);
    for dy in -4i64..=4 {
        for dx in -4i64..=4 {
            let (mut sum, mut n) = (0f64, 0f64);
            for y in dy.max(0)..(h + dy.min(0)) {
                for x in dx.max(0)..(w + dx.min(0)) {
                    sum += (luma(&a.0, x - dx, y - dy) - luma(&b.0, x, y)).abs();
                    n += 1.;
                }
            }
            let mad = sum / n.max(1.);
            let far = ((dx as f64 / w as f64).powi(2) + (dy as f64 / h as f64).powi(2)).sqrt();
            if mad < best.0 - 1e-9 || ((mad - best.0).abs() <= 1e-9 && far < best.1) {
                best = (mad, far);
            }
        }
    }
    best.1
}
pub(crate) fn png(pixels: &[u8], width: u32, height: u32) -> AnyResult<Vec<u8>> {
    let mut bytes = vec![];
    let mut encoder = ::png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(::png::ColorType::Rgba);
    encoder.set_depth(::png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(pixels)?;
    Ok(bytes)
}
pub(crate) fn decode_png(bytes: &[u8]) -> AnyResult<Rgba> {
    let mut decoder = ::png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(::png::Transformations::ALPHA | ::png::Transformations::STRIP_16);
    let mut reader = decoder.read_info()?;
    let mut pixels = vec![0; reader.output_buffer_size().context("Frame too large")?];
    let info = reader.next_frame(&mut pixels)?;
    pixels.truncate(info.buffer_size());
    Ok((pixels, info.width, info.height))
}
/// Nearest-neighbour fit. These frames are for an agent to look at, not deliver.
pub(crate) fn fit(source: &Rgba, width: u32, height: u32) -> Vec<u8> {
    let (pixels, w, h) = source;
    let mut out = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let sx = (x as u64 * *w as u64 / width as u64) as usize;
            let sy = (y as u64 * *h as u64 / height as u64) as usize;
            let at = (sy * *w as usize + sx) * 4;
            out.extend_from_slice(&pixels[at..at + 4]);
        }
    }
    out
}
pub(crate) fn image(pixels: &[u8], width: u32, height: u32) -> Result<Image> {
    let bytes = png(pixels, width, height).map_err(failed)?;
    Ok(Image {
        data: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &bytes),
        mime_type: "image/png".into(),
    })
}
/// Each cell's time as its label ("12.40"), in the sheet's own time base.
fn cell_labels(request: &SheetRequest) -> Vec<String> {
    request
        .cells
        .iter()
        .map(|c| format!("{:.2}", c.composition.unwrap_or(c.source)))
        .collect()
}
/// Digits, a point and a colon, 3×5, one row of bits per line (top first).
fn glyph(ch: char) -> Option<[u8; 5]> {
    Some(match ch {
        '0' => [7, 5, 5, 5, 7],
        '1' => [2, 6, 2, 2, 7],
        '2' => [7, 1, 7, 4, 7],
        '3' => [7, 1, 7, 1, 7],
        '4' => [5, 5, 7, 1, 1],
        '5' => [7, 4, 7, 1, 7],
        '6' => [7, 4, 7, 5, 7],
        '7' => [7, 1, 1, 1, 1],
        '8' => [7, 5, 7, 5, 7],
        '9' => [7, 5, 7, 1, 7],
        '.' => [0, 0, 0, 0, 2],
        ':' => [0, 2, 0, 2, 0],
        '-' => [0, 0, 7, 0, 0],
        _ => return None,
    })
}
/// `text` in white on a dark plate at (x, y) of an RGBA canvas `width`
/// wide, each font pixel `k`×`k`.
fn stamp(canvas: &mut [u8], width: u32, height: u32, x: u32, y: u32, text: &str, k: u32) {
    let chars: Vec<[u8; 5]> = text.chars().filter_map(glyph).collect();
    let (pw, ph) = ((chars.len() as u32 * 4 + 1) * k, 7 * k);
    let mut put = |px: u32, py: u32, rgb: [u8; 3]| {
        if px < width && py < height {
            let i = ((py * width + px) * 4) as usize;
            canvas[i..i + 3].copy_from_slice(&rgb);
            canvas[i + 3] = 255;
        }
    };
    for py in 0..ph {
        for px in 0..pw {
            put(x + px, y + py, [16, 16, 16]);
        }
    }
    for (n, g) in chars.iter().enumerate() {
        for (row, bits) in g.iter().enumerate() {
            for col in 0..3u32 {
                if bits & (4 >> col) != 0 {
                    for dy in 0..k {
                        for dx in 0..k {
                            put(
                                x + (1 + n as u32 * 4 + col) * k + dx,
                                y + (1 + row as u32) * k + dy,
                                [255, 255, 255],
                            );
                        }
                    }
                }
            }
        }
    }
}
fn sheet(cells: &[Rgba], plan: &SheetPlan, labels: &[String]) -> Result<Image> {
    let (cell_w, cell_h) = (plan.cell_width, plan.cell_height);
    let (width, height) = (cell_w * plan.columns as u32, cell_h * plan.rows as u32);
    let mut canvas = vec![0u8; (width * height * 4) as usize];
    for (index, cell) in cells.iter().enumerate() {
        let (column, row) = (index % plan.columns, index / plan.columns);
        let fitted = fit(cell, cell_w, cell_h);
        for line in 0..cell_h as usize {
            let start =
                ((row * cell_h as usize + line) * width as usize + column * cell_w as usize) * 4;
            let source = line * cell_w as usize * 4;
            canvas[start..start + cell_w as usize * 4]
                .copy_from_slice(&fitted[source..source + cell_w as usize * 4]);
        }
        // Its time in the cell's corner (w252: no cell said when it was).
        if let Some(label) = labels.get(index) {
            let k = (cell_h / 60).clamp(1, 4);
            stamp(
                &mut canvas,
                width,
                height,
                column as u32 * cell_w + k,
                row as u32 * cell_h + k,
                label,
                k,
            );
        }
    }
    image(&canvas, width, height)
}
impl EngineJobs {
    fn original(&self, request: &MediaRequest) -> Result<PathBuf> {
        let asset = request
            .asset
            .as_ref()
            .and_then(|asset| asset["id"].as_str())
            .ok_or_else(|| Error::invalid("Supply assetId or layerId."))?;
        // A file read by path (pm.look/measure/probe { path }): not in the project.
        if asset.starts_with("file:")
            && let Some(path) = request.asset.as_ref().and_then(|a| a["path"].as_str())
        {
            return Ok(PathBuf::from(path));
        }
        let published = self.published(&request.snapshot)?;
        crate::media::for_session(
            &published.snapshot,
            &published.media,
            published.path.as_deref(),
            &crate::media::cache_root(self.export_profile()),
        )
        .map_err(failed)?
        .catalog
        .originals
        .remove(asset)
        .ok_or_else(|| Error::invalid("This media's original is offline. Relink it first."))
    }
    /// The asset's source frames at `times` (seconds of its source, as its
    /// layers read them), `width` × `height`, drawn by the renderer the way
    /// every other path reads the file: Interpret Footage, a v1 project's
    /// video reading (`videoColor`), the asset's timing and the image
    /// sequence rule (`pm_render::footage`). Straight RGBA8 for the PNG.
    pub(super) fn source_frames(
        &self,
        request: &MediaRequest,
        times: &[f64],
        size: (u32, u32),
    ) -> Result<Vec<Rgba>> {
        let footage = self.footage(request)?;
        let mut renderer = pm_render::Renderer::headless().map_err(failed)?;
        footage.frames(&mut renderer, times, size)
    }
    fn footage(&self, request: &MediaRequest) -> Result<Footage> {
        let path = self.original(request)?;
        let id = request
            .asset
            .as_ref()
            .and_then(|a| a["id"].as_str())
            .unwrap_or_default();
        let published = self.published(&request.snapshot)?;
        let record = published
            .snapshot
            .root()
            .and_then(|root| root.get("assets"))
            .and_then(|assets| assets.get(id));
        let interpretation = record.and_then(pm_render::footage::interpretation);
        let sequence = record.is_some_and(pm_render::footage::is_sequence);
        Ok(Footage {
            path,
            interpretation,
            sequence,
        })
    }
}

#[derive(PartialEq)]
struct Footage {
    path: PathBuf,
    interpretation: Option<pm_media::interpret::Interpretation>,
    sequence: bool,
}
impl Footage {
    fn frames(
        &self,
        renderer: &mut pm_render::Renderer,
        times: &[f64],
        (width, height): (u32, u32),
    ) -> Result<Vec<Rgba>> {
        let size = Size::new(width, height);
        let ticks = |seconds: f64| {
            Ticks::saturating_from_i128(
                (seconds * pm_protocol::common::TICKS_PER_SECOND as f64).round() as i128,
            )
        };
        let unpremultiply = |mut pixels: Vec<u8>| {
            for px in pixels.chunks_exact_mut(4) {
                let a = u32::from(px[3]);
                if a > 0 && a < 255 {
                    for c in &mut px[..3] {
                        *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
                    }
                }
            }
            (pixels, width, height)
        };
        // A batch of frames per readback (w255: the structure read waited on
        // the GPU once per small frame, hundreds of times a clip); a batch
        // that fails is read a frame at a time.
        let fit = pm_protocol::snapshot::SourceFit::Stretch;
        let mut out = Vec::with_capacity(times.len());
        for chunk in times.chunks(pm_render::Renderer::source_batch_limit(size).max(1)) {
            let at: Vec<Ticks> = chunk.iter().map(|t| ticks(*t)).collect();
            match renderer.source_rgba8_batch(
                &self.path,
                &at,
                size,
                fit,
                self.interpretation.as_ref(),
                self.sequence,
            ) {
                Ok(frames) if frames.len() == chunk.len() => {
                    out.extend(frames.into_iter().map(unpremultiply))
                }
                _ => {
                    for &time in &at {
                        let pixels = renderer
                            .source_rgba8_export(
                                &self.path,
                                time,
                                size,
                                fit,
                                self.interpretation.as_ref(),
                                self.sequence,
                            )
                            .map_err(failed)?;
                        out.push(unpremultiply(pixels));
                    }
                }
            }
        }
        Ok(out)
    }
}
fn seconds(micros: Option<i64>) -> Option<f64> {
    micros.map(|us| us as f64 / 1_000_000.)
}
fn decibels(level: f64) -> f64 {
    (20. * level.max(1e-9).log10() * 10.).round() / 10.
}
