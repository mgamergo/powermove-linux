//! SDR preview on the window renderer's wgpu device and queue; Auto's
//! measured playback quality ([`PlaybackQuality`]).
use crate::{Channels, Snapshot, policy, resources::ResourceSnapshot, studio};
use anyhow::{Context as _, Result, bail, ensure};
use pm_export::gpu_time::GpuSpan;
use pm_export::render::{self, MediaPaths};
use pm_gpu::target::Target;
use pm_kernel::project_io::{MediaSource, MediaTable};
use pm_protocol::{color::Precision, common::Ticks};
use pm_render::{
    CommandBracket, OutputKind, RenderError, RenderRequest, Renderer, text::host::RenderFonts,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

struct PreviewTarget {
    target: Target,
    texture: Arc<wgpu::Texture>,
}

struct PreviewTargets {
    label: &'static str,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
    slots: Vec<PreviewTarget>,
}

impl PreviewTargets {
    fn new(
        label: &'static str,
        format: wgpu::TextureFormat,
        transfers: wgpu::TextureUsages,
    ) -> Self {
        Self {
            label,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | transfers,
            slots: Vec::new(),
        }
    }

    fn acquire(&mut self, device: &wgpu::Device, [width, height]: [u32; 2]) -> &PreviewTarget {
        self.slots
            .retain(|slot| (slot.target.width(), slot.target.height()) == (width, height));
        // GPUI and the scopes hold the Arc until their draws are submitted.
        // Once released, queue ordering protects work already in flight.
        if let Some(i) = self
            .slots
            .iter()
            .position(|slot| Arc::strong_count(&slot.texture) == 1)
        {
            return &self.slots[i];
        }
        let target = Target::new(device, self.label, width, height, self.format, self.usage);
        let texture = Arc::new(target.texture.clone());
        self.slots.push(PreviewTarget { target, texture });
        self.slots.last().unwrap()
    }
}

struct DiskPresentation {
    pixels: std::sync::Weak<Vec<u8>>,
    channels: Channels,
    mastering: crate::color::Mastering,
    source: Arc<wgpu::Texture>,
    texture: Arc<wgpu::Texture>,
}

struct StudioScene {
    edition: u64,
    composition: String,
    media: MediaPaths,
    fonts: u64,
    resources: u64,
    pane: studio::Pane,
    source: Option<Arc<studio::ViewerSource>>,
}

pub struct Preview {
    studio: Option<StudioScene>,
    studio_resources: studio::StudioResourceCache,
    pub(crate) pane: studio::Pane,
    renderer: Renderer,
    fonts: RenderFonts,
    installed_fonts: Option<u64>,
    prewarmed: Option<(u64, u64, Arc<ResourceSnapshot>)>,
    targets: PreviewTargets,
    pre_tone_targets: PreviewTargets,
    display: Option<display::Renderer>,
    last_disk: Option<DiskPresentation>,
}

pub fn preview_size(
    width: u32,
    height: u32,
    presentation_width: u32,
    presentation_height: u32,
    quality_scale: f64,
) -> pm_protocol::common::Size {
    let (cw, ch) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let cap = (960.0 / cw.max(ch)).min(1.0);
    let size = pm_protocol::common::Size::new(
        ((cw * cap).round() as u32).max(2),
        ((ch * cap).round() as u32).max(2),
    );
    let presentation = if presentation_width > 0 && presentation_height > 0 {
        (f64::from(presentation_width) / f64::from(size.width))
            .min(f64::from(presentation_height) / f64::from(size.height))
            .min(1.0)
    } else {
        1.0
    };
    let scale = (presentation * quality_scale.clamp(0.25, 1.0)).min(1.0);
    if scale >= 1.0 {
        return size;
    }
    pm_protocol::common::Size::new(
        (f64::from(size.width) * scale).round().max(2.0) as u32,
        (f64::from(size.height) * scale).round().max(2.0) as u32,
    )
}

fn bounded_presentation_size(presentation: [u32; 2], limit: u32) -> [u32; 2] {
    let scale = (f64::from(limit) / f64::from(presentation[0].max(1)))
        .min(f64::from(limit) / f64::from(presentation[1].max(1)))
        .min(1.0);
    [
        (f64::from(presentation[0]) * scale).round().max(1.0) as u32,
        (f64::from(presentation[1]) * scale).round().max(1.0) as u32,
    ]
}

/// One settled frame read back from the display-encoded RGBA8 presentation
/// texture. Rows are tightly packed, top-down; colour is premultiplied by
/// alpha. This is the editor composition's own frame, not desktop capture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureImage {
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
}

/// One exact-frame attempt: either the settled pixels or the in-flight work
/// the caller waits for. Layer/render failures are fatal errors instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureAttempt {
    Ready(CaptureImage),
    Pending(String),
}

/// One interactive preview frame: the display texture handed to the window,
/// plus the floating-point composition frame scopes analyze. When output
/// tone-mapping is part of presentation, the display pass composites the toned
/// target while `source` stays the same frame before that output tone; the
/// Output scopes apply delivery tone exactly once.
pub struct PreviewFrame {
    pub texture: Arc<wgpu::Texture>,
    pub source: Arc<wgpu::Texture>,
    pub failure: Option<String>,
    pub cost: FrameCost,
}

/// The measured cost of one presented preview frame.
#[derive(Clone, Copy, Debug)]
pub struct FrameCost {
    /// Wall time from the frame's encode to the completion of its preview
    /// submissions: the cost playback has to fit in its content frame.
    pub total_ms: f64,
    /// The GPU's own share, timestamped where the adapter supports it and
    /// approximated by the post-submit drain where it does not.
    pub gpu_ms: f64,
}

/// Auto's measured playback quality on Linux: the shared
/// [`policy::AutoQuality`] applied to the chrome's choice. The viewer loop
/// feeds a frame's cost here and draws the next frame at
/// [`PlaybackQuality::scale`].
#[derive(Debug, Default)]
pub struct PlaybackQuality {
    choice: policy::Quality,
    auto: policy::AutoQuality,
    /// The playback run the last sample came from, and the clock the policy's
    /// run detection reads.
    run: Option<u64>,
    clock: f64,
}

/// One step of [`PlaybackQuality`]'s clock per sample: under
/// [`policy::NEW_RUN_S`], so a run's slow frames stay one run.
const SAMPLE_S: f64 = 0.1;
impl PlaybackQuality {
    /// `choice` is the chrome's quality (`Auto`, `Full`, `½`, `¼`); a fixed
    /// one stands as what it says.
    pub fn new(choice: policy::Quality) -> Self {
        Self {
            choice,
            ..Self::default()
        }
    }
    pub fn set(&mut self, choice: policy::Quality) {
        self.choice = choice;
    }
    /// The render scale for a frame at `moment`: Auto is exact while paused,
    /// and reduced only while a slow drag or playback says it must be.
    pub fn scale(&self, moment: policy::Moment) -> f64 {
        self.choice.scale(&self.auto, moment)
    }
    /// A paused or dragged frame drawn at `scale` took `cost_ms` against a
    /// refresh of `refresh_ms`: whether Auto's dragged scale changed.
    pub fn measure_still(&mut self, cost_ms: f64, refresh_ms: f64, scale: f64) -> bool {
        if !cost_ms.is_finite() || !refresh_ms.is_finite() || refresh_ms <= 0. {
            return false;
        }
        let before = self.scale(policy::Moment::Scrub);
        self.auto.record_still(cost_ms, refresh_ms, scale);
        self.scale(policy::Moment::Scrub) != before
    }
    /// A playing frame drawn at [`Self::scale`]`(Moment::Playing)` took
    /// `cost_ms` against a `content_ms` content frame, the `run`th run of
    /// playback, when the GPU's own share is not known. The whole cost is
    /// then treated as the part that scales with pixels: a half-resolution
    /// frame is predicted to cost four times as much at full. Auto therefore
    /// returns to full only when half resolution was far enough under the
    /// content frame — conservative, late, never a cycle between the two.
    pub fn measure_play(&mut self, cost_ms: f64, content_ms: f64, run: u64) -> bool {
        self.measure_play_gpu(cost_ms, cost_ms, content_ms, run)
    }
    /// [`Self::measure_play`] with the GPU's own share of the frame's cost,
    /// as macOS measures it. The CPU share does not shrink with resolution;
    /// the GPU share predicts a full-resolution frame by the pixels.
    pub fn measure_play_gpu(
        &mut self,
        cost_ms: f64,
        gpu_ms: f64,
        content_ms: f64,
        run: u64,
    ) -> bool {
        // The policy drops a sample it cannot use, and this clock must not move
        // for one: six of them would step past the run gap and restart the
        // warm-up in the middle of a run.
        if !cost_ms.is_finite()
            || cost_ms < 0.
            || !gpu_ms.is_finite()
            || gpu_ms < 0.
            || !content_ms.is_finite()
            || content_ms <= 0.
        {
            return false;
        }
        let before = self.scale(policy::Moment::Playing);
        let mut step = SAMPLE_S;
        if self.run != Some(run) {
            // The policy tells a restart from a slow frame by the gap between
            // sample times, which a run whose frames each outlast that gap
            // never satisfies. The run is known here, so the clock steps past
            // the gap on a new one instead of reading the wall clock.
            self.run = Some(run);
            step += policy::NEW_RUN_S;
        }
        self.clock += step;
        let gpu_ms = gpu_ms.min(cost_ms);
        self.auto.record_play_serial(
            policy::PlayCost {
                cpu_ms: (cost_ms - gpu_ms).max(0.),
                gpu_ms,
            },
            content_ms,
            before,
            self.clock,
        );
        self.scale(policy::Moment::Playing) != before
    }
}

impl Preview {
    fn configured(
        device: wgpu::Device,
        queue: wgpu::Queue,
        fonts: RenderFonts,
        isolate_layers: bool,
    ) -> Self {
        let mut renderer = Renderer::new(device, queue);
        renderer.set_program_cache_dir(pm_gpu::pipeline_cache::shader_cache_dir());
        renderer.prewarm_common();
        renderer.set_isolate_layers(isolate_layers);
        renderer.set_draw_reuse(true);
        Self {
            renderer,
            studio: None,
            studio_resources: Default::default(),
            pane: studio::Pane {
                camera: studio::ViewCamera::Active,
                tier: studio::Preview::Fast,
            },
            fonts,
            installed_fonts: None,
            prewarmed: None,
            targets: PreviewTargets::new(
                "Powermove SDR preview",
                wgpu::TextureFormat::Rgba16Float,
                wgpu::TextureUsages::COPY_DST,
            ),
            pre_tone_targets: PreviewTargets::new(
                "Powermove pre-tone scope frame",
                wgpu::TextureFormat::Rgba16Float,
                wgpu::TextureUsages::empty(),
            ),
            display: None,
            last_disk: None,
        }
    }

    pub fn new(device: wgpu::Device, queue: wgpu::Queue, fonts: RenderFonts) -> Self {
        Self::configured(device, queue, fonts, true)
    }

    /// The capture renderer must not turn missing media or a broken sequence
    /// frame into a Media Offline card: those pixels are placeholders, not a
    /// settled composition frame. With layer isolation off they remain layer
    /// failures and `capture_frame_once` refuses them by name.
    pub fn capture(device: wgpu::Device, queue: wgpu::Queue, fonts: RenderFonts) -> Self {
        Self::configured(device, queue, fonts, false)
    }

    pub fn prewarm(
        &mut self,
        snapshot: &Snapshot,
        resources: &Arc<ResourceSnapshot>,
    ) -> Result<()> {
        let warmed = self
            .prewarmed
            .as_ref()
            .is_some_and(|(doc, revision, pins)| {
                *doc == snapshot.doc_id
                    && *revision == snapshot.revision
                    && crate::resources::ResourceSnapshot::same_pins(pins, resources)
            });
        if warmed {
            return Ok(());
        }
        self.renderer
            .set_document_effects(&snapshot.document, &resources.definitions)
            .map_err(anyhow::Error::msg)
            .context("Load the composition's effects")?;
        if resources.pending && !self.renderer.missing_effects().is_empty() {
            let waiting = self
                .renderer
                .missing_effects()
                .iter()
                .map(|missing| missing.effect.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            anyhow::bail!("extensions still loading for effects: {waiting}");
        }
        self.renderer
            .prewarm_programs_for(&snapshot.document, &snapshot.render_comp());
        self.prewarmed = Some((snapshot.doc_id, snapshot.revision, resources.clone()));
        Ok(())
    }

    /// Draw one exact final-output frame at `size` and copy its displayed
    /// sRGB RGBA8 texels back to the CPU. Unlike the interactive preview this
    /// never accepts scrub stand-ins or reduced quality; media patience is
    /// bounded by the caller's deadline. Retriable in-flight states are
    /// reported as [`CaptureAttempt::Pending`]
    /// so the runtime can wait for the frame to settle within its deadline.
    pub fn capture_frame_once(
        &mut self,
        snapshot: &Snapshot,
        media: &MediaPaths,
        resources: &Arc<ResourceSnapshot>,
        time: Ticks,
        size: [u32; 2],
        deadline: Instant,
    ) -> Result<CaptureAttempt> {
        self.last_disk = None;
        let time_left = |what: &str| -> Result<std::time::Duration> {
            let left = deadline
                .checked_duration_since(Instant::now())
                .filter(|left| !left.is_zero());
            anyhow::ensure!(
                left.is_some(),
                "timed out waiting for a settled frame: {what}"
            );
            Ok(left.unwrap())
        };
        time_left("the capture did not begin rendering")?;
        if resources.pending {
            return Ok(CaptureAttempt::Pending(
                "extensions are still loading".to_owned(),
            ));
        }
        self.prewarm(snapshot, resources)?;
        time_left("the capture renderer did not finish preparing")?;
        let missing = self.renderer.missing_effects();
        ensure!(
            missing.is_empty(),
            "effects unavailable for settled frame capture: {}",
            missing
                .iter()
                .map(|missing| missing.effect.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        self.fonts
            .sync(&mut self.renderer, &mut self.installed_fonts);
        time_left("the capture fonts did not finish preparing")?;
        let composition = snapshot.render_comp();
        let limit = self.renderer.device().limits().max_texture_dimension_2d;
        ensure!(
            size[0] > 0 && size[1] > 0 && size[0] <= limit && size[1] <= limit,
            "settled frame size {size:?} is outside this GPU's limits"
        );
        let mut request = RenderRequest::sized(
            pm_protocol::common::Size::new(size[0], size[1]),
            Precision::Float16,
        );
        self.sync_studio(
            snapshot,
            media,
            resources,
            time,
            pm_protocol::common::Size::new(size[0], size[1]),
        )?;
        request.output_kind = OutputKind::Final;
        request.viewer = true;
        request.read_ahead = false;
        request.output_tone = crate::color::HdrView::of(&snapshot.document, &composition, media)
            .and_then(|view| view.tone(crate::color::Mastering::LinearP3));

        let target = &self.targets.acquire(self.renderer.device(), size).target;
        // Exact paused frames may otherwise wait out the renderer's own
        // still/decode patience. Capture patience is the caller's deadline:
        // media that misses it comes back as a stand-in or pending decode and
        // the outer retry rejects it when the deadline has passed.
        self.renderer.set_playback(Some(deadline));
        let rendered = match self.renderer.render_into(
            &snapshot.document,
            &composition,
            time,
            &request,
            media,
            target,
            None,
        ) {
            Ok(rendered) => rendered,
            Err(error) => {
                let pending = match &error {
                    RenderError::MediaPending => Some("an image file is being read".to_owned()),
                    RenderError::CompatPending(needs) => {
                        Some(format!("waiting for {} compatibility rasters", needs.len()))
                    }
                    RenderError::ShaderFallbackPending(draws) => Some(format!(
                        "waiting for {} shader fallback layer draws",
                        draws.len()
                    )),
                    RenderError::WatchdogPending => {
                        Some("waiting for the GPU watchdog to judge an earlier frame".to_owned())
                    }
                    _ => None,
                };
                if let Some(pending) = pending {
                    return Ok(CaptureAttempt::Pending(pending));
                }
                return Err(error.into());
            }
        };
        if !rendered.stand_ins.is_empty() {
            return Ok(CaptureAttempt::Pending(format!(
                "{} video layers still show decoded stand-in frames",
                rendered.stand_ins.len()
            )));
        }
        if let Some(error) = self.fonts.after_render() {
            bail!("settled frame capture font failure: {error}");
        }
        ensure!(
            rendered.failures.is_empty(),
            "settled frame capture would omit layers: {}",
            rendered
                .failures
                .iter()
                .map(|failure| format!("{}: {}", failure.layer, failure.message))
                .collect::<Vec<_>>()
                .join("; ")
        );
        let display = self
            .display
            .get_or_insert_with(|| display::Renderer::new(self.renderer.device()));
        let texture = display.render(
            self.renderer.device(),
            self.renderer.queue(),
            &target.view,
            crate::Channels::Rgb,
            crate::color::Mastering::LinearP3,
            size,
        )?;
        let remaining = time_left("the composition did not finish rendering")?;
        let rgba8 = pm_gpu::readback::read_raw_timeout(
            self.renderer.device(),
            self.renderer.queue(),
            &texture,
            Some(remaining),
        )?;
        time_left("the GPU readback finished after the capture deadline")?;
        Ok(CaptureAttempt::Ready(CaptureImage {
            width: size[0],
            height: size[1],
            rgba8,
        }))
    }

    // A camera move changes projection without reparsing models. Changing an
    // authored camera, tier, document or resource set needs a new scene source.
    fn sync_studio(
        &mut self,
        snapshot: &Snapshot,
        media: &MediaPaths,
        resources: &ResourceSnapshot,
        time: Ticks,
        size: pm_protocol::common::Size,
    ) -> Result<studio::SceneRequest> {
        let composition = snapshot.render_comp();
        let doc = &snapshot.document;
        let camera = &self.pane.camera;
        self.renderer
            .set_plane_camera(studio::plane_camera(camera, doc, &composition, time.get()));
        let request = studio::SceneRequest {
            composition,
            revision: doc.revision(),
            ticks: time.get(),
            width: size.width,
            height: size.height,
            still: None,
        };
        let edition = doc.edition();
        let fonts = self.fonts.generation();
        if let Some(scene) = &mut self.studio
            && scene.edition == edition
            && scene.composition == request.composition
            && scene.media == *media
            && scene.fonts == fonts
            && scene.resources == resources.generation
            && scene.pane.tier == self.pane.tier
            && (scene.pane.camera == *camera
                || !matches!(
                    (&scene.pane.camera, camera),
                    (studio::ViewCamera::Layer { .. }, _) | (_, studio::ViewCamera::Layer { .. })
                ))
        {
            if scene.pane.camera != *camera {
                if let Some(source) = &scene.source {
                    source
                        .set_camera(&request.composition, camera.clone())
                        .map_err(anyhow::Error::msg)?;
                    source.attach(&mut self.renderer);
                }
                scene.pane.camera = camera.clone();
            }
            return Ok(request);
        }
        let source = if crate::draws_studio(doc, &request.composition) {
            studio::ViewerSource::new(
                &self.renderer,
                doc.clone(),
                media,
                &request,
                self.pane.tier,
                camera.clone(),
                Some(&self.fonts),
                None,
                None,
                self.studio_resources.clone(),
            )
            .map_err(anyhow::Error::msg)?
        } else {
            None
        };
        if let Some(source) = &source {
            source.attach(&mut self.renderer);
        } else {
            self.renderer.set_studio_source(None, Default::default());
        }
        self.studio = Some(StudioScene {
            edition,
            composition: request.composition.clone(),
            media: media.clone(),
            fonts,
            resources: resources.generation,
            pane: self.pane.clone(),
            source,
        });
        Ok(request)
    }

    pub(crate) fn definitions(&self) -> pm_protocol::definitions::DefinitionSetSnapshot {
        self.renderer.definitions()
    }

    pub(crate) fn pick(
        &mut self,
        scene: &crate::runtime::StudioFrame,
        media: &MediaPaths,
        resources: &Arc<ResourceSnapshot>,
        uv: [f32; 2],
    ) -> Result<Option<pm_render::scene3d::provider::SurfaceHit>> {
        ensure!(
            uv.iter().all(|x| (0. ..=1.).contains(x)),
            "pick outside the composition"
        );
        self.prewarm(&scene.snapshot, resources)?;
        self.pane = scene.pane.clone();
        let request =
            self.sync_studio(&scene.snapshot, media, resources, scene.time, scene.size)?;
        self.renderer
            .pick_studio_surface(&request, uv[0], uv[1])
            .map_err(anyhow::Error::msg)
    }

    pub fn frame(
        &mut self,
        snapshot: &Snapshot,
        media: &MediaPaths,
        resources: &Arc<ResourceSnapshot>,
        time: Ticks,
        playing: bool,
        quality_scale: f64,
        channels: Channels,
        mastering: crate::color::Mastering,
        output_tone: Option<pm_render::OutputTone>,
        scopes: bool,
        presentation_size: [u32; 2],
    ) -> Result<PreviewFrame> {
        self.last_disk = None;
        self.prewarm(snapshot, resources)?;
        self.fonts
            .sync(&mut self.renderer, &mut self.installed_fonts);
        let composition = snapshot.render_comp();
        let (width, height) = render::composition_size(&snapshot.document, &composition)?;
        let presentation_size = bounded_presentation_size(
            presentation_size,
            self.renderer.device().limits().max_texture_dimension_2d,
        );
        let size = preview_size(
            width,
            height,
            presentation_size[0],
            presentation_size[1],
            quality_scale,
        );
        self.sync_studio(snapshot, media, resources, time, size)?;
        let mut request = RenderRequest::sized(size, Precision::Float16);
        request.read_ahead = playing;
        request.viewer = true;
        request.output_tone = output_tone;

        let dimensions = [size.width, size.height];
        let slot = self.targets.acquire(self.renderer.device(), dimensions);
        // Scopes need a second output only when the display tone differs.
        let pre_tone_slot = if scopes && output_tone.is_some() {
            Some(
                self.pre_tone_targets
                    .acquire(self.renderer.device(), dimensions),
            )
        } else {
            self.pre_tone_targets.slots.clear();
            None
        };
        // The preview draws on the window's device and queue, which GPUI also
        // submits to. A frame is timed from its encode to the queue drain that
        // carries both the render and display submissions; the timestamp
        // resolution afterwards is measurement machinery, not frame cost.
        let started = Instant::now();
        let done = Arc::new(AtomicU64::new(u64::MAX));
        let signal = done.clone();
        let engine_span = GpuSpan::new(self.renderer.device(), self.renderer.queue()).map(Arc::new);
        let bracket: Option<Arc<dyn CommandBracket>> = engine_span
            .clone()
            .map(|span| span as Arc<dyn CommandBracket>);
        self.renderer.set_bracket(bracket);
        let result = if let Some(pre_tone) = pre_tone_slot {
            self.renderer.render_into_with_pre_tone(
                &snapshot.document,
                &composition,
                time,
                &request,
                media,
                &slot.target,
                None,
                &pre_tone.target,
            )
        } else {
            self.renderer.render_into(
                &snapshot.document,
                &composition,
                time,
                &request,
                media,
                &slot.target,
                None,
            )
        };
        self.renderer.set_bracket(None);
        // Bound the number of preview submissions in flight and let the engine
        // check the shader watchdog before handing the surface to GPUI. On
        // adapters without timestamp queries, this post-submit drain is the
        // documented approximation of the GPU portion: it excludes encoding,
        // media resolution and other CPU-side work done before submission.
        let gpu_started = Instant::now();
        self.renderer.wait_idle();
        let approximate_engine_us = gpu_started.elapsed().as_secs_f64() * 1_000_000.;
        if let Some(error) = self.renderer.watchdog_stopped() {
            bail!("{error}");
        }
        if let Some(error) = self.fonts.after_render() {
            bail!("{error}");
        }
        let failure = result?
            .failures
            .first()
            .map(|failure| format!("{failure:?}"));
        let display = self
            .display
            .get_or_insert_with(|| display::Renderer::new(self.renderer.device()));
        let texture = display.render(
            self.renderer.device(),
            self.renderer.queue(),
            &slot.target.view,
            channels,
            mastering,
            presentation_size,
        )?;
        // Not a per-submission fence — wgpu has none: the callback hangs on
        // this registration's submission index and fires once every submission
        // up to it has finished, so a window frame still executing ahead of it
        // is inside this number. Never the reverse, which is the direction
        // that would raise the scale too early.
        self.renderer.queue().on_submitted_work_done(move || {
            signal.store(
                u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX - 1),
                Ordering::Release,
            );
        });
        self.renderer.wait_idle();
        let engine_us = engine_span
            .as_ref()
            .and_then(|span| span.read_us(self.renderer.device(), self.renderer.queue()));
        // Auto's prediction scales only the resolution-dependent render pass;
        // the display pass draws the same output size at every quality.
        let gpu_us = engine_us.unwrap_or(approximate_engine_us);
        // A queue waited out to empty always runs this submission's callback;
        // a device that never reported it gives no measurement rather than a
        // made-up one, and Auto leaves the scale where it was.
        let total_ms = match done.load(Ordering::Acquire) {
            u64::MAX => f64::NAN,
            micros => micros as f64 / 1000.,
        };
        Ok(PreviewFrame {
            texture,
            source: pre_tone_slot.unwrap_or(slot).texture.clone(),
            failure,
            cost: FrameCost {
                total_ms,
                gpu_ms: gpu_us / 1000.,
            },
        })
    }

    /// The disk reader shares the same immutable buffer across repeated draws
    /// of one content frame. A weak key lets it evict those bytes at any time.
    pub fn disk_frame(
        &mut self,
        pixels: &Arc<Vec<u8>>,
        size: pm_protocol::common::Size,
        channels: Channels,
        mastering: crate::color::Mastering,
        presentation_size: [u32; 2],
    ) -> Result<PreviewFrame> {
        if let Some(last) = &self.last_disk
            && last.pixels.as_ptr() == Arc::as_ptr(pixels)
            && [last.source.width(), last.source.height()] == [size.width, size.height]
            && [last.texture.width(), last.texture.height()] == presentation_size
            && last.channels == channels
            && last.mastering == mastering
        {
            if let Some(error) = self.renderer.watchdog_stopped() {
                bail!("{error}");
            }
            return Ok(PreviewFrame {
                source: last.source.clone(),
                texture: last.texture.clone(),
                failure: None,
                // No submission took place. Auto must not advance its sample clock.
                cost: FrameCost {
                    total_ms: f64::NAN,
                    gpu_ms: f64::NAN,
                },
            });
        }
        let frame = self.cached_frame(
            pixels,
            size.width,
            size.height,
            channels,
            mastering,
            presentation_size,
        )?;
        self.last_disk = Some(DiskPresentation {
            pixels: Arc::downgrade(pixels),
            channels,
            mastering,
            source: frame.source.clone(),
            texture: frame.texture.clone(),
        });
        Ok(frame)
    }

    /// Present one validated disk-cache frame. The stored bytes are the
    /// composition's final RGBA16F frame; the display pass performs the
    /// viewer's one scaling/conversion pass exactly as for a drawn source.
    pub fn cached_frame(
        &mut self,
        rgba16f: &[u8],
        width: u32,
        height: u32,
        channels: Channels,
        mastering: crate::color::Mastering,
        presentation_size: [u32; 2],
    ) -> Result<PreviewFrame> {
        self.last_disk = None;
        self.pre_tone_targets.slots.clear();
        let limit = self.renderer.device().limits().max_texture_dimension_2d;
        ensure!(width > 0 && height > 0, "empty cached frame");
        ensure!(
            width <= limit && height <= limit,
            "cached frame exceeds GPU size limit"
        );
        ensure!(
            rgba16f.len() as u64 == u64::from(width) * u64::from(height) * 8,
            "cached frame byte length does not match its size"
        );
        let presentation_size = bounded_presentation_size(presentation_size, limit);
        let slot = self
            .targets
            .acquire(self.renderer.device(), [width, height]);
        // Queue writes accept packed rows. Only buffer-to-texture copies need 256-byte alignment.
        self.renderer.queue().write_texture(
            slot.texture.as_image_copy(),
            rgba16f,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 8),
                rows_per_image: Some(height),
            },
            slot.texture.size(),
        );
        let display = self
            .display
            .get_or_insert_with(|| display::Renderer::new(self.renderer.device()));
        let started = Instant::now();
        let output = display.render(
            self.renderer.device(),
            self.renderer.queue(),
            &slot.target.view,
            channels,
            mastering,
            presentation_size,
        )?;
        self.renderer.wait_idle();
        if let Some(error) = self.renderer.watchdog_stopped() {
            bail!("{error}");
        }
        let cost = started.elapsed().as_secs_f64() * 1000.;
        Ok(PreviewFrame {
            texture: output,
            source: slot.texture.clone(),
            failure: None,
            cost: FrameCost {
                total_ms: cost,
                gpu_ms: cost,
            },
        })
    }
}

/// Keep the extracted ranges alive for every consumer of the scene's paths.
pub struct Media {
    table: MediaTable,
    pub paths: Arc<MediaPaths>,
    _extracted: tempfile::TempDir,
}

impl Media {
    pub fn resolve(snapshot: &Snapshot, table: MediaTable) -> Result<Self> {
        let extracted = tempfile::Builder::new()
            .prefix("powermove-media-")
            .tempdir()?;
        let mut paths = MediaPaths::default();
        let assets: std::collections::HashSet<_> =
            render::asset_ids(&snapshot.document).into_iter().collect();
        for (index, entry) in table.iter().enumerate() {
            let id = entry.id.to_string_lossy();
            if !assets.contains(&id) {
                continue;
            }
            let path = match &entry.source {
                MediaSource::File { path, .. } => path.clone(),
                _ => {
                    let path = extracted.path().join(index.to_string());
                    entry
                        .copy_to(&path)
                        .with_context(|| format!("Read media {}", entry.id))?;
                    path
                }
            };
            paths.insert(id, path);
        }
        // Apply LUT retains its small file in the profile archive and records
        // it as the asset's sourcePath, as macOS reads it. LUTs are not part
        // of the media admission lane, so resolve that record here; every
        // other asset kind still needs the project media table.
        if let Some(records) = snapshot
            .root()
            .and_then(|root| root.get("assets"))
            .map(|assets| assets.to_value())
        {
            for id in assets {
                if paths.paths.contains_key(&id) {
                    continue;
                }
                let Some(record) = records.get(&id) else {
                    continue;
                };
                if record.get("kind").and_then(pm_model::Value::as_str) != Some("lut") {
                    continue;
                }
                let Some(source) = record
                    .get("sourcePath")
                    .and_then(pm_model::Value::as_str)
                    .map(std::path::PathBuf::from)
                    .filter(|path| path.is_file())
                else {
                    continue;
                };
                paths.insert(id, source);
            }
        }
        Ok(Self {
            table,
            paths: Arc::new(paths),
            _extracted: extracted,
        })
    }

    pub fn matches(&self, table: &MediaTable) -> bool {
        self.table.shares_entries_with(table)
    }
}

#[path = "linux_viewer/display.rs"]
pub mod display;

#[cfg(test)]
mod tests {
    use super::{PlaybackQuality, bounded_presentation_size, preview_size};
    use crate::policy::{self, Moment};
    use pm_protocol::common::Size;

    #[test]
    fn disk_presentation_reuses_only_the_same_live_pixels_and_display_settings() {
        use super::{Preview, RenderFonts};
        use crate::{Channels, color::Mastering};
        use std::sync::Arc;

        let _guard = pm_gpu::test_admission::acquire();
        let Ok(gpu) = pm_gpu::Gpu::new("Linux disk presentation") else {
            return;
        };
        let mut preview = Preview::new(
            gpu.device.clone(),
            gpu.queue.clone(),
            RenderFonts::new(pm_text::host::FontBroker::new()),
        );
        let red = Arc::new([0, 60, 0, 0, 0, 0, 0, 60].repeat(6));
        let green = Arc::new([0, 0, 0, 60, 0, 0, 0, 60].repeat(6));
        let size = Size::new(3, 2);
        let rgb = Channels::Rgb;
        let p3 = Mastering::LinearP3;
        let read = |frame: &super::PreviewFrame| {
            pm_gpu::readback::read_raw(&gpu.device, &gpu.queue, &frame.texture).unwrap()
        };
        let first = preview.disk_frame(&red, size, rgb, p3, [3, 2]).unwrap();
        let repeated = preview.disk_frame(&red, size, rgb, p3, [3, 2]).unwrap();
        assert!(Arc::ptr_eq(&first.texture, &repeated.texture));
        assert!(Arc::ptr_eq(&first.source, &repeated.source));
        assert!(repeated.cost.total_ms.is_nan());
        assert_eq!(Arc::strong_count(&red), 1);
        let channel = preview
            .disk_frame(&red, size, Channels::Blue, p3, [3, 2])
            .unwrap();
        assert_eq!(read(&channel), [0, 0, 0, 255].repeat(6));
        let second = preview.disk_frame(&green, size, rgb, p3, [3, 2]).unwrap();
        assert_eq!(read(&second), [0, 255, 0, 255].repeat(6));
        assert_eq!(read(&first), [255, 0, 0, 255].repeat(6));
        let scaled = preview.disk_frame(&green, size, rgb, p3, [2, 1]).unwrap();
        assert_eq!(read(&scaled), [0, 255, 0, 255].repeat(2));
        assert!(
            preview
                .disk_frame(&green, size, rgb, Mastering::Edr, [2, 1])
                .is_err()
        );
        assert!(
            preview
                .disk_frame(&green, Size::new(1, 1), rgb, p3, [3, 2])
                .is_err()
        );
        assert!(
            preview
                .cached_frame(&[], u32::MAX, u32::MAX, rgb, p3, [3, 2])
                .is_err()
        );
    }

    #[test]
    fn lut_assets_resolve_their_retained_source_path() {
        use std::sync::Arc;
        let dir = tempfile::tempdir().unwrap();
        let lut = dir.path().join("Look.cube");
        std::fs::write(&lut, "LUT_3D_SIZE 2\n").unwrap();
        let project = format!(
            r#"{{"id":"p","w":16,"h":16,"fps":30,"dur":1,"assets":{{"look":{{"id":"look","kind":"lut","sourcePath":"{}"}},"clip":{{"id":"clip","kind":"video","sourcePath":"{}"}}}},"layers":[],"comps":{{}}}}"#,
            lut.display(),
            lut.display()
        );
        let root = pm_model::Node::from_value(pm_model::json::parse(&project).unwrap(), 0);
        let snapshot = crate::Snapshot {
            doc_id: 1,
            revision: 0,
            document: Arc::new(pm_model::Document::from_root(Some(root), 0)),
        };
        let media = super::Media::resolve(&snapshot, Default::default()).unwrap();
        assert_eq!(media.paths.paths.get("look"), Some(&lut));
        assert!(
            !media.paths.paths.contains_key("clip"),
            "other media still uses the project media table"
        );
    }

    /// Auto's playback rule on Linux: a run of full frames that keeps
    /// missing its content frame plays at half, a run of cheap reduced
    /// frames comes back to full, a stop is exact, and a fixed choice never
    /// moves. The counts are the run's own, so the loops ask for the change
    /// rather than assume where it lands.
    #[test]
    fn auto_playback_goes_to_half_when_frames_miss_their_content_frame() {
        let content = 1000. / 24.;
        let play =
            |quality: &mut PlaybackQuality, cost: f64| quality.measure_play(cost, content, 1);
        let mut auto = PlaybackQuality::new(policy::Quality::Auto);
        let mut late = 1;
        while auto.scale(Moment::Playing) == 1. && late < 40 {
            play(&mut auto, 120.);
            assert!(
                late > 1 || auto.scale(Moment::Playing) == 1.,
                "one late frame is a hitch, not a pace"
            );
            late += 1;
        }
        assert_eq!(
            auto.scale(Moment::Playing),
            policy::AUTO_FLOOR,
            "a slow run plays at half"
        );
        assert_eq!(auto.scale(Moment::Paused), 1., "a stop is exact");
        // A pass near the content frame is not a return: at half, 30 ms of a
        // 41.7 ms frame predicts a full frame at four times that, which does
        // not fit. An untimed GPU share predicts 30 and would have returned,
        // then dropped again — the cycle this pins.
        for _ in 0..40 {
            play(&mut auto, 30.);
        }
        assert_eq!(
            auto.scale(Moment::Playing),
            policy::AUTO_FLOOR,
            "a pass near the content frame does not return"
        );
        let mut cheap = 1;
        while auto.scale(Moment::Playing) < 1. && cheap < 120 {
            play(&mut auto, 4.);
            assert!(
                cheap > 1 || auto.scale(Moment::Playing) < 1.,
                "one cheap frame does not bring it back"
            );
            cheap += 1;
        }
        assert_eq!(auto.scale(Moment::Playing), 1., "cheap reduced frames");
        let mut fixed = PlaybackQuality::new(policy::Quality::Quarter);
        for _ in 0..40 {
            play(&mut fixed, 120.);
        }
        assert_eq!(fixed.scale(Moment::Playing), 0.25, "a fixed quality stays");
    }

    /// A run whose frames each outlast the policy's run gap is a slow run, not
    /// a string of restarts: the sample clock counts samples, so Auto reaches
    /// half instead of starting its warm-up on every frame. A new run still
    /// warms up.
    #[test]
    fn a_slow_run_reaches_half_instead_of_restarting_its_warm_up() {
        let content = 1000. / 24.;
        let mut quality = PlaybackQuality::new(policy::Quality::Auto);
        for _ in 0..40 {
            quality.measure_play(600., content, 9);
        }
        assert_eq!(
            quality.scale(Moment::Playing),
            policy::AUTO_FLOOR,
            "600 ms frames are a slow run, not a restart every frame"
        );
        let mut fresh = PlaybackQuality::new(policy::Quality::Auto);
        fresh.measure_play(600., content, 10);
        assert_eq!(fresh.scale(Moment::Playing), 1., "a new run starts at full");
    }

    /// A new run is a restart even when it follows the last sample closely:
    /// its first frames are warming, and its pace is judged after them.
    #[test]
    fn a_new_run_starts_the_warm_up_over() {
        let content = 1000. / 24.;
        let mut quality = PlaybackQuality::new(policy::Quality::Auto);
        for _ in 0..4 {
            quality.measure_play(120., content, 1);
        }
        quality.measure_play(120., content, 1);
        quality.measure_play(120., content, 1);
        assert_eq!(
            quality.scale(Moment::Playing),
            1.,
            "two late frames are a pace, not a drop"
        );
        for _ in 0..4 {
            quality.measure_play(120., content, 2);
        }
        assert_eq!(
            quality.scale(Moment::Playing),
            1.,
            "a new run's first frames are not judged"
        );
        for _ in 0..3 {
            quality.measure_play(120., content, 2);
        }
        assert_eq!(
            quality.scale(Moment::Playing),
            policy::AUTO_FLOOR,
            "and its pace is judged after them"
        );
    }

    /// A sample the policy cannot use must not move the clock either: six of
    /// them would step past the run gap and restart the warm-up mid-run.
    #[test]
    fn an_unmeasurable_sample_leaves_the_clock_alone() {
        let content = 1000. / 24.;
        let mut quality = PlaybackQuality::new(policy::Quality::Auto);
        for _ in 0..4 {
            quality.measure_play(120., content, 1);
        }
        quality.measure_play(120., content, 1);
        quality.measure_play(120., content, 1);
        assert_eq!(quality.scale(Moment::Playing), 1., "two late frames");
        for _ in 0..6 {
            assert!(
                !quality.measure_play(f64::NAN, content, 1),
                "an unmeasurable sample changes nothing"
            );
        }
        quality.measure_play(120., content, 1);
        assert_eq!(
            quality.scale(Moment::Playing),
            policy::AUTO_FLOOR,
            "the run's pace is still judged, not restarted"
        );
    }

    /// The panel's fact moves only when Auto's scale does: the sample that
    /// reports the change through `measure_play`'s return is the one the
    /// editor has to publish.
    #[test]
    fn measure_play_reports_a_scale_change_once() {
        let content = 1000. / 24.;
        let mut quality = PlaybackQuality::new(policy::Quality::Auto);
        let mut reported = Vec::new();
        for _ in 0..40 {
            if quality.measure_play(120., content, 2) {
                reported.push(quality.scale(Moment::Playing));
            }
        }
        assert_eq!(
            reported,
            vec![policy::AUTO_FLOOR],
            "the drop is reported once, and only the drop"
        );
    }

    /// A measured GPU share predicts the return to full the way macOS does:
    /// the CPU part does not scale with pixels, so a cheap reduced frame can
    /// bring playback back even when its total cost alone would not fit.
    #[test]
    fn auto_playback_uses_the_gpu_share_to_predict_full_resolution() {
        let content = 1000. / 24.;
        let mut quality = PlaybackQuality::new(policy::Quality::Auto);
        for _ in 0..40 {
            quality.measure_play_gpu(120., 100., content, 1);
        }
        assert_eq!(quality.scale(Moment::Playing), policy::AUTO_FLOOR);
        for _ in 0..40 {
            quality.measure_play_gpu(30., 0.5, content, 1);
        }
        assert_eq!(
            quality.scale(Moment::Playing),
            1.,
            "the GPU share, not the total cost, predicts the full frame"
        );
    }

    /// A slow paused frame teaches Auto about the next drag, as macOS's
    /// non-playing measurement does; a stopped frame itself remains exact.
    #[test]
    fn auto_stills_reduce_a_slow_drag_but_never_a_pause() {
        let mut quality = PlaybackQuality::new(policy::Quality::Auto);
        assert!(quality.measure_still(80., 16.67, 1.));
        assert_eq!(quality.scale(Moment::Scrub), policy::AUTO_FLOOR);
        assert_eq!(quality.scale(Moment::Paused), 1.);
    }

    #[test]
    fn linux_preview_quality_scales_the_capped_still_size() {
        assert_eq!(
            preview_size(1920, 1080, 1920, 1080, 1.0),
            Size::new(960, 540)
        );
        assert_eq!(
            preview_size(1920, 1080, 1920, 1080, 0.5),
            Size::new(480, 270)
        );
        assert_eq!(
            preview_size(1920, 1080, 1920, 1080, 0.25),
            Size::new(240, 135)
        );
        assert_eq!(preview_size(8, 8, 8, 8, 0.01), Size::new(2, 2));
    }

    #[test]
    fn presentation_sizes_are_bounded_to_the_device_limit() {
        assert_eq!(
            bounded_presentation_size([32768, 18432], 16384),
            [16384, 9216]
        );
        assert_eq!(bounded_presentation_size([640, 360], 16384), [640, 360]);
    }

    #[test]
    fn linux_preview_uses_the_presentation_size_below_the_cap() {
        assert_eq!(preview_size(1920, 1080, 480, 270, 1.0), Size::new(480, 270));
        assert_eq!(preview_size(1920, 1080, 480, 270, 0.5), Size::new(240, 135));
        assert_eq!(
            preview_size(1920, 1080, 0, 0, 1.0),
            Size::new(960, 540),
            "a missing presentation falls back to the still cap"
        );
    }
}
