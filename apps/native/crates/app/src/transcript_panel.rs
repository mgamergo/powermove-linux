//! Window ▸ Panels ▸ Transcript: what the open composition's clips say, in
//! playback order. Words a cut took out stay in place, struck through (from
//! the cut records, see pm-mcp `cut_review`). Click a word to move the
//! playhead there; Shift-click selects a passage, which Cut removes (one
//! Undo step) or Change… hands to the Agent as context. Search shows the
//! paragraphs that say it. Transcripts come from the media's transcript
//! (made on import and cached with the media), read off the main thread.
use crate::session::Controller;
use gpui::{prelude::*, *};
#[cfg(target_os = "linux")]
use pm_shell::text_input::{TextEvent, TextInputKind, TextInputView as SearchField};
#[cfg(not(target_os = "linux"))]
use pm_shell::text::{TextEvent, TextField as SearchField, TextKind};
use pm_transcribe::pipeline::Word;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

/// Clip trims select words by midpoint, even for zero-duration transcript marks.
struct Words {
    words: Vec<Word>,
    ordered: bool,
}

fn midpoint(w: &Word) -> f64 {
    (w.start + w.end) / 2.
}

impl Words {
    fn new(words: Vec<Word>) -> Self {
        let ordered = words.windows(2).all(|w| midpoint(&w[0]) <= midpoint(&w[1]));
        Self { words, ordered }
    }

    fn within(&self, start: f64, end: f64) -> impl Iterator<Item = &Word> {
        let mut slice = self.words.as_slice();
        if self.ordered {
            slice = &slice[slice.partition_point(|w| midpoint(w) < start)..];
            slice = &slice[..slice.partition_point(|w| midpoint(w) < end)];
        }
        slice
            .iter()
            .filter(move |w| start <= midpoint(w) && midpoint(w) < end)
    }
}

enum Heard {
    Loading,
    Ready(Arc<Words>),
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Sources {
    document: u64,
    revision: u64,
    catalog: u64,
}

impl Sources {
    fn same_media(self, other: Self) -> bool {
        self.document == other.document && self.catalog == other.catalog
    }
}

/// One word in playback order. `cut`: the cut that took it out (struck).
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub text: String,
    pub time: f64,
    pub end: f64,
    pub layer: String,
    pub cut: Option<String>,
}

#[derive(Default)]
pub struct State {
    heard: HashMap<PathBuf, Heard>,
    /// Asset → file, as last read from the open project.
    files: BTreeMap<String, PathBuf>,
    sources: Option<Sources>,
    cache: Option<Arc<Vec<Item>>>,
    /// Selected words (indices into the rows), first and last.
    anchor: Option<usize>,
    selection: Option<(usize, usize)>,
    search: Option<(Entity<SearchField>, Subscription)>,
    query: String,
    status: String,
}

impl State {
    fn plan(&mut self, sources: Sources, files: BTreeMap<String, PathBuf>) -> Vec<PathBuf> {
        if self.sources.is_none_or(|old| !old.same_media(sources)) {
            // The file watcher can report new bytes at an unchanged path.
            self.heard.clear();
            self.selection = None;
            self.anchor = None;
        }
        self.sources = Some(sources);
        self.files = files;
        self.cache = None;
        let active: HashSet<_> = self.files.values().collect();
        self.heard.retain(|path, _| active.contains(path));
        let mut jobs = Vec::new();
        for path in self.files.values() {
            if !self.heard.contains_key(path) {
                self.heard.insert(path.clone(), Heard::Loading);
                jobs.push(path.clone());
            }
        }
        jobs
    }

    fn finish(&mut self, sources: Sources, path: PathBuf, result: Heard) -> bool {
        if !self
            .sources
            .is_some_and(|current| current.same_media(sources))
            || !matches!(self.heard.get(&path), Some(Heard::Loading))
        {
            return false;
        }
        self.heard.insert(path, result);
        self.cache = None;
        true
    }
}

fn num(v: &Value, fallback: f64) -> f64 {
    let v = if v.is_object() { &v["v"] } else { v };
    v.as_f64().unwrap_or(fallback)
}

/// The composition's words in playback order: each video or audio clip's
/// part of its media's words, at composition time, and the words each cut
/// took out at its join, struck. A linked pair's words are listed once.
fn rows(doc: &Value, heard: &HashMap<String, Arc<Words>>) -> Vec<Item> {
    let mut out = vec![];
    let mut seen = HashSet::new();
    for l in doc["layers"].as_array().into_iter().flatten() {
        if !matches!(l["type"].as_str(), Some("video" | "audio")) {
            continue;
        }
        let Some(asset) = l["d"]["asset"].as_str() else {
            continue;
        };
        let Some(words) = heard.get(asset) else {
            continue;
        };
        let rate = if l["type"] == "video" {
            num(&l["d"]["speed"], 1.)
        } else {
            1.
        };
        if rate <= 0.
            || l["d"]["sourceTime"]["kf"]
                .as_array()
                .is_some_and(|k| !k.is_empty())
        {
            continue;
        }
        let trim = num(&l["d"]["trim"], 0.);
        let from = l["from"].as_f64().unwrap_or(0.);
        let dur = l["dur"].as_f64().unwrap_or(0.);
        let until = trim + dur * rate;
        for w in words.within(trim, until) {
            if !seen.insert((asset, (w.start * 1000.).round() as i64)) {
                continue;
            }
            out.push(Item {
                text: w.text.trim().to_owned(),
                time: from + (w.start.max(trim) - trim) / rate,
                end: from + (w.end.min(until) - trim) / rate,
                layer: l["id"].as_str().unwrap_or_default().to_owned(),
                cut: None,
            });
        }
    }
    for cut in pm_mcp::cut_review::list(doc) {
        let Some(words) = cut["mediaId"].as_str().and_then(|a| heard.get(a)) else {
            continue;
        };
        let (a, b) = (num(&cut["source"][0], 0.), num(&cut["source"][1], 0.));
        let at = cut["time"].as_f64().unwrap_or(0.);
        for (k, word) in words.within(a, b).filter(|w| midpoint(w) > a).enumerate() {
            out.push(Item {
                text: word.text.trim().to_owned(),
                // Just before what follows the join.
                time: at - 1e-3 + k as f64 * 1e-6,
                end: at,
                layer: cut["layerId"].as_str().unwrap_or_default().to_owned(),
                cut: cut["id"].as_str().map(str::to_owned),
            });
        }
    }
    out.retain(|w| !w.text.is_empty());
    out.sort_by(|x, y| x.time.total_cmp(&y.time));
    out
}

/// Paragraphs: a new one after a sentence ends past 12 words, or after a
/// pause of a second or more. Index ranges into `items`.
pub fn paragraphs(items: &[Item]) -> Vec<std::ops::Range<usize>> {
    let mut out = vec![];
    let mut start = 0;
    for i in 1..items.len() {
        let prev = &items[i - 1];
        let sentence = prev.text.ends_with(['.', '?', '!']) && i - start >= 12;
        let pause = items[i].cut.is_none() && prev.cut.is_none() && items[i].time - prev.end >= 1.;
        if sentence || pause || i - start >= 60 {
            out.push(start..i);
            start = i;
        }
    }
    if start < items.len() {
        out.push(start..items.len());
    }
    out
}

/// A cut can span struck words, but all kept words must share one clip.
fn selected_range(items: &[Item], (a, b): (usize, usize)) -> Option<(&str, [f64; 2], String)> {
    let mut kept = items.get(a..=b)?.iter().filter(|w| w.cut.is_none());
    let first = kept.next()?;
    let mut words = first.text.clone();
    let mut end = first.end;
    for word in kept {
        if word.layer != first.layer {
            return None;
        }
        words.push(' ');
        words.push_str(&word.text);
        end = word.end;
    }
    Some((&first.layer, [first.time, end], words))
}

fn timecode(t: f64) -> String {
    let t = t.max(0.);
    format!("{}:{:05.2}", (t / 60.).floor() as u64, t % 60.)
}

fn open_comp(root: &pm_model::Node) -> &pm_model::Node {
    let id = root
        .get("compId")
        .and_then(pm_model::Node::as_str)
        .filter(|id| !id.is_empty());
    pm_kernel::model::comp_node(root, id).unwrap_or(root)
}

/// Cut joins read only layers and frame rate. Older files may keep either
/// field at the root, where realizing the open composition would leave it.
fn transcript_doc(root: &pm_model::Node) -> Option<Value> {
    let comp = open_comp(root);
    let mut doc = Value::Object(Default::default());
    for field in ["layers", "fps"] {
        if let Some(node) = comp.get(field).or_else(|| root.get(field)) {
            doc[field] = pm_model::json::to_serde(node).ok()?;
        }
    }
    Some(doc)
}

impl Controller {
    fn transcript_sources(&self) -> Result<Sources, &'static str> {
        let p = self.published.as_ref().ok_or("No project is open.")?;
        let inputs = crate::media_refresh::Inputs::published(p);
        if !self.media_refresh.catalog_ready(&inputs) {
            return Err(if self.media_refresh.catalog_failed(&inputs) {
                "Couldn’t read the project’s media."
            } else {
                "Locating the clips’ media…"
            });
        }
        Ok(Sources {
            document: p.snapshot.doc_id,
            revision: p.revision(),
            catalog: self.media_refresh.observation_epoch(),
        })
    }

    /// The media worker has already resolved the original files. Never read
    /// the filesystem, hash media or materialize embedded bytes during layout.
    fn load_transcripts(&mut self, sources: Sources, cx: &mut Context<Self>) {
        if self.transcript.sources == Some(sources) {
            return;
        }
        let Some(p) = &self.published else { return };
        let Some(root) = p.snapshot.root() else {
            return;
        };
        let comp = open_comp(root);
        let comp = if comp.get("layers").is_some() {
            comp
        } else {
            root
        };
        let files = pm_kernel::model::layers_of(comp)
            .filter(|l| {
                matches!(
                    l.get("type").and_then(pm_model::Node::as_str),
                    Some("video" | "audio")
                )
            })
            .filter_map(|l| l.get("d")?.get("asset")?.as_str())
            .filter(|id| {
                !p.media.is_proxy_only(id)
                    && !pm_builtins::delivery::embedded_proxy(&p.snapshot, id)
            })
            .filter_map(|id| Some((id.to_owned(), self.media_base.originals.get(id)?.clone())))
            .collect();
        for path in self.transcript.plan(sources, files) {
            let request = crate::transcription::Request {
                path: path.clone(),
                start: None,
                end: None,
                language: None,
                word_timestamps: true,
                // A person opened the panel: ahead of the import queue.
                background: None,
            };
            let work = cx.background_spawn(async move {
                let cancel = Arc::new(AtomicBool::new(false));
                // The media's cached transcript (made on import), or made
                // now ahead of the import queue.
                let result = match crate::transcripts::get() {
                    Some(cache) => cache.transcribe(request, cancel, |_| {}),
                    None => crate::transcription::transcribe(request, cancel, |_| {}),
                };
                match result {
                    Ok(t) => Heard::Ready(Arc::new(Words::new(
                        t.segments.into_iter().flat_map(|s| s.words).collect(),
                    ))),
                    Err(e) => Heard::Failed(e.to_string()),
                }
            });
            cx.spawn(async move |this, cx| {
                let result = work.await;
                let _ = this.update(cx, |v, cx| {
                    if v.transcript.finish(sources, path, result) {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }
    fn transcript_rows(&mut self, sources: Option<Sources>) -> Arc<Vec<Item>> {
        let Some(p) = self.published.clone() else {
            return Arc::default();
        };
        if sources.is_none() || self.transcript.sources != sources {
            return Arc::default();
        }
        if let Some(rows) = &self.transcript.cache {
            return rows.clone();
        }
        let heard: HashMap<_, _> = self
            .transcript
            .files
            .iter()
            .filter_map(|(asset, path)| match self.transcript.heard.get(path) {
                Some(Heard::Ready(w)) => Some((asset.clone(), w.clone())),
                _ => None,
            })
            .collect();
        let rows = Arc::new(
            p.snapshot
                .root()
                .and_then(transcript_doc)
                .map(|doc| rows(&doc, &heard))
                .unwrap_or_default(),
        );
        if self
            .transcript
            .selection
            .is_some_and(|(_, b)| b >= rows.len())
        {
            self.transcript.selection = None;
            self.transcript.anchor = None;
        }
        self.transcript.cache = Some(rows.clone());
        rows
    }
    fn transcript_click(&mut self, index: usize, extend: bool, cx: &mut Context<Self>) {
        let rows = self.transcript_rows(self.transcript_sources().ok());
        let Some(word) = rows.get(index) else { return };
        match (extend, self.transcript.anchor) {
            (true, Some(anchor)) => {
                self.transcript.selection = Some((anchor.min(index), anchor.max(index)));
            }
            _ => {
                self.transcript.anchor = Some(index);
                self.transcript.selection = Some((index, index));
                if let Some(id) = &word.cut {
                    // A struck word opens its cut: the playhead at the join.
                    self.cut_action(&json!({"type":"cutOpen","id":id}), cx);
                } else {
                    self.seek(word.time);
                }
            }
        }
        self.transcript.status.clear();
        cx.notify();
    }
    /// Cut: the selected words of one clip go, as a person's own cut (kept,
    /// so it never waits for review). One Undo step, "Cut Words".
    fn transcript_cut(&mut self, cx: &mut Context<Self>) {
        let rows = self.transcript_rows(self.transcript_sources().ok());
        let (Some(sel), Some(p), Some(session)) = (
            self.transcript.selection,
            self.published.clone(),
            self.session.as_ref(),
        ) else {
            return;
        };
        let Some((layer, range, words)) = selected_range(&rows, sel) else {
            self.transcript.status = "Select words of one clip to cut them.".into();
            cx.notify();
            return;
        };
        // The words either side stay whole: no cut edge falls inside them.
        let around: Vec<Value> = rows
            .iter()
            .enumerate()
            .filter(|(i, w)| w.cut.is_none() && w.layer == layer && !(sel.0..=sel.1).contains(i))
            .map(|(_, w)| json!([w.text, w.time, w.end]))
            .collect();
        let args = json!({"operation":"cut","layerId":layer,
            "ranges": [range],
            "notes":[{"kind":"other","reason":"Cut in the Transcript panel","words":words,"kept":true}],
            "words": around});
        let project = session.project.clone();
        let kernel = self.kernel.clone();
        let work = cx.background_spawn(async move {
            let body = crate::cut_review::plan(&p, &project, &args)?;
            let call = pm_kernel::Call::Transact {
                label: Some("Cut Words".into()),
                expected_revision: Some(p.revision()),
                body,
            };
            match kernel
                .call(&project, pm_kernel::Request::new(pm_kernel::Caller::native(), call))
                .wait()
            {
                Some(Ok(ack)) if !matches!(ack.reply, pm_kernel::Reply::Throw(_)) => Ok(()),
                Some(Ok(ack)) => match ack.reply {
                    pm_kernel::Reply::Throw(e) => Err(e.to_string()),
                    _ => unreachable!(),
                },
                _ => Err("The words couldn’t be cut.".to_owned()),
            }
        });
        self.transcript.selection = None;
        self.transcript.anchor = None;
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |v, cx| {
                if let Err(e) = result {
                    v.transcript.status = e;
                }
                cx.notify();
            });
        })
        .detach();
    }
    /// Change…: the passage goes to the Agent's composer as context.
    fn transcript_ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.transcript_rows(self.transcript_sources().ok());
        let Some((a, b)) = self.transcript.selection else {
            return;
        };
        let Some(passage) = rows.get(a..=b) else {
            return;
        };
        let text = agent_context(passage);
        self.show_builtin("agent", window, cx);
        let Some(runtime) = self.builtins.runtime.clone() else { return };
        let work = cx.background_spawn(async move {
            let mut result = runtime.draft_agent_context(&text);
            for _ in 0..30 {
                if result.is_ok() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
                result = runtime.draft_agent_context(&text);
            }
            result
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |v, cx| {
                if let Some(view) = v.builtins.views.get("agent").cloned() {
                    view.update(cx, |view, cx| view.focus_when_ready("agent-composer-text", cx));
                }
                if let Err(e) = result {
                    v.transcript.status = e;
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// What the Agent is handed for a selected passage: where it is and what it
/// says, struck words marked as already cut.
pub fn agent_context(words: &[Item]) -> String {
    let (Some(first), Some(last)) = (words.first(), words.last()) else {
        return String::new();
    };
    let said = words
        .iter()
        .map(|w| if w.cut.is_some() { format!("~~{}~~", w.text) } else { w.text.clone() })
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "Change this passage ({} to {} in the composition): “{said}”\n",
        timecode(first.time),
        timecode(last.end)
    )
}

pub fn panel(
    v: &mut Controller,
    id: &str,
    bounds: pm_shell::layout::Rect,
    window: &mut Window,
    cx: &mut Context<Controller>,
) -> Option<AnyElement> {
    (id == "transcript").then(|| render(v, bounds, window, cx))
}

fn render(
    v: &mut Controller,
    bounds: pm_shell::layout::Rect,
    window: &mut Window,
    cx: &mut Context<Controller>,
) -> AnyElement {
    let t = v.host.borrow().tokens.clone();
    let (c, m, ty) = (&t.colors, &t.metrics, &t.typography);
    let height = (bounds.h - m.header).max(0.);
    if v.published.is_none() {
        return pm_shell::view::empty_state(&t, "No Transcript", "Open a project to read what its clips say.")
            .size_full()
            .into_any_element();
    }
    let sources = v.transcript_sources();
    if let Ok(sources) = sources {
        v.load_transcripts(sources, cx);
    }
    let rows = v.transcript_rows(sources.ok());
    let loading = v
        .transcript
        .heard
        .values()
        .any(|h| matches!(h, Heard::Loading));
    let failed = v.transcript.heard.values().find_map(|h| match h {
        Heard::Failed(e) => Some(e.clone()),
        _ => None,
    });
    let search = v
        .transcript
        .search
        .get_or_insert_with(|| {
            let field = cx.new(|cx| {
                #[cfg(target_os = "linux")]
                {
                    let mut f = SearchField::with_kind(
                        TextInputKind::DenseText,
                        "Search transcript",
                        String::new(),
                        t.clone(),
                        cx,
                    );
                    f.set_placeholder("Search transcript");
                    f.set_fill(false);
                    f
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let mut f = SearchField::new(
                        TextKind::Primary,
                        "Search transcript",
                        "",
                        t.clone(),
                        window,
                        cx,
                    );
                    f.set_placeholder("Search transcript");
                    f.set_bare(true);
                    f
                }
            });
            let events = cx.subscribe(&field, |v, _, event: &TextEvent, cx| match event {
                TextEvent::Changed(q) | TextEvent::Committed(q) => {
                    v.transcript.query = q.clone();
                    cx.notify();
                }
                TextEvent::Cancelled => {
                    v.transcript.query.clear();
                    if let Some((f, _)) = &v.transcript.search {
                        f.update(cx, |f, cx| f.set_value("", cx));
                    }
                    cx.notify();
                }
                _ => {}
            });
            (field, events)
        })
        .0
        .clone();
    let query = v.transcript.query.trim().to_lowercase();
    let selection = v.transcript.selection.filter(|&(_, end)| end < rows.len());
    let now = v.time();
    let wash = rgba(c.text << 8 | (t.translucency.selected * 255.).round() as u32);
    let mut list = div()
        .id("transcript-words")
        .role(Role::List)
        .aria_label("Transcript")
        .flex()
        .flex_col()
        .gap(px(m.gap))
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px(m.inset))
        .py(px(m.gap))
        .text_size(px(ty.reading));
    let mut shown = 0;
    for range in paragraphs(&rows) {
        let said = || rows[range.clone()].iter().map(|w| w.text.to_lowercase()).collect::<Vec<_>>().join(" ");
        if !query.is_empty() && !said().contains(&query) {
            continue;
        }
        shown += 1;
        let mut words = div().flex().flex_wrap().gap_x(px(t.space.sm)).min_w_0();
        for i in range.clone() {
            let w = &rows[i];
            let selected = selection.is_some_and(|(a, b)| (a..=b).contains(&i));
            let found = !query.is_empty() && w.text.to_lowercase().contains(&query);
            let spoken = w.cut.is_none() && now >= w.time && now < w.end;
            let mut word = div()
                .id(("transcript-word", i))
                .role(Role::Button)
                .aria_label(if w.cut.is_some() {
                    format!("{}, cut", w.text)
                } else {
                    w.text.clone()
                })
                .rounded(px(m.inner_radius))
                .text_color(rgb(if w.cut.is_some() { c.muted } else { c.text }))
                .child(w.text.clone())
                .on_click(cx.listener(move |v, e: &ClickEvent, _, cx| {
                    v.transcript_click(i, e.modifiers().shift, cx)
                }));
            if w.cut.is_some() {
                word = word.line_through();
                let cut = w.cut.clone().unwrap_or_default();
                word = word.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |v, e: &MouseDownEvent, _, _| {
                        let entries = [
                            pm_shell::MenuEntry::item("Hear Before", format!("cutBefore:{cut}")),
                            pm_shell::MenuEntry::item("Restore Cut", format!("cutRestore:{cut}")),
                        ];
                        v.host.borrow().context_menu(&entries, f32::from(e.position.x), f32::from(e.position.y));
                    }),
                );
            }
            if selected || found {
                word = word.bg(wash);
            }
            if spoken {
                word = word.font_weight(FontWeight::SEMIBOLD);
            }
            words = words.child(word);
        }
        let start = rows[range.start].time;
        list = list.child(
            div()
                .flex()
                .gap(px(m.gap))
                .child(
                    div()
                        .flex_none()
                        .w(px(48.))
                        .text_size(px(ty.minimum))
                        .text_color(rgb(c.muted))
                        .child(timecode(start)),
                )
                .child(words.flex_1()),
        );
    }
    let empty = if rows.is_empty() {
        Some((
            "textformat",
            "No Transcript",
            if let Err(message) = sources {
                message.to_owned()
            } else if loading {
                "Reading the clips’ speech…".to_owned()
            } else if let Some(e) = failed {
                e
            } else {
                "No speech in this composition’s clips.".to_owned()
            },
            !loading && sources.is_ok(),
            false,
        ))
    } else if shown == 0 {
        Some((
            "magnifyingglass",
            "No Matching Words",
            "No words match your search.".to_owned(),
            false,
            true,
        ))
    } else {
        None
    };
    let hover = c.hover;
    let has_selection = selection.is_some();
    // A struck word selected alone: its cut, heard and put back from here.
    let open_cut = selection
        .filter(|(a, b)| a == b)
        .and_then(|(a, _)| rows.get(a))
        .and_then(|w| w.cut.clone());
    let button = |id: &'static str, label: &'static str, enabled: bool| {
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .aria_disabled(!enabled)
            .flex_none()
            .h(px(m.control))
            .px(px(t.space.lg))
            .flex()
            .items_center()
            .justify_center()
            .whitespace_nowrap()
            .rounded(px(m.control_radius))
            .bg(rgb(if enabled { c.raised } else { c.fill }))
            .border_1()
            .border_color(rgb(if enabled { c.separator } else { c.hairline }))
            .when(enabled, |d| {
                d.cursor_pointer().hover_style(move |s| s.bg(rgb(hover)))
            })
            .when(!enabled, |d| d.opacity(0.55))
            .text_size(px(ty.label))
            .font_weight(FontWeight(ty.medium_weight))
            .text_color(rgb(if enabled { c.text } else { c.muted }))
            .child(label)
    };
    let show_footer = empty.is_none();
    if let Some((icon, title, message, offer_import, offer_clear)) = empty {
        list = list
            .items_center()
            .justify_center()
            .child(
                pm_shell::kit::empty_state(&t, icon, title, &message)
                    .w_full()
                    .justify_center()
                    .p(px(m.inset))
                    .when(offer_import, |d| {
                        d.child(
                            button("transcript-import", "Import Media…", true)
                                .mt(px(t.space.sm))
                                .on_click(cx.listener(|v, _, _, _| {
                                    v.host.borrow().send_command("importMedia", vec![]);
                                })),
                        )
                    })
                    .when(offer_clear, |d| {
                        d.child(
                            button("transcript-clear-search", "Clear Search", true)
                                .mt(px(t.space.sm))
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.transcript.query.clear();
                                    if let Some((f, _)) = &v.transcript.search {
                                        f.update(cx, |f, cx| f.set_value("", cx));
                                    }
                                    cx.notify();
                                })),
                        )
                    }),
            );
    }
    let mut footer = div()
        .flex()
        .items_center()
        .gap(px(t.space.md))
        .px(px(m.inset))
        .pb(px(m.inset))
        .pt(px(t.space.sm));
    footer = match open_cut {
        Some(cut) => {
            let play = |side: &'static str, cut: String| {
                move |v: &mut Controller, _: &ClickEvent, _: &mut Window, cx: &mut Context<Controller>| {
                    v.cut_action(&json!({"type":"cutPlay","side":side,"id":cut}), cx)
                }
            };
            let restore = cut.clone();
            footer
                .child(button("transcript-before", "Before", has_selection).on_click(cx.listener(play("before", cut.clone()))))
                .child(button("transcript-after", "After", has_selection).on_click(cx.listener(play("after", cut))))
                .child(button("transcript-restore", "Restore", has_selection).on_click(cx.listener(move |v, _, _, cx| {
                    v.cut_action(&json!({"type":"cutRestore","id":restore}), cx);
                    v.transcript.selection = None;
                    v.transcript.anchor = None;
                })))
        }
        None => footer
            .child(button("transcript-cut", "Cut", has_selection).on_click(cx.listener(|v, _, _, cx| v.transcript_cut(cx))))
            .child(
                button("transcript-ask", "Change…", has_selection)
                    .on_click(cx.listener(|v, _, window, cx| v.transcript_ask(window, cx))),
            ),
    };
    let footer = footer
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(ty.minimum))
                .text_color(rgb(c.muted))
                .child(v.transcript.status.clone()),
        );
    div()
        .flex()
        .flex_col()
        .w_full()
        .h(px(height))
        .child(
            div().mx(px(m.inset)).mt(px(m.inset)).child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(t.space.sm))
                    .h(px(m.control))
                    .px(px(t.space.md))
                    .rounded(px(m.control_radius))
                    .bg(rgb(c.field))
                    .border_1()
                    .border_color(rgb(c.hairline))
                    .child(pm_shell::symbol::symbol(
                        "magnifyingglass",
                        m.symbol_inline,
                        pm_shell::symbol::Weight::Medium,
                        c.muted,
                        window,
                    ))
                    .child(div().flex_1().min_w(px(0.)).h_full().child(search)),
            ),
        )
        .child(list)
        .when(show_footer, |d| d.child(footer))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{
        BTreeMap, HashMap, Heard, Sources, State, Value, Word, Words, agent_context, paragraphs,
        rows, selected_range,
    };
    use std::sync::Arc;

    fn heard() -> HashMap<String, Arc<Words>> {
        let words = vec![
            ("So".into(), 1.0, 1.2),
            ("um".into(), 1.3, 1.6),
            ("today".into(), 1.7, 2.1),
            ("we".into(), 3.5, 3.7),
            ("go".into(), 3.8, 4.0),
        ];
        let words = words
            .into_iter()
            .map(|(text, start, end)| Word {
                text,
                start,
                end,
                confidence: None,
            })
            .collect();
        HashMap::from([("a".to_owned(), Arc::new(Words::new(words)))])
    }
    /// The clip after a filler cut: the filler struck at its join, the rest
    /// at composition time, in order.
    fn doc() -> Value {
        serde_json::from_str(
            r#"{"layers":[
            {"id":"v1","type":"video","from":0.0,"dur":0.3,"d":{"asset":"a","trim":{"v":1.0},"speed":{"v":1.0}}},
            {"id":"v2","type":"video","from":0.3,"dur":3.0,"d":{"asset":"a","trim":{"v":1.65},"speed":{"v":1.0}},
             "cuts":[{"id":"cut_1","edge":"in","kind":"filler","length":0.35,"source":[1.3,1.65]}]},
            {"id":"s1","type":"audio","from":0.0,"dur":0.3,"d":{"asset":"a","trim":{"v":1.0}}}
            ]}"#,
        )
        .unwrap()
    }

    #[test]
    fn transcript_uses_open_layers_and_inherits_root_frame_rate() {
        let root = pm_model::Node::parse_bytes(
            br#"{
            "compId":"nested","fps":24,"assets":{"x":{}},
            "layers":[{"id":"old"}],"comps":{"nested":{"layers":[{"id":"clip"}]}}
        }"#,
            1,
        )
        .unwrap();
        let selected = super::transcript_doc(&root).unwrap();
        assert_eq!(
            selected,
            serde_json::json!({"fps":24,"layers":[{"id":"clip"}]})
        );
        assert!(selected_range(&[], (0, 0)).is_none());
    }

    #[test]
    fn midpoint_trims_keep_zero_length_marks_and_handle_unordered_words() {
        for times in [[0., 1., 1., 2., 3.], [3., 1., 2., 1., 0.]] {
            let words = Words::new(
                times
                    .map(|time| Word {
                        text: time.to_string(),
                        start: time,
                        end: time,
                        confidence: None,
                    })
                    .into(),
            );
            let actual: Vec<_> = words.within(1., 2.).map(|w| w.start).collect();
            assert_eq!(actual, [1., 1.]);
            assert_eq!(words.within(2., 1.).count(), 0);
        }
    }

    #[test]
    fn linked_tracks_share_a_read_and_replaced_files_reject_late_results() {
        let mut state = State::default();
        let source = Sources {
            document: 1,
            revision: 1,
            catalog: 1,
        };
        let mut files = BTreeMap::from([("v".into(), "clip".into()), ("a".into(), "clip".into())]);
        assert_eq!(state.plan(source, files.clone()).len(), 1);
        let edit = Sources {
            revision: 2,
            ..source
        };
        assert!(state.plan(edit, files.clone()).is_empty());
        let replaced = Sources { catalog: 2, ..edit };
        assert_eq!(state.plan(replaced, files.clone()).len(), 1);
        let finished = || Heard::Ready(heard()["a"].clone());
        assert!(!state.finish(source, "clip".into(), finished()));
        assert!(state.finish(replaced, "clip".into(), finished()));
        files.insert("a".into(), "second".into());
        assert_eq!(
            state
                .plan(
                    Sources {
                        revision: 3,
                        ..replaced
                    },
                    files
                )
                .len(),
            1
        );
        assert_eq!(state.files["a"], std::path::Path::new("second"));
    }

    #[test]
    fn words_play_in_order_with_cut_words_struck_at_their_join() {
        let items = rows(&doc(), &heard());
        let said: Vec<(&str, bool)> = items.iter().map(|w| (w.text.as_str(), w.cut.is_some())).collect();
        assert_eq!(
            said,
            vec![("So", false), ("um", true), ("today", false), ("we", false), ("go", false)]
        );
        assert!((items[2].time - 0.35).abs() < 1e-9, "{items:?}");
        assert_eq!(items[1].cut.as_deref(), Some("cut_1"));
    }

    #[test]
    fn a_selection_cuts_the_kept_words_of_one_clip_and_tells_the_agent_the_passage() {
        let items = rows(&doc(), &heard());
        let (layer, range, words) = selected_range(&items, (2, 4)).unwrap();
        assert_eq!(layer, "v2");
        assert_eq!(words, "today we go");
        assert!(
            (range[0] - 0.35).abs() < 1e-9 && (range[1] - 2.65).abs() < 1e-9,
            "{range:?}"
        );
        // So (v1) and today (v2) are two clips.
        assert!(selected_range(&items, (0, 2)).is_none());
        let context = agent_context(&items[0..3]);
        assert_eq!(context, "Change this passage (0:00.00 to 0:00.75 in the composition): “So ~~um~~ today”\n");
    }

    #[test]
    fn paragraphs_break_at_long_pauses() {
        let items = rows(&doc(), &heard());
        let ranges = paragraphs(&items);
        assert_eq!(ranges, vec![0..3, 3..5]);
    }
}
