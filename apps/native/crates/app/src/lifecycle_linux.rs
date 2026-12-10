//! Linux compile-closure lifecycle implementation for the real controller.
//! Close decisions use GPUI's window prompt and the kernel close seam; no
//! AppKit object enters this path.
use crate::session::Controller;
use gpui::Context;

/// What opening a project in a window does (one project per window).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenPlan {
    Here,
    AfterClose,
    Refuse,
}

pub fn open_plan(has_project: bool, opening: bool, closing: bool) -> OpenPlan {
    if closing {
        OpenPlan::Refuse
    } else if has_project || opening {
        OpenPlan::AfterClose
    } else {
        OpenPlan::Here
    }
}

/// The compile shell has no coordinated application quit yet. It therefore
/// never reports one in progress; close-window behavior itself is real.
pub(crate) fn quitting(_cx: &gpui::App) -> bool {
    false
}

pub(crate) fn reason(
    reply: Option<Result<pm_kernel::session::ShellReply, pm_kernel::KernelFailure>>,
) -> String {
    match reply {
        Some(Err(error)) => error.to_string(),
        Some(Ok(pm_kernel::session::ShellReply::Closed {
            recovery_copy: Some(_),
            ..
        })) => "the file couldn’t be written, so a recovered copy is in the library".into(),
        _ => "the project library didn’t answer".into(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    Close,
    Window,
    Project,
    Quit,
}

impl Controller {
    /// Asks before discarding a dirty project, then closes through the same
    /// kernel shell close call the Linux editor uses. The Save answer uses the controller's kernel save before closing.
    pub fn request_close(&mut self, intent: Intent, cx: &mut Context<Self>) {
        if self.close_pending {
            return;
        }
        let Some(session) = self.session.clone() else {
            return;
        };
        let dirty = self.published.as_ref().is_some_and(|p| p.dirty);
        let handle = cx.windows().into_iter().next();
        if !dirty {
            self.close_pending = true;
            self.close_after_answer(session, intent, false, handle, cx);
            return;
        }
        let Some(handle) = handle else {
            self.message = "Close needs a window for its save question".into();
            cx.notify();
            return;
        };
        let answer = handle.update(cx, |_, window, cx| {
            window.prompt(
                gpui::PromptLevel::Warning,
                "Save changes before closing?",
                Some("Your changes are kept in the project only if you save them."),
                &["Save", "Don't Save", "Cancel"],
                cx,
            )
        });
        let Ok(answer) = answer else {
            self.message = "The close question could not open".into();
            cx.notify();
            return;
        };
        self.close_pending = true;
        cx.spawn(async move |this, cx| {
            let answer = answer.await.ok();
            let _ = this.update(cx, |controller, cx| {
                controller.close_pending = false;
                match answer {
                    Some(1) => {
                        controller.close_pending = true;
                        controller.close_after_answer(session, intent, true, Some(handle), cx);
                    }
                    Some(0) => match controller.compile_save() {
                        Ok(()) => {
                            controller.close_pending = true;
                            controller.close_after_answer(session, intent, false, Some(handle), cx);
                        }
                        Err(error) => controller.message = error,
                    },
                    _ => {
                        controller.message = "Close cancelled".into();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn close_after_answer(
        &mut self,
        session: pm_kernel::session::SessionHandle,
        intent: Intent,
        discard: bool,
        window_handle: Option<gpui::AnyWindowHandle>,
        cx: &mut Context<Self>,
    ) {
        let kernel = self.kernel.clone();
        cx.spawn(async move |this, cx| {
            let result = crate::linux::project::close(&kernel, session, discard, None).await;
            let _ = this.update(cx, |controller, cx| {
                controller.close_pending = false;
                match result {
                    Ok(crate::linux::project::CloseOutcome::Closed) => {
                        controller.session = None;
                        if let Some(viewer) = controller.viewer.take() {
                            let _ = viewer.retire();
                        }
                        controller.refresh_compile_publication();
                        controller.message = match intent {
                            Intent::Quit => "Closed for quit".into(),
                            _ => "Closed".into(),
                        };
                        if !matches!(intent, Intent::Quit)
                            && let Some(handle) = window_handle
                        {
                            let _ = handle.update(cx, |_, window, _| window.remove_window());
                        }
                    }
                    Ok(crate::linux::project::CloseOutcome::Mismatch) => {
                        controller.message = "The project changed while it closed".into();
                    }
                    Err(error) => {
                        controller.message = error.to_string();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Controller {
    /// Region picking is macOS-only in the current shell; on Linux there is
    /// never a region pick owned by the controller to end.
    pub(crate) fn end_region_pick(&self) {}

    /// Cancels this window's pending close and any replacement queued behind
    /// it. Coordinated application quit state is outside the Linux compile
    /// closure, so there is no quit to cancel here.
    pub fn cancel_close(&mut self, cx: &mut Context<Self>) {
        if let Some(next) = self.replace_with.take() {
            self.dispose_pending(next, cx);
        }
        self.close_pending = false;
        self.closing_note = None;
        self.close_operation.take();
        self.mcp.bind_window(self.window_key, self.session.clone());
        self.mcp
            .closing
            .store(false, std::sync::atomic::Ordering::Release);
        cx.notify();
    }

    /// Commits an open text edit, then runs `then`. This is the same gizmo
    /// commit/wait shape as the product path, without any AppKit dependency.
    pub(crate) fn finish_edits_then(
        &mut self,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) -> bool {
        let Some(gizmos) = self.builtins.gizmos.clone() else {
            return false;
        };
        if !gizmos.update(cx, |g, cx| g.finish_text(true, cx)) {
            return false;
        }
        let kernel = self.kernel.clone();
        let project = self.session.as_ref().map(|s| s.project.clone());
        cx.spawn(async move |this, cx| {
            for _ in 0..60 {
                let open = project
                    .as_ref()
                    .and_then(|p| kernel.published(p))
                    .is_some_and(|p| p.entry.is_some());
                let editing = this
                    .update(cx, |v, cx| {
                        v.builtins
                            .gizmos
                            .as_ref()
                            .is_some_and(|g| g.read(cx).text_open().is_some())
                    })
                    .unwrap_or(false);
                if !open && !editing {
                    break;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(50))
                    .await;
            }
            let _ = this.update(cx, |v, cx| then(v, cx));
        })
        .detach();
        true
    }

    /// Completes a close through the kernel. Full multi-window quit
    /// coordination is outside the compile closure; this path is the same
    /// project close and never discards recovery data.
    pub fn complete_close(&mut self, intent: Intent, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let kernel = self.kernel.clone();
        cx.spawn(async move |this, cx| {
            let result = crate::linux::project::close(&kernel, session, false, None).await;
            let _ = this.update(cx, |controller, cx| {
                match result {
                    Ok(crate::linux::project::CloseOutcome::Closed) => {
                        controller.session = None;
                        if let Some(viewer) = controller.viewer.take() {
                            let _ = viewer.retire();
                        }
                        controller.refresh_compile_publication();
                        controller.message = match intent {
                            Intent::Quit => "Closed for quit".into(),
                            _ => "Closed".into(),
                        };
                    }
                    Ok(crate::linux::project::CloseOutcome::Mismatch) => {
                        controller.message = "The project changed while it closed".into();
                    }
                    Err(error) => controller.message = error.to_string(),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
