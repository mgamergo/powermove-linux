//! Linux fallback for ImageIO-only operations.
//!
//! Common raster formats are served by the cross-platform `image` crate
//! (`raster.rs`). Formats whose only engine implementation is Apple ImageIO
//! (HEIC, PSD, gain-map composition) report a clear
//! unsupported error here.

use super::{Animation, ImageBackend, ImageColor, ImageFormat, Rgba, StillImage, pool_rgba};
use crate::error::{MediaError, Result};
use crate::pool::FramePool;
use image::{AnimationDecoder, ImageDecoder, metadata::LoopCount};
use pm_protocol::color::{AlphaMode, Transfer};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

fn unsupported(path: &Path) -> MediaError {
    MediaError::unsupported(format!(
        "{} requires Apple ImageIO or is not readable by the Linux image backends",
        path.display()
    ))
}

pub fn convert_to_linear_srgb(
    still: &StillImage,
    pool: &FramePool,
    alpha: AlphaMode,
) -> Result<StillImage> {
    #[cfg(target_os = "linux")]
    {
        use moxcms::{ColorProfile, DataColorSpace, Layout, RenderingIntent, ToneReprCurve};
        use pm_protocol::color::may_unpremultiply;

        let profile = still
            .color
            .icc
            .as_deref()
            .ok_or_else(|| MediaError::invalid("the still has no ICC profile"))?;
        let f = &still.frame;
        if f.format.layout != crate::frame::Layout::Rgba {
            return Err(MediaError::unsupported("ICC conversion of planar stills"));
        }
        let error = |e: moxcms::CmsError| MediaError::Image(format!("ICC conversion: {e}"));
        let source = ColorProfile::new_from_slice(profile).map_err(error)?;
        let (layout, channels) = match source.color_space {
            DataColorSpace::Rgb => (Layout::Rgb, 3),
            DataColorSpace::Gray => (Layout::Gray, 1),
            _ => return Err(MediaError::unsupported("ICC color model on an RGB still")),
        };
        let mut linear_srgb = ColorProfile::new_srgb();
        let linear = ToneReprCurve::Parametric(vec![1.0]);
        linear_srgb.red_trc = Some(linear.clone());
        linear_srgb.green_trc = Some(linear.clone());
        linear_srgb.blue_trc = Some(linear);
        linear_srgb.cicp = None;
        let transform = source
            .create_transform_f32(
                layout,
                &linear_srgb,
                Layout::Rgb,
                moxcms::TransformOptions {
                    rendering_intent: RenderingIntent::RelativeColorimetric,
                    prefer_fixed_point: false,
                    allow_extended_range_rgb_xyz: true,
                    ..Default::default()
                },
            )
            .map_err(error)?;
        let (w, h) = (f.format.width, f.format.height);
        let mut rgba = rgba_unit(f)?;
        let mut input = Vec::with_capacity(w * h * channels);
        let mut multipliers = Vec::with_capacity(w * h);
        let matte = match alpha {
            AlphaMode::PremultipliedWithColor { matte } => matte.map(|m| m as f32),
            _ => [0.0; 3],
        };
        for px in rgba.chunks_exact_mut(4) {
            let a = px[3];
            let multiplier = match alpha {
                AlphaMode::Opaque => {
                    px[3] = 1.0;
                    1.0
                }
                AlphaMode::Straight => a,
                AlphaMode::Premultiplied | AlphaMode::PremultipliedWithColor { .. } => {
                    let unpremultiply = may_unpremultiply(f64::from(a));
                    for (component, matte) in px[..3].iter_mut().zip(matte) {
                        *component -= (1.0 - a) * matte;
                        if unpremultiply {
                            *component /= a;
                        }
                    }
                    if unpremultiply { a } else { 1.0 }
                }
            };
            input.extend_from_slice(&px[..channels]);
            multipliers.push(multiplier);
        }
        let mut rgb = vec![0.0; w * h * 3];
        transform.transform(&input, &mut rgb).map_err(error)?;
        for ((px, rgb), multiplier) in rgba
            .chunks_exact_mut(4)
            .zip(rgb.chunks_exact(3))
            .zip(multipliers)
        {
            for (component, linear) in px[..3].iter_mut().zip(rgb) {
                *component = linear * multiplier;
            }
        }
        let opaque = matches!(alpha, AlphaMode::Opaque);
        let frame = pool_rgba(
            pool,
            w,
            h,
            Rgba::F32(&rgba),
            !opaque,
            32,
            format!("ICC extended linear sRGB from {}", f.format.label),
        )?;
        Ok(StillImage {
            frame,
            format: still.format,
            backend: still.backend,
            bit_depth: 32,
            float: true,
            color: ImageColor::plain(
                Transfer::Linear,
                if opaque {
                    AlphaMode::Opaque
                } else {
                    AlphaMode::Premultiplied
                },
            ),
            orientation: still.orientation,
            oriented: still.oriented,
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (still, pool, alpha);
        Err(MediaError::unsupported("ICC conversion on this platform"))
    }
}

/// The samples of a packed RGBA frame as 0..1 RGBA (integers over their
/// maximum code; floats as stored).
pub fn rgba_unit(f: &crate::frame::DecodedFrame) -> Result<Vec<f32>> {
    use crate::frame::PlaneFormat;
    let (w, h) = (f.format.width, f.format.height);
    let format = f.format.planes[0].format;
    let max = ((1u32 << f.format.bits.clamp(1, 16)) - 1) as f32;
    f.with_planes(|pl| {
        let p = &pl[0];
        let mut out = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            let row = |n: usize| unsafe { std::slice::from_raw_parts(p.ptr.add(y * p.stride), n) };
            match format {
                PlaneFormat::Rgba8 => out.extend(row(w * 4).iter().map(|&v| f32::from(v) / max)),
                PlaneFormat::Rgba16 => out.extend(
                    row(w * 8)
                        .chunks_exact(2)
                        .map(|c| f32::from(u16::from_le_bytes([c[0], c[1]])) / max),
                ),
                PlaneFormat::Rgba16Float => out.extend(
                    row(w * 8)
                        .chunks_exact(2)
                        .map(|c| half::f16::from_bits(u16::from_le_bytes([c[0], c[1]])).to_f32()),
                ),
                _ => out.extend(
                    row(w * 16)
                        .chunks_exact(4)
                        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])),
                ),
            }
        }
        out
    })
}

pub fn pixel_size(path: &Path) -> Result<(u32, u32)> {
    image::image_dimensions(path).map_err(|e| MediaError::Image(e.to_string()))
}

pub fn decoded_bytes_estimate(path: &Path) -> Result<usize> {
    let (w, h) = pixel_size(path)?;
    Ok(w as usize * h as usize * 4)
}

pub fn preview_bytes_estimate(path: &Path, edge: u32) -> Result<usize> {
    let whole = decoded_bytes_estimate(path)?;
    let (w, h) = pixel_size(path)?;
    let ratio = (f64::from(edge) / f64::from(w.max(h).max(1))).min(1.0);
    Ok((whole as f64 * ratio * ratio).ceil() as usize)
}

struct AnimationFrames {
    frames: image::Frames<'static>,
    loop_count: u32,
    icc: Option<Vec<u8>>,
}

impl AnimationFrames {
    fn new(decoder: impl AnimationDecoder<'static>, icc: Option<Vec<u8>>) -> Self {
        Self {
            loop_count: match decoder.loop_count() {
                LoopCount::Infinite => 0,
                LoopCount::Finite(count) => count.get(),
            },
            frames: decoder.into_frames(),
            icc,
        }
    }
}

fn image_error(error: image::ImageError) -> MediaError {
    MediaError::Image(error.to_string())
}

fn animation_frames(path: &Path) -> Result<Option<AnimationFrames>> {
    let reader = image::ImageReader::open(path)?.with_guessed_format()?;
    fn frames(
        mut decoder: impl AnimationDecoder<'static> + ImageDecoder,
    ) -> Result<AnimationFrames> {
        let icc = decoder.icc_profile().map_err(image_error)?;
        Ok(AnimationFrames::new(decoder, icc))
    }
    let format = reader.format();
    let input: BufReader<File> = reader.into_inner();
    match format {
        Some(image::ImageFormat::Gif) => {
            frames(image::codecs::gif::GifDecoder::new(input).map_err(image_error)?).map(Some)
        }
        Some(image::ImageFormat::WebP) => {
            let decoder = image::codecs::webp::WebPDecoder::new(input).map_err(image_error)?;
            decoder.has_animation().then(|| frames(decoder)).transpose()
        }
        Some(image::ImageFormat::Png) => {
            let mut decoder = image::codecs::png::PngDecoder::new(input).map_err(image_error)?;
            if !decoder.is_apng().map_err(image_error)? {
                return Ok(None);
            }
            let icc = decoder.icc_profile().map_err(image_error)?;
            let decoder = decoder.apng().map_err(image_error)?;
            Ok(Some(AnimationFrames::new(decoder, icc)))
        }
        _ => Ok(None),
    }
}

pub fn animation(path: &Path) -> Result<Option<Animation>> {
    let Some(source) = animation_frames(path)? else {
        return Ok(None);
    };
    const MAX_SEQUENCE_FRAMES: usize = 4096;
    let mut delays = Vec::new();
    for frame in source.frames {
        if delays.len() == MAX_SEQUENCE_FRAMES {
            return Err(MediaError::invalid("too many animation frames"));
        }
        let (ms, denominator) = frame.map_err(image_error)?.delay().numer_denom_ms();
        delays.push(if ms == 0 {
            0.1
        } else {
            f64::from(ms) / f64::from(denominator) / 1000.0
        });
    }
    Ok((delays.len() > 1).then_some(Animation {
        frames: delays.len(),
        delays,
        loop_count: Some(source.loop_count),
    }))
}

pub fn read_frame(
    path: &Path,
    index: usize,
    pool: &FramePool,
    format: ImageFormat,
) -> Result<StillImage> {
    if matches!(
        format,
        ImageFormat::Gif | ImageFormat::Png | ImageFormat::WebP
    ) && let Some(mut source) = animation_frames(path)?
    {
        let next = || MediaError::invalid("animation frame out of range");
        for _ in 0..index {
            source
                .frames
                .next()
                .ok_or_else(next)?
                .map_err(image_error)?;
        }
        let pixels = source
            .frames
            .next()
            .ok_or_else(next)?
            .map_err(image_error)?
            .into_buffer();
        let frame = pool_rgba(
            pool,
            pixels.width() as usize,
            pixels.height() as usize,
            Rgba::U8(pixels.as_raw()),
            false,
            8,
            "animation RGBA8".into(),
        )?;
        let mut color =
            ImageColor::plain(Transfer::DisplayE, AlphaMode::Straight).with_icc(source.icc);
        if format == ImageFormat::Png
            && let Some(chunks) = super::png_color::PngChunks::read(path)?
        {
            color = chunks.apply(color);
        }
        return Ok(StillImage {
            frame,
            format,
            backend: ImageBackend::ImageCrate,
            bit_depth: 8,
            float: false,
            color,
            orientation: 1,
            oriented: true,
        });
    }
    if index != 0 {
        return Err(MediaError::invalid("animation frame out of range"));
    }
    if format == ImageFormat::Tiff {
        return super::raster::read_linux_tiff(path, pool, None);
    }
    super::raster::read(path, pool, format).map_err(|e| match e {
        MediaError::Image(_) => unsupported(path),
        other => other,
    })
}

pub fn read_still(
    path: &Path,
    pool: &FramePool,
    format: ImageFormat,
    _hdr: bool,
) -> Result<StillImage> {
    read_frame(path, 0, pool, format)
}

pub fn has_gain_map(_path: &Path) -> Result<bool> {
    Ok(false)
}

/// Header-only probe for viewer preview eligibility: returns oriented
/// `(width, height, depth_bits)` without decoding pixels.
pub fn preview_probe(path: &Path) -> Option<(u32, u32, u8)> {
    use image::ImageDecoder as _;
    use image::metadata::Orientation;
    let mut decoder = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .into_decoder()
        .ok()?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let color = decoder.color_type();
    let channels = u16::from(color.channel_count()).max(1);
    let depth = (color.bits_per_pixel() / channels) as u8;
    let swapped = matches!(
        decoder.orientation().ok(),
        Some(
            Orientation::Rotate90FlipH
                | Orientation::Rotate90
                | Orientation::Rotate270FlipH
                | Orientation::Rotate270
        )
    );
    Some(if swapped { (h, w, depth) } else { (w, h, depth) })
}

pub fn read_preview(path: &Path, pool: &FramePool, max_edge: u32) -> Result<StillImage> {
    let mut head = [0; 64];
    let len = File::open(path)?.read(&mut head)?;
    let format = super::sniff(&head[..len]);
    let max_edge = Some(max_edge.max(1));
    let result = super::raster::read_scaled(path, pool, format, max_edge);
    if format == ImageFormat::Tiff {
        result.or_else(|_| super::raster::read_linux_tiff(path, pool, max_edge))
    } else {
        result
    }
}
