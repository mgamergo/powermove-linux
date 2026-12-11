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

/// Portable quit coordination for the Linux closure. The coordinator owns no
/// platform object: it asks every registered controller to close, and when
/// the last close succeeds GPUI quits the application.
#[derive(Default)]
struct LinuxQuit {
    quitting: bool,
}
impl gpui::Global for LinuxQuit {}

#[cfg(test)]
static QUIT_REQUESTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub(crate) fn quitting(cx: &gpui::App) -> bool {
    cx.try_global::<LinuxQuit>()
        .is_some_and(|quit| quit.quitting)
}

#[cfg(test)]
pub(crate) fn quit_requests() -> usize {
    QUIT_REQUESTS.load(std::sync::atomic::Ordering::Acquire)
}

fn cancel_quit(cx: &mut gpui::App) {
    if cx.has_global::<LinuxQuit>() {
        cx.global_mut::<LinuxQuit>().quitting = false;
    }
    pm_shell::session::set_quitting(false);
}

/// Starts an application quit through every open controller's ordinary close
/// path. Dirty projects still ask their own save question; a cancellation or
/// close failure cancels the quit.
pub(crate) fn begin_quit(cx: &mut gpui::App) {
    cx.default_global::<LinuxQuit>().quitting = true;
    pm_shell::session::set_quitting(true);
    reconcile_quit(cx);
}

/// Reconciles an in-progress quit with the controllers present now: any
/// project that finished opening after the quit began closes through the same
/// path, and the quit completes once nothing owns or is closing a project.
/// Controllers already closing (or answering their close prompt) are left to
/// the close they are in.
pub(crate) fn reconcile_quit(cx: &mut gpui::App) {
    if !quitting(cx) {
        return;
    }
    for controller in crate::entry::editors(cx) {
        let _ = controller.update(cx, |controller, cx| {
            if controller.session.is_some() && !controller.close_pending {
                controller.request_close(Intent::Quit, cx);
            }
        });
    }
    finish_quit_if_closed(cx);
}

/// Quits once no registered controller still owns or is closing a project.
fn finish_quit_if_closed(cx: &mut gpui::App) {
    if !quitting(cx) {
        return;
    }
    let open = crate::entry::editors(cx).into_iter().any(|controller| {
        let controller = controller.read(cx);
        controller.session.is_some() || controller.close_pending || controller.opening
    });
    if open {
        return;
    }
    cancel_quit(cx);
    #[cfg(test)]
    QUIT_REQUESTS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    cx.quit();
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

fn close_project_blocking(
    kernel: &pm_kernel::KernelHandle,
    session: pm_kernel::session::SessionHandle,
    discard: bool,
) -> anyhow::Result<crate::linux::project::CloseOutcome> {
    let call = if discard {
        pm_kernel::session::ShellCall::DiscardClose(session)
    } else {
        pm_kernel::session::ShellCall::Close(session)
    };
    match kernel
        .shell(call)
        .wait()
        .ok_or_else(|| anyhow::anyhow!("The project service stopped"))??
    {
        pm_kernel::session::ShellReply::Closed { .. } => {
            Ok(crate::linux::project::CloseOutcome::Closed)
        }
        _ => anyhow::bail!("The project did not close"),
    }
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
        let handle = self.host.borrow().window_handle();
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
                        Err(error) => {
                            controller.message = error;
                            controller.cancel_close(cx);
                        }
                    },
                    _ => {
                        controller.message = "Close cancelled".into();
                        controller.cancel_close(cx);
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
        let closing = cx
            .background_executor()
            .spawn(async move { close_project_blocking(&kernel, session, discard) });
        cx.spawn(async move |this, cx| {
            let result = closing.await;
            let _ = this.update(cx, |controller, cx| {
                controller.close_pending = false;
                match result {
                    Ok(crate::linux::project::CloseOutcome::Closed) => {
                        controller.session = None;
                        controller.media_refresh.stop_watching();
                        if let Some(viewer) = controller.viewer.take() {
                            let _ = viewer.retire();
                        }
                        controller.refresh_compile_publication();
                        if intent == Intent::Project {
                            controller.show_no_project(cx);
                            controller.leave_page(cx);
                            if let Some(next) = controller.replace_with.take() {
                                controller.apply_pending(next, cx);
                            }
                        } else {
                            controller.message = match intent {
                                Intent::Quit => "Closed for quit".into(),
                                _ => "Closed".into(),
                            };
                            if intent == Intent::Quit {
                                controller.closed_for_quit = true;
                            } else if let Some(handle) = window_handle {
                                let _ = handle.update(cx, |_, window, _| window.remove_window());
                            }
                        }
                    }
                    Ok(crate::linux::project::CloseOutcome::Mismatch) => {
                        controller.message = "The project changed while it closed".into();
                        controller.cancel_close(cx);
                    }
                    Err(error) => {
                        controller.message = error.to_string();
                        controller.cancel_close(cx);
                    }
                }
                cx.notify();
                // A quit waits on every close, not only the ones it started:
                // the last successful close of any intent finishes it.
                cx.defer(finish_quit_if_closed);
            });
        })
        .detach();
    }
}

impl Controller {
    /// The window after its project closed and nothing replaced it: no
    /// project, not closing. Linux has no metal layer to restore here.
    fn show_no_project(&mut self, cx: &mut Context<Self>) {
        self.mcp
            .closing
            .store(false, std::sync::atomic::Ordering::Release);
        self.close_pending = false;
        self.closed_for_quit = false;
        self.closing_note = None;
        self.path = None;
        self.mcp.bind_window(self.window_key, None);
        self.host
            .borrow()
            .set_document_metadata("Untitled", "", false, None);
        self.message = "No project".into();
        if let Some(shell) = self.shell.as_ref().and_then(gpui::WeakEntity::upgrade) {
            shell.update(cx, |shell, _| shell.bind_project("shell-untitled".into()));
        }
    }
}

impl Controller {
    /// Region picking is macOS-only in the current shell; on Linux there is
    /// never a region pick owned by the controller to end.
    pub(crate) fn end_region_pick(&self) {}

    /// Cancels this window's pending close, any coordinated application quit
    /// waiting on it, and any replacement queued behind the close.
    pub fn cancel_close(&mut self, cx: &mut Context<Self>) {
        cancel_quit(cx);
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
            let result = cx
                .background_executor()
                .spawn(async move { close_project_blocking(&kernel, session, false) })
                .await;
            let _ = this.update(cx, |controller, cx| {
                match result {
                    Ok(crate::linux::project::CloseOutcome::Closed) => {
                        controller.session = None;
                        controller.media_refresh.stop_watching();
                        if let Some(viewer) = controller.viewer.take() {
                            let _ = viewer.retire();
                        }
                        controller.refresh_compile_publication();
                        if intent == Intent::Project {
                            controller.show_no_project(cx);
                            controller.leave_page(cx);
                            if let Some(next) = controller.replace_with.take() {
                                controller.apply_pending(next, cx);
                            }
                        } else {
                            controller.message = match intent {
                                Intent::Quit => "Closed for quit".into(),
                                _ => "Closed".into(),
                            };
                        }
                    }
                    Ok(crate::linux::project::CloseOutcome::Mismatch) => {
                        controller.message = "The project changed while it closed".into();
                        controller.cancel_close(cx);
                    }
                    Err(error) => {
                        controller.message = error.to_string();
                        controller.cancel_close(cx);
                    }
                }
                cx.notify();
                cx.defer(finish_quit_if_closed);
            });
        })
        .detach();
    }
}
