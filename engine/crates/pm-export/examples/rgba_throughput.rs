//! Run once per process for cold and warm RGBA8 timings. Each line gives
//! width, sample (0 is cold), conversion nanoseconds and SHA-256 of the bytes.
//! `cargo run --release -p pm-export --example rgba_throughput -- 1920`
use pm_export::convert::{ConvertParams, WorkingFrame, convert};
use pm_export::{AlphaOutput, ColorTags, InputFormat, WorkingEncoding};
use sha2::{Digest, Sha256};
use std::time::Instant;

fn main() {
    let width: u32 = std::env::args()
        .nth(1)
        .map_or(1920, |s| s.parse().expect("width in pixels"));
    let height = width * 9 / 16;
    let rgba: Vec<_> = (0..width * height)
        .flat_map(|i| {
            let x = (i % width) as f32 / width as f32;
            let y = (i / width) as f32 / height as f32;
            [x, y, 1. - x, 1.]
        })
        .collect();
    let frame = WorkingFrame {
        width,
        height,
        rgba: &rgba,
    };
    let params = ConvertParams {
        working: WorkingEncoding::Standard,
        alpha: AlphaOutput::None,
        tags: ColorTags::Rec709QuickTime,
        dither: true,
        frame: 5,
    };
    for run in 0..4 {
        let t = Instant::now();
        let output = convert(&frame, InputFormat::Rgba8, &params).unwrap();
        let ns = t.elapsed().as_nanos();
        let digest = Sha256::digest(output.planes[0].u8().unwrap());
        println!("{width} {run} {ns} {digest:x}");
    }
}
