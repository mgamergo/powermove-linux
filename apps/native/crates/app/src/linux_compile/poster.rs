//! Poster/last-frame state in the Linux compile closure. Storage layout is the
//! product layout; engine-backed poster generation remains outside the closure.
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct StillWatch {
    pub shown: Option<((u64, i64), std::time::Instant)>,
    pub watching: bool,
    pub writing: bool,
    pub stored: Option<std::time::Instant>,
}

impl StillWatch {
    pub(crate) fn saw(&mut self, revision: u64, time: i64, now: std::time::Instant) -> bool {
        let shown = (revision, time);
        if self.shown.is_some_and(|(was, _)| was == shown) {
            return false;
        }
        self.shown = Some((shown, now));
        !std::mem::replace(&mut self.watching, true)
    }

    pub(crate) fn held(&self, now: std::time::Instant) -> std::time::Duration {
        self.shown.map_or(Default::default(), |(_, at)| now - at)
    }
}

fn stem(id: &str) -> String {
    id.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn files(dir: &Path, id: &str) -> (PathBuf, PathBuf) {
    let stem = stem(id);
    (
        dir.join(format!("{stem}.png")),
        dir.join(format!("{stem}.stamp")),
    )
}

fn last_frame_files(profile: &Path, id: &str) -> (PathBuf, PathBuf) {
    files(&profile.join("caches").join("last-frames"), id)
}

pub(crate) fn opening_poster(profile: &Path, id: &str) -> Option<PathBuf> {
    [
        last_frame_files(profile, id).0,
        files(&profile.join("caches").join("thumbnails"), id).0,
    ]
    .into_iter()
    .find(|poster| poster.is_file())
}

pub(crate) fn decode(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let file = std::fs::File::open(path).ok()?;
    let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut data = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut data).ok()?;
    data.truncate(info.buffer_size());
    Some((info.width, info.height, data))
}

pub(crate) fn forget_last_frame(profile: &Path, id: &str) {
    let (image, stamp) = last_frame_files(profile, id);
    let _ = std::fs::remove_file(image);
    let _ = std::fs::remove_file(stamp);
}

pub(crate) fn forget_all(profile: &Path, id: &str) {
    let (image, stamp) = files(&profile.join("caches").join("thumbnails"), id);
    let _ = std::fs::remove_file(image);
    let _ = std::fs::remove_file(stamp);
    forget_last_frame(profile, id);
}
