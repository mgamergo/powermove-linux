//! Portable, headless software delivery through an explicitly selected FFmpeg
//! executable. No shell, Node, browser, display, or GPU is involved. Video is
//! streamed with pipe backpressure; PCM is spooled in a private job directory.
//! A file is published only after probing and decoding the sampled pictures.
//!
//! Distribution must supply appropriately licensed software encoders. The
//! app's LGPL FFmpeg build deliberately does not include libx264/libx265.

#[cfg(target_os = "linux")]
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "linux")]
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::atomic::AtomicOutput;
use crate::convert::{EncoderInput, Plane, PlaneData};
use crate::pipeline::Sink;
use crate::timescale::video_timing;
use crate::verify::{self, AudioReport, Evidence, TimecodeReport, VerifyReport};
use crate::*;

/// Tools are explicit so tests and headless hosts can select their own build.
#[derive(Clone, Debug)]
pub struct SoftwareTools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}
fn path_tools() -> SoftwareTools {
    SoftwareTools {
        ffmpeg: "ffmpeg".into(),
        ffprobe: "ffprobe".into(),
    }
}

#[cfg(target_os = "linux")]
fn software_tools_for_exe_dir(exe_dir: Option<&Path>) -> SoftwareTools {
    if let Some(dir) = exe_dir {
        let ffmpeg = dir.join("ffmpeg");
        let ffprobe = dir.join("ffprobe");
        if ffmpeg.is_file() && ffprobe.is_file() {
            return SoftwareTools { ffmpeg, ffprobe };
        }
    }
    path_tools()
}

impl Default for SoftwareTools {
    fn default() -> Self {
        #[cfg(target_os = "linux")]
        {
            let exe_dir = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(Path::to_path_buf));
            software_tools_for_exe_dir(exe_dir.as_deref())
        }
        #[cfg(not(target_os = "linux"))]
        {
            path_tools()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum HardwareApi {
    Nvenc,
    Vaapi,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct HardwareEncoder {
    api: HardwareApi,
    codec: &'static str,
    device: Option<PathBuf>,
    /// CUDA device index passed to NVENC. Pinning it keeps the probe and the
    /// export on the same adapter instead of FFmpeg's unspecified default.
    gpu: Option<u32>,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HwMode {
    Off,
    Auto,
    Vaapi,
    Nvdec,
}

#[cfg(target_os = "linux")]
fn hw_mode_value(value: Option<&str>) -> HwMode {
    match value.unwrap_or("auto").trim().to_ascii_lowercase().as_str() {
        "off" => HwMode::Off,
        "vaapi" => HwMode::Vaapi,
        "nvdec" => HwMode::Nvdec,
        _ => HwMode::Auto,
    }
}

#[cfg(target_os = "linux")]
fn hw_mode() -> HwMode {
    #[cfg(test)]
    if let Some(mode) = test_hw_mode_override() {
        return mode;
    }
    hw_mode_value(std::env::var("PM_HWACCEL").ok().as_deref())
}

#[cfg(all(test, target_os = "linux"))]
static TEST_HW_MODE_OVERRIDE: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(usize::MAX);

#[cfg(all(test, target_os = "linux"))]
fn test_hw_mode_override() -> Option<HwMode> {
    match TEST_HW_MODE_OVERRIDE.load(Ordering::Relaxed) {
        0 => Some(HwMode::Off),
        1 => Some(HwMode::Auto),
        2 => Some(HwMode::Vaapi),
        3 => Some(HwMode::Nvdec),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn hardware_probe_timeout() -> Duration {
    #[cfg(test)]
    {
        Duration::from_millis(TEST_PROBE_TIMEOUT_MS.load(Ordering::Relaxed))
    }
    #[cfg(not(test))]
    {
        Duration::from_secs(10)
    }
}

#[cfg(all(test, target_os = "linux"))]
static TEST_PROBE_TIMEOUT_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(10_000);

#[cfg(target_os = "linux")]
fn vendor_hint(selection: &str) -> Option<u32> {
    let s = selection.trim().to_ascii_lowercase();
    if s == "nvidia" || s.contains("geforce") || s.contains("rtx") || s.contains("nvidia") {
        Some(0x10de)
    } else if s == "amd" || s.contains("radeon") || s.contains("amd") {
        Some(0x1002)
    } else if s == "intel" || s.contains("intel") {
        Some(0x8086)
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
fn node_vendor(name: &str) -> Option<u32> {
    let text = fs::read_to_string(format!("/sys/class/drm/{name}/device/vendor")).ok()?;
    u32::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok()
}

#[cfg(target_os = "linux")]
fn vaapi_nodes(prefer: Option<u32>) -> Vec<PathBuf> {
    let mut nodes = vec![];
    if let Ok(entries) = fs::read_dir("/dev/dri") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("renderD") {
                nodes.push((entry.path(), node_vendor(&name)));
            }
        }
    }
    nodes.sort_by(|(a, av), (b, bv)| {
        let rank = |v: &Option<u32>| usize::from(*v != prefer);
        rank(av).cmp(&rank(bv)).then_with(|| a.cmp(b))
    });
    nodes.into_iter().map(|(path, _)| path).collect()
}

/// Hardware encoding is useful only where it can preserve the exact output
/// contract without a format conversion: opaque 8-bit 4:2:0 H.264/HEVC with
/// the codecs' default chroma siting. Hardware encoders currently do not emit
/// top-left chroma siting, so HDR/topleft exports stay on libx264/libx265.
#[cfg(target_os = "linux")]
fn hardware_encoder_candidates(spec: &ExportSpec) -> Vec<HardwareEncoder> {
    let mode = hw_mode();
    if mode == HwMode::Off
        || spec.alpha != AlphaOutput::None
        || spec.input_format() != InputFormat::V420
        || spec.tags.chroma_location() == ChromaLocation::TopLeft
    {
        return vec![];
    }
    let (nvenc, vaapi) = match spec.codec {
        Codec::H264 { .. } => ("h264_nvenc", "h264_vaapi"),
        Codec::Hevc { ten_bit: false, .. } => ("hevc_nvenc", "hevc_vaapi"),
        _ => return vec![],
    };
    let nvenc = || HardwareEncoder {
        api: HardwareApi::Nvenc,
        codec: nvenc,
        device: None,
        gpu: Some(nvenc_gpu_index()),
    };
    let prefer = std::env::var("PM_GPU_ADAPTER")
        .ok()
        .and_then(|s| vendor_hint(&s));
    let vaapi: Vec<_> = vaapi_nodes(prefer)
        .into_iter()
        .map(|device| HardwareEncoder {
            api: HardwareApi::Vaapi,
            codec: vaapi,
            device: Some(device),
            gpu: None,
        })
        .collect();
    match mode {
        HwMode::Off => vec![],
        HwMode::Nvdec => vec![nvenc()],
        HwMode::Vaapi => vaapi,
        HwMode::Auto => match prefer {
            Some(0x1002) | Some(0x8086) => vaapi.into_iter().chain([nvenc()]).collect(),
            Some(0x10de) => [nvenc()].into_iter().chain(vaapi).collect(),
            _ => vaapi.into_iter().chain([nvenc()]).collect(),
        },
    }
}

/// The CUDA ordinal passed to NVENC. GPU 0 is the deterministic default (and
/// the right device on the common single-NVIDIA-GPU host).
#[cfg(target_os = "linux")]
fn nvenc_gpu_index() -> u32 {
    nvenc_gpu_index_value(std::env::var("PM_NVENC_GPU").ok().as_deref())
}

#[cfg(target_os = "linux")]
fn nvenc_gpu_index_value(value: Option<&str>) -> u32 {
    value.and_then(|s| s.trim().parse().ok()).unwrap_or(0)
}

/// ffprobe's names for the CICP tags this exporter writes.
fn cicp_names(cicp: (u16, u16, u16)) -> (&'static str, &'static str, &'static str) {
    let (p, t, m) = cicp;
    let primaries = if p == 9 { "bt2020" } else { "bt709" };
    let transfer = match t {
        16 => "smpte2084",
        18 => "arib-std-b67",
        13 => "iec61966-2-1",
        _ => "bt709",
    };
    let matrix = if m == 9 { "bt2020nc" } else { "bt709" };
    (primaries, transfer, matrix)
}

/// One uniform NV12 probe picture. Luma is dark enough that either direction
/// of a full/limited range conversion moves its mean beyond the codec noise
/// tolerance, and the two chroma channels differ so a U/V exchange cannot hide
/// behind neutral chroma.
#[cfg(target_os = "linux")]
fn tagged_nv12_input(w: usize, h: usize) -> Vec<u8> {
    let mut frame = vec![40u8; w * h];
    for _ in 0..w.div_ceil(2) * h.div_ceil(2) {
        frame.push(90);
        frame.push(170);
    }
    frame
}

#[cfg(target_os = "linux")]
fn channel_mean(bytes: impl IntoIterator<Item = u8>) -> f64 {
    let mut sum = 0u64;
    let mut len = 0u64;
    for b in bytes {
        sum += u64::from(b);
        len += 1;
    }
    sum as f64 / len.max(1) as f64
}

#[cfg(target_os = "linux")]
fn mean_matches(mean: f64, expected: u8) -> bool {
    // Low-bitrate hardware quantization moves a flat channel's mean by a few
    // code values. A full/limited conversion of probe luma 40 moves it by at
    // least ten, so this tolerance accepts the former and rejects the latter.
    (mean - f64::from(expected)).abs() <= 8.0
}

/// Largest mean absolute per-pixel error a probe plane may show. A flat
/// channel quantizes within a code value or two at the probe's bit rate, so
/// eight keeps a wide margin, while any banded corruption covering half a
/// plane's pixels moves the error far past it. The 8x4 regional grid cannot
/// see that case at export widths: an 8-pixel band is 1/240 of a 1920-wide
/// region, so the region mean barely moves even though every other pixel is
/// wrong.
#[cfg(target_os = "linux")]
const MAX_PLANE_MEAN_ERROR: f64 = 8.0;

#[cfg(target_os = "linux")]
fn plane_mean_error(bytes: impl IntoIterator<Item = u8>, expected: u8) -> f64 {
    let mut sum = 0u64;
    let mut len = 0u64;
    for b in bytes {
        sum += u64::from(b.abs_diff(expected));
        len += 1;
    }
    sum as f64 / len.max(1) as f64
}

#[cfg(target_os = "linux")]
fn regional_means_match(
    width: usize,
    height: usize,
    expected: u8,
    sample: impl Fn(usize, usize) -> u8,
) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    const GRID_X: usize = 8;
    const GRID_Y: usize = 4;
    let grid_x = width.min(GRID_X);
    let grid_y = height.min(GRID_Y);
    for gy in 0..grid_y {
        let y0 = gy * height / grid_y;
        let y1 = (gy + 1) * height / grid_y;
        for gx in 0..grid_x {
            let x0 = gx * width / grid_x;
            let x1 = (gx + 1) * width / grid_x;
            let mut sum = 0u64;
            let mut len = 0u64;
            for y in y0..y1 {
                for x in x0..x1 {
                    sum += u64::from(sample(x, y));
                    len += 1;
                }
            }
            if !mean_matches(sum as f64 / len.max(1) as f64, expected) {
                return false;
            }
        }
    }
    true
}

#[cfg(target_os = "linux")]
fn tagged_nv12_frame(frame: &[u8], w: usize, h: usize) -> bool {
    let ylen = w * h;
    if frame.len() != ylen * 3 / 2 {
        return false;
    }
    let chroma = &frame[ylen..];
    let y = channel_mean(frame[..ylen].iter().copied());
    let u = channel_mean(chroma.iter().step_by(2).copied());
    let v = channel_mean(chroma.iter().skip(1).step_by(2).copied());
    let cw = w.div_ceil(2);
    let ch = h.div_ceil(2);
    let uv = |x, y| ylen + (y * cw + x) * 2;
    mean_matches(y, 40)
        && mean_matches(u, 90)
        && mean_matches(v, 170)
        && plane_mean_error(frame[..ylen].iter().copied(), 40) <= MAX_PLANE_MEAN_ERROR
        && plane_mean_error(chroma.iter().step_by(2).copied(), 90) <= MAX_PLANE_MEAN_ERROR
        && plane_mean_error(chroma.iter().skip(1).step_by(2).copied(), 170) <= MAX_PLANE_MEAN_ERROR
        && regional_means_match(w, h, 40, |x, y| frame[y * w + x])
        && regional_means_match(cw, ch, 90, |x, y| frame[uv(x, y)])
        && regional_means_match(cw, ch, 170, |x, y| frame[uv(x, y) + 1])
        && v - u >= 32.0
}

/// A hardware probe's durable result. Only compatible probes and probes that
/// encoded a stream but broke the output contract are cacheable; process,
/// device-session and I/O failures can clear on the next export.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HardwareProbeOutcome {
    Compatible,
    Incompatible,
    Transient,
}

/// The GPU a probe runs on: NVENC is addressed by CUDA ordinal, VA-API by
/// render node. An encoder without either shares one queue per API.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ProbeDevice {
    Nvenc(u32),
    Vaapi(Option<PathBuf>),
}

#[cfg(target_os = "linux")]
impl HardwareEncoder {
    fn probe_device(&self) -> ProbeDevice {
        match self.api {
            HardwareApi::Nvenc => ProbeDevice::Nvenc(self.gpu.unwrap_or(0)),
            HardwareApi::Vaapi => ProbeDevice::Vaapi(self.device.clone()),
        }
    }
}

/// How many probe children may exist at once on one device. A driver that
/// leaves ffmpeg in D-state keeps each child's slot until that child is
/// actually reaped, so once this many are wedged the device refuses further
/// probes, which then fall back to software, instead of stacking more ffmpeg
/// processes on the driver.
#[cfg(target_os = "linux")]
const MAX_CONCURRENT_PROBES_PER_DEVICE: usize = 2;

#[cfg(target_os = "linux")]
fn probe_device_slots() -> &'static (Mutex<HashMap<ProbeDevice, usize>>, Condvar) {
    static SLOTS: OnceLock<(Mutex<HashMap<ProbeDevice, usize>>, Condvar)> = OnceLock::new();
    SLOTS.get_or_init(|| (Mutex::new(HashMap::new()), Condvar::new()))
}

/// One probe child's claim on a device, released when the child is reaped
/// rather than when the caller stops waiting for it.
#[cfg(target_os = "linux")]
struct ProbeSlot {
    device: ProbeDevice,
}

#[cfg(target_os = "linux")]
impl Drop for ProbeSlot {
    fn drop(&mut self) {
        let (slots, ready) = probe_device_slots();
        let mut running = slots.lock().unwrap();
        match running.get_mut(&self.device) {
            Some(count) if *count > 1 => *count -= 1,
            Some(_) => {
                running.remove(&self.device);
            }
            None => {}
        }
        drop(running);
        // Waiters re-check their own device under the lock, so waking all of
        // them is what keeps a freed NVENC slot from starving a VA-API waiter.
        ready.notify_all();
    }
}

#[cfg(target_os = "linux")]
fn acquire_probe_slot(device: &ProbeDevice, deadline: Instant) -> Option<ProbeSlot> {
    let (slots, ready) = probe_device_slots();
    let mut running = slots.lock().unwrap();
    loop {
        let count = running.get(device).copied().unwrap_or(0);
        if count < MAX_CONCURRENT_PROBES_PER_DEVICE {
            running.insert(device.clone(), count + 1);
            return Some(ProbeSlot {
                device: device.clone(),
            });
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        let (waited, _) = ready.wait_timeout(running, deadline - now).unwrap();
        running = waited;
    }
}

/// Probes the exact codec, dimensions, rate, bit rate and colour tags with a
/// tagged raw frame before committing the export to a hardware encoder.
///
/// `deadline` is the absolute instant the whole probe request must end by. It
/// is the caller's, not this stage's: every child either fits inside it or the
/// probe reports a transient failure and the export stays on software.
#[cfg(target_os = "linux")]
fn probe_hardware_encoder(
    tools: &SoftwareTools,
    spec: &ExportSpec,
    encoder: &HardwareEncoder,
    scratch: &Path,
    deadline: Instant,
) -> HardwareProbeOutcome {
    let input = scratch.join("hardware-probe.nv12");
    if fs::write(
        &input,
        tagged_nv12_input(spec.width as usize, spec.height as usize),
    )
    .is_err()
    {
        return HardwareProbeOutcome::Transient;
    }
    let mut cmd = command(&tools.ffmpeg);
    if let (HardwareApi::Vaapi, Some(device)) = (encoder.api, &encoder.device) {
        cmd.arg("-vaapi_device").arg(device);
    }
    let (p, t, m) = spec.tags.cicp();
    cmd.args([
        "-f",
        "rawvideo",
        "-pixel_format",
        "nv12",
        "-video_size",
        &format!("{}x{}", spec.width, spec.height),
        "-framerate",
        &format!("{}/{}", spec.rate.num(), spec.rate.den()),
        "-color_primaries",
        &p.to_string(),
        "-color_trc",
        &t.to_string(),
        "-colorspace",
        &m.to_string(),
        "-color_range",
        "tv",
        "-i",
    ]);
    cmd.arg(&input).args(["-frames:v", "1"]);
    if encoder.api == HardwareApi::Vaapi {
        cmd.args(["-vf", "format=nv12,hwupload"]);
    }
    video_options(&mut cmd, spec, Some(encoder));
    if mux_options(&mut cmd, spec).is_err() {
        return HardwareProbeOutcome::Incompatible;
    }
    let encoded = scratch.join("hardware-probe.mp4");
    cmd.args(["-f", "mp4", "-y"]).arg(&encoded);
    if run_probe_stage(cmd, encoder, scratch, deadline).is_err() {
        // ffmpeg exits the same way for an absent/unsupported encoder and for
        // a transient device-session or I/O failure, so do not cache either.
        return HardwareProbeOutcome::Transient;
    }
    validate_tagged_probe(tools, spec, encoder, &encoded, scratch, deadline)
}

/// Opening the encoder is not enough: it can accept the stream and still
/// corrupt the picture, change range, exchange chroma channels, or drop the
/// colour tags the output contract requires.
#[cfg(target_os = "linux")]
fn validate_tagged_probe(
    tools: &SoftwareTools,
    spec: &ExportSpec,
    encoder: &HardwareEncoder,
    encoded: &Path,
    scratch: &Path,
    deadline: Instant,
) -> HardwareProbeOutcome {
    let mut cmd = Command::new(&tools.ffprobe);
    cmd.args(["-v", "error", "-show_streams", "-of", "json"])
        .arg(encoded);
    let Ok(probe_bytes) = run_probe_stage(cmd, encoder, scratch, deadline) else {
        return HardwareProbeOutcome::Transient;
    };
    let Ok(probe) = serde_json::from_slice::<Value>(&probe_bytes) else {
        return HardwareProbeOutcome::Transient;
    };
    let Some(video) = probe["streams"]
        .as_array()
        .and_then(|streams| streams.iter().find(|s| s["codec_type"] == "video"))
    else {
        return HardwareProbeOutcome::Transient;
    };
    let (primaries, transfer, matrix) = cicp_names(spec.tags.cicp());
    let codec = match spec.codec {
        Codec::H264 { .. } => "h264",
        Codec::Hevc { .. } => "hevc",
        _ => return HardwareProbeOutcome::Incompatible,
    };
    if video["codec_name"] != codec
        || number(video, "width") != u64::from(spec.width)
        || number(video, "height") != u64::from(spec.height)
        || video["pix_fmt"] != "yuv420p"
        || video["color_primaries"] != primaries
        || video["color_transfer"] != transfer
        || video["color_space"] != matrix
        || video["color_range"] != "tv"
    {
        return HardwareProbeOutcome::Incompatible;
    }

    let w = spec.width as usize;
    let h = spec.height as usize;
    let frame_bytes = w * h * 3 / 2;
    let mut cmd = command(&tools.ffmpeg);
    cmd.arg("-i")
        .arg(encoded)
        .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "nv12", "-"]);
    let Ok(frame) = run_probe_stage(cmd, encoder, scratch, deadline) else {
        return HardwareProbeOutcome::Transient;
    };
    if frame.len() == frame_bytes && tagged_nv12_frame(&frame, w, h) {
        HardwareProbeOutcome::Compatible
    } else {
        HardwareProbeOutcome::Incompatible
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct HardwareProbeKey {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
    encoder: HardwareEncoder,
    width: u32,
    height: u32,
    rate: (i64, i64),
    codec: Codec,
    container: Container,
    tags: ColorTags,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HardwareProbeCacheEntry {
    InProgress(u64),
    Cached(bool),
}

#[cfg(target_os = "linux")]
fn hardware_probe_cache() -> &'static (
    Mutex<HashMap<HardwareProbeKey, HardwareProbeCacheEntry>>,
    Condvar,
) {
    static CACHE: OnceLock<(
        Mutex<HashMap<HardwareProbeKey, HardwareProbeCacheEntry>>,
        Condvar,
    )> = OnceLock::new();
    CACHE.get_or_init(|| (Mutex::new(HashMap::new()), Condvar::new()))
}

#[cfg(target_os = "linux")]
fn next_hardware_probe_generation() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[cfg(target_os = "linux")]
struct HardwareProbeGuard<'a> {
    cache: &'a Mutex<HashMap<HardwareProbeKey, HardwareProbeCacheEntry>>,
    ready: &'a Condvar,
    key: HardwareProbeKey,
    generation: u64,
    finished: bool,
}

#[cfg(target_os = "linux")]
impl HardwareProbeGuard<'_> {
    fn finish(mut self, outcome: HardwareProbeOutcome) -> bool {
        let mut entries = self.cache.lock().unwrap();
        let owned = entries
            .get(&self.key)
            .is_some_and(|entry| *entry == HardwareProbeCacheEntry::InProgress(self.generation));
        if owned {
            match outcome {
                HardwareProbeOutcome::Compatible => {
                    entries.insert(self.key.clone(), HardwareProbeCacheEntry::Cached(true));
                }
                HardwareProbeOutcome::Incompatible => {
                    entries.insert(self.key.clone(), HardwareProbeCacheEntry::Cached(false));
                }
                HardwareProbeOutcome::Transient => {
                    entries.remove(&self.key);
                }
            }
        }
        drop(entries);
        self.finished = true;
        self.ready.notify_all();
        owned && outcome == HardwareProbeOutcome::Compatible
    }
}

#[cfg(target_os = "linux")]
impl Drop for HardwareProbeGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let mut entries = self.cache.lock().unwrap();
            if entries
                .get(&self.key)
                .is_some_and(|entry| *entry == HardwareProbeCacheEntry::InProgress(self.generation))
            {
                entries.remove(&self.key);
            }
            drop(entries);
            self.ready.notify_all();
        }
    }
}

#[cfg(target_os = "linux")]
fn probe_cache_result_until(
    key: HardwareProbeKey,
    deadline: Instant,
    probe: impl FnOnce() -> HardwareProbeOutcome,
) -> bool {
    let (cache, ready) = hardware_probe_cache();
    let mut entries = cache.lock().unwrap();
    let generation = loop {
        match entries.get(&key).copied() {
            Some(HardwareProbeCacheEntry::Cached(result)) => return result,
            Some(HardwareProbeCacheEntry::InProgress(_)) => {
                let now = Instant::now();
                if now >= deadline {
                    return false;
                }
                let (waited, _) = ready.wait_timeout(entries, deadline - now).unwrap();
                entries = waited;
            }
            None => {
                if Instant::now() >= deadline {
                    return false;
                }
                let generation = next_hardware_probe_generation();
                entries.insert(key.clone(), HardwareProbeCacheEntry::InProgress(generation));
                break generation;
            }
        }
    };
    drop(entries);

    let guard = HardwareProbeGuard {
        cache,
        ready,
        key,
        generation,
        finished: false,
    };
    let outcome = probe();
    let outcome = if Instant::now() >= deadline {
        HardwareProbeOutcome::Transient
    } else {
        outcome
    };
    guard.finish(outcome)
}

#[cfg(target_os = "linux")]
fn probe_hardware_encoder_cached(
    tools: &SoftwareTools,
    spec: &ExportSpec,
    encoder: &HardwareEncoder,
    scratch: &Path,
    deadline: Instant,
) -> bool {
    let key = HardwareProbeKey {
        ffmpeg: tools.ffmpeg.clone(),
        ffprobe: tools.ffprobe.clone(),
        encoder: encoder.clone(),
        width: spec.width,
        height: spec.height,
        rate: (spec.rate.num(), spec.rate.den()),
        codec: spec.codec,
        container: spec.container,
        tags: spec.tags,
    };
    probe_cache_result_until(key, deadline, || {
        probe_hardware_encoder(tools, spec, encoder, scratch, deadline)
    })
}

#[cfg(target_os = "linux")]
fn select_hardware_encoder(
    tools: &SoftwareTools,
    spec: &ExportSpec,
    scratch: &Path,
) -> Option<HardwareEncoder> {
    // One absolute deadline for the whole selection: the cache wait, the
    // device slot, the probe encode, the ffprobe pass and the decode check all
    // have to finish inside it. Minting a fresh one per stage would let a
    // wedged driver hold an export for a multiple of the timeout.
    let deadline = Instant::now() + hardware_probe_timeout();
    select_hardware_encoder_from(hardware_encoder_candidates(spec), |encoder| {
        probe_hardware_encoder_cached(tools, spec, encoder, scratch, deadline)
    })
}

#[cfg(target_os = "linux")]
fn select_hardware_encoder_from(
    candidates: Vec<HardwareEncoder>,
    mut probe: impl FnMut(&HardwareEncoder) -> bool,
) -> Option<HardwareEncoder> {
    candidates.into_iter().find(|encoder| probe(encoder))
}

#[cfg(not(target_os = "linux"))]
fn select_hardware_encoder(
    _tools: &SoftwareTools,
    _spec: &ExportSpec,
    _scratch: &Path,
) -> Option<HardwareEncoder> {
    None
}

struct Process {
    child: Option<Child>,
    #[cfg(target_os = "linux")]
    slot: Option<ProbeSlot>,
}
impl Process {
    fn new(child: Child) -> Self {
        Self {
            child: Some(child),
            #[cfg(target_os = "linux")]
            slot: None,
        }
    }

    #[cfg(target_os = "linux")]
    fn with_probe_slot(child: Child, slot: ProbeSlot) -> Self {
        Self {
            child: Some(child),
            slot: Some(slot),
        }
    }

    fn child(&mut self) -> &mut Child {
        self.child.as_mut().expect("process child")
    }

    #[cfg(target_os = "linux")]
    fn detach_reaper(&mut self) {
        if let Some(mut child) = self.child.take() {
            child.stdin.take();
            let _ = child.kill();
            // The child can outlive this call (a driver in D-state ignores the
            // kill), so its device slot travels with it and comes back only
            // once the reaper has collected the process.
            let slot = self.slot.take();
            let _ = std::thread::spawn(move || {
                reap_detached_child(child);
                drop(slot);
            });
        }
    }

    fn wait(&mut self, cancel: &AtomicBool) -> Result<(), Error> {
        self.wait_with_deadline(cancel, None)
    }

    fn wait_with_deadline(
        &mut self,
        cancel: &AtomicBool,
        deadline: Option<Instant>,
    ) -> Result<(), Error> {
        self.child().stdin.take();
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(Error::Cancelled);
            }
            if let Some(status) = self.child().try_wait().map_err(io)? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(Error::Encode(format!(
                        "software codec exited with {status}"
                    )))
                };
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                #[cfg(target_os = "linux")]
                self.detach_reaper();
                return Err(Error::Encode("software codec probe timed out".into()));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            child.stdin.take();
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(target_os = "linux")]
fn reap_detached_child(mut child: Child) {
    #[cfg(test)]
    detached_reap_test_gate();
    let _ = child.wait();
}

#[cfg(all(test, target_os = "linux"))]
#[derive(Clone)]
struct DetachedReapTestGate {
    entered: std::sync::mpsc::Sender<()>,
    release: std::sync::Arc<(Mutex<bool>, Condvar)>,
}

#[cfg(all(test, target_os = "linux"))]
static DETACHED_REAP_TEST_GATE: Mutex<Option<DetachedReapTestGate>> = Mutex::new(None);

#[cfg(all(test, target_os = "linux"))]
fn detached_reap_test_gate() {
    let gate = DETACHED_REAP_TEST_GATE.lock().unwrap().clone();
    if let Some(gate) = gate {
        let _ = gate.entered.send(());
        let (lock, ready) = &*gate.release;
        let mut released = lock.lock().unwrap();
        while !*released {
            released = ready.wait(released).unwrap();
        }
    }
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn io(e: std::io::Error) -> Error {
    Error::Io(e.to_string())
}
fn private_file(path: &Path) -> Result<File, Error> {
    let mut open = OpenOptions::new();
    open.write(true).read(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    open.open(path).map_err(io)
}
fn command(tool: &Path) -> Command {
    let mut c = Command::new(tool);
    c.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
    c
}
fn run(cmd: Command, cancel: &AtomicBool, scratch: &Path) -> Result<Vec<u8>, Error> {
    run_to_file(cmd, cancel, scratch)?;
    fs::read(scratch.join("command-output")).map_err(io)
}

fn run_to_file(cmd: Command, cancel: &AtomicBool, scratch: &Path) -> Result<(), Error> {
    run_to_file_with_deadline(cmd, cancel, scratch, None)
}

/// Runs one hardware probe stage's child and returns what it printed.
///
/// The child takes a slot on its device before it is spawned and gives it back
/// when it is reaped, so a driver that wedges one probe child cannot be handed
/// an unbounded number more: the next probe finds no slot and reports a
/// transient failure, which keeps that export on software.
#[cfg(target_os = "linux")]
fn run_probe_stage(
    cmd: Command,
    encoder: &HardwareEncoder,
    scratch: &Path,
    deadline: Instant,
) -> Result<Vec<u8>, Error> {
    let slot = acquire_probe_slot(&encoder.probe_device(), deadline)
        .ok_or_else(|| Error::Encode("hardware probe device is busy".into()))?;
    run_to_file_with(
        cmd,
        &AtomicBool::new(false),
        scratch,
        Some(deadline),
        move |child| Process::with_probe_slot(child, slot),
    )?;
    fs::read(scratch.join("command-output")).map_err(io)
}

fn run_to_file_with_deadline(
    cmd: Command,
    cancel: &AtomicBool,
    scratch: &Path,
    deadline: Option<Instant>,
) -> Result<(), Error> {
    run_to_file_with(cmd, cancel, scratch, deadline, Process::new)
}

fn run_to_file_with(
    mut cmd: Command,
    cancel: &AtomicBool,
    scratch: &Path,
    deadline: Option<Instant>,
    wrap: impl FnOnce(Child) -> Process,
) -> Result<(), Error> {
    let output = scratch.join("command-output");
    // Each operation is sequential; remove only this job's previous capture.
    if output.exists() {
        fs::remove_file(&output).map_err(io)?;
    }
    let file = private_file(&output)?;
    cmd.stdout(Stdio::from(file))
        .stderr(Stdio::null())
        .stdin(Stdio::null());
    let mut process = wrap(cmd.spawn().map_err(io)?);
    process.wait_with_deadline(cancel, deadline)?;
    Ok(())
}

/// Runs a decoder that writes raw frames of `frame_bytes` each to its
/// standard output, and hands every frame to `each` with its index.
fn decode_frames(
    mut cmd: Command,
    frame_bytes: usize,
    cancel: &AtomicBool,
    each: &mut dyn FnMut(u64, &[u8]),
) -> Result<(), Error> {
    use std::io::Read;
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null());
    let mut process = Process::new(cmd.spawn().map_err(io)?);
    let mut out = process.child().stdout.take().expect("piped output");
    let mut frame = vec![0u8; frame_bytes];
    let mut index = 0u64;
    'frames: loop {
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        let mut filled = 0;
        while filled < frame.len() {
            match out.read(&mut frame[filled..]).map_err(io)? {
                0 if filled == 0 => break 'frames,
                0 => return Err(Error::Verify("decoded picture length mismatch".into())),
                n => filled += n,
            }
        }
        each(index, &frame);
        index += 1;
    }
    process.wait(cancel)
}

/// Encodes the same engine-owned input planes as VideoToolbox, behind `Sink`.
/// HEVC alpha has no interoperable software encoder here and is rejected
/// before an output is created; it is never silently flattened.
pub struct SoftwareSink {
    // Processes close before the directory and AtomicOutput are removed.
    encoder: Process,
    audio_file: Option<File>,
    scratch: Scratch,
    output: AtomicOutput,
    spec: ExportSpec,
    tools: SoftwareTools,
    next: u64,
    audio_frames: u64,
    evidence: Evidence,
    /// Frames of the written file checked so far.
    checked: std::sync::Arc<std::sync::atomic::AtomicU64>,
    hardware_encoder: bool,
}

impl SoftwareSink {
    pub fn new(spec: &ExportSpec) -> Result<Self, Error> {
        Self::with_tools(spec, SoftwareTools::default())
    }
    pub fn with_tools(spec: &ExportSpec, tools: SoftwareTools) -> Result<Self, Error> {
        spec.validate()?;
        if !matches!(
            spec.container,
            Container::Mov | Container::Mp4 | Container::Webm
        ) {
            return Err(Error::InvalidSpec(
                "software video sink needs MOV, MP4, or WebM".into(),
            ));
        }
        // libx265 here writes no RPUs: Dolby Vision is the VideoToolbox
        // encoder's, never plain HLG under its name.
        if crate::verify::expected_dolby_vision(spec) == Some(true) {
            return Err(Error::InvalidSpec(
                "Dolby Vision 8.4 requires the VideoToolbox sink".into(),
            ));
        }
        if matches!(spec.codec, Codec::Hevc { .. }) && spec.alpha != AlphaOutput::None {
            return Err(Error::InvalidSpec(
                "HEVC alpha requires the VideoToolbox sink".into(),
            ));
        }
        let output = match spec.overwrite {
            Overwrite::InPlace => {
                AtomicOutput::in_place(&spec.destination, spec.container.extension(), spec.mode)?
            }
            o => AtomicOutput::new(&spec.destination, o, spec.mode)?,
        };
        let work = output.temp_path().with_extension("work");
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&work).map_err(io)?;
        let scratch = Scratch(work);
        let audio_file = spec
            .audio
            .map(|_| private_file(&scratch.0.join("audio.pcm")))
            .transpose()?;
        let hardware = select_hardware_encoder(&tools, spec, &scratch.0);
        let mut cmd = command(&tools.ffmpeg);
        if let Some(hw) = &hardware
            && hw.api == HardwareApi::Vaapi
            && let Some(device) = &hw.device
        {
            cmd.arg("-vaapi_device").arg(device);
        }
        cmd.args([
            "-f",
            "rawvideo",
            "-pixel_format",
            raw_format(spec.input_format(), spec.alpha),
            "-video_size",
            &format!("{}x{}", spec.width, spec.height),
            "-framerate",
            &format!("{}/{}", spec.rate.num(), spec.rate.den()),
            "-color_primaries",
            &spec.tags.cicp().0.to_string(),
            "-color_trc",
            &spec.tags.cicp().1.to_string(),
            "-colorspace",
            &spec.tags.cicp().2.to_string(),
            "-color_range",
            "tv",
            "-i",
            "pipe:0",
            "-an",
        ]);
        if let Some(hw) = &hardware
            && hw.api == HardwareApi::Vaapi
        {
            cmd.args(["-vf", "format=nv12,hwupload"]);
        }
        video_options(&mut cmd, spec, hardware.as_ref());
        mux_options(&mut cmd, spec)?;
        let video_path = scratch
            .0
            .join(format!("video.{}", spec.container.extension()));
        // Reserve every media file owner-only before handing it to FFmpeg.
        // -y is confined to this job's create_new file, never a destination.
        private_file(&video_path)?;
        cmd.arg("-y").arg(video_path);
        let log = private_file(&scratch.0.join("encoder.log"))?;
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log));
        let encoder = Process::new(cmd.spawn().map_err(io)?);
        Ok(Self {
            encoder,
            audio_file,
            scratch,
            output,
            spec: spec.clone(),
            tools,
            next: 0,
            audio_frames: 0,
            evidence: Evidence::default(),
            checked: Default::default(),
            hardware_encoder: hardware.is_some(),
        })
    }

    fn complete(mut self, cancel: &AtomicBool) -> Result<Delivered, Error> {
        if self.next != self.spec.frames {
            return Err(Error::InvalidFrame("incomplete video".into()));
        }
        self.encoder.wait(cancel).map_err(|e| {
            if matches!(e, Error::Cancelled) {
                e
            } else {
                // Bound diagnostics and keep them local to this job.
                let log =
                    fs::read_to_string(self.scratch.0.join("encoder.log")).unwrap_or_default();
                Error::Encode(format!(
                    "{e}: {}",
                    log.chars().take(4096).collect::<String>()
                ))
            }
        })?;
        self.audio_file.take();
        let video = self
            .scratch
            .0
            .join(format!("video.{}", self.spec.container.extension()));
        if let Some(audio) = self.spec.audio {
            if self.audio_frames == 0 {
                return Err(Error::InvalidFrame("audio track has no samples".into()));
            }
            let mut cmd = command(&self.tools.ffmpeg);
            cmd.arg("-i")
                .arg(&video)
                .args([
                    "-f",
                    audio_input(audio.codec),
                    "-ar",
                    &audio.sample_rate.to_string(),
                    "-ac",
                    &audio.channels.to_string(),
                    "-i",
                ])
                .arg(self.scratch.0.join("audio.pcm"))
                .args([
                    "-map",
                    "0:v:0",
                    "-map",
                    "1:a:0",
                    "-c:v",
                    "copy",
                    "-c:a",
                    match audio.codec {
                        AudioCodec::Pcm16 => "pcm_s16le",
                        AudioCodec::Pcm24 => "pcm_s24le",
                        AudioCodec::PcmF32 => "pcm_f32le",
                        AudioCodec::Aac => "aac",
                        AudioCodec::Opus => "libopus",
                    },
                ]);
            if audio.codec == AudioCodec::Aac {
                cmd.args(["-b:a", &(128_000 * u32::from(audio.channels)).to_string()]);
            }
            if audio.codec == AudioCodec::Opus {
                cmd.args(["-b:a", "160000"]);
            }
            mux_options(&mut cmd, &self.spec)?;
            private_file(self.output.temp_path())?;
            cmd.arg("-y").arg(self.output.temp_path());
            run(cmd, cancel, &self.scratch.0)?;
        } else {
            fs::rename(video, self.output.temp_path()).map_err(io)?;
        }
        let report = probe_and_verify(
            &self.tools,
            self.output.temp_path(),
            &self.spec,
            self.audio_frames,
            &self.evidence,
            cancel,
            &self.checked,
            &self.scratch.0,
            self.hardware_encoder,
        )?;
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        Ok(Delivered {
            path: self.output.commit()?,
            report,
        })
    }
}

impl Sink for SoftwareSink {
    type Output = Delivered;
    fn video(&mut self, index: u64, input: &EncoderInput) -> Result<(), Error> {
        input.validate()?;
        if index != self.next
            || index >= self.spec.frames
            || input.width != self.spec.width
            || input.height != self.spec.height
            || input.format != self.spec.input_format()
        {
            return Err(Error::InvalidFrame(
                "software sink input index, size, or format mismatch".into(),
            ));
        }
        let bytes = pack(input, self.spec.alpha);
        self.encoder
            .child()
            .stdin
            .as_mut()
            .ok_or_else(|| Error::Encode("encoder pipe closed".into()))?
            .write_all(&bytes)
            .map_err(io)?;
        self.evidence.add(index, self.spec.frames, input);
        self.next += 1;
        Ok(())
    }
    fn audio(&mut self, samples: &[f32]) -> Result<(), Error> {
        let Some(spec) = self.spec.audio else {
            return Err(Error::InvalidFrame("audio was not requested".into()));
        };
        if !samples.len().is_multiple_of(usize::from(spec.channels))
            || samples.iter().any(|s| !s.is_finite())
        {
            return Err(Error::InvalidFrame("invalid interleaved PCM".into()));
        }
        let bytes = audio_bytes(samples, spec, self.audio_frames);
        self.audio_file
            .as_mut()
            .ok_or_else(|| Error::InvalidFrame("audio spool closed".into()))?
            .write_all(&bytes)
            .map_err(io)?;
        self.audio_frames += (samples.len() / usize::from(spec.channels)) as u64;
        Ok(())
    }
    fn count_checked(&mut self, checked: std::sync::Arc<std::sync::atomic::AtomicU64>) {
        self.checked = checked;
    }

    fn finish(self) -> Result<Delivered, Error> {
        self.complete(&AtomicBool::new(false))
    }
    fn finish_with_cancel(self, cancel: &AtomicBool) -> Result<Delivered, Error> {
        self.complete(cancel)
    }
}

fn audio_input(codec: AudioCodec) -> &'static str {
    match codec {
        AudioCodec::Pcm16 => "s16le",
        AudioCodec::Pcm24 => "s24le",
        _ => "f32le",
    }
}

// The native PCM quantizer (pm-audio offline contract), kept portable here so
// selecting a muxer cannot change rounding or delegate dither to a codec build.
fn audio_bytes(samples: &[f32], spec: AudioSpec, first: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 4);
    for (k, &v) in samples.iter().enumerate() {
        match spec.codec {
            AudioCodec::Pcm16 => {
                let channels = usize::from(spec.channels);
                let frame = first.wrapping_add((k / channels) as u64);
                let mut z =
                    frame.wrapping_mul(64).wrapping_add((k % channels) as u64) ^ 0x5EED_D17E;
                z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                z ^= z >> 31;
                let noise =
                    ((z >> 40) as f64 - ((z >> 16) & 0xFF_FFFF) as f64) / (1u64 << 24) as f64;
                let value = (f64::from(v) * 32768.0 + noise)
                    .round()
                    .clamp(-32768.0, 32767.0) as i16;
                out.extend(value.to_le_bytes());
            }
            AudioCodec::Pcm24 => {
                let value = (f64::from(v) * 8_388_608.0)
                    .round()
                    .clamp(-8_388_608.0, 8_388_607.0) as i32;
                out.extend(&value.to_le_bytes()[..3]);
            }
            _ => out.extend(v.to_le_bytes()),
        }
    }
    out
}

fn raw_format(format: InputFormat, alpha: AlphaOutput) -> &'static str {
    match format {
        InputFormat::Y416 if alpha != AlphaOutput::None => "yuva444p16le",
        InputFormat::Y416 => "yuv444p16le",
        InputFormat::V216 => "yuv422p16le",
        InputFormat::V420 => "nv12",
        InputFormat::X420 => "p010le",
        InputFormat::I420 => "yuv420p",
        InputFormat::I420a => "yuva420p",
        _ => unreachable!("software codec validated before opening"),
    }
}
fn video_options(cmd: &mut Command, s: &ExportSpec, hardware: Option<&HardwareEncoder>) {
    cmd.args(["-threads", "2", "-filter_threads", "1"]);
    match s.codec {
        Codec::ProRes(p) => {
            let profile = match p {
                ProResProfile::Proxy => "0",
                ProResProfile::Lt => "1",
                ProResProfile::Standard => "2",
                ProResProfile::Hq => "3",
                ProResProfile::P4444 => "4",
                ProResProfile::P4444Xq => "5",
            };
            cmd.args([
                "-c:v",
                "prores_ks",
                "-profile:v",
                profile,
                "-pix_fmt",
                if p.is_4444() {
                    if s.alpha == AlphaOutput::None {
                        "yuv444p10le"
                    } else {
                        "yuva444p10le"
                    }
                } else {
                    "yuv422p10le"
                },
                "-alpha_bits",
                "16",
            ]);
        }
        Codec::H264 { .. } => {
            if let Some(hw) = hardware {
                cmd.args(["-c:v", hw.codec, "-profile:v", "high"]);
            } else {
                cmd.args([
                    "-c:v",
                    "libx264",
                    "-profile:v",
                    "high",
                    "-pix_fmt",
                    "yuv420p",
                ]);
            }
        }
        Codec::Hevc { ten_bit, .. } => {
            if let Some(hw) = hardware {
                cmd.args(["-c:v", hw.codec, "-profile:v", "main", "-tag:v", "hvc1"]);
            } else {
                // Some FFmpeg builds do not forward chroma_sample_location to
                // libx265. Set the HEVC VUI directly for non-default siting.
                let x265_params = if s.tags.chroma_location() == ChromaLocation::TopLeft {
                    "pools=none:frame-threads=1:log-level=error:chromaloc=2"
                } else {
                    "pools=none:frame-threads=1:log-level=error"
                };
                cmd.args([
                    "-c:v",
                    "libx265",
                    "-profile:v",
                    if ten_bit { "main10" } else { "main" },
                    "-pix_fmt",
                    if ten_bit { "yuv420p10le" } else { "yuv420p" },
                    "-x265-params",
                    x265_params,
                    "-tag:v",
                    "hvc1",
                ]);
            }
        }
        Codec::Vp9 { .. } | Codec::Vp8 { .. } => {
            cmd.args([
                "-c:v",
                if matches!(s.codec, Codec::Vp9 { .. }) {
                    "libvpx-vp9"
                } else {
                    "libvpx"
                },
                "-pix_fmt",
                if s.alpha == AlphaOutput::None {
                    "yuv420p"
                } else {
                    "yuva420p"
                },
                "-auto-alt-ref",
                "0",
            ]);
        }
        Codec::Png { .. } => unreachable!(),
    }
    if let Some(hw) = hardware
        && hw.api == HardwareApi::Nvenc
    {
        cmd.arg("-gpu").arg(hw.gpu.unwrap_or(0).to_string());
    }
    if let Some(rate) = s.codec.bitrate_bps() {
        cmd.args(["-b:v", &rate.to_string()]);
    }
    let (p, t, m) = s.tags.cicp();
    cmd.args([
        "-color_primaries",
        &p.to_string(),
        "-color_trc",
        &t.to_string(),
        "-colorspace",
        &m.to_string(),
        "-color_range",
        "tv",
    ]);
    // 4:2:0 chroma that is not at the codecs' default place says where it is.
    let rows_subsampled = !matches!(s.input_format(), InputFormat::Y416 | InputFormat::V216);
    if rows_subsampled && s.tags.chroma_location() == ChromaLocation::TopLeft {
        cmd.args(["-chroma_sample_location", "topleft"]);
    }
}
fn mux_options(cmd: &mut Command, s: &ExportSpec) -> Result<(), Error> {
    if s.container.is_quicktime_family() {
        let timing = video_timing(s.rate)?;
        cmd.args([
            "-video_track_timescale",
            &timing.timescale.to_string(),
            "-movie_timescale",
            &timing.timescale.to_string(),
            "-movflags",
            "+faststart+write_colr",
        ]);
        if let Some(tc) = &s.timecode {
            cmd.args(["-timecode", &tc.format.format(tc.start_frame)]);
            if let Some(reel) = &tc.reel {
                cmd.args(["-metadata:s:v:0", &format!("reel_name={reel}")]);
            }
        }
    }
    Ok(())
}

// Only repack the already converted planes. FFmpeg never chooses a matrix.
fn pack(input: &EncoderInput, alpha: AlphaOutput) -> Vec<u8> {
    let mut out = Vec::new();
    match input.format {
        InputFormat::Y416 => {
            let data = input.planes[0].u16().unwrap();
            for ch in [1, 2, 3, 0]
                .into_iter()
                .take(if alpha == AlphaOutput::None { 3 } else { 4 })
            {
                for pixel in data.chunks_exact(4) {
                    out.extend(pixel[ch].to_le_bytes());
                }
            }
        }
        InputFormat::V216 => {
            let data = input.planes[0].u16().unwrap();
            for p in data.chunks_exact(4) {
                out.extend(p[1].to_le_bytes());
                out.extend(p[3].to_le_bytes());
            }
            for ch in [0, 2] {
                for p in data.chunks_exact(4) {
                    out.extend(p[ch].to_le_bytes());
                }
            }
        }
        _ => {
            for p in &input.planes {
                match &p.data {
                    PlaneData::U8(v) => out.extend(v),
                    PlaneData::U16(v) => out.extend(v.iter().flat_map(|v| v.to_le_bytes())),
                }
            }
        }
    }
    out
}

fn unpack(bytes: &[u8], spec: &ExportSpec) -> EncoderInput {
    let w = spec.width as usize;
    let h = spec.height as usize;
    let format = spec.input_format();
    let planes = if matches!(format, InputFormat::Y416 | InputFormat::V216) {
        let data: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|v| u16::from_le_bytes([v[0], v[1]]))
            .collect();
        let mut v = Vec::with_capacity(w * h * if format == InputFormat::Y416 { 4 } else { 2 });
        if format == InputFormat::Y416 {
            for i in 0..w * h {
                v.extend([
                    if spec.alpha == AlphaOutput::None {
                        65535
                    } else {
                        data[3 * w * h + i]
                    },
                    data[i],
                    data[w * h + i],
                    data[2 * w * h + i],
                ]);
            }
        } else {
            for i in 0..w * h / 2 {
                v.extend([
                    data[w * h + i],
                    data[2 * i],
                    data[w * h + w * h / 2 + i],
                    data[2 * i + 1],
                ]);
            }
        }
        vec![Plane {
            data: PlaneData::U16(v),
            row_samples: w * if format == InputFormat::Y416 { 4 } else { 2 },
            rows: h,
        }]
    } else {
        let mut start = 0;
        crate::convert::plane_layout(format, spec.width, spec.height)
            .into_iter()
            .map(|(row_samples, rows, u16s)| {
                let len = row_samples * rows * if u16s { 2 } else { 1 };
                let slice = &bytes[start..start + len];
                start += len;
                Plane {
                    row_samples,
                    rows,
                    data: if u16s {
                        PlaneData::U16(
                            slice
                                .chunks_exact(2)
                                .map(|v| u16::from_le_bytes([v[0], v[1]]))
                                .collect(),
                        )
                    } else {
                        PlaneData::U8(slice.to_vec())
                    },
                }
            })
            .collect()
    };
    EncoderInput {
        format,
        width: spec.width,
        height: spec.height,
        planes,
        light: None,
    }
}

fn number(v: &Value, key: &str) -> u64 {
    v[key]
        .as_u64()
        .or_else(|| v[key].as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(0)
}
fn rational(v: &Value, key: &str) -> Option<(u64, u64)> {
    let (n, d) = v[key].as_str()?.split_once('/')?;
    Some((n.parse().ok()?, d.parse().ok()?))
}

#[allow(clippy::too_many_arguments)]
fn probe_and_verify(
    tools: &SoftwareTools,
    path: &Path,
    spec: &ExportSpec,
    audio_frames: u64,
    evidence: &Evidence,
    cancel: &AtomicBool,
    checked: &std::sync::atomic::AtomicU64,
    scratch: &Path,
    hardware_encoder: bool,
) -> Result<VerifyReport, Error> {
    let mut cmd = Command::new(&tools.ffprobe);
    cmd.args([
        "-v",
        "error",
        "-count_frames",
        "-show_streams",
        "-of",
        "json",
    ])
    .arg(path);
    let probe: Value = serde_json::from_slice(&run(cmd, cancel, scratch)?)
        .map_err(|e| Error::Verify(format!("invalid probe: {e}")))?;
    let streams = probe["streams"]
        .as_array()
        .ok_or_else(|| Error::Verify("probe has no streams".into()))?;
    let video = streams
        .iter()
        .find(|s| s["codec_type"] == "video")
        .ok_or_else(|| Error::Verify("video track missing".into()))?;
    let want_name = match spec.codec {
        Codec::H264 { .. } => "h264",
        Codec::Hevc { .. } => "hevc",
        Codec::ProRes(_) => "prores",
        Codec::Vp9 { .. } => "vp9",
        Codec::Vp8 { .. } => "vp8",
        _ => unreachable!(),
    };
    let mut problems = vec![];
    if video["codec_name"] != want_name
        || number(video, "width") != u64::from(spec.width)
        || number(video, "height") != u64::from(spec.height)
        || number(video, "nb_read_frames") != spec.frames
    {
        problems.push("codec, dimensions, or decoded frame count mismatch".into());
    }
    if let Some((n, d)) = rational(video, "avg_frame_rate") {
        if n * spec.rate.den() as u64 != d * spec.rate.num() as u64 {
            problems.push("frame rate mismatch".into());
        }
    } else {
        problems.push("missing frame rate".into());
    }
    let want_profile = match spec.codec {
        Codec::H264 { .. } => "High",
        Codec::Hevc { ten_bit: true, .. } => "Main 10",
        Codec::Hevc { .. } => "Main",
        Codec::ProRes(p) => match p {
            ProResProfile::Proxy => "Proxy",
            ProResProfile::Lt => "LT",
            ProResProfile::Standard => "Standard",
            ProResProfile::Hq => "HQ",
            ProResProfile::P4444 => "4444",
            ProResProfile::P4444Xq => "XQ",
        },
        Codec::Vp9 { .. } => "Profile 0",
        Codec::Vp8 { .. } => "0",
        _ => unreachable!(),
    };
    // VP8 has no standardized profile string in ffprobe.
    if !matches!(spec.codec, Codec::Vp8 { .. }) && video["profile"] != want_profile {
        problems.push(format!(
            "profile {:?}, expected {want_profile}",
            video["profile"]
        ));
    }
    let pix = video["pix_fmt"].as_str().unwrap_or("");
    let want_pix = match spec.codec {
        Codec::ProRes(p) if p.is_4444() => {
            if spec.alpha == AlphaOutput::None {
                "yuv444p12le"
            } else {
                "yuva444p12le"
            }
        }
        Codec::ProRes(_) => "yuv422p10le",
        Codec::Hevc { ten_bit: true, .. } => "yuv420p10le",
        _ => "yuv420p",
    };
    // FFmpeg's native VPX decoder omits the separate alpha stream. It is
    // validated below with the libvpx decoder and AlphaMode from the muxer.
    if pix != want_pix {
        problems.push(format!("pixel format {pix}, expected {want_pix}"));
    }
    let (primaries, transfer, matrix) = cicp_names(spec.tags.cicp());
    if video["color_primaries"] != primaries
        || video["color_transfer"] != transfer
        || video["color_space"] != matrix
        || (video["color_range"] != "tv"
            && !(matches!(spec.codec, Codec::ProRes(_)) && video["color_range"].is_null()))
    {
        problems.push(format!(
            "color tags/range mismatch: primaries={} transfer={} matrix={} range={}",
            video["color_primaries"],
            video["color_transfer"],
            video["color_space"],
            video["color_range"]
        ));
    }
    let timing = video_timing(spec.rate)?;
    let mut movie_timescale = timing.timescale as u32;
    let mut media_timescale = movie_timescale;
    let mut duration = timing.duration(spec.frames) as u64;
    let mut timecode = None;
    let mut dolby_vision = None;
    if spec.container.is_quicktime_family() {
        let movie = crate::mp4box::Movie::read(path)?;
        let track = movie
            .track(b"vide")
            .ok_or_else(|| Error::Verify("no MOV video track".into()))?;
        movie_timescale = movie.movie_timescale;
        if let Some(visual) = &track.visual {
            let (stream, full_range) = verify::stream_problems(
                visual,
                spec.tags.cicp(),
                spec.tags.chroma_location().sample_loc_type(),
            );
            problems.extend(stream);
            problems.extend(verify::dolby_vision_problem(
                verify::expected_dolby_vision(spec),
                visual.dolby_vision,
            ));
            dolby_vision = visual.dolby_vision;
            if full_range {
                problems.push("the stream is flagged full range".into());
            }
        }
        media_timescale = track.media_timescale;
        duration = track.stts_duration();
        if movie_timescale != timing.timescale as u32
            || media_timescale != timing.timescale as u32
            || duration != timing.duration(spec.frames) as u64
            || track
                .stts
                .iter()
                .any(|&(_, d)| i64::from(d) != timing.frame_duration)
        {
            problems.push("movie/media timescale or frame duration mismatch".into());
        }
        timecode = movie
            .track(b"tmcd")
            .and_then(|t| t.tmcd.as_ref())
            .map(|t| TimecodeReport {
                start_frame: t.start_frame.unwrap_or(u32::MAX),
                drop_frame: t.drop_frame(),
                frames_per_second: t.frames_per_second,
                reel: t.reel.clone(),
            });
        match (&spec.timecode, &timecode) {
            (None, None) => {}
            (Some(w), Some(g))
                if i64::from(g.start_frame) == w.start_frame
                    && g.drop_frame == w.format.is_drop_frame()
                    && g.reel == w.reel => {}
            _ => problems.push("timecode mismatch".into()),
        }
    }
    let audio = streams.iter().find(|s| s["codec_type"] == "audio");
    let audio_report = if let (Some(want), Some(got)) = (spec.audio, audio) {
        let name = match want.codec {
            AudioCodec::Aac => "aac",
            AudioCodec::Opus => "opus",
            AudioCodec::Pcm16 => "pcm_s16le",
            AudioCodec::Pcm24 => "pcm_s24le",
            AudioCodec::PcmF32 => "pcm_f32le",
        };
        if got["codec_name"] != name
            || number(got, "sample_rate") != u64::from(want.sample_rate)
            || number(got, "channels") != u64::from(want.channels)
        {
            problems.push("audio coding mismatch".into());
        }
        // Decode after priming removal; AAC/Opus packet padding may extend the
        // final packet, but cannot lose an authored sample. Container length is
        // checked separately for exact presented samples when available.
        let mut cmd = command(&tools.ffmpeg);
        cmd.arg("-i")
            .arg(path)
            .args(["-map", "0:a:0", "-f", "f32le", "pipe:1"]);
        // Stream to a file rather than retain an unbounded audio buffer.
        run_to_file(cmd, cancel, scratch)?;
        let bytes = fs::metadata(scratch.join("command-output"))
            .map_err(io)?
            .len();
        let decoded = bytes / (4 * u64::from(want.channels));
        let padding = if want.codec.is_pcm() { 0 } else { 2048 };
        if decoded < audio_frames || decoded > audio_frames + padding {
            problems.push(format!(
                "decoded audio samples {decoded}, expected {audio_frames}"
            ));
        }
        let samples = if let Some((n, d)) = rational(got, "time_base") {
            let ts = number(got, "duration_ts");
            if ts > 0 && d > 0 {
                (ts as u128 * u128::from(n) * u128::from(want.sample_rate) / u128::from(d)) as u64
            } else {
                audio_frames
            }
        } else {
            audio_frames
        };
        if samples.abs_diff(audio_frames) > 1 {
            problems.push(format!(
                "presented audio samples {samples}, expected {audio_frames}"
            ));
        }
        Some(AudioReport {
            codec: name.into(),
            sample_rate: f64::from(want.sample_rate),
            channels: u32::from(want.channels),
            bits_per_channel: number(got, "bits_per_raw_sample").max(number(got, "bits_per_sample"))
                as u32,
            float: want.codec == AudioCodec::PcmF32,
            timescale: want.sample_rate,
            samples,
        })
    } else {
        if spec.audio.is_some() || audio.is_some() {
            problems.push("audio track presence mismatch".into());
        }
        None
    };
    // Every frame, decoded once, in order.
    let mut cmd = command(&tools.ffmpeg);
    if matches!(spec.codec, Codec::Vp9 { .. } | Codec::Vp8 { .. })
        && spec.alpha != AlphaOutput::None
    {
        cmd.args([
            "-c:v",
            if matches!(spec.codec, Codec::Vp9 { .. }) {
                "libvpx-vp9"
            } else {
                "libvpx"
            },
        ]);
    }
    cmd.arg("-i").arg(path).args([
        "-map",
        "0:v:0",
        "-f",
        "rawvideo",
        "-pix_fmt",
        raw_format(spec.input_format(), spec.alpha),
        "pipe:1",
    ]);
    let frame_bytes = {
        let planes = crate::convert::plane_layout(spec.input_format(), spec.width, spec.height)
            .iter()
            .map(|(w, h, u16s)| w * h * if *u16s { 2 } else { 1 })
            .sum::<usize>();
        if spec.input_format() == InputFormat::Y416 && spec.alpha == AlphaOutput::None {
            planes / 4 * 3
        } else {
            planes
        }
    };
    let mut decoded = verify::Decoded::default();
    decode_frames(cmd, frame_bytes, cancel, &mut |index, bytes| {
        decoded.add(index, spec.frames, unpack(bytes, spec));
        checked.fetch_add(1, Ordering::AcqRel);
    })?;
    let mut picture = verify::PictureReport::default();
    verify::check_frames(
        spec.codec,
        &|n| evidence.frames.get(usize::try_from(n).ok()?),
        Some(evidence.frames.len()),
        &decoded.frames,
        &mut picture,
        &mut problems,
    );
    let mut notes = vec![];
    let pixels = verify::check_pixels(
        spec.codec,
        &evidence.blocks,
        &decoded.sampled,
        &mut picture,
        &mut problems,
        &mut notes,
    );
    if !problems.is_empty() {
        return Err(Error::Verify(problems.join("; ")));
    }
    Ok(VerifyReport {
        codec: want_name.into(),
        profile: want_profile.into(),
        pixel_format: pix.into(),
        depth: spec.codec.depth(),
        cicp: spec.tags.cicp(),
        full_range: false,
        alpha: spec.alpha != AlphaOutput::None,
        frames: number(video, "nb_read_frames"),
        movie_timescale,
        media_timescale,
        duration,
        audio: audio_report,
        timecode,
        pixels,
        picture,
        notes,
        dolby_vision,
        content_light: None,
        hardware_encoder: Some(hardware_encoder),
        gpu_encoder_input: false,
        bytes: fs::metadata(path).map_err(io)?.len(),
        mix: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pm_time::Rate;

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_tools_use_a_complete_bundled_pair_before_path_fallback() {
        let root = std::env::temp_dir().join(format!(
            "pm-export-tools-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let _scratch = Scratch(root.clone());

        let missing = software_tools_for_exe_dir(Some(&root));
        assert_eq!(missing.ffmpeg, PathBuf::from("ffmpeg"));
        assert_eq!(missing.ffprobe, PathBuf::from("ffprobe"));

        fs::write(root.join("ffprobe"), b"").unwrap();
        let incomplete = software_tools_for_exe_dir(Some(&root));
        assert_eq!(incomplete.ffmpeg, PathBuf::from("ffmpeg"));
        assert_eq!(incomplete.ffprobe, PathBuf::from("ffprobe"));

        fs::write(root.join("ffmpeg"), b"").unwrap();
        let bundled = software_tools_for_exe_dir(Some(&root));
        assert_eq!(bundled.ffmpeg, root.join("ffmpeg"));
        assert_eq!(bundled.ffprobe, root.join("ffprobe"));

        fs::remove_file(root.join("ffprobe")).unwrap();
        let removed = software_tools_for_exe_dir(Some(&root));
        assert_eq!(removed.ffmpeg, PathBuf::from("ffmpeg"));
        assert_eq!(removed.ffprobe, PathBuf::from("ffprobe"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hwaccel_mode_and_gpu_vendor_hints() {
        assert_eq!(hw_mode_value(None), HwMode::Auto);
        assert_eq!(hw_mode_value(Some("off")), HwMode::Off);
        assert_eq!(hw_mode_value(Some("VAAPI")), HwMode::Vaapi);
        assert_eq!(hw_mode_value(Some("nvdec")), HwMode::Nvdec);
        assert_eq!(vendor_hint("nvidia"), Some(0x10de));
        assert_eq!(vendor_hint("Radeon 860M"), Some(0x1002));
        assert_eq!(vendor_hint("intel"), Some(0x8086));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn tagged_probe_accepts_low_bitrate_quantization_noise() {
        let (w, h) = (64, 64);
        let mut noisy = tagged_nv12_input(w, h);
        let ylen = w * h;
        for (i, y) in noisy[..ylen].iter_mut().enumerate() {
            *y = match i % 9 {
                0 => 36,
                8 => 46,
                _ => 40,
            };
        }
        for (i, uv) in noisy[ylen..].chunks_exact_mut(2).enumerate() {
            uv[0] = match i % 5 {
                0 => 85,
                4 => 94,
                _ => 90,
            };
            uv[1] = match i % 7 {
                0 => 165,
                6 => 174,
                _ => 170,
            };
        }
        assert!(tagged_nv12_frame(&noisy, w, h));
        assert!(tagged_nv12_frame(&tagged_nv12_input(2, 2), 2, 2));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn tagged_probe_rejects_a_regional_luma_inversion_with_the_same_mean() {
        let (w, h) = (64, 64);
        let mut half = tagged_nv12_input(w, h);
        for y in 0..h {
            for x in 0..w {
                half[y * w + x] = if x < w / 2 { 16 } else { 64 };
            }
        }
        assert_eq!(channel_mean(half[..w * h].iter().copied()), 40.0);
        assert!(!tagged_nv12_frame(&half, w, h));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn tagged_probe_rejects_alternating_luma_bands_with_the_same_mean() {
        let (w, h) = (64, 64);
        let mut banded = tagged_nv12_input(w, h);
        for y in 0..h {
            for x in 0..w {
                banded[y * w + x] = if (x / 8) % 2 == 0 { 16 } else { 64 };
            }
        }
        assert_eq!(channel_mean(banded[..w * h].iter().copied()), 40.0);
        assert!(!tagged_nv12_frame(&banded, w, h));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn tagged_probe_rejects_range_conversion_and_chroma_exchange() {
        let (w, h) = (64, 64);
        let clean = tagged_nv12_input(w, h);
        assert!(tagged_nv12_frame(&clean, w, h));

        // full-range input compressed into limited range: 40 -> about 50.
        let mut compressed = clean.clone();
        compressed[..w * h].fill(50);
        assert!(!tagged_nv12_frame(&compressed, w, h));

        // limited-range input incorrectly expanded to full range: 40 -> about 28.
        let mut expanded = clean.clone();
        expanded[..w * h].fill(28);
        assert!(!tagged_nv12_frame(&expanded, w, h));

        let mut swapped = clean.clone();
        for uv in swapped[w * h..].chunks_exact_mut(2) {
            uv.swap(0, 1);
        }
        assert!(!tagged_nv12_frame(&swapped, w, h));
    }

    #[cfg(target_os = "linux")]
    fn hardware_probe_test_key(gpu: u32) -> HardwareProbeKey {
        static UNIQUE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(4096);
        HardwareProbeKey {
            ffmpeg: "ffmpeg".into(),
            ffprobe: "ffprobe".into(),
            encoder: HardwareEncoder {
                api: HardwareApi::Nvenc,
                codec: "h264_nvenc",
                device: None,
                gpu: Some(gpu),
            },
            width: UNIQUE.fetch_add(2, Ordering::Relaxed),
            height: 64,
            rate: (60, 1),
            codec: Codec::H264 {
                bitrate_bps: 100_000,
            },
            container: Container::Mp4,
            tags: ColorTags::Rec709QuickTime,
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hardware_probe_cache_coalesces_equal_keys() {
        let key = hardware_probe_test_key(0);
        let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let first_key = key.clone();
        let first_runs = runs.clone();
        let first_started = started.clone();
        let first = std::thread::spawn(move || {
            probe_within_timeout(first_key, || {
                first_started.store(true, Ordering::Release);
                first_runs.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(50));
                HardwareProbeOutcome::Compatible
            })
        });
        while !started.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        let second_runs = runs.clone();
        let second = std::thread::spawn(move || {
            probe_within_timeout(key, || {
                second_runs.fetch_add(1, Ordering::Relaxed);
                HardwareProbeOutcome::Compatible
            })
        });
        assert!(first.join().unwrap());
        assert!(second.join().unwrap());
        assert_eq!(runs.load(Ordering::Relaxed), 1);
    }

    #[cfg(target_os = "linux")]
    fn probe_within_timeout(
        key: HardwareProbeKey,
        probe: impl FnOnce() -> HardwareProbeOutcome,
    ) -> bool {
        probe_cache_result_until(key, Instant::now() + hardware_probe_timeout(), probe)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hardware_probe_cache_keeps_durable_results_only() {
        let runs = std::sync::atomic::AtomicUsize::new(0);
        let key = hardware_probe_test_key(0);
        for _ in 0..2 {
            assert!(!probe_within_timeout(key.clone(), || {
                runs.fetch_add(1, Ordering::Relaxed);
                HardwareProbeOutcome::Transient
            }));
        }
        assert_eq!(runs.load(Ordering::Relaxed), 2);

        assert!(!probe_within_timeout(key.clone(), || {
            runs.fetch_add(1, Ordering::Relaxed);
            HardwareProbeOutcome::Incompatible
        }));
        assert!(!probe_within_timeout(key.clone(), || {
            runs.fetch_add(1, Ordering::Relaxed);
            HardwareProbeOutcome::Incompatible
        }));
        assert_eq!(runs.load(Ordering::Relaxed), 3);

        let key = hardware_probe_test_key(0);
        assert!(probe_within_timeout(key.clone(), || {
            runs.fetch_add(1, Ordering::Relaxed);
            HardwareProbeOutcome::Compatible
        }));
        assert!(probe_within_timeout(key, || {
            runs.fetch_add(1, Ordering::Relaxed);
            HardwareProbeOutcome::Compatible
        }));
        assert_eq!(runs.load(Ordering::Relaxed), 4);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_waiter_past_its_deadline_does_not_start_a_new_probe() {
        let key = hardware_probe_test_key(0);
        let (cache, ready) = hardware_probe_cache();
        cache.lock().unwrap().insert(
            key.clone(),
            HardwareProbeCacheEntry::InProgress(next_hardware_probe_generation()),
        );
        let deadline = Instant::now() + Duration::from_millis(100);
        let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let waiter_key = key.clone();
        let waiter_runs = runs.clone();
        let waiter = std::thread::spawn(move || {
            probe_cache_result_until(waiter_key, deadline, || {
                waiter_runs.fetch_add(1, Ordering::Relaxed);
                HardwareProbeOutcome::Compatible
            })
        });

        std::thread::sleep(Duration::from_millis(20));
        let mut entries = cache.lock().unwrap();
        while Instant::now() < deadline + Duration::from_millis(20) {
            std::thread::sleep(Duration::from_millis(1));
        }
        entries.remove(&key);
        ready.notify_all();
        drop(entries);

        assert!(!waiter.join().unwrap());
        assert_eq!(runs.load(Ordering::Relaxed), 0);
        assert!(!cache.lock().unwrap().contains_key(&key));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_probe_result_after_its_deadline_is_not_cached() {
        let key = hardware_probe_test_key(0);
        let deadline = Instant::now() + Duration::from_millis(20);
        assert!(!probe_cache_result_until(key.clone(), deadline, || {
            std::thread::sleep(Duration::from_millis(40));
            HardwareProbeOutcome::Compatible
        }));
        let (cache, _) = hardware_probe_cache();
        assert!(!cache.lock().unwrap().contains_key(&key));

        assert!(probe_cache_result_until(
            key.clone(),
            Instant::now() + Duration::from_secs(1),
            || HardwareProbeOutcome::Compatible
        ));
        assert_eq!(
            cache.lock().unwrap().get(&key).copied(),
            Some(HardwareProbeCacheEntry::Cached(true))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_stale_probe_result_does_not_overwrite_a_newer_probe() {
        let key = hardware_probe_test_key(0);
        let (cache, ready) = hardware_probe_cache();
        let stale_generation = next_hardware_probe_generation();
        cache.lock().unwrap().insert(
            key.clone(),
            HardwareProbeCacheEntry::InProgress(stale_generation),
        );
        let stale = HardwareProbeGuard {
            cache,
            ready,
            key: key.clone(),
            generation: stale_generation,
            finished: false,
        };
        let current_generation = next_hardware_probe_generation();
        {
            let mut entries = cache.lock().unwrap();
            entries.remove(&key);
            entries.insert(
                key.clone(),
                HardwareProbeCacheEntry::InProgress(current_generation),
            );
        }

        assert!(!stale.finish(HardwareProbeOutcome::Compatible));
        assert_eq!(
            cache.lock().unwrap().get(&key).copied(),
            Some(HardwareProbeCacheEntry::InProgress(current_generation))
        );
        cache.lock().unwrap().remove(&key);
    }

    #[cfg(target_os = "linux")]
    static PROBE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[cfg(target_os = "linux")]
    struct ProbeTestState {
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    #[cfg(target_os = "linux")]
    fn probe_gate_lock() -> std::sync::MutexGuard<'static, ()> {
        PROBE_TEST_LOCK.lock().unwrap()
    }

    #[cfg(target_os = "linux")]
    impl ProbeTestState {
        fn new(mode: HwMode, timeout: Duration) -> Self {
            let lock = probe_gate_lock();
            TEST_HW_MODE_OVERRIDE.store(
                match mode {
                    HwMode::Off => 0,
                    HwMode::Auto => 1,
                    HwMode::Vaapi => 2,
                    HwMode::Nvdec => 3,
                },
                Ordering::Relaxed,
            );
            TEST_PROBE_TIMEOUT_MS.store(timeout.as_millis() as u64, Ordering::Relaxed);
            Self { _lock: lock }
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for ProbeTestState {
        fn drop(&mut self) {
            TEST_HW_MODE_OVERRIDE.store(usize::MAX, Ordering::Relaxed);
            TEST_PROBE_TIMEOUT_MS.store(10_000, Ordering::Relaxed);
        }
    }

    #[cfg(target_os = "linux")]
    struct InstalledReapGate {
        release: std::sync::Arc<(Mutex<bool>, Condvar)>,
        entered: std::sync::mpsc::Receiver<()>,
    }

    #[cfg(target_os = "linux")]
    impl InstalledReapGate {
        fn install() -> Self {
            let (entered, receiver) = std::sync::mpsc::channel();
            let release = std::sync::Arc::new((Mutex::new(false), Condvar::new()));
            *DETACHED_REAP_TEST_GATE.lock().unwrap() = Some(DetachedReapTestGate {
                entered,
                release: release.clone(),
            });
            Self {
                release,
                entered: receiver,
            }
        }

        fn receiver(&self) -> &std::sync::mpsc::Receiver<()> {
            &self.entered
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for InstalledReapGate {
        fn drop(&mut self) {
            {
                let (lock, ready) = &*self.release;
                let mut released = lock.lock().unwrap();
                *released = true;
                ready.notify_all();
            }
            DETACHED_REAP_TEST_GATE.lock().unwrap().take();
        }
    }

    #[cfg(target_os = "linux")]
    fn write_executable(path: &Path, text: &str) {
        use std::os::unix::fs::PermissionsExt;
        fs::write(path, text).unwrap();
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(path, permissions).unwrap();
    }

    #[cfg(target_os = "linux")]
    fn hanging_probe_spec(destination: PathBuf) -> ExportSpec {
        ExportSpec {
            width: 64,
            height: 64,
            rate: Rate::FPS_30,
            frames: 1,
            codec: Codec::H264 {
                bitrate_bps: 1_000_000,
            },
            container: Container::Mp4,
            tags: ColorTags::Rec709QuickTime,
            alpha: AlphaOutput::None,
            working: WorkingEncoding::Standard,
            dither: Dither::Default,
            audio: None,
            timecode: None,
            destination,
            overwrite: Overwrite::Fail,
            mode: None,
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hanging_probe_times_out_and_a_concurrent_waiter_also_uses_software() {
        let _state = ProbeTestState::new(HwMode::Nvdec, Duration::from_millis(150));
        let reap_gate = InstalledReapGate::install();
        let reaper_entered = reap_gate.receiver();
        let root = std::env::temp_dir().join(format!(
            "pm-export-hanging-probe-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let cleanup = Scratch(root.clone());
        let ffmpeg = root.join("ffmpeg");
        let ffprobe = root.join("ffprobe");
        let started = root.join("probe-started");
        let pid_file = root.join("probe-pid");
        write_executable(
            &ffmpeg,
            // Only the first probe invocation records itself: a second one may
            // start if the cache entry clears, and the software encoder both
            // sinks spawn afterwards uses this same binary.
            &format!(
                "#!/bin/sh\nprobe=0\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    *hardware-probe.nv12) probe=1 ;;\n  esac\ndone\nif [ \"$probe\" = 1 ] && [ ! -e {}/probe-pid ]; then\n  printf '%s' \"$$\" > {}/probe-pid\n  : > {}/probe-started\nfi\nexec sleep 60\n",
                root.display(),
                root.display(),
                root.display()
            ),
        );
        write_executable(&ffprobe, "#!/bin/sh\nexit 1\n");
        let tools = SoftwareTools { ffmpeg, ffprobe };
        let probe_spec = hanging_probe_spec(root.join("key.mp4"));
        let probe_key = HardwareProbeKey {
            ffmpeg: tools.ffmpeg.clone(),
            ffprobe: tools.ffprobe.clone(),
            encoder: HardwareEncoder {
                api: HardwareApi::Nvenc,
                codec: "h264_nvenc",
                device: None,
                gpu: Some(nvenc_gpu_index()),
            },
            width: probe_spec.width,
            height: probe_spec.height,
            rate: (probe_spec.rate.num(), probe_spec.rate.den()),
            codec: probe_spec.codec,
            container: probe_spec.container,
            tags: probe_spec.tags,
        };

        let open = |name: &str| {
            let tools = tools.clone();
            let spec = hanging_probe_spec(root.join(name));
            std::thread::spawn(move || {
                let start = Instant::now();
                let sink = SoftwareSink::with_tools(&spec, tools).unwrap();
                (sink, start.elapsed())
            })
        };
        let first = open("one.mp4");
        let wait = Instant::now();
        while !started.exists() && wait.elapsed() < Duration::from_secs(2) {
            std::thread::yield_now();
        }
        assert!(started.exists(), "the hanging probe did not start");
        let second = open("two.mp4");
        reaper_entered
            .recv_timeout(Duration::from_secs(2))
            .expect("the timed-out probe child was not detached for reaping");

        let (first_sink, first_elapsed) = first.join().unwrap();
        let (second_sink, second_elapsed) = second.join().unwrap();
        assert!(!first_sink.hardware_encoder);
        assert!(!second_sink.hardware_encoder);
        assert!(
            first_elapsed < Duration::from_secs(2),
            "probe owner took {first_elapsed:?}"
        );
        assert!(
            second_elapsed < Duration::from_secs(2),
            "probe waiter took {second_elapsed:?}"
        );
        let (cache, _) = hardware_probe_cache();
        assert!(!cache.lock().unwrap().contains_key(&probe_key));

        // The timed-out child outlives its caller, so the reaper still owes it
        // a wait: the process is held here until the gate lets the reaper run.
        let pid = fs::read_to_string(&pid_file).expect("the probe child recorded its pid");
        assert!(
            Path::new(&format!("/proc/{pid}")).exists(),
            "the probe child vanished before it was reaped"
        );
        drop(reap_gate);
        let wait = Instant::now();
        while Path::new(&format!("/proc/{pid}")).exists() && wait.elapsed() < Duration::from_secs(3)
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists(),
            "the timed-out probe child was left behind"
        );
        drop(first_sink);
        drop(second_sink);
        drop(cleanup);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn tagged_probe_rejects_eight_pixel_bands_at_export_width() {
        let (w, h) = (1920, 1080);
        let ylen = w * h;
        let mut banded = tagged_nv12_input(w, h);
        for y in 0..h {
            for x in 0..w {
                banded[y * w + x] = if (x / 8) % 2 == 0 { 16 } else { 64 };
            }
        }
        // Each 240-pixel region still averages back to the probe mean, so the
        // regional grid and the whole-frame mean both accept this frame.
        assert!(regional_means_match(w, h, 40, |x, y| banded[y * w + x]));
        assert!(mean_matches(
            channel_mean(banded[..ylen].iter().copied()),
            40
        ));
        assert!(!tagged_nv12_frame(&banded, w, h));

        let cw = w.div_ceil(2);
        let ch = h.div_ceil(2);
        let mut chroma = tagged_nv12_input(w, h);
        for y in 0..ch {
            for x in 0..cw {
                chroma[ylen + (y * cw + x) * 2] = if (x / 4) % 2 == 0 { 66 } else { 114 };
            }
        }
        assert!(regional_means_match(cw, ch, 90, |x, y| chroma[ylen + (y * cw + x) * 2]));
        assert!(mean_matches(
            channel_mean(chroma[ylen..].iter().step_by(2).copied()),
            90
        ));
        assert!(!tagged_nv12_frame(&chroma, w, h));
    }

    #[cfg(target_os = "linux")]
    fn probe_test_dir(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "pm-export-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        root
    }

    #[cfg(target_os = "linux")]
    fn probe_test_encoder(gpu: u32) -> HardwareEncoder {
        HardwareEncoder {
            api: HardwareApi::Nvenc,
            codec: "h264_nvenc",
            device: None,
            gpu: Some(gpu),
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn concurrent_probe_children_per_device_are_bounded() {
        let device = ProbeDevice::Nvenc(9_999);
        let held: Vec<ProbeSlot> = (0..MAX_CONCURRENT_PROBES_PER_DEVICE)
            .map(|_| {
                acquire_probe_slot(&device, Instant::now() + Duration::from_secs(1)).expect("slot")
            })
            .collect();
        assert!(
            acquire_probe_slot(&device, Instant::now() + Duration::from_millis(50)).is_none(),
            "a saturated device handed out another probe slot"
        );

        // A second VA-API node has its own queue.
        let other = ProbeDevice::Vaapi(Some(PathBuf::from("/dev/dri/renderD999")));
        let elsewhere = acquire_probe_slot(&other, Instant::now() + Duration::from_millis(50));
        assert!(elsewhere.is_some());

        drop(held);
        assert!(acquire_probe_slot(&device, Instant::now() + Duration::from_millis(50)).is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_probe_chain_that_spends_its_budget_does_not_start_another_probe() {
        let deadline = Instant::now() + Duration::from_millis(60);
        assert!(!probe_cache_result_until(
            hardware_probe_test_key(0),
            deadline,
            || {
                std::thread::sleep(Duration::from_millis(90));
                HardwareProbeOutcome::Compatible
            }
        ));

        // Every candidate in `auto` shares that one budget, so the next device
        // is refused rather than given a fresh timeout of its own.
        let runs = std::sync::atomic::AtomicUsize::new(0);
        assert!(!probe_cache_result_until(
            hardware_probe_test_key(1),
            deadline,
            || {
                runs.fetch_add(1, Ordering::Relaxed);
                HardwareProbeOutcome::Compatible
            }
        ));
        assert_eq!(runs.load(Ordering::Relaxed), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_saturated_device_refuses_a_probe_instead_of_starting_a_child() {
        let root = probe_test_dir("saturated-probe");
        let _cleanup = Scratch(root.clone());
        let marker = root.join("child-started");
        let ffmpeg = root.join("ffmpeg");
        write_executable(
            &ffmpeg,
            &format!("#!/bin/sh\n: > {}\nexec sleep 60\n", marker.display()),
        );
        let tools = SoftwareTools {
            ffmpeg,
            ffprobe: root.join("ffprobe"),
        };
        let spec = hanging_probe_spec(root.join("out.mp4"));
        let encoder = probe_test_encoder(9_998);
        let held: Vec<ProbeSlot> = (0..MAX_CONCURRENT_PROBES_PER_DEVICE)
            .map(|_| {
                acquire_probe_slot(
                    &encoder.probe_device(),
                    Instant::now() + Duration::from_secs(1),
                )
                .expect("slot")
            })
            .collect();

        let outcome = probe_hardware_encoder(
            &tools,
            &spec,
            &encoder,
            &root,
            Instant::now() + Duration::from_millis(200),
        );
        assert_eq!(outcome, HardwareProbeOutcome::Transient);
        assert!(
            !marker.exists(),
            "a probe child started on a saturated device"
        );
        drop(held);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_timed_out_probe_child_keeps_the_device_busy_until_it_is_reaped() {
        let _gate = probe_gate_lock();
        let reap_gate = InstalledReapGate::install();
        let root = probe_test_dir("stuck-probe");
        let _cleanup = Scratch(root.clone());
        let ffmpeg = root.join("ffmpeg");
        write_executable(&ffmpeg, "#!/bin/sh\nexec sleep 60\n");
        let tools = SoftwareTools {
            ffmpeg,
            ffprobe: root.join("ffprobe"),
        };
        let spec = hanging_probe_spec(root.join("out.mp4"));
        let encoder = probe_test_encoder(9_997);
        let device = encoder.probe_device();
        // Leave exactly one slot for the probe that is about to wedge.
        let held: Vec<ProbeSlot> = (0..MAX_CONCURRENT_PROBES_PER_DEVICE - 1)
            .map(|_| acquire_probe_slot(&device, Instant::now() + Duration::from_secs(1)).unwrap())
            .collect();

        let outcome = probe_hardware_encoder(
            &tools,
            &spec,
            &encoder,
            &root,
            Instant::now() + Duration::from_millis(100),
        );
        assert_eq!(outcome, HardwareProbeOutcome::Transient);
        reap_gate
            .receiver()
            .recv_timeout(Duration::from_secs(2))
            .expect("the timed-out probe child was not detached for reaping");
        // ffmpeg in D-state is not collectable, so its slot must stay taken.
        assert!(
            acquire_probe_slot(&device, Instant::now() + Duration::from_millis(50)).is_none(),
            "a stuck probe child released its device slot"
        );

        drop(reap_gate);
        let wait = Instant::now();
        let mut freed = None;
        while wait.elapsed() < Duration::from_secs(3) && freed.is_none() {
            freed = acquire_probe_slot(&device, Instant::now() + Duration::from_millis(50));
            if freed.is_none() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(
            freed.is_some(),
            "the reaped probe child never returned its device slot"
        );
        drop(held);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_probe_stage_cannot_extend_the_callers_deadline() {
        let _gate = probe_gate_lock();
        let root = probe_test_dir("probe-deadline");
        let _cleanup = Scratch(root.clone());
        let ffmpeg = root.join("ffmpeg");
        write_executable(&ffmpeg, "#!/bin/sh\nexec sleep 60\n");
        let tools = SoftwareTools {
            ffmpeg: ffmpeg.clone(),
            ffprobe: root.join("ffprobe"),
        };
        let spec = hanging_probe_spec(root.join("out.mp4"));
        let start = Instant::now();
        let outcome = probe_hardware_encoder(
            &tools,
            &spec,
            &probe_test_encoder(9_996),
            &root,
            start + Duration::from_millis(100),
        );
        assert_eq!(outcome, HardwareProbeOutcome::Transient);
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "the encode stage minted its own deadline: {:?}",
            start.elapsed()
        );

        // The same deadline has to bound the ffprobe stage that follows it.
        let probe_dir = probe_test_dir("probe-deadline-ffprobe");
        let _cleanup = Scratch(probe_dir.clone());
        write_executable(
            &ffmpeg,
            "#!/bin/sh\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    */hardware-probe.mp4) printf 'x' > \"$arg\" ;;\n  esac\ndone\nexit 0\n",
        );
        let tools = SoftwareTools {
            ffmpeg,
            ffprobe: probe_dir.join("ffprobe"),
        };
        write_executable(&tools.ffprobe, "#!/bin/sh\nexec sleep 60\n");
        let spec = hanging_probe_spec(probe_dir.join("out.mp4"));
        let start = Instant::now();
        let outcome = probe_hardware_encoder(
            &tools,
            &spec,
            &probe_test_encoder(9_951),
            &probe_dir,
            start + Duration::from_millis(100),
        );
        assert_eq!(outcome, HardwareProbeOutcome::Transient);
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "the ffprobe stage minted its own deadline: {:?}",
            start.elapsed()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_panicking_probe_clears_in_progress_and_the_next_call_reprobes() {
        let key = hardware_probe_test_key(0);
        let panic_key = key.clone();
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            probe_within_timeout(panic_key, || -> HardwareProbeOutcome {
                panic!("injected probe panic")
            })
        }));
        assert!(panic.is_err());
        let (cache, _) = hardware_probe_cache();
        assert!(!cache.lock().unwrap().contains_key(&key));

        let runs = std::sync::atomic::AtomicUsize::new(0);
        assert!(!probe_within_timeout(key, || {
            runs.fetch_add(1, Ordering::Relaxed);
            HardwareProbeOutcome::Transient
        }));
        assert_eq!(runs.load(Ordering::Relaxed), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nvenc_gpu_uses_the_dedicated_cuda_ordinal() {
        assert_eq!(nvenc_gpu_index_value(None), 0);
        assert_eq!(nvenc_gpu_index_value(Some("2")), 2);
        assert_eq!(nvenc_gpu_index_value(Some(" 1 ")), 1);
        assert_eq!(nvenc_gpu_index_value(Some("nvidia")), 0);
        assert_eq!(nvenc_gpu_index_value(Some("-1")), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_failed_nvenc_probe_continues_to_vaapi() {
        let nvenc = HardwareEncoder {
            api: HardwareApi::Nvenc,
            codec: "h264_nvenc",
            device: None,
            gpu: Some(7),
        };
        let vaapi = HardwareEncoder {
            api: HardwareApi::Vaapi,
            codec: "h264_vaapi",
            device: Some(PathBuf::from("/dev/dri/renderD999")),
            gpu: None,
        };
        let selected = select_hardware_encoder_from(vec![nvenc, vaapi], |encoder| {
            encoder.api == HardwareApi::Vaapi
        });
        assert_eq!(
            selected.map(|encoder| encoder.api),
            Some(HardwareApi::Vaapi)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nvenc_gpu_index_is_part_of_the_probe_key() {
        let zero = hardware_probe_test_key(0);
        let mut one = zero.clone();
        one.encoder.gpu = Some(1);
        assert_ne!(zero, one);
    }

    #[test]
    fn pcm_dither_is_chunk_independent_and_24_bit_rounding_is_exact() {
        let spec = AudioSpec {
            codec: AudioCodec::Pcm16,
            sample_rate: 48000,
            channels: 2,
        };
        let samples: Vec<f32> = (0..200).map(|n| (n as f32 - 100.0) * 0.000_001).collect();
        let whole = audio_bytes(&samples, spec, 0);
        let mut split = audio_bytes(&samples[..70], spec, 0);
        split.extend(audio_bytes(&samples[70..], spec, 35));
        assert_eq!(whole, split);
        let spec = AudioSpec {
            codec: AudioCodec::Pcm24,
            ..spec
        };
        assert_eq!(
            audio_bytes(&[0.0, 0.5, -0.5, 1.0, -1.0], spec, 0),
            vec![0, 0, 0, 0, 0, 64, 0, 0, 192, 255, 255, 127, 0, 0, 128]
        );
    }
    #[cfg(all(feature = "engine", target_os = "macos"))]
    #[test]
    fn portable_pcm_matches_the_engine_quantizer() {
        for (codec, format) in [
            (AudioCodec::Pcm16, pm_audio::offline::PcmFormat::S16),
            (AudioCodec::Pcm24, pm_audio::offline::PcmFormat::S24),
            (AudioCodec::PcmF32, pm_audio::offline::PcmFormat::F32),
        ] {
            let samples: Vec<f32> = (0..2000).map(|n| (n as f32 - 1000.0) / 900.0).collect();
            let spec = AudioSpec {
                codec,
                sample_rate: 48000,
                channels: 2,
            };
            let mut native = vec![];
            pm_audio::offline::encode(format, &samples, 2, 51, &mut native);
            assert_eq!(audio_bytes(&samples, spec, 51), native);
        }
    }
}
