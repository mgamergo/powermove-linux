//! Local text recognition for the frames chosen by export verification.
//! macOS uses Vision; Linux uses local Tesseract OCR.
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
use serde_json::{Value, json};

#[cfg(target_os = "macos")]
#[link(name = "Vision", kind = "framework")]
unsafe extern "C" {}

/// At most this many cues are read back, spread across the export.
const SAMPLES: usize = 6;

/// One cue to look for in the file.
#[derive(Clone, Debug, PartialEq)]
pub struct Expected {
    /// Seconds into the file.
    pub at: f64,
    /// The words showing then, as recognized text compares them.
    pub words: Vec<String>,
    /// The cue as written.
    pub text: String,
}

pub(crate) fn letters(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_uppercase)
}

/// Uppercase letters and digits of each word: how the cue's words and the
/// recognized text are compared (captions are often set in capitals, with
/// punctuation a reader drops).
pub(crate) fn tokens(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|word| letters(word).collect::<String>())
        .filter(|word| !word.is_empty())
        .collect()
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite())
}

/// The cues of `comp`'s captions layers that show in an export of
/// `start..end` (composition seconds) at `fps`: up to [`SAMPLES`], spread
/// evenly, each at a frame where most of its words have appeared (pop and
/// fade words come in one by one).
pub fn expected(comp: &Value, start: f64, end: f64, fps: f64) -> Vec<Expected> {
    let fps = if fps > 0. { fps } else { 30. };
    let mut found = vec![];
    for layer in comp["layers"].as_array().into_iter().flatten() {
        if layer["type"] != "captions" || layer["on"] == false {
            continue;
        }
        let opacity = &layer["p"]["opacity"];
        if opacity["kf"].as_array().is_none_or(Vec::is_empty)
            && number(&opacity["v"]).is_some_and(|o| o <= 0.)
        {
            continue;
        }
        let from = number(&layer["from"]).unwrap_or(0.);
        let until = from + number(&layer["dur"]).unwrap_or(f64::INFINITY);
        for cue in layer["d"]["cues"].as_array().into_iter().flatten() {
            let (Some(s), Some(e)) = (number(&cue["start"]), number(&cue["end"])) else {
                continue;
            };
            let text = cue["text"].as_str().unwrap_or_default();
            // Where it shows in the export, in composition seconds.
            let (a, b) = (
                (from + s).max(from).max(start),
                (from + e).min(until).min(end),
            );
            if b - a < 0.2 || tokens(text).is_empty() {
                continue;
            }
            let words: Vec<(f64, &str)> = cue["words"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|w| Some((from + number(&w["start"])?, w["text"].as_str()?)))
                .collect();
            let at = match words.last() {
                Some((last, _)) => (last + 0.2).clamp(a + 0.15, b - 0.05),
                None => (a + b) / 2.,
            };
            let shown: Vec<String> = if words.is_empty() {
                tokens(text)
            } else {
                words
                    .iter()
                    .filter(|(t, _)| *t <= at - 0.1)
                    .flat_map(|(_, w)| tokens(w))
                    .collect()
            };
            if shown.is_empty() {
                continue;
            }
            // The middle of the file's frame at `at`.
            let frame = ((at - start) * fps).floor();
            found.push(Expected {
                at: (frame + 0.5) / fps,
                words: shown,
                text: text.to_owned(),
            });
        }
    }
    found.sort_by(|a, b| a.at.total_cmp(&b.at));
    if found.len() > SAMPLES {
        let n = found.len();
        found = (0..SAMPLES)
            .map(|i| found[i * (n - 1) / (SAMPLES - 1)].clone())
            .collect();
    }
    found
}

pub(crate) use pm_transcribe::verify::same_printed_word as same_word;

type Lines = Vec<(String, [f64; 4])>;

/// The lines of text in one RGBA8 frame: each line's text and its box
/// (fractions of the frame from the top left). Empty when the recognizer
/// isn't there or fails.
#[cfg(target_os = "macos")]
fn read(pixels: &[u8], w: u32, h: u32) -> Lines {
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

/// Send just this frame to the local OCR process. The original file never
/// leaves the decoder. An unavailable recognizer is not a missing caption.
#[cfg(target_os = "linux")]
fn recognize(pixels: &[u8], w: u32, h: u32) -> Result<Lines, &'static str> {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let mut frame = format!("P6\n{w} {h}\n255\n").into_bytes();
    frame.reserve(w as usize * h as usize * 3);
    for pixel in pixels.chunks_exact(4) {
        frame.extend_from_slice(&pixel[..3]);
    }
    let mut child = Command::new("tesseract")
        .args([
            "stdin",
            "stdout",
            "--psm",
            "11",
            "-c",
            "tessedit_create_tsv=1",
        ])
        .env("OMP_THREAD_LIMIT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Install Tesseract OCR and its English language data to check captions.")?;
    // Reap the worker even when it exited before accepting the input.
    let written = child
        .stdin
        .take()
        .is_some_and(|mut stdin| stdin.write_all(&frame).is_ok());
    let output = child
        .wait_with_output()
        .map_err(|_| "Tesseract OCR stopped.")?;
    if !written || !output.status.success() {
        return Err("Tesseract OCR could not read this frame. Check its language data.");
    }
    let tsv = std::str::from_utf8(&output.stdout).map_err(|_| "Invalid Tesseract output.")?;
    if !tsv.starts_with("level\t") {
        return Err("Tesseract did not return text locations.");
    }
    let (w, h) = (f64::from(w), f64::from(h));
    Ok(tsv
        .lines()
        .filter_map(|line| {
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
        })
        .collect())
}

#[cfg(target_os = "linux")]
fn read(pixels: &[u8], w: u32, h: u32) -> Lines {
    if w < 16 || h < 16 || pixels.len() < (w as usize) * (h as usize) * 4 {
        return vec![];
    }
    recognize(pixels, w, h).unwrap_or_default()
}

/// What one frame of the file showed against the cue expected there: the
/// finding when it falls short.
fn judge(cue: &Expected, lines: &[(String, [f64; 4])]) -> Option<Value> {
    let read: Vec<String> = lines.iter().flat_map(|(t, _)| tokens(t)).collect();
    let shown = cue
        .words
        .iter()
        .filter(|w| read.iter().any(|r| same_word(w, r)))
        .count();
    let said = lines
        .iter()
        .map(|(t, _)| t.as_str())
        .collect::<Vec<_>>()
        .join(" / ");
    let time = (cue.at * 1000.).round() / 1000.;
    if shown * 2 < cue.words.len() || shown == 0 {
        let message = if said.is_empty() {
            format!(
                "No caption in the file at {time:.2} s: the project shows “{}” there.",
                cue.text
            )
        } else {
            format!(
                "The file at {time:.2} s reads “{said}”, not the caption “{}” the project shows there.",
                cue.text
            )
        };
        return Some(
            json!({"kind": "caption-missing", "rank": "blocking", "message": message,
            "time": time, "expected": cue.text, "read": said}),
        );
    }
    // A line of the caption cut by the frame's edge.
    let cut = lines.iter().any(|(t, b)| {
        tokens(t)
            .iter()
            .any(|r| cue.words.iter().any(|w| same_word(w, r)))
            && (b[0] < 0.005 || b[1] < 0.005 || b[2] > 0.995 || b[3] > 0.995)
    });
    cut.then(|| {
        json!({"kind": "caption-cut-off", "rank": "blocking",
            "message": format!("The caption “{}” runs off the frame in the file at {time:.2} s.", cue.text),
            "time": time, "expected": cue.text, "read": said})
    })
}

/// The lines of text in the written file at `path` (`size` its frame) at
/// each of `times` (seconds into the file); empty where a frame can't be
/// read. Once `cancel` is set the rest are left out.
pub(crate) fn read_frames(
    path: &std::path::Path,
    times: &[f64],
    size: (u32, u32),
    cancel: &std::sync::atomic::AtomicBool,
) -> Vec<Lines> {
    if times.is_empty() || size.0 == 0 || size.1 == 0 {
        return vec![];
    }
    let k = (1280. / f64::from(size.0.max(size.1))).min(1.);
    let even = |v: u32| (((f64::from(v) * k) / 2.).round().max(8.) as u32) * 2;
    let (w, h) = (even(size.0), even(size.1));
    let Ok(mut renderer) = pm_render::Renderer::headless() else {
        return vec![];
    };
    times
        .iter()
        .take_while(|_| !cancel.load(std::sync::atomic::Ordering::Acquire))
        .map(|&at| {
            let time = pm_protocol::common::Ticks::saturating_from_i128(
                (at * pm_protocol::common::TICKS_PER_SECOND as f64).round() as i128,
            );
            renderer
                .source_rgba8_export(
                    path,
                    time,
                    pm_protocol::common::Size::new(w, h),
                    pm_protocol::snapshot::SourceFit::Stretch,
                    None,
                    false,
                )
                .ok()
                .map(|pixels| {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read(&pixels, w, h)))
                        .unwrap_or_default()
                })
                .unwrap_or_default()
        })
        .collect()
}

/// Reads the cues back from the written file at `path` (`size` its frame).
/// `None` when there is nothing to check; otherwise the check's result:
/// `ok`, how many cues were read back and seen, and the findings.
pub fn check(path: &std::path::Path, cues: &[Expected], size: (u32, u32)) -> Option<Value> {
    if cues.is_empty() || size.0 == 0 || size.1 == 0 {
        return None;
    }
    // Recognition needs no more than about 1280 px on the long side.
    let k = (1280. / f64::from(size.0.max(size.1))).min(1.);
    let even = |v: u32| (((f64::from(v) * k) / 2.).round().max(8.) as u32) * 2;
    let (w, h) = (even(size.0), even(size.1));
    let mut renderer = pm_render::Renderer::headless().ok()?;
    let mut findings = vec![];
    let mut seen = 0;
    for cue in cues {
        let time = pm_protocol::common::Ticks::saturating_from_i128(
            (cue.at * pm_protocol::common::TICKS_PER_SECOND as f64).round() as i128,
        );
        let pixels = renderer
            .source_rgba8_export(
                path,
                time,
                pm_protocol::common::Size::new(w, h),
                pm_protocol::snapshot::SourceFit::Stretch,
                None,
                false,
            )
            .ok()?;
        let lines = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read(&pixels, w, h)))
            .unwrap_or_default();
        match judge(cue, &lines) {
            Some(finding) => findings.push(finding),
            None => seen += 1,
        }
    }
    Some(
        json!({"ok": findings.is_empty(), "checked": cues.len(), "seen": seen, "findings": findings}),
    )
}

/// The note the person (and the agent) is told with the file when captions
/// that should show are missing from it.
pub fn note(result: &Value) -> Option<String> {
    let findings = result["findings"].as_array()?;
    let first = findings.first()?;
    Some(format!(
        "Captions read back from the file: {} of {} cues are missing or cut off. {}",
        findings.len(),
        result["checked"],
        first["message"].as_str().unwrap_or_default()
    ))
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
