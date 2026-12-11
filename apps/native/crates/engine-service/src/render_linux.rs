//! The scene and frame-request identity the disk render cache shares with
//! Linux fill jobs. The interactive Linux viewer renders through
//! `linux_viewer`; the much larger macOS presenter stays in `render.rs`.
use crate::policy::{Moment, Output};
use anyhow::Result;
use pm_protocol::{
    color::Precision,
    common::{Size, Ticks},
};
use pm_render::RenderError;
use std::{sync::Arc, time::Instant};

/// One immutable render input. Content identity rotates on document, comp,
/// assets, definitions or fonts; it is independent of display output identity.
#[derive(Clone)]
pub struct Scene {
    pub doc: Arc<pm_model::Document>,
    pub comp: String,
    pub media: Arc<pm_export::render::MediaPaths>,
    pub content: u64,
}

/// One viewer frame's request. Fill jobs use the playback form for cost
/// probes and the exact form for the frame they store.
#[derive(Clone, Copy, Debug)]
pub struct FrameSpec {
    pub time: Ticks,
    pub output: Output,
    pub moment: Moment,
    /// Render resolution as a share of `output`; the final pass scales once.
    pub scale: f64,
    /// Playing frames: video waits for exact frames until here, then stands in.
    pub decode_deadline: Option<Instant>,
    /// The exact picture is read (a capture): the final resampler, whatever
    /// the moment and scale.
    pub exact: bool,
    /// Present on macOS' settled-frame path; Linux cache fills do not settle.
    pub settled: bool,
}

impl FrameSpec {
    pub fn exact(time: Ticks, output: Output) -> Self {
        Self {
            time,
            output,
            moment: Moment::Paused,
            scale: 1.,
            decode_deadline: None,
            exact: true,
            settled: false,
        }
    }

    pub(crate) fn render_size(&self) -> Size {
        let px = |v: u32| ((f64::from(v) * self.scale).round() as u32).max(1);
        Size::new(px(self.output.width), px(self.output.height))
    }

    /// A cache fill's exact stored frame is the final output; its playback
    /// probe is not. Fill output is the uncropped composition.
    pub(crate) fn final_picture(&self) -> bool {
        self.exact
    }

    pub(crate) fn read_ahead(&self) -> bool {
        self.moment == Moment::Playing && !self.exact
    }

    pub(crate) fn sampling(&self) -> pm_render::sampling::Sampling {
        if !self.exact && self.moment == Moment::Scrub && self.scale < 1. {
            pm_render::sampling::Sampling::Playback
        } else {
            pm_render::sampling::Sampling::Final
        }
    }

    pub(crate) fn request(&self, _scene: &Scene) -> Result<pm_render::RenderRequest> {
        use pm_protocol::frame::MotionBlurKind;
        let playing = self.moment == Moment::Playing;
        let mut request = pm_render::RenderRequest::sized(self.render_size(), Precision::Float16);
        request.motion_blur = pm_render::motion::MotionBlur::Kind(if playing && !self.exact {
            MotionBlurKind::PreviewPlaying
        } else if self.moment == Moment::Scrub && !self.exact {
            MotionBlurKind::PreviewPaused
        } else {
            MotionBlurKind::Export
        });
        request.sampling = self.sampling();
        request.read_ahead = self.read_ahead();
        if self.final_picture() {
            request.output_kind = pm_render::OutputKind::Final;
        }
        request.viewer = true;
        if self.output.crop.is_some() {
            return Err(RenderError::Composition("cache fills do not crop".into()).into());
        }
        Ok(request)
    }
}
