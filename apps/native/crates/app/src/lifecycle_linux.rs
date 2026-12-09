//! Linux compile-closure lifecycle implementation for the real controller.
//! Close decisions use GPUI's window prompt and the kernel close seam; no
//! AppKit object enters this path.
use crate::session::Controller;
use gpui::Context;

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
