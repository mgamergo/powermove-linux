//! Linux compile-closure pro-media state. Generation is intentionally
//! unimplemented until M3; state needed by project/session logic is kept.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub enum Event {
    Renditions,
    Other,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Preferences {
    background: bool,
}

impl Preferences {
    pub(crate) fn background(&self) -> bool {
        self.background
    }

    /// Still-image duration preference. The compile closure has no Settings
    /// media page yet, so it keeps the product default of "to composition end".
    pub fn still(&self) -> Option<f64> {
        None
    }
}

pub struct ProMedia {
    profile: PathBuf,
    objects: PathBuf,
    pub event_receiver: async_channel::Receiver<Event>,
    #[allow(dead_code)]
    activity: Arc<AtomicBool>,
}

impl ProMedia {
    pub fn new(profile: PathBuf, objects: PathBuf, activity: Arc<AtomicBool>) -> Self {
        let (_sender, event_receiver) = async_channel::unbounded();
        Self {
            profile,
            objects,
            event_receiver,
            activity,
        }
    }
    pub fn objects(&self) -> &Path {
        &self.objects
    }
    pub fn profile(&self) -> &Path {
        &self.profile
    }
    pub(crate) fn refresh_usage(&self) {}
    pub(crate) fn preferences(&self) -> Preferences {
        Preferences::default()
    }
    pub(crate) fn preview_pause_message(&self, _project: &str) -> Option<String> {
        None
    }
    pub fn unimplemented_generation() -> &'static str {
        "Pro media generation is not implemented in this Linux build yet"
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaPassDone;
impl gpui::Global for MediaPassDone {}

impl crate::session::Controller {
    /// Protected-folder scanning is outside the compile closure. Keeping the
    /// refresh hook explicit preserves the session event shape without
    /// pretending folders were scanned.
    pub(crate) fn refresh_waiting_folders(&mut self, _cx: &mut gpui::Context<Self>) {
        self.waiting_folders.clear();
    }

    /// Rendition generation is capability-gated off in this closure. The
    /// event hook is real but has no generation work to apply yet.
    pub(crate) fn pro_media_changed(&mut self, _renditions: bool, _cx: &mut gpui::Context<Self>) {}
}
