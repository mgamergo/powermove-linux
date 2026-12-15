//! Encoding render-cache and compatibility rasters to RGBA8, and placing a
//! painted crop into a canvas window.
//!
//! The viewer and the background jobs read back premultiplied float or unorm
//! pixels; these turn them into the RGBA8 the snapshot transport carries, with
//! the alpha treatment the request asks for, and crop/place them into the
//! window the caller wants.

use pm_protocol::common::PixelRect;
use pm_protocol::snapshot::SnapshotPixels;

use crate::convert::{ConvertParams, rgba8_row};
use crate::{AlphaOutput, ColorTags, WorkingEncoding};

fn params(pixels: SnapshotPixels) -> ConvertParams {
    // Final renderer frames are already display encoded, even for linear projects.
    ConvertParams {
        working: WorkingEncoding::Standard,
        alpha: match pixels {
            SnapshotPixels::Opaque => AlphaOutput::None,
            SnapshotPixels::Premultiplied => AlphaOutput::Premultiplied,
            SnapshotPixels::Straight => AlphaOutput::Straight,
        },
        tags: ColorTags::SrgbImage,
        dither: false,
        frame: 0,
    }
}

/// Premultiplied float RGBA to RGBA8, with the request's alpha treatment.
pub fn encode_rgba8_f32(rgba: &[f32], pixels: SnapshotPixels) -> Vec<u8> {
    // With dithering off, block boundaries need not match the image's rows.
    const BLOCK: usize = 1024 * 4;
    let params = params(pixels);
    let mut out = vec![0; rgba.len() / 4 * 4];
    crate::par::rows(&mut out, BLOCK, |i, block| {
        rgba8_row(&rgba[i * BLOCK..][..block.len()], block, &params, None, 0);
    });
    out
}

/// Convert only the intersection of a float raster and the requested window.
/// The output is transparent wherever there were no painted pixels.
pub fn encode_raster(
    rgba: &[f32],
    pixels: SnapshotPixels,
    crop: [u32; 4],
    canvas: (u32, u32),
    window: Option<PixelRect>,
) -> Option<(Vec<u8>, u32, u32)> {
    let params = params(pixels);
    place(rgba, crop, canvas, window, |src, dst| {
        rgba8_row(src, dst, &params, None, 0)
    })
}

/// Place an already encoded crop into a canvas window. Empty windows have no raster.
pub fn place_raster(
    painted: &[u8],
    crop: [u32; 4],
    canvas: (u32, u32),
    window: Option<PixelRect>,
) -> Option<(Vec<u8>, u32, u32)> {
    place(painted, crop, canvas, window, |src, dst| {
        dst.copy_from_slice(src)
    })
}

fn place<T: Sync>(
    painted: &[T],
    [px, py, pw, ph]: [u32; 4],
    canvas: (u32, u32),
    window: Option<PixelRect>,
    write: impl Fn(&[T], &mut [u8]) + Sync,
) -> Option<(Vec<u8>, u32, u32)> {
    let (cw, ch) = (canvas.0.max(1), canvas.1.max(1));
    let PixelRect {
        x,
        y,
        width,
        height,
    } = window.unwrap_or(PixelRect {
        x: 0,
        y: 0,
        width: cw,
        height: ch,
    });
    let w = width.min(cw.saturating_sub(x));
    let h = height.min(ch.saturating_sub(y));
    if w == 0 || h == 0 {
        return None;
    }
    let stride = (w as usize).checked_mul(4)?;
    let size = stride.checked_mul(h as usize)?;
    if size > isize::MAX as usize {
        return None;
    }
    let mut out = vec![0; size];
    let left = px.max(x);
    let top = py.max(y);
    let right = px.saturating_add(pw).min(x + w);
    let bottom = py.saturating_add(ph).min(y + h);
    if left < right && top < bottom {
        let rows = (top - y) as usize * stride..(bottom - y) as usize * stride;
        let dst = (left - x) as usize * 4;
        let count = (right - left) as usize;
        let src_x = (left - px) as usize;
        let src_y = (top - py) as usize;
        // Address complete pixels only, including a possibly short final row.
        let pixels = painted.as_chunks::<4>().0;
        crate::par::rows(&mut out[rows], stride, |i, row| {
            let Some(src) = (src_y + i)
                .checked_mul(pw as usize)
                .and_then(|offset| offset.checked_add(src_x))
                .and_then(|start| pixels.get(start..))
            else {
                return;
            };
            let src = src[..count.min(src.len())].as_flattened();
            write(src, &mut row[dst..dst + src.len()]);
        });
    }
    Some((out, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_complete_overlapping_pixels_are_converted() {
        let rgba = [
            1., 0., 0., 1., 0., 1., 0., 1., 0., 0., 1., 1., 1., 0., 0., 1., 0.25, 0., 0., 0.5, 0.,
            1., 0., 1., 1., 0., 0., 1., 0., 0., 1., 1., 0.25, 0.,
        ];
        let crop = [3, 2, 3, 3];
        let window = Some(PixelRect {
            x: 4,
            y: 3,
            width: 4,
            height: 2,
        });
        let canvas = (7, 8);
        let pixels = SnapshotPixels::Straight;
        let encoded = encode_rgba8_f32(&rgba, pixels);
        let placed = place_raster(&encoded, crop, canvas, window);
        assert_eq!(encode_raster(&rgba, pixels, crop, canvas, window), placed);
        let (data, w, h) = placed.unwrap();
        assert_eq!((w, h), (3, 2));
        assert_eq!(
            data.as_chunks::<4>().0,
            &[
                [128, 0, 0, 128],
                [0, 255, 0, 255],
                [0; 4],
                [0, 0, 255, 255],
                [0; 4],
                [0; 4],
            ]
        );
    }

    #[test]
    fn empty_windows_and_off_canvas_crops_do_not_wrap() {
        let window = PixelRect {
            x: u32::MAX,
            y: 0,
            width: 9,
            height: 1,
        };
        assert!(place_raster(&[], [0; 4], (2, 1), Some(window)).is_none());
        let blank = place_raster(&[255; 4], [u32::MAX, 0, 9, 1], (2, 1), None);
        assert_eq!(blank, Some((vec![0; 8], 2, 1)));
    }

    #[test]
    fn a_partial_last_block_keeps_the_last_complete_pixel() {
        let mut rgba = vec![1.; 128 * 4096 + 7];
        let last = rgba.len() - 7;
        rgba[last] = 0.;
        let out = encode_rgba8_f32(&rgba, SnapshotPixels::Opaque);
        assert_eq!(out.len(), last + 4);
        assert_eq!(&out[last..], &[0, 255, 255, 255]);
    }
}
