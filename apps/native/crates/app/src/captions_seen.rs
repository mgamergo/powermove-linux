//! Local text recognition for the frames chosen by export verification.
#[cfg(target_os = "macos")]
use objc2::{
    rc::{Allocated, Retained},
    runtime::{AnyClass, AnyObject, Bool},
};
#[cfg(target_os = "macos")]
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGImageAlphaInfo,
    CGImageByteOrderInfo,
};
#[cfg(target_os = "macos")]
use objc2_foundation::{NSArray, NSDictionary, NSRect, NSString};

#[cfg(target_os = "macos")]
#[link(name = "Vision", kind = "framework")]
unsafe extern "C" {}

pub(crate) fn letters(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_uppercase)
}

pub(crate) fn tokens(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split_whitespace()
        .map(|word| letters(word).collect::<String>())
        .filter(|word| !word.is_empty())
}

pub(crate) use pm_transcribe::verify::same_printed_word as same_word;

/// The lines of text in one RGBA8 frame: each line's text and its box
/// (fractions of the frame from the top left). Empty when the recognizer
/// isn't there or fails.
#[cfg(target_os = "macos")]
fn read(pixels: &[u8], w: u32, h: u32) -> Vec<(String, [f64; 4])> {
    let (w, h) = (w as usize, h as usize);
    if w < 16 || h < 16 || pixels.len() < w * h * 4 {
        return vec![];
    }
    let mut copy = pixels[..w * h * 4].to_vec();
    let Some(space) =
        CGColorSpace::with_name(Some(unsafe { objc2_core_graphics::kCGColorSpaceSRGB }))
    else {
        return vec![];
    };
    // The buffer outlives the context; the image copies it.
    let Some(context) = (unsafe {
        CGBitmapContextCreate(
            copy.as_mut_ptr().cast(),
            w,
            h,
            8,
            w * 4,
            Some(&space),
            CGImageAlphaInfo::NoneSkipLast.0 | CGImageByteOrderInfo::Order32Big.0,
        )
    }) else {
        return vec![];
    };
    let Some(image) = CGBitmapContextCreateImage(Some(&context)) else {
        return vec![];
    };
    let (Some(handler_class), Some(request_class)) = (
        AnyClass::get(c"VNImageRequestHandler"),
        AnyClass::get(c"VNRecognizeTextRequest"),
    ) else {
        return vec![];
    };
    unsafe {
        let options = NSDictionary::<AnyObject, AnyObject>::new();
        let alloc: Allocated<AnyObject> = objc2::msg_send![handler_class, alloc];
        let handler: Option<Retained<AnyObject>> =
            objc2::msg_send![alloc, initWithCGImage: &*image, options: &*options];
        let Some(handler) = handler else {
            return vec![];
        };
        let request: Option<Retained<AnyObject>> = objc2::msg_send![request_class, new];
        let Some(request) = request else {
            return vec![];
        };
        // Accurate, with no language correction: a caption's words as drawn.
        let _: () = objc2::msg_send![&*request, setRecognitionLevel: 0isize];
        let _: () = objc2::msg_send![&*request, setUsesLanguageCorrection: Bool::NO];
        let requests = NSArray::from_retained_slice(&[request.clone()]);
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let ok: Bool = objc2::msg_send![&*handler, performRequests: &*requests, error: &mut error];
        if !ok.as_bool() {
            return vec![];
        }
        let results: Option<Retained<NSArray<AnyObject>>> = objc2::msg_send![&*request, results];
        let Some(results) = results else {
            return vec![];
        };
        results
            .iter()
            .filter_map(|line| {
                let best: Option<Retained<NSArray<AnyObject>>> =
                    objc2::msg_send![&*line, topCandidates: 1usize];
                let best = best?.iter().next()?;
                let text: Option<Retained<NSString>> = objc2::msg_send![&*best, string];
                // Normalized, origin at the bottom left.
                let b: NSRect = objc2::msg_send![&*line, boundingBox];
                let (x0, x1) = (b.origin.x, b.origin.x + b.size.width);
                let (y0, y1) = (1. - (b.origin.y + b.size.height), 1. - b.origin.y);
                Some((text?.to_string(), [x0, y0, x1, y1]))
            })
            .collect()
    }
}

type Lines = Vec<(String, [f64; 4])>;

/// Send just this frame to the local OCR process. The original file never
/// leaves the decoder. An unavailable recognizer is not a missing caption.
#[cfg(target_os = "linux")]
fn recognize(pixels: &[u8], w: u32, h: u32) -> Result<Lines, &'static str> {
    use std::{io::Write, process::{Command, Stdio}};
    let mut frame = format!("P6\n{w} {h}\n255\n").into_bytes();
    frame.reserve(w as usize * h as usize * 3);
    for pixel in pixels.chunks_exact(4) {
        frame.extend_from_slice(&pixel[..3]);
    }
    let mut child = Command::new("tesseract")
        .args(["stdin", "stdout", "--psm", "11", "-c", "tessedit_create_tsv=1"])
        .env("OMP_THREAD_LIMIT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Install Tesseract OCR and its English language data to check captions.")?;
    // Reap the worker even when it exited before accepting the input.
    let written = child.stdin.take().is_some_and(|mut stdin| stdin.write_all(&frame).is_ok());
    let output = child.wait_with_output().map_err(|_| "Tesseract OCR stopped.")?;
    if !written || !output.status.success() {
        return Err("Tesseract OCR could not read this frame. Check its language data.");
    }
    let tsv = std::str::from_utf8(&output.stdout).map_err(|_| "Invalid Tesseract output.")?;
    if !tsv.starts_with("level\t") {
        return Err("Tesseract did not return text locations.");
    }
    let (w, h) = (f64::from(w), f64::from(h));
    Ok(tsv.lines().filter_map(|line| {
        let mut row = line.splitn(12, '\t');
        if row.next()? != "5" {
            return None;
        }
        // TSV word rows: five hierarchy ids, pixel rectangle, confidence, text.
        let x = row.nth(5)?.parse::<f64>().ok()? / w;
        let y = row.next()?.parse::<f64>().ok()? / h;
        let right = x + row.next()?.parse::<f64>().ok()? / w;
        let bottom = y + row.next()?.parse::<f64>().ok()? / h;
        let text = row.nth(1)?.trim();
        (!text.is_empty()).then(|| (text.to_owned(), [x, y, right, bottom]))
    }).collect())
}

#[cfg(target_os = "macos")]
fn recognize(pixels: &[u8], w: u32, h: u32) -> Result<Lines, &'static str> {
    std::panic::catch_unwind(|| read(pixels, w, h)).map_err(|_| "Vision could not read this frame.")
}

/// The text shown in the written file at each requested time in seconds.
pub(crate) fn read_frames(
    path: &std::path::Path,
    times: &[f64],
    size: (u32, u32),
) -> Result<Vec<Lines>, &'static str> {
    if times.is_empty() {
        return Ok(vec![]);
    }
    if size.0 == 0 || size.1 == 0 {
        return Err("The exported frame has no size.");
    }
    let k = (1280. / f64::from(size.0.max(size.1))).min(1.);
    let even = |v: u32| (((f64::from(v) * k) / 2.).round().max(8.) as u32) * 2;
    let (w, h) = (even(size.0), even(size.1));
    let mut renderer = pm_render::Renderer::headless()
        .map_err(|_| "The caption checker could not start its renderer.")?;
    times.iter().map(|&at| {
        let time = pm_protocol::common::Ticks::saturating_from_i128(
            (at * pm_protocol::common::TICKS_PER_SECOND as f64).round() as i128,
        );
        let pixels = renderer.source_rgba8_export(
            path, time, pm_protocol::common::Size::new(w, h),
            pm_protocol::snapshot::SourceFit::Stretch, None, false,
        ).map_err(|_| "An exported frame could not be decoded.")?;
        recognize(&pixels, w, h)
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_unicode_edit_is_allowed_only_for_long_words() {
        for (a, b) in [
            ("DECISIONS", "DECISI0NS"),
            ("CAFÉ", "CAFE"),
            ("VIEWS", "VIEW"),
            ("SCOPE", "SCOXE"),
            ("NORTH", "NORTHS"),
        ] {
            assert!(same_word(a, b) && same_word(b, a));
        }
        assert!(!same_word("THE", "THÉ"));
        assert!(!same_word("CAFE", "CÆFÉ"));
        assert!(!same_word("WORDS", "WRODS"));
        assert!(!same_word("VIEW", "VIEWS!"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_blank_frame_reads_no_text() {
        assert!(read(&vec![0; 64 * 64 * 4], 64, 64).is_empty());
    }
}
