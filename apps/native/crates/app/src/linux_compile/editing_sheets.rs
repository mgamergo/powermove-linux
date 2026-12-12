//! Editing sheets on the Linux controller. The form drafts, validation and
//! kernel edit preparation are shared with macOS; this file owns only GPUI
//! sheet presentation and event reduction.
use crate::dialogs;
use crate::seams::modal::ModalHost;
use crate::seams::sheet::{SheetEvent, SheetHost, SheetId, surface_blueprint};
use crate::session::Controller;
use crate::surfaces::dialog_model::WindowId;
use gpui::Context;

pub(crate) struct PrecomposeSheet {
    seed: dialogs::PrecomposeDraft,
    sheet: SheetId,
}

pub(crate) struct KeyframeSheet {
    kind: dialogs::keyframe_sheet_model::Kind,
    ids: Vec<String>,
    context: dialogs::kernel::Context,
    seeded: dialogs::keyframe_sheet_model::Fields,
    sheet: SheetId,
}

pub(crate) struct SpeedSheet {
    draft: crate::surfaces::speed_sheet_model::Draft,
    seeded: crate::surfaces::speed_sheet_model::Fields,
    time: f64,
    document: u64,
    revision: u64,
    published: std::sync::Arc<pm_kernel::Published>,
    sheet: SheetId,
}

pub(crate) struct ExpressionSheet {
    target: crate::surfaces::expression_sheet_model::Target,
    sheet: SheetId,
}

fn report_dialog_error(
    controller: &mut Controller,
    error: dialogs::kernel::DialogError,
    cx: &mut Context<Controller>,
) {
    controller.message = match error {
        dialogs::kernel::DialogError::Invalid(text) => text.into(),
        dialogs::kernel::DialogError::Stale => {
            "The project was changed, so the dialog closed.".into()
        }
        dialogs::kernel::DialogError::MissingBacking(_) | dialogs::kernel::DialogError::Kernel(_) => {
            "That change couldn’t be made. The project wasn’t changed.".into()
        }
    };
    cx.notify();
}

fn submit_prepared(
    controller: &mut Controller,
    edit: dialogs::kernel::PreparedEdit,
    cx: &mut Context<Controller>,
) {
    let pending = edit.submit(&controller.kernel, 0);
    cx.spawn(async move |this, cx| {
        let result = cx
            .background_executor()
            .spawn(async move { pending.wait() })
            .await;
        let _ = this.update(cx, |controller, cx| match result {
            Some(Ok(_)) => controller.refresh_compile_publication(),
            Some(Err(error)) => report_dialog_error(
                controller,
                dialogs::kernel::DialogError::Kernel(error.to_string()),
                cx,
            ),
            None => report_dialog_error(controller, dialogs::kernel::DialogError::Stale, cx),
        });
    })
    .detach();
}

impl Controller {
    pub(crate) fn precompose_sheet(&mut self, cx: &mut Context<Self>) {
        if self.precompose_sheet.is_some() || self.save_pending || self.close_pending {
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
        let Some(published) = self.published.as_ref() else {
            return;
        };
        let Some(seed) = crate::layer_commands::precompose_draft(published) else {
            return;
        };
        let surface = seed.surface(
            crate::surfaces::dialog_model::DialogId("precompose".into()),
            WindowId(published.project.clone()),
        );
        let first = surface.first_selected.clone();
        let open = match self.compile_sheet_host.borrow_mut().open_blueprint(
            &owner,
            surface_blueprint(&surface),
            first.as_deref(),
        ) {
            Ok(open) => open,
            Err(error) => {
                self.message = format!("The Pre-compose sheet could not open: {error}");
                cx.notify();
                return;
            }
        };
        let sheet = open.id;
        let events = open.events.clone();
        self.precompose_sheet = Some(PrecomposeSheet { seed, sheet });
        self.compile_sheet_host.borrow().notify(cx);
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let done = this.update(cx, |controller, cx| controller.precompose_action(&event, cx));
                if !matches!(done, Ok(false)) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn close_precompose_sheet(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = self.precompose_sheet.take() {
            self.compile_sheet_host.borrow_mut().close(open.sheet);
            self.compile_sheet_host.borrow().notify(cx);
        }
    }

    fn read_precompose(
        &self,
        sheet: SheetId,
        seed: &dialogs::PrecomposeDraft,
    ) -> dialogs::PrecomposeDraft {
        let host = self.compile_sheet_host.borrow();
        dialogs::PrecomposeDraft {
            name: host.text(sheet, "name"),
            leave: host.choice(sheet, "leave"),
            adjust_duration: host.choice(sheet, "adjust"),
            size_to_selection: host.choice(sheet, "size"),
            open_after: host.choice(sheet, "open"),
            ..seed.clone()
        }
    }

    pub(crate) fn precompose_action(&mut self, event: &SheetEvent, cx: &mut Context<Self>) -> bool {
        let Some(open) = self.precompose_sheet.as_ref() else {
            return true;
        };
        let sheet = open.sheet;
        if matches!(event, SheetEvent::Cancelled)
            || matches!(event, SheetEvent::Action(id) if id == "cancel")
        {
            self.close_precompose_sheet(cx);
            return true;
        }
        if matches!(event, SheetEvent::Action(id) if id == "apply") {
            let draft = self.read_precompose(sheet, &open.seed);
            self.close_precompose_sheet(cx);
            if let Some(published) = self.published.clone() {
                let plan = crate::layer_commands::precompose_plan(&published, &draft, self.time());
                self.run_layer_plan_at(plan, Some(published.revision()), cx);
            }
            return true;
        }
        if matches!(event, SheetEvent::Action(id) if id == "leave" || id == "move") {
            let mut host = self.compile_sheet_host.borrow_mut();
            let leave = host.choice(sheet, "leave");
            let move_all = host.choice(sheet, "move");
            if matches!(event, SheetEvent::Action(id) if id == "leave") && leave {
                host.set_choice(sheet, "move", false);
            }
            if matches!(event, SheetEvent::Action(id) if id == "move") && move_all {
                host.set_choice(sheet, "leave", false);
            }
            let leave = host.choice(sheet, "leave") && open.seed.can_leave;
            host.enable(sheet, "adjust", !leave);
            host.enable(sheet, "size", !leave);
        }
        self.compile_sheet_host.borrow().notify(cx);
        false
    }

    pub(crate) fn keyframe_sheet(
        &mut self,
        kind: dialogs::keyframe_sheet_model::Kind,
        cx: &mut Context<Self>,
    ) {
        let ids = self
            .published
            .as_ref()
            .map(|published| published.selection.keys().to_vec())
            .unwrap_or_default();
        self.keyframe_sheet_for(kind, ids, cx);
    }

    pub(crate) fn keyframe_sheet_for(
        &mut self,
        kind: dialogs::keyframe_sheet_model::Kind,
        ids: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        if self.keyframe_sheet.is_some() || self.save_pending || self.close_pending {
            return;
        }
        let Some(published) = self.published.clone() else {
            return;
        };
        if ids.is_empty() {
            self.message = "Select keyframes first.".into();
            cx.notify();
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
        let Ok(context) = dialogs::kernel::Context::capture(&self.kernel, &published.project)
        else {
            return;
        };
        let keys = match context.keys(&ids) {
            Ok(keys) if !keys.is_empty() => keys,
            _ => return,
        };
        use dialogs::keyframe_sheet_model::{Kind, property_label};
        let id = crate::surfaces::dialog_model::DialogId(format!(
            "keyframes:{}",
            published.project
        ));
        let owner_id = WindowId(published.project.clone());
        let surface = match kind {
            Kind::Value => {
                let values: Vec<f64> = keys.iter().filter_map(|key| key.value.as_f64()).collect();
                dialogs::keyframe_value(
                    id,
                    owner_id,
                    &property_label(&keys[0].track),
                    &format!("{:.2} s", keys[0].time),
                    keys.len(),
                    &[dialogs::MixedNumber::new(&values)],
                    "",
                )
            }
            Kind::Velocity => {
                let number = |values: Vec<f64>| dialogs::MixedNumber::new(&values);
                dialogs::VelocityDraft {
                    incoming_speed: number(keys.iter().map(|key| key.incoming.speed).collect()),
                    incoming_influence: number(
                        keys.iter().map(|key| key.incoming.influence).collect(),
                    ),
                    outgoing_speed: number(keys.iter().map(|key| key.outgoing.speed).collect()),
                    outgoing_influence: number(
                        keys.iter().map(|key| key.outgoing.influence).collect(),
                    ),
                }
                .surface(id, owner_id, keys.len(), "")
            }
            Kind::Scale => dialogs::ScaleDraft::default().surface(id, owner_id),
        };
        let first = surface.first_selected.clone();
        let open = match self.compile_sheet_host.borrow_mut().open_blueprint(
            &owner,
            surface_blueprint(&surface),
            first.as_deref(),
        ) {
            Ok(open) => open,
            Err(error) => {
                self.message = format!("The keyframe sheet could not open: {error}");
                cx.notify();
                return;
            }
        };
        let sheet = open.id;
        let events = open.events.clone();
        let seeded = dialogs::keyframe_sheet_model::Fields::read(|id| {
            self.compile_sheet_host.borrow().text(sheet, id)
        });
        self.keyframe_sheet = Some(KeyframeSheet {
            kind,
            ids,
            context,
            seeded,
            sheet,
        });
        self.compile_sheet_host.borrow().notify(cx);
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let done = this.update(cx, |controller, cx| controller.keyframe_action(&event, cx));
                if !matches!(done, Ok(false)) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn close_keyframe_sheet(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = self.keyframe_sheet.take() {
            self.compile_sheet_host.borrow_mut().close(open.sheet);
            self.compile_sheet_host.borrow().notify(cx);
        }
    }

    fn keyframe_fields(&self, sheet: SheetId) -> dialogs::keyframe_sheet_model::Fields {
        dialogs::keyframe_sheet_model::Fields::read(|id| {
            self.compile_sheet_host.borrow().text(sheet, id)
        })
    }

    fn keyframe_valid(
        kind: dialogs::keyframe_sheet_model::Kind,
        fields: &dialogs::keyframe_sheet_model::Fields,
    ) -> bool {
        use dialogs::keyframe_sheet_model::Kind;
        match kind {
            Kind::Value => dialogs::MixedNumber::parsed_input(&fields.value)
                .parsed()
                .is_ok(),
            Kind::Velocity => fields.velocity().valid(),
            Kind::Scale => {
                fields
                    .time
                    .trim()
                    .parse::<f64>()
                    .is_ok_and(|n| n.is_finite() && n > 0.)
                    && fields
                        .value
                        .trim()
                        .parse::<f64>()
                        .is_ok_and(|n| n.is_finite())
            }
        }
    }

    pub(crate) fn keyframe_action(&mut self, event: &SheetEvent, cx: &mut Context<Self>) -> bool {
        use dialogs::keyframe_sheet_model::Kind;
        let Some(open) = self.keyframe_sheet.as_ref() else {
            return true;
        };
        let sheet = open.sheet;
        if matches!(event, SheetEvent::Cancelled)
            || matches!(event, SheetEvent::Action(id) if id == "cancel")
        {
            self.close_keyframe_sheet(cx);
            return true;
        }
        let fields = self.keyframe_fields(sheet);
        let valid = Self::keyframe_valid(open.kind, &fields);
        let danger = pm_shell::scale().colors.danger;
        {
            let mut host = self.compile_sheet_host.borrow_mut();
            match open.kind {
                Kind::Value => host.describe(
                    sheet,
                    "value",
                    if valid { "" } else { dialogs::NUMBER_ERROR },
                    danger,
                ),
                Kind::Velocity => host.describe(
                    sheet,
                    "in.speed",
                    if valid { "" } else { dialogs::VELOCITY_ERROR },
                    danger,
                ),
                Kind::Scale => {
                    let time_valid = fields
                        .time
                        .trim()
                        .parse::<f64>()
                        .is_ok_and(|n| n.is_finite() && n > 0.);
                    host.describe(
                        sheet,
                        "time",
                        if time_valid {
                            ""
                        } else {
                            dialogs::TIME_PERCENT_ERROR
                        },
                        danger,
                    );
                    host.describe(
                        sheet,
                        "value",
                        if fields
                            .value
                            .trim()
                            .parse::<f64>()
                            .is_ok_and(|n| n.is_finite())
                        {
                            ""
                        } else {
                            dialogs::NUMBER_ERROR
                        },
                        danger,
                    );
                }
            }
            host.enable(sheet, "apply", valid);
        }
        self.compile_sheet_host.borrow().notify(cx);
        if matches!(event, SheetEvent::Action(id) if id == "apply") {
            if !valid {
                return false;
            }
            if fields == open.seeded {
                self.close_keyframe_sheet(cx);
                return true;
            }
            let edit = match dialogs::keyframe_sheet_model::prepare(
                &open.context,
                open.kind,
                &open.ids,
                &fields,
            ) {
                Ok(edit) => edit,
                Err(error) => {
                    self.close_keyframe_sheet(cx);
                    report_dialog_error(self, error, cx);
                    return true;
                }
            };
            self.close_keyframe_sheet(cx);
            submit_prepared(self, edit, cx);
            return true;
        }
        false
    }

    pub(crate) fn speed_sheet(&mut self, cx: &mut Context<Self>) {
        if self.speed_sheet.is_some() || self.save_pending || self.close_pending {
            return;
        }
        let Some(published) = self.published.clone() else {
            return;
        };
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
        let tracks = crate::layer_commands::shows_tracks(&published);
        let Some(draft) = crate::surfaces::speed_sheet_model::Draft::of(&published, tracks)
        else {
            self.message = "Select a video or audio clip first.".into();
            cx.notify();
            return;
        };
        let open = match self.compile_sheet_host.borrow_mut().open_blueprint(
            &owner,
            draft.blueprint(),
            Some("speed"),
        ) {
            Ok(open) => open,
            Err(error) => {
                self.message = format!("The Speed/Duration sheet could not open: {error}");
                cx.notify();
                return;
            }
        };
        let sheet = open.id;
        let events = open.events.clone();
        let seeded = speed_fields(&self.compile_sheet_host.borrow(), sheet);
        self.speed_sheet = Some(SpeedSheet {
            draft,
            seeded,
            time: self.time(),
            document: published.snapshot.doc_id,
            revision: published.revision(),
            published,
            sheet,
        });
        self.compile_sheet_host.borrow().notify(cx);
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let done = this.update(cx, |controller, cx| controller.speed_action(&event, cx));
                if !matches!(done, Ok(false)) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn close_speed_sheet(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = self.speed_sheet.take() {
            self.compile_sheet_host.borrow_mut().close(open.sheet);
            self.compile_sheet_host.borrow().notify(cx);
        }
    }

    pub(crate) fn speed_action(&mut self, event: &SheetEvent, cx: &mut Context<Self>) -> bool {
        let Some(open) = self.speed_sheet.as_ref() else {
            return true;
        };
        let sheet = open.sheet;
        if matches!(event, SheetEvent::Cancelled)
            || matches!(event, SheetEvent::Action(id) if id == "cancel")
        {
            self.close_speed_sheet(cx);
            return true;
        }
        if matches!(event, SheetEvent::Action(id) if id == "apply") {
            let fields = speed_fields(&self.compile_sheet_host.borrow(), sheet);
            let published = open.published.clone();
            let planned = open
                .draft
                .plan(&fields, &open.seeded, open.time, |command| {
                    crate::layer_commands::in_tracks(&published, command)
                });
            let (document, revision) = (open.document, open.revision);
            self.close_speed_sheet(cx);
            match planned {
                Ok(Some(plan)) => {
                    if self
                        .published
                        .as_ref()
                        .is_some_and(|current| current.snapshot.doc_id == document)
                    {
                        self.run_layer_plan_at(plan, Some(revision), cx);
                    }
                }
                Ok(None) => {}
                Err(message) => {
                    self.message = message.into();
                    cx.notify();
                }
            }
            return true;
        }
        self.compile_sheet_host.borrow().notify(cx);
        false
    }

    pub(crate) fn expression_sheet(&mut self, input: &serde_json::Value, cx: &mut Context<Self>) {
        if self.expression_sheet.is_some() || self.save_pending || self.close_pending {
            return;
        }
        let (Some(target), Some(published)) = (
            crate::surfaces::expression_sheet_model::Target::read(input),
            self.published.clone(),
        ) else {
            return;
        };
        if published.snapshot.doc_id != target.document {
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
        let open = match self.compile_sheet_host.borrow_mut().open_blueprint(
            &owner,
            target.blueprint(),
            Some("expression"),
        ) {
            Ok(open) => open,
            Err(error) => {
                self.message = format!("The expression sheet could not open: {error}");
                cx.notify();
                return;
            }
        };
        let sheet = open.id;
        let events = open.events.clone();
        self.expression_sheet = Some(ExpressionSheet { target, sheet });
        self.validate_expression_sheet(sheet);
        self.compile_sheet_host.borrow().notify(cx);
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let done = this.update(cx, |controller, cx| controller.expression_action(&event, cx));
                if !matches!(done, Ok(false)) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn close_expression_sheet(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = self.expression_sheet.take() {
            self.compile_sheet_host.borrow_mut().close(open.sheet);
            self.compile_sheet_host.borrow().notify(cx);
        }
    }

    fn validate_expression_sheet(&mut self, sheet: SheetId) {
        use crate::surfaces::expression_sheet_model::{problem_at, status};
        let typed = self.compile_sheet_host.borrow().text(sheet, "expression");
        let (text, bad) = status(&typed);
        let tokens = pm_shell::scale();
        let rgb = if bad {
            tokens.colors.danger
        } else {
            tokens.colors.muted
        };
        let mut host = self.compile_sheet_host.borrow_mut();
        host.describe(sheet, "expression", &text, rgb);
        host.mark(
            sheet,
            "expression",
            bad.then(|| problem_at(&typed)).flatten(),
            tokens.colors.danger,
        );
        host.enable(sheet, "apply", !bad);
    }

    pub(crate) fn expression_action(&mut self, event: &SheetEvent, cx: &mut Context<Self>) -> bool {
        let Some((target, sheet)) = self
            .expression_sheet
            .as_ref()
            .map(|open| (open.target.clone(), open.sheet))
        else {
            return true;
        };
        if matches!(event, SheetEvent::Cancelled)
            || matches!(event, SheetEvent::Action(id) if id == "cancel")
        {
            self.close_expression_sheet(cx);
            return true;
        }
        if matches!(event, SheetEvent::Changed { id, .. } if id == "expression")
            || matches!(event, SheetEvent::Committed { id, .. } if id == "expression")
        {
            self.validate_expression_sheet(sheet);
            self.compile_sheet_host.borrow().notify(cx);
        }
        if matches!(event, SheetEvent::Action(id) if id == "apply") {
            let typed = self.compile_sheet_host.borrow().text(sheet, "expression");
            let revision = self.published.as_ref().map(|published| published.revision());
            let call = match target.apply(&typed, revision) {
                Ok(Some(call)) => call,
                Ok(None) => {
                    self.close_expression_sheet(cx);
                    return true;
                }
                Err(problem) => {
                    let danger = pm_shell::scale().colors.danger;
                    let mut host = self.compile_sheet_host.borrow_mut();
                    host.describe(sheet, "expression", &problem, danger);
                    host.enable(sheet, "apply", false);
                    drop(host);
                    self.compile_sheet_host.borrow().notify(cx);
                    return false;
                }
            };
            self.close_expression_sheet(cx);
            let document = self.published.as_ref().map(|published| published.snapshot.doc_id);
            let mut request = pm_kernel::Request::new(pm_kernel::Caller::native(), call);
            if let Some(document) = document {
                request = request.with_document(document);
            }
            self.compile_kernel_request(request, cx);
            return true;
        }
        false
    }
}

fn speed_fields(
    host: &crate::linux::sheet::LinuxSheetHost,
    sheet: SheetId,
) -> crate::surfaces::speed_sheet_model::Fields {
    crate::surfaces::speed_sheet_model::Fields::read(|id| match id {
        "reverse" | "pitch" | "ripple" => host.choice(sheet, id).to_string(),
        _ => host.text(sheet, id),
    })
}
