//! Capture only the target GPUI window. Crop coordinates are window-local points.
use gpui::Window;
use image::{RgbaImage, imageops};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Placeholder for macOS CGImage window captures used by `panel_stage`.
pub struct Picture;

pub fn picture(_window: u32, _area: Option<Area>, _nominal: bool) -> Option<Picture> {
    None
}

pub fn capture(window: &mut Window, area: Option<Area>, nominal: bool) -> Option<RgbaImage> {
    let frame = window.render_to_image().ok()?;
    let scale = f64::from(window.scale_factor());
    let image = if let Some(area) = area {
        if ![area.x, area.y, area.w, area.h]
            .into_iter()
            .all(f64::is_finite)
            || area.w <= 0.
            || area.h <= 0.
        {
            return None;
        }
        let x = (area.x * scale).floor() as u32;
        let y = (area.y * scale).floor() as u32;
        let right = (((area.x + area.w) * scale).ceil() as u32).min(frame.width());
        let bottom = (((area.y + area.h) * scale).ceil() as u32).min(frame.height());
        if x >= right || y >= bottom {
            return None;
        }
        imageops::crop_imm(&frame, x, y, right - x, bottom - y).to_image()
    } else {
        frame
    };
    if !nominal || scale == 1. {
        return Some(image);
    }
    let points = |px| (f64::from(px) / scale).round().max(1.) as u32;
    Some(imageops::resize(
        &image,
        points(image.width()),
        points(image.height()),
        imageops::FilterType::Triangle,
    ))
}
