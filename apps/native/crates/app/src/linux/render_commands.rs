//! View › Render Selection, Keep Rendered and Delete Rendered Frames on
//! Linux. These are the shipping editor's commands; unlike the macOS shell
//! they use the process-wide Linux cache installed in `linux::render_cache`.

use super::{Editor, render_cache, render_tasks};
use gpui::Context;
use pm_engine_service::render_cache::Observation;
use std::time::Duration;

/// How long a Render Selection asked during loading waits, once resources
/// have settled, for the viewer to draw the settled composition.
const SETTLED_FRAME_WAIT: Duration = Duration::from_secs(10);
/// What a waiting Render Selection was asked for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Asked {
    doc_id: u64,
    composition: String,
    range: (f64, f64),
}
/// One look at a waiting Render Selection.
#[derive(Debug, PartialEq)]
enum Wait {
    Keep(String),
    Drop,
    Unread,
    Start,
}
const UNREAD: &str =
    "Render Selection could not start: the viewer has not drawn this composition yet";

/// How long the window's resources have been loaded, from their last load.
#[derive(Default)]
struct Settling(Option<std::time::Instant>);
impl Settling {
    fn since(&mut self, pending: bool) -> Option<Duration> {
        if pending {
            self.0 = None;
            return None;
        }
        Some(self.0.get_or_insert_with(std::time::Instant::now).elapsed())
    }
}

fn wait_step(
    asked: &Asked,
    now: Option<&Asked>,
    resources: &pm_engine_service::resources::ResourceSnapshot,
    observed: bool,
    settled_for: Option<Duration>,
) -> Wait {
    let same =
        now.is_some_and(|now| now.doc_id == asked.doc_id && now.composition == asked.composition);
    if !same {
        return Wait::Drop;
    }
    match settled_for {
        None => Wait::Keep(if resources.loading.is_empty() {
            "Render Selection starts once resources have loaded".to_owned()
        } else {
            format!(
                "Render Selection starts once {} has loaded",
                resources.loading[0].1
            )
        }),
        Some(_) if observed => Wait::Start,
        Some(settled) if settled >= SETTLED_FRAME_WAIT => Wait::Unread,
        Some(_) => Wait::Keep("Reading the composition to render".to_owned()),
    }
}

/// `[from, to)` cut to the composition's `[0, duration)`; `None` when no
/// part of it is inside.
pub(crate) fn within_composition(from: f64, to: f64, duration: f64) -> Option<(f64, f64)> {
    let (from, to) = (from.max(0.), to.min(duration));
    (to > from).then_some((from, to))
}

/// The status line after Keep Rendered.
pub(crate) fn keep_message(kept: pm_engine_service::render_cache::Kept) -> String {
    match (kept.changed, kept.already) {
        (0, 0) => "Render the selection first, then keep it".to_owned(),
        (0, n) => format!("Already kept: {n} rendered frames"),
        (n, _) => format!("Kept {n} rendered frames"),
    }
}

impl Editor {
    /// The selected layer's span in the open composition (the part inside
    /// it), or its work area.
    pub(super) fn render_range(&self) -> Option<(f64, f64)> {
        let published = self.published.as_ref()?;
        let root = published.snapshot.root()?;
        let comp = pm_kernel::model::comp_node(root, published.snapshot.open_comp().as_deref())?;
        let number = |node: Option<&pm_model::Node>| node.and_then(|node| node.to_value().as_f64());
        let duration = number(comp.get("dur")).unwrap_or(0.);
        if let Some(id) = self.timeline.selection.layers().first()
            && let Some(layer) = pm_kernel::model::layers_of(comp)
                .find(|layer| layer.get("id").and_then(crate::node_string) == Some(id.as_str()))
        {
            let from = number(layer.get("from")).unwrap_or(0.);
            let dur = number(layer.get("dur")).unwrap_or(0.);
            return within_composition(from, from + dur, duration);
        }
        let work = comp.get("work");
        let from = number(work.and_then(|work| work.at(0))).unwrap_or(0.);
        let to = number(work.and_then(|work| work.at(1))).unwrap_or(duration);
        (to > from).then_some((from, to))
    }

    /// The project, composition and range a Render Selection is asked for now.
    fn render_ask(&self) -> Option<Asked> {
        let range = self.render_range()?;
        let published = self.published.as_ref()?;
        Some(Asked {
            doc_id: published.snapshot.doc_id,
            composition: published.snapshot.render_comp(),
            range,
        })
    }

    /// The open document and composition a cache command may act on.
    fn render_scope(&self) -> Option<(u64, String)> {
        let published = self.published.as_ref()?;
        Some((published.snapshot.doc_id, published.snapshot.render_comp()))
    }

    /// The viewer has drawn a settled frame of what `asked` names, as this
    /// window's document revision and resource pins are now.
    fn render_observed(&self, asked: &Asked) -> bool {
        let Some(published) = self.published.as_ref() else {
            return false;
        };
        let resources = self.resource_feed.current();
        render_cache::disk().observed(Observation {
            doc_id: asked.doc_id,
            revision: published.snapshot.revision,
            comp: &asked.composition,
            definitions: &resources.definitions,
        })
    }

    /// Asked while resources load, a Render Selection waits for them, then
    /// for the viewer's settled frame of that composition, and starts. It is
    /// bound to the project, composition and range it was asked for; showing
    /// another project or composition drops it. Asking again replaces it.
    pub(super) fn render_selection(&mut self, cx: &mut Context<Self>) {
        let Some(asked) = self.render_ask() else {
            self.message("Nothing to render", cx);
            return;
        };
        self.render_wait += 1;
        let wait = self.render_wait;
        let resources = self.resource_feed.current();
        if !resources.pending && self.render_observed(&asked) {
            return self.start_render_selection(asked, cx);
        }
        cx.spawn(async move |this, cx| {
            let mut shown = String::new();
            let mut settling = Settling::default();
            loop {
                let Ok(step) = this.update(cx, |editor, cx| {
                    let resources = editor.resource_feed.current();
                    let since = settling.since(resources.pending);
                    let step = wait_step(
                        &asked,
                        (editor.render_wait == wait)
                            .then(|| editor.render_ask())
                            .flatten()
                            .as_ref(),
                        &resources,
                        editor.render_observed(&asked),
                        since,
                    );
                    let ours = shown.is_empty() || editor.status == shown;
                    match &step {
                        Wait::Keep(text) if ours && editor.status != *text => {
                            editor.message(text.clone(), cx);
                        }
                        Wait::Drop | Wait::Start if editor.status == shown => {
                            editor.message("", cx);
                        }
                        Wait::Unread if ours => {
                            editor.message(UNREAD, cx);
                        }
                        _ => {}
                    }
                    if step == Wait::Start {
                        editor.start_render_selection(asked.clone(), cx);
                    }
                    step
                }) else {
                    return;
                };
                match step {
                    Wait::Keep(text) => shown = text,
                    Wait::Drop | Wait::Unread | Wait::Start => return,
                }
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
            }
        })
        .detach();
    }

    fn start_render_selection(&mut self, asked: Asked, cx: &mut Context<Self>) {
        let (from, to) = asked.range;
        let Some(published) = self
            .published
            .clone()
            .filter(|published| published.snapshot.doc_id == asked.doc_id)
        else {
            return;
        };
        let disk = render_cache::disk();
        let activity = self.viewer_activity.clone();
        let (revision, resources) = (
            published.snapshot.revision,
            self.resource_feed.current().as_ref().clone(),
        );
        let title = published
            .snapshot
            .root()
            .and_then(|root| root.get("name"))
            .and_then(crate::node_string)
            .map_or("Render".to_owned(), |name| format!("Render {name}"));
        // Spawning the child serializes the document: off the main thread.
        let fill = disk.clone();
        let started = cx.background_executor().spawn(async move {
            let executable = std::env::current_exe().map_err(|e| e.to_string())?;
            let of = Observation {
                doc_id: asked.doc_id,
                revision,
                comp: &asked.composition,
                definitions: &resources.definitions,
            };
            let (queued, fill_id) =
                fill.start_fill_of_tracked(of, from, to, &executable, activity, |_session| {})?;
            if queued > 0 {
                render_tasks::follow(fill, published.project.clone(), title, queued, fill_id);
            }
            Ok::<(u64, u64), String>((queued, fill_id))
        });
        cx.spawn(async move |this, cx| {
            let queued = match started.await {
                Ok((0, _)) => Err("Already rendered".to_owned()),
                Ok(started) => Ok(started),
                Err(e) => Err(e),
            };
            let (total, fill_id) = match queued {
                Ok(started) => started,
                Err(message) => {
                    let _ = this.update(cx, |editor, cx| {
                        editor.message(message, cx);
                    });
                    return;
                }
            };
            let mut shown = String::new();
            loop {
                let bars = disk.bars();
                let ours_running = bars.running && bars.fill == fill_id;
                let next = if ours_running {
                    format!("Rendering {} of {total} frames", bars.done.min(total))
                } else {
                    String::new()
                };
                let ours = this
                    .update(cx, |editor, cx| {
                        let ours = shown.is_empty() || editor.status == shown;
                        if ours && editor.status != next {
                            editor.message(next.clone(), cx);
                        }
                        ours
                    })
                    .unwrap_or(false);
                if !ours || !ours_running {
                    return;
                }
                shown = next;
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
            }
        })
        .detach();
    }

    pub(super) fn keep_rendered(&mut self, cx: &mut Context<Self>) {
        let Some((from, to)) = self.render_range() else {
            self.message("Nothing to keep", cx);
            return;
        };
        let Some((doc_id, composition)) = self.render_scope() else {
            self.message("Nothing to keep", cx);
            return;
        };
        let disk = render_cache::disk();
        let done = cx
            .background_executor()
            .spawn(async move { disk.keep_range_for(doc_id, &composition, from, to, true) });
        cx.spawn(async move |this, cx| {
            let message = match done.await {
                Ok(kept) => keep_message(kept),
                Err(e) => format!("Couldn't keep the rendered frames: {e}"),
            };
            let _ = this.update(cx, |editor, cx| {
                editor.message(message, cx);
            });
        })
        .detach();
    }

    pub(super) fn delete_rendered(&mut self, cx: &mut Context<Self>) {
        let Some((doc_id, composition)) = self.render_scope() else {
            self.message("No rendered frames", cx);
            return;
        };
        let pro_media = self.pro_media.clone();
        let done = cx.background_executor().spawn(async move {
            let disk = render_cache::disk();
            let deleted = disk.delete_rendered_for(doc_id, &composition);
            pro_media.refresh_usage();
            deleted
        });
        cx.spawn(async move |this, cx| {
            let message = match done.await {
                Ok(0) => "No rendered frames".to_owned(),
                Ok(n) => format!("Deleted {n} rendered frames"),
                Err(e) => format!("Couldn't delete the rendered frames: {e}"),
            };
            let _ = this.update(cx, |editor, cx| {
                editor.message(message, cx);
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selected_clip_renders_only_inside_the_composition() {
        assert_eq!(within_composition(0., 20., 10.), Some((0., 10.)));
        assert_eq!(within_composition(-2., 4., 10.), Some((0., 4.)));
        assert_eq!(within_composition(12., 15., 10.), None);
        assert_eq!(within_composition(3., 3., 10.), None);
    }

    #[test]
    fn keeping_kept_frames_again_says_so() {
        use pm_engine_service::render_cache::Kept;
        let kept = |changed, already| keep_message(Kept { changed, already });
        assert_eq!(kept(0, 0), "Render the selection first, then keep it");
        assert_eq!(kept(0, 300), "Already kept: 300 rendered frames");
        assert_eq!(kept(12, 288), "Kept 12 rendered frames");
    }

    #[test]
    fn waiting_is_bound_to_the_project_and_composition() {
        let asked = Asked {
            doc_id: 7,
            composition: "main".into(),
            range: (0., 2.),
        };
        let same = asked.clone();
        let resources = pm_engine_service::resources::ResourceSnapshot::default();
        assert_eq!(
            wait_step(&asked, Some(&same), &resources, true, Some(Duration::ZERO)),
            Wait::Start
        );
        assert_eq!(
            wait_step(
                &asked,
                Some(&same),
                &resources,
                false,
                Some(SETTLED_FRAME_WAIT)
            ),
            Wait::Unread
        );
        let other = Asked {
            composition: "other".into(),
            ..asked.clone()
        };
        assert_eq!(
            wait_step(&asked, Some(&other), &resources, true, Some(Duration::ZERO)),
            Wait::Drop
        );
        // The selection may move while the ask waits: the range asked for is
        // still the one rendered.
        let moved_range = Asked {
            range: (1., 2.),
            ..asked.clone()
        };
        assert_eq!(
            wait_step(
                &asked,
                Some(&moved_range),
                &resources,
                true,
                Some(Duration::ZERO)
            ),
            Wait::Start
        );
    }
}
