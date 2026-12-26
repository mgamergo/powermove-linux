//! Linux seam for viewer comment voice/screen recording.
//! Viewer comment pins, ink annotations, file/image attachments, replies and
//! agent resolution work natively on Linux; live AVFoundation voice-over
//! recording is unavailable and reports that truthfully.

use std::path::PathBuf;

pub const LONGEST: f64 = 300.;

#[cfg(debug_assertions)]
pub(crate) fn silent() -> bool {
    std::env::var_os("PM_SILENT_RECORDING").is_some()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shot {
    pub window: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub position: f64,
    pub zoom: f64,
    pub center: [f64; 2],
}

#[derive(Clone, Debug, PartialEq)]
pub struct Take {
    pub path: PathBuf,
    pub seconds: f64,
    pub cues: String,
}

pub struct Recorder {
    pub levels: Vec<f32>,
}

impl Recorder {
    pub fn seconds(&self) -> f64 {
        0.
    }

    pub fn tick(&mut self, _shot: Option<Shot>, _view: View) -> bool {
        false
    }

    pub fn ink(&mut self, _position: f64) {}

    pub fn finish(self, _to: PathBuf) -> impl FnOnce() -> Result<Take, String> + Send + 'static {
        move || Err("Voice-over comment recording isn’t available on Linux yet.".into())
    }
}
