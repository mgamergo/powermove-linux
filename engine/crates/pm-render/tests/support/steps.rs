//! Video fixtures with a distinct gray level for each frame.

pub const FRAMES: usize = 20;
pub const SIDE: u32 = 64;

/// Source frame `i` is the grey level `20 + 10 i`.
pub fn level(i: usize) -> f64 {
    20.0 + 10.0 * i as f64
}

pub fn h264_codec() -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    return &["-c:v", "h264_videotoolbox", "-allow_sw", "1", "-b:v", "8M"];
    #[cfg(not(target_os = "macos"))]
    &["-c:v", "libx264", "-b:v", "8M"]
}

pub fn write(path: &std::path::Path, fps: u32, codec: &[&str], mux: &[&str]) {
    use std::io::Write;
    let frame = (SIDE * SIDE * 3) as usize;
    let mut raw = Vec::with_capacity(FRAMES * frame);
    for i in 0..FRAMES {
        raw.extend(std::iter::repeat_n(level(i) as u8, frame));
    }
    let mut child = std::process::Command::new(pm_paths::ffmpeg_binary())
        .args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgb24"])
        .args(["-s", &format!("{SIDE}x{SIDE}"), "-r", &fps.to_string()])
        .args(["-i", "pipe:0"])
        .args(codec)
        .args(["-pix_fmt", "yuv420p"])
        .args(["-color_primaries", "bt709", "-color_trc", "bt709"])
        .args(["-colorspace", "bt709"])
        .args(mux)
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("ffmpeg (PM_FFMPEG_DIR)");
    child.stdin.take().unwrap().write_all(&raw).unwrap();
    assert!(child.wait().unwrap().success());
}
