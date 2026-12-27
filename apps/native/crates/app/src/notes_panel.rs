//! Window ▸ Panels ▸ Notes (S104) over pm-services `surface_backing::projects`
//! `Notes`: the project's direction notes (`notes`, v1's field), in a native
//! multiline editor. Typing saves 250 ms after the last keystroke and at once
//! when the editor loses focus or the project changes; a write lands only
//! while the project still holds what the editor last saw, and, as in v1, it
//! is not an Undo step (`DirectWrite`).
use gpui::{prelude::*, *};
use pm_kernel::{Call, Caller, KernelHandle, Reply, Request};
use pm_services::surface_backing::{
    Session,
    projects::{NOTES_DEBOUNCE_MS, NoteWrite, Notes, NotesHost},
};
#[cfg(target_os = "macos")]
use pm_shell::text::{TextEvent, TextField, TextKind};
#[cfg(target_os = "linux")]
use pm_shell::text_input::{TextEvent, TextInputKind, TextInputView as TextField};
use std::time::{Duration, Instant};

/// The small host surface the Notes panel needs. The macOS session controller
/// and the Linux editor both implement it; the reducer and save path are shared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotesFlushOutcome {
    Clean,
    Failed,
    TimedOut,
}

pub(crate) trait NotesPanelController: Sized + 'static {
    fn notes_kernel(&self) -> KernelHandle;
    fn notes_published(&self) -> Option<std::sync::Arc<pm_kernel::Published>>;
    fn notes_tokens(&self) -> pm_design::Tokens;
    fn notes_state(&mut self) -> &mut State;

    fn notes_write_active(&mut self) -> bool {
        let notes = &self.notes_state().notes;
        notes
            .current
            .as_ref()
            .is_some_and(|session| notes.write_active(session))
    }

    fn notes_can_release(&mut self) -> bool {
        let notes = &self.notes_state().notes;
        notes
            .current
            .as_ref()
            .is_none_or(|session| notes.can_release(session))
    }

    fn notes_write_busy(&mut self) -> bool {
        let notes = &self.notes_state().notes;
        notes
            .current
            .as_ref()
            .is_some_and(|session| notes.write_busy(session))
    }

    fn notes_write_failed(&mut self) -> bool {
        let notes = &self.notes_state().notes;
        notes
            .current
            .as_ref()
            .is_some_and(|session| notes.write_failed(session))
    }

    /// Force the debounce and invoke `then` only after the kernel write is
    /// acknowledged. A negative acknowledgement is an outcome, never a silent
    /// close/save of stale project data.
    fn finish_notes_then(
        &mut self,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, NotesFlushOutcome, &mut Context<Self>) + 'static,
    ) -> bool {
        if !self.notes_write_active() {
            return false;
        }
        let already_failed = self.notes_write_failed() && !self.notes_write_busy();
        if !already_failed {
            self.flush_notes(true, cx);
        }
        cx.spawn(async move |this, cx| {
            let deadline = Instant::now() + Duration::from_secs(5);
            let outcome = loop {
                if already_failed {
                    break NotesFlushOutcome::Failed;
                }
                let state = match this.update(cx, |v, cx| {
                    if v.notes_write_failed() && !v.notes_write_busy() {
                        Some(NotesFlushOutcome::Failed)
                    } else {
                        v.flush_notes(true, cx);
                        if v.notes_write_active() {
                            None
                        } else if v.notes_can_release() {
                            Some(NotesFlushOutcome::Clean)
                        } else {
                            Some(NotesFlushOutcome::Failed)
                        }
                    }
                }) {
                    Ok(state) => state,
                    Err(_) => return,
                };
                if let Some(outcome) = state {
                    break outcome;
                }
                if Instant::now() >= deadline {
                    break NotesFlushOutcome::TimedOut;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(25))
                    .await;
            };
            let _ = this.update(cx, |v, cx| then(v, outcome, cx));
        })
        .detach();
        true
    }

    /// Writes the draft when it is due (or now, with `force`), on a worker.
    fn flush_notes(&mut self, force: bool, cx: &mut Context<Self>) {
        let Some(current) = self.notes_state().notes.current.clone() else {
            return;
        };
        let write = match self.notes_state().notes.flush(&current, now_ms(), force) {
            Ok(Some(write)) => write,
            _ => return,
        };
        let kernel = self.notes_kernel();
        let task = write.clone();
        let work = cx.background_spawn(async move { Kernel(&kernel).persist(&task) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |v, cx| {
                // Only a failure shows; the text stays in the editor to retry.
                let state = v.notes_state();
                state.status = match state.notes.settle(&write, result) {
                    Ok(()) => String::new(),
                    Err(e) => e.diagnostic().to_string(),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn notes_typed(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(current) = self.notes_state().notes.current.clone() else {
            return;
        };
        if self
            .notes_state()
            .notes
            .input(&current, text, now_ms())
            .is_err()
        {
            return;
        }
        let timer = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(NOTES_DEBOUNCE_MS))
                .await;
            let _ = this.update(cx, |v, cx| v.flush_notes(false, cx));
        });
        self.notes_state().timer = Some(timer);
    }
}

#[cfg(any(
    target_os = "macos",
    target_os = "linux"
))]
impl NotesPanelController for crate::session::Controller {
    fn notes_kernel(&self) -> KernelHandle {
        self.kernel.clone()
    }

    fn notes_published(&self) -> Option<std::sync::Arc<pm_kernel::Published>> {
        self.published.clone()
    }

    fn notes_tokens(&self) -> pm_design::Tokens {
        self.host.borrow().tokens.clone()
    }

    fn notes_state(&mut self) -> &mut State {
        &mut self.notes
    }
}

#[derive(Default)]
pub struct State {
    field: Option<Entity<TextField>>,
    _events: Option<Subscription>,
    notes: Notes,
    /// The project revision the editor last observed.
    seen: Option<(Session, u64)>,
    timer: Option<Task<()>>,
    /// The last write's failure, if any.
    pub status: String,
}

/// The `notes` the published project holds.
pub fn published_notes(p: &pm_kernel::Published) -> String {
    p.snapshot
        .root()
        .and_then(|root| root.get("notes"))
        .and_then(|n| match n.kind() {
            pm_model::NodeKind::String(s) => Some(s.to_string_lossy()),
            _ => None,
        })
        .unwrap_or_default()
}
fn session(p: &pm_kernel::Published) -> Session {
    Session {
        project: p.project.clone(),
        incarnation: p.snapshot.doc_id,
    }
}
/// The kernel write: held to the document and to the text the editor saw.
pub struct Kernel<'a>(pub &'a KernelHandle);
impl NotesHost for Kernel<'_> {
    fn persist(&mut self, write: &NoteWrite) -> pm_services::Result<()> {
        let failed = |why: &str| {
            pm_services::ServiceError::message(pm_services::ServiceErrorCode::Unavailable, why)
        };
        let p = self
            .0
            .published(&write.session.project)
            .filter(|p| p.snapshot.doc_id == write.session.incarnation)
            .ok_or_else(|| failed("The project closed before its notes were saved."))?;
        if published_notes(&p) != write.expected {
            return Err(failed("The notes changed elsewhere. Your text is kept."));
        }
        let call = Call::DirectWrite {
            ops: vec![pm_model::ops::Op::Leaf(pm_model::patch::Patch::set(
                vec!["notes".into()],
                pm_model::Value::from(write.text.as_str()),
            ))],
        };
        match self
            .0
            .call(
                &write.session.project,
                Request::new(Caller::native(), call).with_document(write.session.incarnation),
            )
            .wait()
        {
            Some(Ok(ack)) => match ack.reply {
                Reply::Throw(e) => Err(failed(&e.to_string())),
                _ => Ok(()),
            },
            Some(Err(e)) => Err(failed(&e.to_string())),
            None => Err(failed("The project closed before its notes were saved.")),
        }
    }
}
use pm_kernel::locks::now_ms;

pub(crate) fn panel<H: NotesPanelController>(
    v: &mut H,
    id: &str,
    bounds: pm_shell::layout::Rect,
    window: &mut Window,
    cx: &mut Context<H>,
) -> Option<AnyElement> {
    (id == "notes").then(|| render(v, bounds, window, cx))
}

#[cfg(target_os = "linux")]
fn draft_matches_field(field: &TextField, shown: &str) -> bool {
    field.editing_text() == shown
}

#[cfg(target_os = "macos")]
fn draft_matches_field(field: &TextField, shown: &str) -> bool {
    field.value() == shown
}

fn render<H: NotesPanelController>(
    v: &mut H,
    bounds: pm_shell::layout::Rect,
    window: &mut Window,
    cx: &mut Context<H>,
) -> AnyElement {
    #[cfg(target_os = "linux")]
    let _ = window;
    let t = v.notes_tokens();
    let Some(p) = v.notes_published() else {
        return pm_shell::kit::empty_state(
            &t,
            "doc.text",
            "No Notes",
            "Open a project to write its notes.",
        )
        .size_full()
        .justify_center()
        .p(px(t.metrics.inset))
        .into_any_element();
    };
    let session = session(&p);
    let text = published_notes(&p);
    let field = match v.notes_state().field.clone() {
        Some(field) => field,
        None => {
            let tokens = t.clone();
            #[cfg(target_os = "macos")]
            let field = cx.new(|cx| {
                let mut field = TextField::new(
                    TextKind::Multiline,
                    "Project notes",
                    &text,
                    tokens,
                    window,
                    cx,
                );
                field.set_placeholder(
                    "Direction notes — saved with this project as its creative brief.",
                );
                field.set_fill(true);
                field
            });
            #[cfg(target_os = "linux")]
            let field = cx.new(|cx| {
                let mut field = TextField::with_kind(
                    TextInputKind::Multiline,
                    "Project notes",
                    text.clone(),
                    tokens,
                    cx,
                );
                field.set_placeholder(
                    "Direction notes — saved with this project as its creative brief.",
                );
                field.set_fill(false);
                field.set_line_bounds(4, 12);
                field
            });
            let events = cx.subscribe(&field, |v, _, event: &TextEvent, cx| match event {
                TextEvent::Changed(text) => v.notes_typed(text.clone(), cx),
                TextEvent::Committed(text) => {
                    v.notes_typed(text.clone(), cx);
                    v.flush_notes(true, cx);
                }
                _ => {}
            });
            v.notes_state()._events = Some(events);
            v.notes_state().field = Some(field.clone());
            field
        }
    };
    // A new document: the old one's pending text is written first, then the
    // editor shows the new project's notes.
    if v.notes_state().notes.current.as_ref() != Some(&session) {
        v.flush_notes(true, cx);
        v.notes_state().notes.attach(session.clone(), text.clone());
        v.notes_state().seen = None;
        field.update(cx, |f, cx| f.set_value(&text, cx));
    }
    if v.notes_state().seen.as_ref() != Some(&(session.clone(), p.revision())) {
        v.notes_state().seen = Some((session.clone(), p.revision()));
        let _ = v.notes_state().notes.observe(&session, text);
        if let Some(draft) = v.notes_state().notes.draft(&session) {
            let shown = draft.text.clone();
            field.update(cx, |f, cx| {
                if !draft_matches_field(f, &shown) {
                    f.set_value(&shown, cx);
                }
            });
        }
    }
    let (c, m, ty) = (&t.colors, &t.metrics, &t.typography);
    let editor = div()
        .flex_1()
        .min_h_0()
        .when(cfg!(target_os = "linux"), |d| {
            d.p(px(t.space.md))
                .rounded(px(m.control_radius))
                .bg(rgb(c.field))
                .border_1()
                .border_color(rgb(c.hairline))
        })
        .child(field);
    div()
        .id("notes")
        .flex()
        .flex_col()
        .w_full()
        .h(px((bounds.h - m.header).max(0.)))
        .p(px(m.inset))
        .gap(px(t.space.xs))
        .child(editor)
        .when(!v.notes_state().status.is_empty(), |d| {
            d.child(
                div()
                    .flex_none()
                    .min_h(px(ty.minimum * 1.4))
                    .text_size(px(ty.minimum))
                    .text_color(rgb(c.muted))
                    .child(v.notes_state().status.clone()),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{Kernel, NotesFlushOutcome, NotesPanelController, published_notes};
    use gpui::AppContext;
    use pm_kernel::session::{ShellCall, ShellReply};
    use pm_kernel::{KernelActor, KernelConfig, OpenSource, persistence::DiskFormat};
    use pm_services::surface_backing::{
        Session,
        projects::{NoteWrite, NotesHost},
    };

    fn actor(profile: &std::path::Path) -> KernelActor {
        let actor = KernelActor::spawn(KernelConfig::default());
        let attached = actor
            .handle()
            .shell(ShellCall::AttachLibrary {
                profile: profile.into(),
                format: DiskFormat::V1_2,
                electron_profile: None,
            })
            .wait();
        assert!(matches!(attached, Some(Ok(ShellReply::Library(_)))));
        let project = pm_model::json::parse(
            r##"{"id":"doc-1","name":"Synthetic","compId":"c","w":640,"h":360,"fps":30,"dur":10,"bg":"#000000","assets":{},"comps":{},"layers":[]}"##,
        )
        .unwrap();
        actor
            .handle()
            .open("synthetic", OpenSource::Untitled(project))
            .wait()
            .unwrap()
            .unwrap();
        actor
    }

    struct Harness {
        kernel: pm_kernel::KernelHandle,
        published: Option<std::sync::Arc<pm_kernel::Published>>,
        state: super::State,
    }

    impl NotesPanelController for Harness {
        fn notes_kernel(&self) -> pm_kernel::KernelHandle {
            self.kernel.clone()
        }

        fn notes_published(&self) -> Option<std::sync::Arc<pm_kernel::Published>> {
            self.published.clone()
        }

        fn notes_tokens(&self) -> pm_design::Tokens {
            pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default())
        }

        fn notes_state(&mut self) -> &mut super::State {
            &mut self.state
        }
    }

    #[test]
    fn a_failed_notes_write_still_blocks_release() {
        let session = Session {
            project: "synthetic".into(),
            incarnation: 1,
        };
        let mut reducer = pm_services::surface_backing::projects::Notes::default();
        reducer.attach(session.clone(), String::new());
        reducer.input(&session, "unsaved".into(), 0).unwrap();
        let write = reducer.flush(&session, 0, true).unwrap().unwrap();
        let failure = pm_services::ServiceError::message(
            pm_services::ServiceErrorCode::Unavailable,
            "synthetic failure",
        );
        assert!(reducer.settle(&write, Err(failure)).is_err());
        assert!(reducer.write_active(&session));
        assert!(reducer.write_failed(&session));
        assert!(!reducer.write_busy(&session));
        assert!(!reducer.can_release(&session));
    }

    #[gpui::test]
    fn lifecycle_flush_waits_for_the_kernel_acknowledgement(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let profile = tempfile::tempdir().unwrap();
        let actor = actor(profile.path());
        let kernel = actor.handle();
        let published = kernel.published("synthetic").unwrap();
        let harness = cx.new(|_| Harness {
            kernel: kernel.clone(),
            published: Some(published.clone()),
            state: super::State::default(),
        });
        let outcomes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = outcomes.clone();
        cx.update(|cx| {
            harness.update(cx, |harness, cx| {
                let session = Session {
                    project: "synthetic".into(),
                    incarnation: published.snapshot.doc_id,
                };
                harness
                    .state
                    .notes
                    .attach(session, published_notes(&published));
                let session = harness.state.notes.current.clone().unwrap();
                harness
                    .state
                    .notes
                    .input(&session, "Lifecycle notes".into(), 0)
                    .unwrap();
                assert!(harness.finish_notes_then(cx, move |_, outcome, _| {
                    seen.lock().unwrap().push(outcome);
                }));
            });
        });
        for _ in 0..200 {
            cx.run_until_parked();
            if !outcomes.lock().unwrap().is_empty() {
                break;
            }
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(25));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            outcomes.lock().unwrap().as_slice(),
            &[NotesFlushOutcome::Clean]
        );
        let published = kernel.published("synthetic").unwrap();
        assert_eq!(published_notes(&published), "Lifecycle notes");
        actor.shutdown();
    }

    #[test]
    fn notes_write_round_trips_through_the_kernel_without_undo() {
        let profile = tempfile::tempdir().unwrap();
        let actor = actor(profile.path());
        let kernel = actor.handle();
        let published = kernel.published("synthetic").unwrap();
        let mut reducer = pm_services::surface_backing::projects::Notes::default();
        let ticket_session = Session {
            project: "ticket".into(),
            incarnation: 1,
        };
        reducer.attach(ticket_session.clone(), String::new());
        reducer.input(&ticket_session, "x".into(), 0).unwrap();
        let ticket = reducer
            .flush(&ticket_session, 0, true)
            .unwrap()
            .unwrap()
            .ticket;
        let write = NoteWrite {
            ticket,
            session: Session {
                project: "synthetic".into(),
                incarnation: published.snapshot.doc_id,
            },
            expected: String::new(),
            text: "Warm grade, slow push-in.".into(),
        };
        Kernel(&kernel).persist(&write).unwrap();
        let published = kernel.published("synthetic").unwrap();
        assert_eq!(published_notes(&published), "Warm grade, slow push-in.");
        assert!(Kernel(&kernel).persist(&write).is_err());
        actor.shutdown();
    }
}
