//! History, appearance and poster data for the macOS Settings form.

/// Settings follows the user's appearance and accessibility preferences.
pub(crate) fn base_tokens(editor: &pm_design::Tokens) -> pm_design::Tokens {
    pm_design::Tokens::new(editor.scheme, editor.accessibility)
}

/// Where the toolbar's back and forward go: the sections visited, in order.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct History {
    pages: Vec<String>,
    at: usize,
    /// The section back or forward asked for, which arriving does not record.
    going: Option<String>,
}
impl History {
    /// The page shows `id`.
    pub fn visit(&mut self, id: &str) {
        if self.going.as_deref() == Some(id) {
            self.going = None;
            return;
        }
        self.going = None;
        if self.pages.get(self.at).map(String::as_str) == Some(id) {
            return;
        }
        if !self.pages.is_empty() {
            self.pages.truncate(self.at + 1);
        }
        self.pages.push(id.to_owned());
        self.at = self.pages.len() - 1;
    }
    pub fn back(&mut self) -> Option<String> {
        self.at = self.at.checked_sub(1)?;
        self.going = self.pages.get(self.at).cloned();
        self.going.clone()
    }
    pub fn forward(&mut self) -> Option<String> {
        if self.at + 1 >= self.pages.len() {
            return None;
        }
        self.at += 1;
        self.going = self.pages.get(self.at).cloned();
        self.going.clone()
    }
    /// The section showing.
    pub fn current(&self) -> Option<String> {
        self.pages.get(self.at).cloned()
    }
    #[cfg(test)]
    pub fn can(&self) -> (bool, bool) {
        (self.at > 0, self.at + 1 < self.pages.len())
    }
}

/// Settings › Project's poster: the first of `candidates` that exists, keyed
/// by its modification time. Reads the file system: call it off the main
/// thread when it can be (`FactsIo`).
pub(crate) struct PosterIo {
    pub(crate) candidates: [std::path::PathBuf; 2],
    pub(crate) id: String,
}
impl PosterIo {
    pub(crate) fn resolve(self) -> Option<String> {
        let id = self.id;
        self.candidates
            .into_iter()
            .find(|f| f.exists())
            .map(|file| {
                // Its key names the file it shows: a picture written since is a
                // new key, never the cached one.
                let stamp = std::fs::metadata(&file)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_millis());
                let key = format!("settings/poster/{id}/{stamp}");
                crate::media_thumbs::register(&key, file);
                key
            })
    }
}
