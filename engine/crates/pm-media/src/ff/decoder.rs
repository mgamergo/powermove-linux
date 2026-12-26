//! FFmpeg software decoding straight into pool memory.
//!
//! A custom `get_buffer2` gives decoders with direct rendering (`DR1`) their
//! output planes inside pool slots, so the GPU importer can wrap them without
//! a copy. Every plane gets its own `AVBufferRef` (section 26 amendment 6):
//! FFmpeg's HEVC alpha path replaces one plane's buffer reference of a picture
//! it is still decoding (`replace_alpha_plane` in `hevc/refs.c`), and with a
//! single reference for all planes that freed the whole slot under a live
//! decode (S6 finding 2).
//!
//! Decoders that ignore `get_buffer2` (wrappers around libraries with their
//! own allocators) and pixel formats the importer cannot sample are copied
//! into a pool frame once; such frames report `copied`.

#[cfg(target_os = "linux")]
use super::hw::{Candidate as HwCandidate, HwApi};
use super::{Input, Packet, check, cstr};
use crate::error::{MediaError, Result};
use crate::frame::{
    DecodedFrame, Layout, PixelFormat, Pixels, PlaneDesc, PlaneFormat, PoolFrame, PoolPlane,
};
use crate::pool::{FramePool, PAGE, ROW_ALIGN, SlotRef, ceil_rshift};
use crate::sys::ffmpeg as ff;
use pm_protocol::color::{Range, SampleAlignment};
use std::ffi::{CString, c_int, c_void};
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
use std::ptr;
use std::sync::Arc;

/// Planar layout of a pixel format the importer samples directly: every
/// component on its own plane, LSB-aligned, little-endian, one depth.
#[derive(Clone, Debug)]
pub struct PlanarLayout {
    pub rgb: bool,
    pub depth: u8,
    pub alpha: bool,
    pub log2_chroma_w: u8,
    pub log2_chroma_h: u8,
    pub planes: Vec<PlanePlacement>,
    pub total: usize,
}

#[derive(Clone, Debug)]
pub struct PlanePlacement {
    pub offset: usize,
    pub stride: usize,
    /// Visible size in samples.
    pub width: usize,
    pub height: usize,
    pub bytes_per_sample: usize,
    pub log2_w: u8,
    pub log2_h: u8,
}

impl PlanarLayout {
    /// The layout for `fmt`, or None when the importer cannot sample it as is.
    pub fn for_format(fmt: ff::AVPixelFormat, width: i32, height: i32) -> Option<PlanarLayout> {
        unsafe {
            let d = ff::av_pix_fmt_desc_get(fmt);
            if d.is_null() {
                return None;
            }
            let d = &*d;
            let flags = d.flags as u32;
            if flags
                & (ff::AV_PIX_FMT_FLAG_HWACCEL
                    | ff::AV_PIX_FMT_FLAG_PAL
                    | ff::AV_PIX_FMT_FLAG_BITSTREAM
                    | ff::AV_PIX_FMT_FLAG_FLOAT)
                != 0
            {
                return None;
            }
            let n = d.nb_components as usize;
            if n < 3 || flags & ff::AV_PIX_FMT_FLAG_PLANAR == 0 {
                return None;
            }
            let depth = d.comp[0].depth;
            if depth > 16 || (depth > 8 && flags & ff::AV_PIX_FMT_FLAG_BE != 0) {
                return None;
            }
            let rgb = flags & ff::AV_PIX_FMT_FLAG_RGB != 0;
            let mut planes = Vec::with_capacity(n);
            for i in 0..n {
                // Y′CbCr(A): component i on plane i. RGB: planes hold G, B, R,
                // then A (gbrp order), and the descriptor lists R, G, B, A.
                let comp = if rgb { [1, 2, 0, 3][i] } else { i };
                let c = d.comp[comp];
                if c.plane as usize != i || c.offset != 0 || c.shift != 0 || c.depth != depth {
                    return None;
                }
                let chroma = !rgb && (i == 1 || i == 2);
                let (lw, lh) = if chroma {
                    (d.log2_chroma_w, d.log2_chroma_h)
                } else {
                    (0, 0)
                };
                planes.push(PlanePlacement {
                    offset: 0,
                    stride: 0,
                    width: ceil_rshift(width as usize, lw),
                    height: ceil_rshift(height as usize, lh),
                    bytes_per_sample: c.step as usize,
                    log2_w: lw,
                    log2_h: lh,
                });
            }
            let mut l = PlanarLayout {
                rgb,
                depth: depth as u8,
                alpha: flags & ff::AV_PIX_FMT_FLAG_ALPHA != 0,
                log2_chroma_w: if rgb { 0 } else { d.log2_chroma_w },
                log2_chroma_h: if rgb { 0 } else { d.log2_chroma_h },
                planes,
                total: 0,
            };
            l.pad_to(width as usize, height as usize, &[0; 8]);
            Some(l)
        }
    }

    /// Places planes for a coded size of `w` × `h` with FFmpeg's per-plane
    /// linesize alignment; every offset and stride stays Metal-aligned.
    pub fn pad_to(&mut self, w: usize, h: usize, linesize_align: &[i32; 8]) {
        let mut off = 0;
        for (i, p) in self.planes.iter_mut().enumerate() {
            let a =
                (ROW_ALIGN.max(linesize_align[i].max(1) as usize)).div_ceil(ROW_ALIGN) * ROW_ALIGN;
            p.stride = (ceil_rshift(w, p.log2_w) * p.bytes_per_sample).div_ceil(a) * a;
            p.offset = off;
            off += p.stride * ceil_rshift(h, p.log2_h);
            off = off.div_ceil(ROW_ALIGN) * ROW_ALIGN;
        }
        // Tail padding for decoders that over-read the last row.
        self.total = (off + ROW_ALIGN * 4).div_ceil(PAGE) * PAGE;
    }

    pub fn pixel_format(
        &self,
        width: usize,
        height: usize,
        range: Range,
        label: String,
    ) -> PixelFormat {
        let pf = if self.depth > 8 {
            PlaneFormat::R16
        } else {
            PlaneFormat::R8
        };
        PixelFormat {
            layout: if self.rgb {
                Layout::PlanarRgb
            } else {
                Layout::Planar
            },
            bits: self.depth,
            alignment: SampleAlignment::Lsb,
            range: if self.rgb { Range::Full } else { range },
            log2_chroma_w: self.log2_chroma_w,
            log2_chroma_h: self.log2_chroma_h,
            alpha_bits: if self.alpha { self.depth } else { 0 },
            planes: self
                .planes
                .iter()
                .map(|p| PlaneDesc {
                    format: pf,
                    width: p.width,
                    height: p.height,
                })
                .collect(),
            width,
            height,
            label,
            rgba_premultiplied: false,
        }
    }
}

/// What the Linux hardware path cost: how long a CUDA device and its decoder
/// took to open, how long a reset's flush holds the decoder, and the slowest
/// send, receive and download seen. Read by the random-access repro
/// (`examples/seek_stall.rs`): a seek that stalls shows up in one of these.
///
/// Only hardware decoders are timed and counted. The send, receive and flush
/// sites check the decoder's own [`HwApi`](super::hw::HwApi) before touching
/// a clock, so a software decode pays nothing for this, and a software arm of
/// the repro reports zero here.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HardwareStats {
    pub devices_opened: u64,
    pub devices_closed: u64,
    pub device_open_max_us: u64,
    pub decoder_open_max_us: u64,
    pub flushes: u64,
    pub flush_us: u64,
    pub flush_max_us: u64,
    pub sends: u64,
    pub send_us: u64,
    pub send_max_us: u64,
    pub receives: u64,
    pub receive_us: u64,
    pub receive_max_us: u64,
    pub transfers: u64,
    pub transfer_us: u64,
    pub transfer_max_us: u64,
    /// Decoders inside each call right now, indexed by `CALL_*`.
    pub active: [u64; CALL_SLOTS],
}

/// The calls this module instruments, numbered for the active counters.
#[cfg(target_os = "linux")]
pub const CALL_DEVICE_OPEN: usize = 1;
#[cfg(target_os = "linux")]
pub const CALL_DECODER_OPEN: usize = 2;
#[cfg(target_os = "linux")]
pub const CALL_FLUSH: usize = 3;
#[cfg(target_os = "linux")]
pub const CALL_SEND: usize = 4;
#[cfg(target_os = "linux")]
pub const CALL_RECEIVE: usize = 5;
#[cfg(target_os = "linux")]
pub const CALL_TRANSFER: usize = 6;
/// One counter per call, plus index 0 which nothing uses.
#[cfg(target_os = "linux")]
pub const CALL_SLOTS: usize = 7;

/// How many decoders are inside each call right now. A reader that finds one
/// stuck reads which call it is in, and more than one running counter means
/// the process has overlapping decoders and the answer is ambiguous.
#[cfg(target_os = "linux")]
static HW_ACTIVE: [std::sync::atomic::AtomicU64; CALL_SLOTS] =
    [const { std::sync::atomic::AtomicU64::new(0) }; CALL_SLOTS];

#[cfg(target_os = "linux")]
fn enter(call: usize) {
    HW_ACTIVE[call].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(target_os = "linux")]
fn leave(call: usize) {
    HW_ACTIVE[call].fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(target_os = "linux")]
static HW_DEVICES_OPENED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "linux")]
static HW_DEVICES_CLOSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "linux")]
static HW_DEVICE_OPEN_MAX_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "linux")]
static HW_DECODER_OPEN_MAX_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "linux")]
static HW_FLUSHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "linux")]
static HW_FLUSH_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "linux")]
static HW_FLUSH_MAX_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "linux")]
static HW_SENDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "linux")]
static HW_SEND_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "linux")]
static HW_SEND_MAX_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "linux")]
static HW_RECEIVES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "linux")]
static HW_RECEIVE_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "linux")]
static HW_RECEIVE_MAX_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "linux")]
static HW_TRANSFERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "linux")]
static HW_TRANSFER_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "linux")]
static HW_TRANSFER_MAX_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Releases a hardware device reference and counts the close, so the success
/// path and every construction failure release through the same place.
#[cfg(target_os = "linux")]
fn close_device(device: &mut *mut ff::AVBufferRef) {
    if !device.is_null() {
        HW_DEVICES_CLOSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    unsafe { ff::av_buffer_unref(device) };
}

#[cfg(target_os = "linux")]
fn note_us(us: u64, sum: &std::sync::atomic::AtomicU64, max: &std::sync::atomic::AtomicU64) {
    use std::sync::atomic::Ordering::Relaxed;
    sum.fetch_add(us, Relaxed);
    max.fetch_max(us, Relaxed);
}

/// Zeroes every counter and active count. For a harness that must not mix a
/// software reference decode's calls into the arm it measures.
#[cfg(target_os = "linux")]
pub fn reset_hardware_stats() {
    use std::sync::atomic::Ordering::Relaxed;
    for c in [
        &HW_DEVICES_OPENED,
        &HW_DEVICES_CLOSED,
        &HW_DEVICE_OPEN_MAX_US,
        &HW_DECODER_OPEN_MAX_US,
        &HW_FLUSHES,
        &HW_FLUSH_US,
        &HW_FLUSH_MAX_US,
        &HW_SENDS,
        &HW_SEND_US,
        &HW_SEND_MAX_US,
        &HW_RECEIVES,
        &HW_RECEIVE_US,
        &HW_RECEIVE_MAX_US,
        &HW_TRANSFERS,
        &HW_TRANSFER_US,
        &HW_TRANSFER_MAX_US,
    ] {
        c.store(0, Relaxed);
    }
    for c in HW_ACTIVE.iter() {
        c.store(0, Relaxed);
    }
}

/// The hardware counters as they stand. Safe to read from another thread
/// while a decode runs: relaxed atomics only, they never steer decoding.
#[cfg(target_os = "linux")]
pub fn hardware_stats() -> HardwareStats {
    use std::sync::atomic::Ordering::Relaxed;
    HardwareStats {
        devices_opened: HW_DEVICES_OPENED.load(Relaxed),
        devices_closed: HW_DEVICES_CLOSED.load(Relaxed),
        device_open_max_us: HW_DEVICE_OPEN_MAX_US.load(Relaxed),
        decoder_open_max_us: HW_DECODER_OPEN_MAX_US.load(Relaxed),
        flushes: HW_FLUSHES.load(Relaxed),
        flush_us: HW_FLUSH_US.load(Relaxed),
        flush_max_us: HW_FLUSH_MAX_US.load(Relaxed),
        sends: HW_SENDS.load(Relaxed),
        send_us: HW_SEND_US.load(Relaxed),
        send_max_us: HW_SEND_MAX_US.load(Relaxed),
        receives: HW_RECEIVES.load(Relaxed),
        receive_us: HW_RECEIVE_US.load(Relaxed),
        receive_max_us: HW_RECEIVE_MAX_US.load(Relaxed),
        transfers: HW_TRANSFERS.load(Relaxed),
        transfer_us: HW_TRANSFER_US.load(Relaxed),
        transfer_max_us: HW_TRANSFER_MAX_US.load(Relaxed),
        active: std::array::from_fn(|i| HW_ACTIVE[i].load(Relaxed)),
    }
}

struct Opaque {
    pool: FramePool,
    #[cfg(target_os = "linux")]
    hw_format: ff::AVPixelFormat,
}

unsafe extern "C" fn get_buffer2(
    ctx: *mut ff::AVCodecContext,
    frame: *mut ff::AVFrame,
    flags: c_int,
) -> c_int {
    unsafe {
        let op = &*((*ctx).opaque as *const Opaque);
        let Some(mut layout) =
            PlanarLayout::for_format((*frame).format, (*frame).width, (*frame).height)
        else {
            return ff::avcodec_default_get_buffer2(ctx, frame, flags);
        };
        // Decoders may write past the visible size (macroblock and edge padding).
        let (mut w, mut h) = ((*frame).width, (*frame).height);
        let mut align = [0 as c_int; 8];
        ff::avcodec_align_dimensions2(ctx, &mut w, &mut h, align.as_mut_ptr());
        layout.pad_to(w as usize, h as usize + 2, &align);
        let Ok(slot) = op.pool.acquire(layout.total) else {
            return ff::averror(libc::ENOMEM);
        };
        let base = slot.ptr();
        let n = layout.planes.len();
        for p in 0..n {
            let start = layout.planes[p].offset;
            let end = if p + 1 < n {
                layout.planes[p + 1].offset
            } else {
                layout.total
            };
            let token = Box::into_raw(Box::new(slot.clone()));
            let buf = ff::av_buffer_create(
                base.add(start),
                end - start,
                Some(release),
                token as *mut c_void,
                0,
            );
            if buf.is_null() {
                drop(Box::from_raw(token));
                for q in 0..p {
                    ff::av_buffer_unref(&mut (*frame).buf[q]);
                }
                return ff::averror(libc::ENOMEM);
            }
            (*frame).buf[p] = buf;
            (*frame).data[p] = base.add(start);
            (*frame).linesize[p] = layout.planes[p].stride as c_int;
        }
        (*frame).extended_data = (*frame).data.as_mut_ptr();
        0
    }
}

unsafe extern "C" fn release(opaque: *mut c_void, _data: *mut u8) {
    unsafe { drop(Box::from_raw(opaque as *mut SlotRef)) }
}

/// Picks the requested hardware format, or the first software format the
/// decoder offers. Returning NONE for an unavailable hardware format makes the
/// decode fail so the session can fall back to software.
unsafe extern "C" fn get_format(
    ctx: *mut ff::AVCodecContext,
    fmt: *const ff::AVPixelFormat,
) -> ff::AVPixelFormat {
    unsafe {
        #[cfg(target_os = "linux")]
        {
            let desired = (*((*ctx).opaque as *const Opaque)).hw_format;
            if desired != ff::AV_PIX_FMT_NONE {
                let mut p = fmt;
                while *p != ff::AV_PIX_FMT_NONE {
                    if *p == desired {
                        return desired;
                    }
                    p = p.add(1);
                }
                return ff::AV_PIX_FMT_NONE;
            }
        }
        let _ = ctx;
        let mut p = fmt;
        while *p != ff::AV_PIX_FMT_NONE {
            let d = ff::av_pix_fmt_desc_get(*p);
            if !d.is_null() && (*d).flags as u32 & ff::AV_PIX_FMT_FLAG_HWACCEL == 0 {
                return *p;
            }
            p = p.add(1);
        }
        ff::AV_PIX_FMT_NONE
    }
}

/// Owns one decoded AVFrame while its planes are in use.
struct FfFrame(*mut ff::AVFrame);

unsafe impl Send for FfFrame {}
unsafe impl Sync for FfFrame {}

impl Drop for FfFrame {
    fn drop(&mut self) {
        unsafe { ff::av_frame_free(&mut self.0) }
    }
}

/// FFmpeg decoders that advertise DR1 but copy from the library's own frame
/// into the `get_buffer2` frame (FFmpeg's VP8 libvpx wrapper calls
/// `ff_get_buffer` then `av_image_copy2`; libvpx's VP8 decoder has no
/// external frame buffers).
const INTERNAL_COPY: [&str; 1] = ["libvpx"];

/// Interlacing reported on decoded frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FieldFlags {
    pub interlaced: bool,
    pub top_field_first: bool,
}

#[cfg(target_os = "linux")]
struct HardwareDecode {
    api: HwApi,
    device: *mut ff::AVBufferRef,
}

enum HardwareRequest {
    None,
    #[cfg(target_os = "linux")]
    Linux(HwCandidate),
}

pub struct FfDecoder {
    ctx: *mut ff::AVCodecContext,
    pool: FramePool,
    pkt: *mut ff::AVPacket,
    frame: *mut ff::AVFrame,
    name: String,
    #[cfg(target_os = "linux")]
    hardware: Option<HardwareDecode>,
    dr1: bool,
    internal_copy: bool,
    draining: bool,
    /// Frames FFmpeg flagged corrupt (dropped, never returned).
    pub corrupt: usize,
    /// Interlacing of the last decoded frame.
    pub last_fields: FieldFlags,
}

unsafe impl Send for FfDecoder {}

impl FfDecoder {
    /// Opens a decoder for stream `stream` of `input`: FFmpeg's native
    /// decoder for the codec, or `name` (for example `libdav1d`).
    pub fn new(
        input: &Input,
        stream: usize,
        name: Option<&str>,
        pool: FramePool,
        threads: i32,
    ) -> Result<Self> {
        Self::new_for_purpose(
            input,
            stream,
            name,
            pool,
            threads,
            crate::vt::DecodePurpose::Export,
        )
    }

    /// Interactive VP9 uses slice threading. Frame threading queues later
    /// pictures and pins additional reference buffers; a small viewer lease
    /// repeatedly loses that state and seeks again. Export keeps its threads.
    pub fn new_for_purpose(
        input: &Input,
        stream: usize,
        name: Option<&str>,
        pool: FramePool,
        threads: i32,
        purpose: crate::vt::DecodePurpose,
    ) -> Result<Self> {
        Self::new_inner(
            input,
            stream,
            name,
            pool,
            threads,
            purpose,
            HardwareRequest::None,
        )
    }

    /// Opens a hardware-accelerated FFmpeg decoder on Linux. Candidates are
    /// probed in preference order; every open failure is collected and the
    /// caller falls back to the software backend.
    #[cfg(target_os = "linux")]
    pub fn new_hardware_for_purpose(
        input: &Input,
        stream: usize,
        pool: FramePool,
        threads: i32,
        purpose: crate::vt::DecodePurpose,
    ) -> Result<Self> {
        let candidates = super::hw::candidates();
        if candidates.is_empty() {
            return Err(MediaError::unsupported("no hardware decode device"));
        }
        let mut failures = vec![];
        for candidate in &candidates {
            match Self::new_inner(
                input,
                stream,
                None,
                pool.clone(),
                threads,
                purpose,
                HardwareRequest::Linux(candidate.clone()),
            ) {
                Ok(d) => return Ok(d),
                Err(e) => failures.push(format!("{}: {e}", candidate.api.label())),
            }
        }
        Err(MediaError::unsupported(format!(
            "hardware decoder open failed ({})",
            failures.join("; ")
        )))
    }

    fn new_inner(
        input: &Input,
        stream: usize,
        name: Option<&str>,
        pool: FramePool,
        threads: i32,
        purpose: crate::vt::DecodePurpose,
        hardware_request: HardwareRequest,
    ) -> Result<Self> {
        unsafe {
            let par = input.par(stream);
            let codec = match name {
                Some(n) => {
                    let c = CString::new(n).map_err(|_| MediaError::invalid("decoder name"))?;
                    ff::avcodec_find_decoder_by_name(c.as_ptr())
                }
                None => ff::avcodec_find_decoder((*par).codec_id),
            };
            if codec.is_null() {
                return Err(MediaError::unsupported(format!(
                    "no FFmpeg decoder {} for {}",
                    name.unwrap_or("(native)"),
                    input.codec_name(stream)
                )));
            }
            #[cfg(target_os = "linux")]
            let (hw_api, hw_pix_fmt, mut hw_device) = match hardware_request {
                HardwareRequest::Linux(candidate) => {
                    let mut pix_fmt = ff::AV_PIX_FMT_NONE;
                    let mut index = 0;
                    loop {
                        let config = ff::avcodec_get_hw_config(codec, index);
                        if config.is_null() {
                            break;
                        }
                        if (*config).device_type == candidate.api.device_type()
                            && (*config).methods
                                & ff::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32
                                != 0
                        {
                            pix_fmt = (*config).pix_fmt;
                            break;
                        }
                        index += 1;
                    }
                    if pix_fmt == ff::AV_PIX_FMT_NONE {
                        return Err(MediaError::unsupported(format!(
                            "{} hwaccel is unavailable for {}",
                            candidate.api.label(),
                            input.codec_name(stream)
                        )));
                    }
                    if candidate.api == HwApi::Cuda
                        && (*par).codec_id == ff::AV_CODEC_ID_HEVC
                        && ((*par).width < 144 || (*par).height < 144)
                    {
                        return Err(MediaError::unsupported(
                            "CUDA/NVDEC HEVC requires at least 144x144",
                        ));
                    }
                    let device_text = match &candidate.device {
                        Some(path) => Some(
                            CString::new(path.as_os_str().as_bytes())
                                .map_err(|_| MediaError::invalid("device path contains NUL"))?,
                        ),
                        None => None,
                    };
                    let mut device = ptr::null_mut();
                    let t = std::time::Instant::now();
                    enter(CALL_DEVICE_OPEN);
                    let opened = check(
                        ff::av_hwdevice_ctx_create(
                            &mut device,
                            candidate.api.device_type(),
                            device_text.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                            ptr::null_mut(),
                            0,
                        ),
                        "open hardware device",
                    );
                    let us = t.elapsed().as_micros() as u64;
                    leave(CALL_DEVICE_OPEN);
                    HW_DEVICE_OPEN_MAX_US.fetch_max(us, std::sync::atomic::Ordering::Relaxed);
                    if opened.is_ok() {
                        HW_DEVICES_OPENED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    opened?;
                    (Some(candidate.api), pix_fmt, device)
                }
                HardwareRequest::None => (None, ff::AV_PIX_FMT_NONE, ptr::null_mut()),
            };
            #[cfg(not(target_os = "linux"))]
            let mut hw_device: *mut ff::AVBufferRef = ptr::null_mut();
            let mut ctx = ff::avcodec_alloc_context3(codec);
            if ctx.is_null() {
                #[cfg(target_os = "linux")]
                close_device(&mut hw_device);
                return Err(MediaError::OutOfMemory(0));
            }
            if let Err(e) = check(
                ff::avcodec_parameters_to_context(ctx, par),
                "codec parameters",
            ) {
                ff::avcodec_free_context(&mut ctx);
                #[cfg(target_os = "linux")]
                close_device(&mut hw_device);
                return Err(e);
            }
            #[cfg(target_os = "linux")]
            if hw_api.is_some() {
                (*ctx).hw_device_ctx = ff::av_buffer_ref(hw_device);
                if (*ctx).hw_device_ctx.is_null() {
                    ff::avcodec_free_context(&mut ctx);
                    close_device(&mut hw_device);
                    return Err(MediaError::OutOfMemory(0));
                }
            }
            (*ctx).pkt_timebase = (*input.st(stream)).time_base;
            // Linux uploads planes to wgpu itself, so cropped plane origins do
            // not need the CPU/GPU linear-texture alignment VideoToolbox and
            // Metal require. Let libavcodec apply the exact cropping rectangle;
            // the hardware download below applies it with the same flag.
            #[cfg(target_os = "linux")]
            {
                (*ctx).flags |= ff::AV_CODEC_FLAG_UNALIGNED as c_int;
            }
            #[cfg(target_os = "linux")]
            let thread_count = if hw_api.is_some() { 1 } else { threads };
            #[cfg(not(target_os = "linux"))]
            let thread_count = threads;
            (*ctx).thread_count = thread_count;
            if purpose == crate::vt::DecodePurpose::Display
                && (*par).codec_id == ff::AV_CODEC_ID_VP9
                && crate::decode::diag::knob("PM_ABL_VP9_FRAME_THREADS") != Some(1)
            {
                (*ctx).thread_type = ff::FF_THREAD_SLICE as i32;
            }
            let op = Box::into_raw(Box::new(Opaque {
                pool: pool.clone(),
                #[cfg(target_os = "linux")]
                hw_format: hw_pix_fmt,
            }));
            (*ctx).opaque = op as *mut c_void;
            (*ctx).get_format = Some(get_format);
            (*ctx).get_buffer2 = Some(get_buffer2);
            #[cfg(target_os = "linux")]
            let opened_at = hw_api.is_some().then(std::time::Instant::now);
            #[cfg(target_os = "linux")]
            if opened_at.is_some() {
                enter(CALL_DECODER_OPEN);
            }
            if let Err(e) = check(
                ff::avcodec_open2(ctx, codec, ptr::null_mut()),
                "open decoder",
            ) {
                ff::avcodec_free_context(&mut ctx);
                drop(Box::from_raw(op));
                #[cfg(target_os = "linux")]
                if opened_at.is_some() {
                    leave(CALL_DECODER_OPEN);
                }
                #[cfg(target_os = "linux")]
                close_device(&mut hw_device);
                return Err(e);
            }
            let name = cstr((*codec).name).unwrap_or_default();
            let internal_copy = INTERNAL_COPY.contains(&name.as_str());
            #[cfg(target_os = "linux")]
            let hardware = hw_api.map(|api| HardwareDecode {
                api,
                device: hw_device,
            });
            #[cfg(target_os = "linux")]
            if let Some(opened_at) = opened_at {
                leave(CALL_DECODER_OPEN);
                HW_DECODER_OPEN_MAX_US.fetch_max(
                    opened_at.elapsed().as_micros() as u64,
                    std::sync::atomic::Ordering::Relaxed,
                );
            }
            let dr1 = (*codec).capabilities & ff::AV_CODEC_CAP_DR1 as c_int != 0
                && !internal_copy
                && hw_device.is_null();
            Ok(FfDecoder {
                ctx,
                pool,
                pkt: ff::av_packet_alloc(),
                frame: ff::av_frame_alloc(),
                name,
                #[cfg(target_os = "linux")]
                hardware,
                dr1,
                internal_copy,
                draining: false,
                corrupt: 0,
                last_fields: FieldFlags::default(),
            })
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn hardware(&self) -> Option<HwApi> {
        self.hardware.as_ref().map(|h| h.api)
    }

    /// Closes a failed Linux hardware decoder immediately. The codec context
    /// owns the hardware frames context; both it and the device reference are
    /// released before the decode service opens a replacement. The inert
    /// decoder value remains only so the failed session can be dropped or
    /// replaced by its owner.
    #[cfg(target_os = "linux")]
    pub(crate) fn release_hardware(&mut self) {
        if self.hardware.is_none() {
            return;
        }
        unsafe {
            if !self.ctx.is_null() {
                let op = (*self.ctx).opaque as *mut Opaque;
                ff::avcodec_free_context(&mut self.ctx);
                drop(Box::from_raw(op));
            }
            ff::av_packet_free(&mut self.pkt);
            ff::av_frame_free(&mut self.frame);
            if let Some(mut hardware) = self.hardware.take() {
                close_device(&mut hardware.device);
            }
        }
        self.dr1 = false;
    }

    /// Whether the decoder's codec context has been closed early after a
    /// hardware failure.
    #[cfg(target_os = "linux")]
    pub(crate) fn closed(&self) -> bool {
        self.ctx.is_null()
    }

    /// Whether this decoder's calls are timed: only a hardware session is, so
    /// the software path pays no clock or atomic for the diagnostics.
    #[cfg(target_os = "linux")]
    fn timed(&self) -> bool {
        self.hardware.is_some()
    }

    /// The decoder writes its output into pool frames itself.
    pub fn direct(&self) -> bool {
        self.dr1
    }

    /// Sends one packet (`None` drains) and appends every frame now available.
    pub fn send(&mut self, p: Option<&Packet>, out: &mut Vec<DecodedFrame>) -> Result<()> {
        self.send_with(p, |decoder, pts| {
            let f = unsafe { ff::av_frame_alloc() };
            if f.is_null() {
                return Err(MediaError::OutOfMemory(0));
            }
            unsafe { ff::av_frame_move_ref(f, decoder.frame) };
            out.push(decoder.adopt(pts, f)?);
            Ok(())
        })
    }

    fn send_with(
        &mut self,
        p: Option<&Packet>,
        mut receive: impl FnMut(&mut Self, i64) -> Result<()>,
    ) -> Result<()> {
        if self.ctx.is_null() {
            return Err(MediaError::decode("decoder is closed"));
        }
        unsafe {
            match p {
                Some(p) => {
                    if self.draining {
                        self.flush();
                    }
                    ff::av_packet_unref(self.pkt);
                    check(
                        ff::av_new_packet(self.pkt, p.data.len() as c_int),
                        "allocate packet",
                    )?;
                    ptr::copy_nonoverlapping(p.data.as_ptr(), (*self.pkt).data, p.data.len());
                    (*self.pkt).pts = p.pts;
                    (*self.pkt).dts = p.dts.unwrap_or(ff::AV_NOPTS_VALUE);
                    (*self.pkt).duration = p.duration;
                    if p.key {
                        (*self.pkt).flags |= ff::AV_PKT_FLAG_KEY as c_int;
                    }
                    if let Some(a) = &p.additional {
                        let sd = ff::av_packet_new_side_data(
                            self.pkt,
                            ff::AV_PKT_DATA_MATROSKA_BLOCKADDITIONAL,
                            8 + a.len(),
                        );
                        if sd.is_null() {
                            return Err(MediaError::OutOfMemory(a.len()));
                        }
                        ptr::copy_nonoverlapping(1u64.to_be_bytes().as_ptr(), sd, 8);
                        ptr::copy_nonoverlapping(a.as_ptr(), sd.add(8), a.len());
                    }
                    #[cfg(target_os = "linux")]
                    let timed = self.timed();
                    #[cfg(target_os = "linux")]
                    let t = timed.then(std::time::Instant::now);
                    #[cfg(target_os = "linux")]
                    if timed {
                        enter(CALL_SEND);
                    }
                    let r = ff::avcodec_send_packet(self.ctx, self.pkt);
                    #[cfg(target_os = "linux")]
                    if let Some(t) = t {
                        use std::sync::atomic::Ordering::Relaxed;
                        HW_SENDS.fetch_add(1, Relaxed);
                        note_us(t.elapsed().as_micros() as u64, &HW_SEND_US, &HW_SEND_MAX_US);
                        leave(CALL_SEND);
                    }
                    // Damaged packets are reported per frame; a decoder that
                    // rejects one keeps going with the next.
                    if r < 0 && r != ff::AVERROR_INVALIDDATA {
                        check(r, "send packet")?;
                    }
                }
                None => {
                    if !self.draining {
                        #[cfg(target_os = "linux")]
                        let timed = self.timed();
                        #[cfg(target_os = "linux")]
                        let t = timed.then(std::time::Instant::now);
                        #[cfg(target_os = "linux")]
                        if timed {
                            enter(CALL_SEND);
                        }
                        let r = ff::avcodec_send_packet(self.ctx, ptr::null());
                        #[cfg(target_os = "linux")]
                        if let Some(t) = t {
                            use std::sync::atomic::Ordering::Relaxed;
                            HW_SENDS.fetch_add(1, Relaxed);
                            note_us(t.elapsed().as_micros() as u64, &HW_SEND_US, &HW_SEND_MAX_US);
                            leave(CALL_SEND);
                        }
                        if r != ff::AVERROR_EOF {
                            check(r, "drain")?;
                        }
                        self.draining = true;
                    }
                }
            }
            loop {
                #[cfg(target_os = "linux")]
                let timed = self.timed();
                #[cfg(target_os = "linux")]
                let t = timed.then(std::time::Instant::now);
                #[cfg(target_os = "linux")]
                if timed {
                    enter(CALL_RECEIVE);
                }
                let r = ff::avcodec_receive_frame(self.ctx, self.frame);
                #[cfg(target_os = "linux")]
                if let Some(t) = t {
                    use std::sync::atomic::Ordering::Relaxed;
                    HW_RECEIVES.fetch_add(1, Relaxed);
                    note_us(
                        t.elapsed().as_micros() as u64,
                        &HW_RECEIVE_US,
                        &HW_RECEIVE_MAX_US,
                    );
                    leave(CALL_RECEIVE);
                }
                if r == ff::averror(libc::EAGAIN) || r == ff::AVERROR_EOF {
                    break;
                }
                if r == ff::AVERROR_INVALIDDATA {
                    self.corrupt += 1;
                    continue;
                }
                check(r, "receive frame")?;
                let flags = (*self.frame).flags as u32;
                if flags & ff::AV_FRAME_FLAG_CORRUPT != 0 || (*self.frame).decode_error_flags != 0 {
                    if std::env::var_os("PM_MEDIA_TRACE").is_some() {
                        eprintln!(
                            "{}: corrupt frame pts {} (flags {flags:#x}, decode_error_flags {:#x})",
                            self.name,
                            (*self.frame).pts,
                            (*self.frame).decode_error_flags
                        );
                    }
                    self.corrupt += 1;
                    ff::av_frame_unref(self.frame);
                    continue;
                }
                self.last_fields = FieldFlags {
                    interlaced: flags & ff::AV_FRAME_FLAG_INTERLACED != 0,
                    top_field_first: flags & ff::AV_FRAME_FLAG_TOP_FIELD_FIRST != 0,
                };
                let pts = if (*self.frame).pts != ff::AV_NOPTS_VALUE {
                    (*self.frame).pts
                } else {
                    (*self.frame).best_effort_timestamp
                };
                let result = receive(self, pts);
                ff::av_frame_unref(self.frame);
                result?;
            }
        }
        Ok(())
    }

    /// Decode TIFF indices with FFmpeg; use the file's full 16-bit color
    /// table because FFmpeg's PAL8 entries are already reduced to 8 bits.
    #[cfg(target_os = "linux")]
    pub(crate) fn tiff_palette(
        &mut self,
        packets: &[Packet],
        palette: &[[u16; 3]],
    ) -> Result<image::DynamicImage> {
        let mut image = None;
        for packet in packets.iter().map(Some).chain([None]) {
            self.send_with(packet, |decoder, _| {
                let frame = unsafe { &*decoder.frame };
                if frame.format != ff::AV_PIX_FMT_PAL8
                    || frame.width <= 0
                    || frame.height <= 0
                    || frame.data[0].is_null()
                {
                    return Err(MediaError::decode("TIFF did not decode to palette indices"));
                }
                let (w, h) = (frame.width as usize, frame.height as usize);
                let mut rgb = Vec::new();
                let samples = w
                    .checked_mul(h)
                    .and_then(|n| n.checked_mul(3))
                    .ok_or_else(|| MediaError::invalid("TIFF dimensions overflow"))?;
                rgb.try_reserve_exact(samples)
                    .map_err(|_| MediaError::OutOfMemory(samples.saturating_mul(2)))?;
                for y in 0..h {
                    let row = unsafe {
                        std::slice::from_raw_parts(
                            frame.data[0].offset(y as isize * frame.linesize[0] as isize),
                            w,
                        )
                    };
                    for &index in row {
                        let entry = palette.get(index as usize).ok_or_else(|| {
                            MediaError::invalid("TIFF index outside its color table")
                        })?;
                        rgb.extend_from_slice(entry);
                    }
                }
                image = image::ImageBuffer::from_raw(w as u32, h as u32, rgb)
                    .map(image::DynamicImage::ImageRgb16);
                Ok(())
            })?;
            if let Some(image) = image.take() {
                return Ok(image);
            }
        }
        Err(MediaError::decode("FFmpeg output no TIFF image"))
    }

    /// Wraps a decoded frame. Frames already in pool slots are used as they
    /// are; others are copied into a pool frame once.
    fn adopt(&mut self, pts: i64, f: *mut ff::AVFrame) -> Result<DecodedFrame> {
        #[cfg(target_os = "linux")]
        let owner = {
            let owner = FfFrame(f);
            if self.hardware.is_some() {
                if !is_hardware_frame(unsafe { (*owner.0).format }) {
                    return Err(MediaError::decode(
                        "hardware decoder did not select its hardware pixel format",
                    ));
                }
                validate_hardware_download(transfer_hardware_frame(owner)?)?
            } else {
                owner
            }
        };
        #[cfg(not(target_os = "linux"))]
        let owner = FfFrame(f);
        self.adopt_cpu(pts, owner)
    }

    fn adopt_cpu(&mut self, pts: i64, owner: FfFrame) -> Result<DecodedFrame> {
        let f = owner.0;
        unsafe {
            let fmt = (*f).format;
            let (w, h) = ((*f).width as usize, (*f).height as usize);
            let label = cstr(ff::av_get_pix_fmt_name(fmt)).unwrap_or_default();
            let full = (*f).color_range == ff::AVCOL_RANGE_JPEG || label.starts_with("yuvj");
            let range = if full { Range::Full } else { Range::Limited };
            if let Some(layout) = PlanarLayout::for_format(fmt, (*f).width, (*f).height) {
                let slots: Option<Vec<SlotRef>> = (0..layout.planes.len())
                    .map(|p| self.pool.find_containing((*f).data[p]))
                    .collect();
                if let Some(slots) = slots {
                    // Rendered into our slots by the decoder (or copied there by
                    // a wrapper that advertises DR1 but copies internally).
                    let planes = slots
                        .into_iter()
                        .enumerate()
                        .map(|(p, slot)| PoolPlane {
                            offset: (*f).data[p].offset_from(slot.ptr()) as usize,
                            stride: (*f).linesize[p] as usize,
                            decoder_ptr: (*f).data[p] as usize,
                            slot,
                        })
                        .collect();
                    return Ok(DecodedFrame {
                        pts,
                        format: Arc::new(layout.pixel_format(w, h, range, label)),
                        pixels: Pixels::Pool(Arc::new(PoolFrame {
                            planes,
                            owner: Some(Box::new(owner)),
                            copied: self.internal_copy,
                        })),
                        color: None,
                    });
                }
                // The decoder used its own memory: one copy of the planes.
                let mut l = layout.clone();
                l.pad_to(w, h, &[0; 8]);
                let slot = self.pool.acquire(l.total)?;
                for (p, pl) in l.planes.iter().enumerate() {
                    let row = pl.width * pl.bytes_per_sample;
                    for y in 0..pl.height {
                        ptr::copy_nonoverlapping(
                            (*f).data[p].offset(y as isize * (*f).linesize[p] as isize),
                            slot.ptr().add(pl.offset + y * pl.stride),
                            row,
                        );
                    }
                }
                let planes = l
                    .planes
                    .iter()
                    .map(|pl| PoolPlane {
                        slot: slot.clone(),
                        offset: pl.offset,
                        stride: pl.stride,
                        decoder_ptr: slot.ptr() as usize + pl.offset,
                    })
                    .collect();
                return Ok(DecodedFrame {
                    pts,
                    format: Arc::new(l.pixel_format(w, h, range, label)),
                    pixels: Pixels::Pool(Arc::new(PoolFrame {
                        planes,
                        owner: None,
                        copied: true,
                    })),
                    color: None,
                });
            }
            #[cfg(target_os = "linux")]
            if let Some(converted) = convert_nv12_to_planar(&self.pool, f, range) {
                return Ok(DecodedFrame { pts, ..converted? });
            }
            let converted = convert_to_planar(&self.pool, f, range, label)?;
            Ok(DecodedFrame { pts, ..converted })
        }
    }

    /// Drops all decoder state so decoding can restart at any random-access
    /// point (a seek within one session).
    pub fn flush(&mut self) {
        if !self.ctx.is_null() {
            #[cfg(target_os = "linux")]
            let timed = self.timed();
            #[cfg(target_os = "linux")]
            let t = timed.then(std::time::Instant::now);
            #[cfg(target_os = "linux")]
            if timed {
                enter(CALL_FLUSH);
            }
            unsafe { ff::avcodec_flush_buffers(self.ctx) };
            #[cfg(target_os = "linux")]
            if let Some(t) = t {
                use std::sync::atomic::Ordering::Relaxed;
                HW_FLUSHES.fetch_add(1, Relaxed);
                note_us(
                    t.elapsed().as_micros() as u64,
                    &HW_FLUSH_US,
                    &HW_FLUSH_MAX_US,
                );
                leave(CALL_FLUSH);
            }
        }
        self.draining = false;
    }
}

impl Drop for FfDecoder {
    fn drop(&mut self) {
        unsafe {
            if !self.ctx.is_null() {
                let op = (*self.ctx).opaque as *mut Opaque;
                ff::avcodec_free_context(&mut self.ctx);
                drop(Box::from_raw(op));
            }
            ff::av_packet_free(&mut self.pkt);
            ff::av_frame_free(&mut self.frame);
            #[cfg(target_os = "linux")]
            if let Some(mut hardware) = self.hardware.take() {
                close_device(&mut hardware.device);
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn is_hardware_frame(fmt: ff::AVPixelFormat) -> bool {
    unsafe {
        let d = ff::av_pix_fmt_desc_get(fmt);
        !d.is_null() && (*d).flags as u32 & ff::AV_PIX_FMT_FLAG_HWACCEL != 0
    }
}

/// Hardware decode is eligible only for opaque 8-bit 4:2:0 streams. An
/// in-band sequence-parameter change (for example to 10-bit p010) must not
/// be silently resampled: the hardware session fails and the decode service
/// opens the stream's software backend instead.
#[cfg(target_os = "linux")]
fn validate_hardware_download(frame: FfFrame) -> Result<FfFrame> {
    unsafe {
        let fmt = (*frame.0).format;
        if matches!(
            fmt,
            ff::AV_PIX_FMT_YUV420P | ff::AV_PIX_FMT_YUVJ420P | ff::AV_PIX_FMT_NV12
        ) {
            return Ok(frame);
        }
        let label = cstr(ff::av_get_pix_fmt_name(fmt)).unwrap_or_else(|| fmt.to_string());
        Err(MediaError::decode(format!(
            "hardware decoder downloaded unsupported pixel format {label}"
        )))
    }
}

#[cfg(target_os = "linux")]
fn transfer_hardware_frame(input: FfFrame) -> Result<FfFrame> {
    unsafe {
        let sw = ff::av_frame_alloc();
        if sw.is_null() {
            return Err(MediaError::OutOfMemory(0));
        }
        let t = std::time::Instant::now();
        enter(CALL_TRANSFER);
        let transferred = check(
            ff::av_hwframe_transfer_data(sw, input.0, 0),
            "transfer hardware frame",
        );
        leave(CALL_TRANSFER);
        HW_TRANSFERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        note_us(
            t.elapsed().as_micros() as u64,
            &HW_TRANSFER_US,
            &HW_TRANSFER_MAX_US,
        );
        if let Err(e) = transferred {
            let mut failed = sw;
            ff::av_frame_free(&mut failed);
            return Err(e);
        }
        let src = &*input.0;
        let dst = &mut *sw;
        dst.pts = src.pts;
        dst.best_effort_timestamp = src.best_effort_timestamp;
        dst.duration = src.duration;
        dst.sample_aspect_ratio = src.sample_aspect_ratio;
        dst.color_range = src.color_range;
        dst.color_primaries = src.color_primaries;
        dst.color_trc = src.color_trc;
        dst.colorspace = src.colorspace;
        dst.chroma_location = src.chroma_location;
        dst.flags = src.flags;
        dst.decode_error_flags = src.decode_error_flags;
        dst.crop_top = src.crop_top;
        dst.crop_bottom = src.crop_bottom;
        dst.crop_left = src.crop_left;
        dst.crop_right = src.crop_right;
        if dst.crop_top != 0 || dst.crop_bottom != 0 || dst.crop_left != 0 || dst.crop_right != 0 {
            // The decoder applies only right/bottom cropping to opaque hardware
            // frames. Now that the pixels are in an ordinary software format,
            // the same libavcodec cropping step applies the full rectangle.
            if let Err(e) = check(
                ff::av_frame_apply_cropping(sw, ff::AV_FRAME_CROP_UNALIGNED as c_int),
                "apply frame cropping",
            ) {
                let mut failed = sw;
                ff::av_frame_free(&mut failed);
                return Err(e);
            }
        }
        Ok(FfFrame(sw))
    }
}

/// Splits FFmpeg's 8-bit semi-planar NV12 into the planar yuv420p layout the
/// software decoder produces. This is a repacking only; no chroma resampling
/// or color conversion occurs.
#[cfg(target_os = "linux")]
unsafe fn convert_nv12_to_planar(
    pool: &FramePool,
    f: *const ff::AVFrame,
    range: Range,
) -> Option<Result<DecodedFrame>> {
    unsafe {
        if (*f).format != ff::AV_PIX_FMT_NV12 {
            return None;
        }
        if (*f).data[0].is_null() || (*f).data[1].is_null() {
            return Some(Err(MediaError::decode("NV12 frame is missing planes")));
        }
        let (w, h) = ((*f).width as usize, (*f).height as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let plane = |width, height, log2_w, log2_h| PlanePlacement {
            offset: 0,
            stride: 0,
            width,
            height,
            bytes_per_sample: 1,
            log2_w,
            log2_h,
        };
        let mut layout = PlanarLayout {
            rgb: false,
            depth: 8,
            alpha: false,
            log2_chroma_w: 1,
            log2_chroma_h: 1,
            planes: vec![plane(w, h, 0, 0), plane(cw, ch, 1, 1), plane(cw, ch, 1, 1)],
            total: 0,
        };
        layout.pad_to(w, h, &[0; 8]);
        let slot = match pool.acquire(layout.total) {
            Ok(slot) => slot,
            Err(e) => return Some(Err(e)),
        };
        for y in 0..h {
            ptr::copy_nonoverlapping(
                (*f).data[0].offset(y as isize * (*f).linesize[0] as isize),
                slot.ptr()
                    .add(layout.planes[0].offset + y * layout.planes[0].stride),
                w,
            );
        }
        for y in 0..ch {
            let src = (*f).data[1].offset(y as isize * (*f).linesize[1] as isize);
            let cb = slot
                .ptr()
                .add(layout.planes[1].offset + y * layout.planes[1].stride);
            let cr = slot
                .ptr()
                .add(layout.planes[2].offset + y * layout.planes[2].stride);
            for x in 0..cw {
                *cb.add(x) = *src.add(2 * x);
                *cr.add(x) = *src.add(2 * x + 1);
            }
        }
        let planes = layout
            .planes
            .iter()
            .map(|pl| PoolPlane {
                slot: slot.clone(),
                offset: pl.offset,
                stride: pl.stride,
                decoder_ptr: slot.ptr() as usize + pl.offset,
            })
            .collect();
        Some(Ok(DecodedFrame {
            pts: 0,
            format: Arc::new(layout.pixel_format(w, h, range, "yuv420p".into())),
            pixels: Pixels::Pool(Arc::new(PoolFrame {
                planes,
                owner: None,
                copied: true,
            })),
            color: None,
        }))
    }
}

/// Converts any FFmpeg pixel format the importer cannot sample (packed,
/// semi-planar, paletted, big-endian, gray) into planar Y′CbCr(A) or
/// G, B, R(A) at the format's own depth, with one copy.
unsafe fn convert_to_planar(
    pool: &FramePool,
    f: *const ff::AVFrame,
    range: Range,
    label: String,
) -> Result<DecodedFrame> {
    unsafe {
        let fmt = (*f).format;
        let d = ff::av_pix_fmt_desc_get(fmt);
        if d.is_null() {
            return Err(MediaError::unsupported(format!("pixel format {fmt}")));
        }
        let d = &*d;
        let flags = d.flags as u32;
        if flags
            & (ff::AV_PIX_FMT_FLAG_HWACCEL
                | ff::AV_PIX_FMT_FLAG_BITSTREAM
                | ff::AV_PIX_FMT_FLAG_FLOAT)
            != 0
        {
            return Err(MediaError::unsupported(format!("pixel format {label}")));
        }
        let (w, h) = ((*f).width as usize, (*f).height as usize);
        let pal = flags & ff::AV_PIX_FMT_FLAG_PAL != 0;
        let rgb = pal || flags & ff::AV_PIX_FMT_FLAG_RGB != 0;
        let gray = !rgb && d.nb_components <= 2;
        let alpha = flags & ff::AV_PIX_FMT_FLAG_ALPHA != 0;
        let depth = if pal {
            8
        } else {
            (0..d.nb_components as usize)
                .map(|c| d.comp[c].depth)
                .max()
                .unwrap_or(8) as u8
        };
        let (lw, lh) = if rgb || gray {
            (0, 0)
        } else {
            (d.log2_chroma_w, d.log2_chroma_h)
        };
        let bps = if depth > 8 { 2 } else { 1 };
        let n = 3 + alpha as usize;
        let mut layout = PlanarLayout {
            rgb,
            depth,
            alpha,
            log2_chroma_w: lw,
            log2_chroma_h: lh,
            planes: (0..n)
                .map(|i| {
                    let (pw, ph) = if !rgb && (i == 1 || i == 2) {
                        (lw, lh)
                    } else {
                        (0, 0)
                    };
                    PlanePlacement {
                        offset: 0,
                        stride: 0,
                        width: ceil_rshift(w, pw),
                        height: ceil_rshift(h, ph),
                        bytes_per_sample: bps,
                        log2_w: pw,
                        log2_h: ph,
                    }
                })
                .collect(),
            total: 0,
        };
        layout.pad_to(w, h, &[0; 8]);
        let slot = pool.acquire(layout.total)?;
        let mut line = vec![0u16; w + 1];
        let put = |plane: &PlanePlacement, y: usize, vals: &[u16]| {
            let row = slot.ptr().add(plane.offset + y * plane.stride);
            for (x, &v) in vals.iter().take(plane.width).enumerate() {
                if bps == 2 {
                    *(row as *mut u16).add(x) = v;
                } else {
                    *row.add(x) = v as u8;
                }
            }
        };
        // Planar output order: Y′ Cb Cr A, or G B R A (gbrp order).
        // Component indices in the descriptor: YUV(A) = 0,1,2,(3); RGB(A) = R,G,B,(A).
        let src_comp = |out_plane: usize| -> usize {
            if rgb {
                [1, 2, 0, 3][out_plane]
            } else {
                out_plane
            }
        };
        let neutral = if depth > 8 { 1u16 << (depth - 1) } else { 128 };
        for (op, plane) in layout.planes.iter().enumerate() {
            for y in 0..plane.height {
                if pal {
                    // Palette entries are native-endian 0xAARRGGBB.
                    let palette = (*f).data[1] as *const u32;
                    let idx = (*f).data[0].offset(y as isize * (*f).linesize[0] as isize);
                    for (x, slot) in line.iter_mut().enumerate().take(w) {
                        let argb = *palette.add(*idx.add(x) as usize);
                        *slot = match op {
                            0 => (argb >> 8) & 0xFF,
                            1 => argb & 0xFF,
                            2 => (argb >> 16) & 0xFF,
                            _ => argb >> 24,
                        } as u16;
                    }
                } else if gray && (op == 1 || op == 2) {
                    line[..w].fill(neutral);
                } else {
                    let c = if gray && op == 3 { 1 } else { src_comp(op) };
                    let mut data: [*const u8; 4] =
                        [(*f).data[0], (*f).data[1], (*f).data[2], (*f).data[3]];
                    let linesize: [c_int; 4] = [
                        (*f).linesize[0],
                        (*f).linesize[1],
                        (*f).linesize[2],
                        (*f).linesize[3],
                    ];
                    ff::av_read_image_line2(
                        line.as_mut_ptr() as *mut c_void,
                        data.as_mut_ptr(),
                        linesize.as_ptr(),
                        d,
                        0,
                        y as c_int,
                        c as c_int,
                        plane.width as c_int,
                        0,
                        2,
                    );
                    // Components shallower than the output depth are scaled up.
                    let cd = d.comp[c].depth as u8;
                    if cd < depth {
                        for v in &mut line[..plane.width] {
                            *v <<= depth - cd;
                        }
                    }
                }
                put(plane, y, &line[..plane.width]);
            }
        }
        let planes = layout
            .planes
            .iter()
            .map(|pl| PoolPlane {
                slot: slot.clone(),
                offset: pl.offset,
                stride: pl.stride,
                decoder_ptr: slot.ptr() as usize + pl.offset,
            })
            .collect();
        Ok(DecodedFrame {
            pts: 0,
            format: Arc::new(layout.pixel_format(w, h, range, format!("{label} (converted)"))),
            pixels: Pixels::Pool(Arc::new(PoolFrame {
                planes,
                owner: None,
                copied: true,
            })),
            color: None,
        })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn bare_frame(fmt: ff::AVPixelFormat) -> FfFrame {
        unsafe {
            let frame = ff::av_frame_alloc();
            assert!(!frame.is_null());
            (*frame).format = fmt;
            FfFrame(frame)
        }
    }

    #[test]
    fn hardware_download_accepts_only_8_bit_420() {
        for fmt in [
            ff::AV_PIX_FMT_YUV420P,
            ff::AV_PIX_FMT_YUVJ420P,
            ff::AV_PIX_FMT_NV12,
        ] {
            assert!(validate_hardware_download(bare_frame(fmt)).is_ok());
        }
        assert!(validate_hardware_download(bare_frame(ff::AV_PIX_FMT_P010LE)).is_err());
    }
}
