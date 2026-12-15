//! `<video>` in a realm: a file's frames at a time, for `drawImage` (an
//! extension that reads a clip's frames, as rotoscoping does). Frames are
//! decoded at the requested time, colour-managed and upright, in sRGB.
use crate::{Error, Result};
use pm_recorder::ImageData;
use std::path::Path;

/// One opened video.
pub(crate) struct Video {
    #[cfg(target_os = "macos")]
    generator: objc2::rc::Retained<objc2_av_foundation::AVAssetImageGenerator>,
    #[cfg(target_os = "linux")]
    path: std::path::PathBuf,
    pub duration: f64,
    pub width: u32,
    pub height: u32,
}
// SAFETY: the generator is only used under the host's lock, one call at a
// time; AVFoundation objects may be used from any one thread at a time.
#[cfg(target_os = "macos")]
unsafe impl Send for Video {}

fn unreadable() -> Error {
    Error::Host("The video cannot be decoded.".into())
}

#[cfg(target_os = "macos")]
impl Video {
    pub fn open(path: &Path) -> Result<Self> {
        use objc2_av_foundation::{AVAssetImageGenerator, AVURLAsset};
        use objc2_core_media::kCMTimeZero;
        use objc2_foundation::{NSString, NSURL};
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        // SAFETY: a file URL and no options; the asset is kept by the generator.
        let (generator, duration) = unsafe {
            let asset = AVURLAsset::URLAssetWithURL_options(&url, None);
            #[allow(deprecated)]
            let duration = asset.duration().seconds();
            let generator = AVAssetImageGenerator::assetImageGeneratorWithAsset(&asset);
            generator.setAppliesPreferredTrackTransform(true);
            // Exact frames: the frame at the time asked, never a nearby one.
            generator.setRequestedTimeToleranceBefore(kCMTimeZero);
            generator.setRequestedTimeToleranceAfter(kCMTimeZero);
            (generator, duration)
        };
        if !(duration.is_finite() && duration > 0.) {
            return Err(Error::Host(format!(
                "The video cannot be decoded (duration {duration})."
            )));
        }
        let mut video = Self {
            generator,
            duration,
            width: 0,
            height: 0,
        };
        let first = video.frame(0.)?;
        (video.width, video.height) = (first.width(), first.height());
        Ok(video)
    }
    pub fn frame(&self, seconds: f64) -> Result<ImageData> {
        use objc2_core_media::CMTime;
        let at = seconds.clamp(0., self.duration);
        // SAFETY: a valid CMTime and a null actual-time pointer.
        #[allow(deprecated)]
        let image = unsafe {
            self.generator.copyCGImageAtTime_actualTime_error(
                CMTime::with_seconds(at, 600_000),
                std::ptr::null_mut(),
            )
        }
        .map_err(|error| {
            Error::Host(format!(
                "The video's frame at {at} s cannot be decoded: {}",
                error.localizedDescription()
            ))
        })?;
        crate::image::rgba_of(&image).ok_or_else(unreadable)
    }
}

#[cfg(target_os = "linux")]
impl Video {
    pub fn open(path: &Path) -> Result<Self> {
        let probe = pm_media::probe::probe(path)
            .map_err(|_| unreadable())?
            .probe;
        let video = probe.video.as_ref().ok_or_else(unreadable)?;
        let duration = video.duration();
        if !duration.is_finite() || duration <= 0. {
            return Err(unreadable());
        }
        crate::image::rgba_bytes(video.width.into(), video.height.into())?;
        let (width, height) = pm_media::interpret::resolve_video(video, &Default::default())
            .display_size((video.width, video.height));
        crate::image::rgba_bytes(width.into(), height.into())?;
        Ok(Self {
            path: path.to_owned(),
            width,
            height,
            duration,
        })
    }
}

/// A realm shares one bounded media cache and graphics device across all clips.
#[derive(Default)]
pub(crate) struct Frames {
    #[cfg(target_os = "linux")]
    renderer: Option<Box<pm_render::Renderer>>,
}

impl Frames {
    #[cfg(not(target_os = "linux"))]
    pub fn read(&mut self, video: &Video, seconds: f64) -> Result<ImageData> {
        video.frame(seconds)
    }

    #[cfg(target_os = "linux")]
    pub fn read(&mut self, video: &Video, seconds: f64) -> Result<ImageData> {
        use pm_protocol::{
            common::{Size, TICKS_PER_SECOND, Ticks},
            snapshot::SourceFit,
        };

        if !seconds.is_finite() {
            return Err(unreadable());
        }
        // The duration is exclusive. Seeking to it shows the last frame.
        let rate = TICKS_PER_SECOND as f64;
        let end = ((video.duration * rate).ceil() as i64)
            .saturating_sub(1)
            .max(0);
        let time = Ticks::new(((seconds * rate).round() as i64).clamp(0, end))
            .map_err(|_| unreadable())?;
        let renderer = match &mut self.renderer {
            Some(renderer) => renderer,
            None => self.renderer.insert(Box::new(
                pm_render::Renderer::headless().map_err(|_| unreadable())?,
            )),
        };
        if video.width.max(video.height) > renderer.device().limits().max_texture_dimension_2d {
            return Err(unreadable());
        }
        let mut pixels = renderer
            .source_rgba8_export(
                &video.path,
                time,
                Size::new(video.width, video.height),
                SourceFit::Stretch,
                None,
                false,
            )
            .map_err(|_| unreadable())?;
        crate::image::demultiply(&mut pixels);
        ImageData::from_rgba(video.width, video.height, pixels).map_err(|_| unreadable())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
impl Video {
    pub fn open(_: &Path) -> Result<Self> {
        Err(unreadable())
    }
    pub fn frame(&self, _: f64) -> Result<ImageData> {
        Err(unreadable())
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    #[test]
    fn a_clip_opens_with_its_duration_size_and_frames() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../../engine/fixtures/h264-aac.mp4");
        let video = super::Video::open(&path).unwrap();
        assert!((video.duration - 2.).abs() < 0.05, "{}", video.duration);
        assert_eq!((video.width, video.height), (160, 90));
        let mut frames = super::Frames::default();
        let red = frames.read(&video, 0.5).unwrap();
        let green = frames.read(&video, 1.5).unwrap();
        let at =
            |frame: &pm_recorder::ImageData| frame.bytes()[(45 * 160 + 80) * 4..][..4].to_vec();
        #[cfg(target_os = "linux")]
        {
            assert_eq!(at(&frames.read(&video, -1.).unwrap()), at(&red));
            assert_eq!(
                at(&frames.read(&video, video.duration).unwrap()),
                at(&green)
            );
            assert!(frames.read(&video, f64::NAN).is_err());
        }
        // Colour-managed from the clip's tagged colour: red (247, 36, 0), green (63, 251, 0).
        assert!(at(&red)[0] > 200 && at(&red)[1] < 80, "{:?}", at(&red));
        assert!(
            at(&green)[1] > 200 && at(&green)[0] < 100,
            "{:?}",
            at(&green)
        );
    }
}
