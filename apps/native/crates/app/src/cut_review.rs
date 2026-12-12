//! Reviewing an agent's cuts (the Agent panel's Review Cuts card and the
//! Transcript panel): open a cut (the playhead jumps to its join), hear it
//! Before (the passage as it was) or After (the join), a second either side,
//! Keep cuts, or Restore one as its own Undo step. Keep and Restore are
//! `edit_video` plans (pm-mcp `cut_review`) written through the kernel;
//! Before plays the restore inside a gesture that is cancelled when the
//! passage ends, so it never reaches history or the saved project.
use crate::session::Controller;
use gpui::{AppContext, Context};
use pm_kernel::{Call, Caller, GestureCall, KernelHandle, Published, Reply, Request, WriteBody};
use pm_protocol::clock::TransportCommand;
use serde_json::{Value, json};

/// How much is heard either side of a join.
pub const AROUND: f64 = 1.0;

/// A Before playing: the gesture that holds the cut restored, and where the
/// playhead goes back to when it ends.
#[derive(Default)]
pub struct Preview {
    pending: Option<std::rc::Rc<()>>,
    gesture: Option<HeldCut>,
    back_to: f64,
    /// Set by the first tick that sees the run going, so a run that
    /// has not started yet is not taken for one that ended.
    started: bool,
}

impl Preview {
    fn accept(&mut self, pending: &std::rc::Rc<()>) -> bool {
        self.pending
            .take_if(|p| std::rc::Rc::ptr_eq(p, pending))
            .is_some()
    }
}

/// A preview may finish opening after a tab is closed or a different cut
/// is chosen. Its temporary restore must also be cancelled in those cases.
struct HeldCut {
    kernel: KernelHandle,
    project: String,
    document: u64,
    gesture: u64,
}
impl Drop for HeldCut {
    fn drop(&mut self) {
        drop(
            self.kernel.call(
                &self.project,
                Request::new(
                    Caller::native(),
                    Call::Gesture(GestureCall::Cancel {
                        gesture: self.gesture,
                    }),
                )
                .with_document(self.document),
            ),
        );
    }
}

/// The open composition as MCP plans edits on it.
pub fn realized(p: &Published) -> Option<Value> {
    let value = p.snapshot.document.to_value()?;
    serde_json::from_str(&pm_model::json::to_canonical_string(
        &pm_model::canonical::realize_project(value),
    ))
    .ok()
}
/// The cut `id` as listed: its join time and length.
pub fn find(p: &Value, id: &str) -> Option<Value> {
    pm_mcp::cut_review::list(p)
        .into_iter()
        .find(|c| c["id"] == id)
}
/// The write for an `edit_video` cut operation (`restore_cut`, `keep_cuts`).
pub fn plan(p: &Published, project: &str, args: &Value) -> Result<WriteBody, String> {
    let doc = realized(p).ok_or("No project is open.")?;
    pm_mcp::video::plan(&doc, project, args, None)
        .map(|plan| plan.body)
        .map_err(|e| e.to_string())
}
fn write(
    kernel: &KernelHandle,
    project: &str,
    published: &Published,
    label: &str,
    body: WriteBody,
) -> Result<(), String> {
    let call = Call::Transact {
        label: Some(label.into()),
        expected_revision: Some(published.revision()),
        body,
    };
    match kernel
        .call(
            project,
            Request::new(Caller::native(), call).with_document(published.snapshot.doc_id),
        )
        .wait()
    {
        Some(Ok(ack)) => match ack.reply {
            Reply::Throw(e) => Err(e.to_string()),
            _ => Ok(()),
        },
        Some(Err(e)) => Err(e.to_string()),
        None => Err("The project closed.".into()),
    }
}
/// Keep `ids` (one Undo step, "Keep Cuts").
pub fn keep(
    kernel: &KernelHandle,
    p: &Published,
    project: &str,
    ids: &[String],
) -> Result<(), String> {
    let body = plan(p, project, &json!({"operation":"keep_cuts","cutIds":ids}))?;
    let label = if ids.len() == 1 {
        "Keep Cut"
    } else {
        "Keep Cuts"
    };
    write(kernel, project, p, label, body)
}
/// Restore `id` (one Undo step, "Restore Cut").
pub fn restore(
    kernel: &KernelHandle,
    p: &Published,
    project: &str,
    id: &str,
) -> Result<(), String> {
    let body = plan(p, project, &json!({"operation":"restore_cut","cutId":id}))?;
    write(kernel, project, p, "Restore Cut", body)
}
/// Opens a gesture holding the cut `id` restored; its id.
fn hold_restored(
    kernel: &KernelHandle,
    p: &Published,
    project: &str,
    id: &str,
) -> Result<u64, String> {
    let body = plan(p, project, &json!({"operation":"restore_cut","cutId":id}))?;
    let call = |call: Call| {
        kernel
            .call(
                project,
                Request::new(Caller::native(), call).with_document(p.snapshot.doc_id),
            )
            .wait()
    };
    let Some(Ok(ack)) = call(Call::Gesture(GestureCall::Begin {
        label: "Before".into(),
    })) else {
        return Err("The project is busy.".into());
    };
    let Reply::Gesture(gesture) = ack.reply else {
        return Err("The project is busy.".into());
    };
    match call(Call::Gesture(GestureCall::Step {
        gesture,
        body,
        replace: true,
    })) {
        Some(Ok(ack)) if !matches!(ack.reply, Reply::Throw(_)) => Ok(gesture),
        _ => {
            call(Call::Gesture(GestureCall::Cancel { gesture }));
            Err("This cut can't be heard as it was.".into())
        }
    }
}

impl Controller {
    /// A Review Cuts action: `{type, id | ids, side}` as the panel sends it.
    pub fn cut_action(&mut self, action: &Value, cx: &mut Context<Self>) {
        let (Some(p), Some(session)) = (self.published.clone(), self.session.as_ref()) else {
            return;
        };
        let project = session.project.clone();
        // During Before the cut itself is absent. Cancel that provisional
        // restore before looking up the next action or planning its write.
        if self.cut_preview.gesture.is_some() {
            self.end_cut_preview();
            let pending = std::rc::Rc::new(());
            self.cut_preview.pending = Some(pending.clone());
            let sync = self.kernel.sync();
            let settled = cx.background_spawn(async move { sync.wait() });
            let action = action.clone();
            cx.spawn(async move |this, cx| {
                if settled.await.is_some() {
                    let _ = this.update(cx, |v, cx| {
                        if v.cut_preview.accept(&pending) {
                            v.refresh(cx);
                            v.cut_action(&action, cx);
                        }
                    });
                }
            })
            .detach();
            return;
        }
        let id = action["id"].as_str().unwrap_or_default().to_owned();
        match action["type"].as_str().unwrap_or_default() {
            "cutOpen" => {
                if let Some(cut) = realized(&p).and_then(|doc| find(&doc, &id)) {
                    self.end_cut_preview();
                    self.seek(cut["time"].as_f64().unwrap_or(0.));
                }
            }
            "cutPlay" => {
                let Some(cut) = realized(&p).and_then(|doc| find(&doc, &id)) else {
                    return;
                };
                let t = cut["time"].as_f64().unwrap_or(0.);
                let len = cut["length"].as_f64().unwrap_or(0.);
                self.end_cut_preview();
                if action["side"] == "before" {
                    let kernel = self.kernel.clone();
                    let pending = std::rc::Rc::new(());
                    self.cut_preview.pending = Some(pending.clone());
                    let held = cx.background_spawn(async move {
                        let gesture = hold_restored(&kernel, &p, &project, &id)?;
                        Ok::<_, String>(HeldCut {
                            kernel,
                            project,
                            gesture,
                            document: p.snapshot.doc_id,
                        })
                    });
                    cx.spawn(async move |this, cx| {
                        let held = held.await;
                        let _ = this.update(cx, |v, cx| {
                            if !v.cut_preview.accept(&pending) {
                                return;
                            }
                            match held {
                                Ok(gesture) => {
                                    // A completed kernel step can reach us before the publication
                                    // listener. Start playback against the restored document.
                                    v.refresh(cx);
                                    if !v.published.as_ref().is_some_and(|p| {
                                        p.snapshot.doc_id == gesture.document
                                            && p.project == gesture.project
                                    }) {
                                        return;
                                    }
                                    v.cut_preview.gesture = Some(gesture);
                                    v.cut_preview.back_to = t;
                                    v.play_passage(t - AROUND, t + len + AROUND);
                                    cx.notify();
                                }
                                Err(e) => {
                                    v.message = e;
                                    cx.notify();
                                }
                            }
                        });
                    })
                    .detach();
                } else {
                    self.play_passage(t - AROUND, t + AROUND);
                }
            }
            "cutKeep" => {
                let ids: Vec<String> = action["ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                if ids.is_empty() {
                    return;
                }
                self.end_cut_preview();
                let kernel = self.kernel.clone();
                let work = cx.background_spawn(async move { keep(&kernel, &p, &project, &ids) });
                self.after_cut_write(work, cx);
            }
            "cutRestore" => {
                self.end_cut_preview();
                let kernel = self.kernel.clone();
                let work = cx.background_spawn(async move { restore(&kernel, &p, &project, &id) });
                self.after_cut_write(work, cx);
            }
            _ => {}
        }
    }
    fn after_cut_write(&mut self, work: gpui::Task<Result<(), String>>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            if let Err(e) = work.await {
                let _ = this.update(cx, |v, cx| {
                    v.message = e;
                    cx.notify();
                });
            }
        })
        .detach();
    }
    /// Each display tick (from `watch_run`): a Before that finished playing
    /// gives the project back as it is.
    pub fn watch_cut_preview(&mut self) {
        if self.cut_preview.gesture.is_none() {
            return;
        }
        if self.running() {
            self.cut_preview.started = true;
        } else if self.cut_preview.started {
            let back = self.cut_preview.back_to;
            self.end_cut_preview();
            self.seek(back);
        }
    }
    /// Cancels a Before's gesture (nothing of it stays).
    pub fn end_cut_preview(&mut self) {
        if self.cut_preview.gesture.is_some() && self.running() {
            self.transport(TransportCommand::Pause);
        }
        self.cut_preview = Preview::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listed_cut_is_found_by_id_with_its_join() {
        let doc: Value = serde_json::from_str(
            r#"{"layers":[{"id":"v2","type":"video","from":2.0,"dur":3.0,"d":{"asset":"a"},
            "cuts":[{"id":"cut_1","edge":"in","kind":"pause","length":1.0,"source":[3.0,4.0]}]}]}"#,
        )
        .unwrap();
        let cut = find(&doc, "cut_1").unwrap();
        assert_eq!(cut["time"], 2.0);
        assert_eq!(cut["layerId"], "v2");
        assert!(find(&doc, "cut_2").is_none());
    }
}
