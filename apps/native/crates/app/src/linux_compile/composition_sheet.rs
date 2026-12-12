//! Composition settings and New Composition sheets on the Linux controller.
//! The draft, validation and stale-document proof stay in the shared dialog
//! model/kernel modules; this file owns only GPUI sheet presentation and
//! event reduction.
use crate::dialogs;
use crate::seams::modal::ModalHost;
use crate::seams::sheet::{SheetEvent, SheetHost, SheetId, surface_blueprint};
use crate::session::Controller;
use crate::surfaces::dialog_model::{WindowId, number_text};
use gpui::Context;

pub(crate) struct CompositionSheet {
    context: dialogs::kernel::Context,
    seed: dialogs::CompositionDraft,
    settings: bool,
    pub(crate) sheet: SheetId,
}

impl Controller {
    /// `target` is the composition to edit; the open one when there is none.
    pub(crate) fn composition_sheet(
        &mut self,
        settings: bool,
        target: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.composition_sheet.is_some() || self.save_pending || self.close_pending {
            return;
        }
        let owner = crate::seams::window::WindowRef::new(self.shell_window_id(cx));
        if self
            .compile_sheet_host
            .borrow()
            .modal()
            .active(&owner)
            .is_some()
        {
            return;
        }
        let Some(project) = self.session.as_ref().map(|session| session.project.clone()) else {
            self.message = "Open a project first.".into();
            cx.notify();
            return;
        };
        let mut context = match dialogs::kernel::Context::capture(&self.kernel, &project) {
            Ok(context) => context,
            Err(error) => return self.composition_dialog_error(error, cx),
        };
        if let Some(target) = target {
            context.composition = target;
        }
        let seed = match context.composition_draft(settings) {
            Ok(draft) => draft,
            Err(error) => return self.composition_dialog_error(error, cx),
        };
        let surface = seed.surface(
            crate::surfaces::dialog_model::DialogId(format!("composition:{project}")),
            WindowId(project),
            settings,
            0,
        );
        let first = surface.first_selected.clone();
        let open = match self.compile_sheet_host.borrow_mut().open_blueprint(
            &owner,
            surface_blueprint(&surface),
            first.as_deref(),
        ) {
            Ok(open) => open,
            Err(error) => {
                self.message = format!("The composition sheet could not open: {error}");
                cx.notify();
                return;
            }
        };
        let sheet = open.id;
        let events = open.events.clone();
        self.composition_sheet = Some(CompositionSheet {
            context,
            seed,
            settings,
            sheet,
        });
        self.compile_sheet_host.borrow().notify(cx);
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let done = this.update(cx, |controller, cx| controller.composition_action(&event, cx));
                if !matches!(done, Ok(false)) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn close_composition_sheet(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = self.composition_sheet.take() {
            self.compile_sheet_host.borrow_mut().close(open.sheet);
            self.compile_sheet_host.borrow().notify(cx);
        }
    }

    fn read_composition(
        &self,
        sheet: SheetId,
        seed: &dialogs::CompositionDraft,
    ) -> dialogs::CompositionDraft {
        let host = self.compile_sheet_host.borrow();
        seed.read(
            |id| host.text(sheet, id),
            host.changed_colour(sheet, "background"),
        )
    }

    /// Resolution fills size, validation enables the footer, and duration
    /// explains frame count or cut layers. Cancel writes nothing.
    pub(crate) fn composition_action(&mut self, event: &SheetEvent, cx: &mut Context<Self>) -> bool {
        let Some(open) = self.composition_sheet.as_ref() else {
            return true;
        };
        let sheet = open.sheet;
        if matches!(event, SheetEvent::Cancelled)
            || matches!(event, SheetEvent::Action(id) if id == "cancel")
        {
            self.close_composition_sheet(cx);
            return true;
        }
        if matches!(event, SheetEvent::Action(id) if id == "apply") {
            let draft = self.read_composition(sheet, &open.seed);
            if !draft.errors().is_empty() {
                return false;
            }
            let settings = open.settings;
            let context = open.context.clone();
            let kernel = self.kernel.clone();
            let new_id = (!settings).then(|| pm_kernel::new_id("C"));
            let edit = match context.composition_edit(&draft, new_id.as_deref()) {
                Ok(edit) => edit,
                Err(error) => {
                    self.close_composition_sheet(cx);
                    self.composition_dialog_error(error, cx);
                    return true;
                }
            };
            let document = edit.document();
            let pending = edit.submit(&kernel, 0);
            self.close_composition_sheet(cx);
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { pending.wait() })
                    .await;
                let _ = this.update(cx, |controller, cx| match result {
                    Some(Ok(_)) => {
                        if let Some(comp_id) = new_id {
                            controller.compile_kernel_call(
                                pm_kernel::Call::OpenComposition { comp_id, document },
                                cx,
                            );
                        } else {
                            controller.refresh(cx);
                        }
                    }
                    Some(Err(error)) => controller.composition_dialog_error(
                        dialogs::kernel::DialogError::Kernel(error.to_string()),
                        cx,
                    ),
                    None => {
                        controller.composition_dialog_error(dialogs::kernel::DialogError::Stale, cx)
                    }
                });
            })
            .detach();
            return true;
        }

        if matches!(event, SheetEvent::Action(id) if id == "resolution") {
            let mut draft = self.read_composition(sheet, &open.seed);
            let selected = self.compile_sheet_host.borrow().popup(sheet, "resolution");
            if let Some((label, ..)) =
                selected.and_then(|index| pm_builtins::RESOLUTIONS.get(index))
                && draft.choose_resolution(label)
            {
                self.compile_sheet_host
                    .borrow_mut()
                    .set_text(sheet, "size.0", &number_text(draft.width));
                self.compile_sheet_host
                    .borrow_mut()
                    .set_text(sheet, "size.1", &number_text(draft.height));
            }
        }
        let current = self.read_composition(sheet, &open.seed);
        self.compile_sheet_host
            .borrow_mut()
            .select(sheet, "resolution", current.resolution_index());
        let errors = current.errors();
        let danger = pm_shell::scale().colors.danger;
        for (key, id) in [
            ("name", "name"),
            ("size", "size.0"),
            ("fps", "fps"),
            ("duration", "duration"),
        ] {
            self.compile_sheet_host
                .borrow_mut()
                .describe(sheet, id, errors.get(key).copied().unwrap_or(""), danger);
        }
        self.compile_sheet_host
            .borrow_mut()
            .enable(sheet, "apply", errors.is_empty());
        let cut = if open.settings {
            open.context.layers_cut_by(current.duration).unwrap_or(0)
        } else {
            0
        };
        if let Some(error) = errors.get("duration") {
            self.compile_sheet_host
                .borrow_mut()
                .describe(sheet, "duration", error, danger);
        } else {
            let (detail, warns) = current.duration_detail(cut);
            let color = if warns {
                pm_shell::scale().colors.warning
            } else {
                pm_shell::scale().colors.muted
            };
            self.compile_sheet_host
                .borrow_mut()
                .describe(sheet, "duration", &detail, color);
        }
        self.compile_sheet_host.borrow().notify(cx);
        false
    }

    fn composition_dialog_error(
        &mut self,
        error: dialogs::kernel::DialogError,
        cx: &mut Context<Self>,
    ) {
        self.message = match error {
            dialogs::kernel::DialogError::Invalid(text) => text.into(),
            dialogs::kernel::DialogError::Stale => {
                "The project was changed, so the dialog closed.".into()
            }
            dialogs::kernel::DialogError::MissingBacking(_)
            | dialogs::kernel::DialogError::Kernel(_) => {
                "That change couldn’t be made. The project wasn’t changed.".into()
            }
        };
        self.errors.borrow_mut().push("Editor", &self.message);
        cx.notify();
    }
}
