//! C11 Project-panel actions on Linux. Product decisions reuse the shared
//! panel/importer planners; this file owns only Linux presentation and routing.

use crate::media_sequence::{self, Answer, Choice};
use crate::platform::PlatformIo;
use crate::seams::alert::AlertHost;
use crate::seams::file_drop::{FileDrops, lease_as_media, system_file_drops};
use crate::seams::modal::ModalHost;
use crate::seams::sheet::{
    EditPolicy, SheetBlueprint, SheetButtonSpec, SheetEvent, SheetHost, SheetId, SheetNumberRow,
    SheetRowNote, SheetRowSpec,
};
use gpui::{AnyElement, Context, ObjectFit, div, img, prelude::*, px, rgb};
use pm_builtins::media_import::ImportRequest;
use pm_kernel::{Call, Caller, Published, Reply, Request, SelectionCall};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, atomic::AtomicBool};

const SEQUENCE_TITLE: &str = "Import Image Sequence";
const SEQUENCE_INTRO: &str = "Turn your numbered images into one clip.";

pub(super) struct SequenceSheet {
    choice: Choice,
    place: Option<(f64, Option<usize>)>,
    folder: Option<String>,
    required: bool,
    lease: Option<Arc<dyn crate::seams::file_drop::DropLease>>,
    sheet: SheetId,
}

pub(super) struct ProjectPreview {
    items: Vec<(String, PathBuf)>,
    index: usize,
    name: String,
    kind: String,
    image: Option<PathBuf>,
}

fn sequence_blueprint(choice: &Choice, fps: &str) -> SheetBlueprint {
    let warning = choice
        .warning()
        .map(|(title, text)| format!("{title}\n{text}"));
    let mut rows = vec![
        SheetRowSpec::Heading(crate::seams::sheet::SheetHeadingRow {
            title: format!("{}\n{}", choice.count(), choice.files()),
        }),
        SheetRowSpec::Number(SheetNumberRow {
            id: "fps".into(),
            label: "Frame rate".into(),
            value: fps.into(),
            unit: "fps".into(),
            enabled: true,
            edit: EditPolicy::CONTINUOUS,
            note: Some(SheetRowNote {
                text: choice.duration(fps),
                reserve: Some("000.000 s".into()),
                kind: crate::seams::sheet::SheetNoteKind::Muted,
            }),
        }),
    ];
    if warning.is_some() {
        rows.push(SheetRowSpec::Button(SheetButtonSpec::action(
            "reimport",
            "Reimport…",
            false,
            false,
        )));
    }
    if !choice.required {
        rows.push(SheetRowSpec::Button(SheetButtonSpec::action(
            "individual",
            "Individual Images",
            false,
            false,
        )));
    }
    rows.push(SheetRowSpec::Button(SheetButtonSpec::action(
        "cancel", "Cancel", false, true,
    )));
    rows.push(SheetRowSpec::Button(SheetButtonSpec::action(
        "import", "Import", true, false,
    )));
    let footer = if choice.required {
        vec!["cancel".into(), "import".into()]
    } else {
        vec!["individual".into(), "cancel".into(), "import".into()]
    };
    SheetBlueprint {
        title: SEQUENCE_TITLE.into(),
        line: Some(SEQUENCE_INTRO.into()),
        warning,
        wide: false,
        rows,
        footer,
        footer_leading: choice.warning().is_some().then(|| "reimport".into()),
        sheet_keys: true,
    }
}

fn composition_fps(published: Option<&Arc<Published>>) -> f64 {
    published
        .and_then(|p| {
            let root = p.snapshot.root()?;
            let open = p.snapshot.open_comp();
            let comp = pm_kernel::model::comp_node(root, open.as_deref()).unwrap_or(root);
            comp.get("fps")
                .or_else(|| root.get("fps"))
                .and_then(|n| n.to_value().as_f64())
        })
        .and_then(|fps| Choice::fps(&fps.to_string()))
        .unwrap_or(30.)
}

pub(crate) fn import_requests_for_plan(
    plan: crate::media_import::Brought,
    place: Option<(f64, Option<usize>)>,
    folder: Option<String>,
    originals: BTreeMap<String, PathBuf>,
    svg: pm_builtins::media_import::SvgPlacement,
    received: Option<Arc<dyn pm_builtins::media_import::ReceivedMedia>>,
) -> Vec<ImportRequest> {
    let mut requests = Vec::new();
    let (place_at, place_index) = (place.map(|(at, _)| at), place.and_then(|(_, i)| i));
    if !plan.kept.is_empty() {
        requests.push(ImportRequest {
            paths: plan.kept,
            folder: folder.clone(),
            keep_folders: true,
            originals: originals.clone(),
            received: received.clone(),
            ..Default::default()
        });
    }
    if !plan.files.is_empty() {
        requests.push(ImportRequest {
            paths: plan.files,
            folder,
            place_at,
            place_index,
            originals,
            svg,
            received,
            ..Default::default()
        });
    }
    requests
}

impl super::Editor {
    pub(super) fn project_asset_names(&self) -> std::collections::HashMap<String, String> {
        let Some(published) = &self.published else {
            return Default::default();
        };
        crate::project_actions::asset_names(published)
    }

    /// Project items as layers at the playhead in one undo step.
    pub(super) fn add_project_items(
        &mut self,
        assets: &[String],
        comps: &[String],
        cx: &mut Context<Self>,
    ) {
        let Some(published) = &self.published else {
            return;
        };
        match pm_builtins::media_import::place_items(
            published, assets, comps, self.time, None, None,
        ) {
            Ok((layers, commands)) if !commands.is_empty() => {
                let plan = crate::layer_commands::Plan {
                    label: "Add to Timeline".into(),
                    commands,
                    select: Some(layers),
                    count_keys: None,
                };
                if let Some(request) = super::layer_plan_request(&plan, published) {
                    self.submit(request, None, cx);
                }
            }
            Err(why) => self.message(why, cx),
            _ => {}
        }
    }

    /// New Comp from Selection: create the composition and layer, open it,
    /// then select the layer. The three calls match macOS's kernel ordering.
    pub(super) fn new_comp_from_asset(&mut self, asset: &str, cx: &mut Context<Self>) {
        let (Some(published), Some(session)) = (&self.published, &self.session) else {
            return;
        };
        if self.busy {
            return;
        }
        let (comp_id, layers, commands) =
            match pm_builtins::media_import::comp_from_asset(published, asset) {
                Ok(plan) => plan,
                Err(why) => return self.message(why, cx),
            };
        let plan = crate::layer_commands::Plan {
            label: "New Comp from Selection".into(),
            commands,
            select: None,
            count_keys: None,
        };
        let Some(call) = crate::layer_commands::transaction(&plan, Some(published.revision()))
        else {
            return;
        };
        let document = published.snapshot.doc_id;
        let project = session.project.clone();
        let kernel = self.kernel.clone();
        self.pause();
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let make = Request::new(Caller::native(), call).with_document(document);
            let result = super::apply(&kernel, &project, make, None).await;
            let result = match result {
                Ok(_) => {
                    let open = Request::new(
                        Caller::native(),
                        Call::OpenComposition {
                            comp_id: comp_id.clone(),
                            document,
                        },
                    )
                    .with_document(document);
                    super::apply(&kernel, &project, open, None).await
                }
                Err(error) => Err(error),
            };
            let result = match result {
                Ok(_) => {
                    let select = Request::new(
                        Caller::native(),
                        SelectionCall::Layers {
                            ids: layers,
                            add: false,
                        },
                    )
                    .with_document(document);
                    super::apply(&kernel, &project, select, None).await
                }
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |editor, cx| editor.finish_edit(result, cx));
        })
        .detach();
    }

    /// Delete Media asks through AlertHost and sends the answer back into the
    /// shared panel reducer, which produces the actual kernel delete.
    pub(super) fn confirm_delete_media(
        &mut self,
        owner: pm_panel_media::Stamp,
        token: u64,
        assets: &[String],
        references: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(runtime) = self
            .panels
            .project
            .as_ref()
            .map(|mounted| mounted.runtime.clone())
        else {
            return;
        };
        let name = assets
            .first()
            .filter(|_| assets.len() == 1 && references > 0)
            .and_then(|id| self.project_asset_names().get(id).cloned());
        let alert =
            crate::project_actions::delete_media_alert(name.as_deref(), assets.len(), references);
        let owner_window = self.window_ref();
        let handle = self.alert_host.show(&owner_window, alert, cx);
        let answer = handle.answer.clone();
        let undo_owner = owner.clone();
        cx.spawn(async move |this, cx| {
            let approved = answer.recv().await.ok().flatten().is_some_and(|o| o.action);
            let confirmed = cx
                .background_executor()
                .spawn(async move { runtime.project_confirm_delete(owner, token, approved) })
                .await;
            let outcome = match confirmed {
                Ok(confirmed) => {
                    let delete_message = confirmed.delete_message;
                    match confirmed.pending {
                        Some(pending) => match pending.await {
                            Some(Ok(ack)) => match ack.reply {
                                Reply::Throw(error) => Err(error.to_string()),
                                _ => Ok(delete_message.map(|message| (ack.revision, message))),
                            },
                            Some(Err(error)) => Err(format!("{error:?}")),
                            None => Ok(None),
                        },
                        None => Ok(None),
                    }
                }
                Err(error) => Err(error.to_string()),
            };
            match outcome {
                Err(message) => {
                    let _ = this.update(cx, |editor, cx| editor.message(message, cx));
                }
                Ok(Some((revision, message))) => {
                    let _ = this.update(cx, |editor, cx| {
                        editor.show_delete_toast(
                            pm_panel_media::Stamp {
                                revision,
                                ..undo_owner.clone()
                            },
                            message,
                            cx,
                        );
                    });
                }
                Ok(None) => {}
            }
        })
        .detach();
    }

    /// The Delete acknowledgement toast's Undo button sends the same scoped
    /// history request macOS sends.
    pub(super) fn show_delete_toast(
        &mut self,
        owner: pm_panel_media::Stamp,
        message: String,
        cx: &mut Context<Self>,
    ) {
        let kernel = self.kernel.clone();
        self.action_toast = Some(cx.new(|cx| {
            crate::action_toast::ToastView::new(
                message,
                move |cx| {
                    let request = crate::project_actions::delete_undo_request(&owner);
                    cx.spawn({
                        let kernel = kernel.clone();
                        let project = owner.project.clone();
                        async move |cx| {
                            let _ = kernel.call(&project, request).await;
                            let _ = cx.update(|cx| cx.refresh_windows());
                        }
                    })
                    .detach();
                },
                cx,
            )
        }));
        cx.notify();
    }

    /// Replace footage picks one media file and imports it as a relink.
    pub(super) fn pick_replacement(&mut self, asset: String, cx: &mut Context<Self>) {
        if self.busy || self.panels.project.is_none() {
            return;
        }
        let kind = crate::platform::PickKind::Files {
            extensions: pm_builtins::media_import::extensions()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            multiple: false,
            folders: false,
        };
        self.busy = true;
        let chosen = {
            let mut platform = crate::platform::linux::io(cx);
            platform.pick(&self.window_ref(), kind)
        };
        cx.spawn(async move |this, cx| {
            let result = chosen.recv().await.unwrap_or_else(|_| {
                Err(crate::platform::PickError::Failed(
                    "The file picker closed".into(),
                ))
            });
            let _ = this.update(cx, |editor, cx| {
                editor.busy = false;
                match result {
                    Ok(Some(paths)) if !paths.is_empty() => {
                        let originals = editor
                            .media
                            .clone()
                            .filter(|media| {
                                editor.published.as_ref().is_some_and(|p| {
                                    super::panels::viewer_media_matches(media, &p.media)
                                })
                            })
                            .map(|media| Self::viewer_original_paths(&media.paths()))
                            .unwrap_or_default();
                        editor.run_import_requests(
                            vec![ImportRequest {
                                paths,
                                replace: Some(asset),
                                originals,
                                ..Default::default()
                            }],
                            cx,
                        );
                    }
                    Ok(_) => {}
                    Err(error) => editor.failure("File Picker", error.to_string(), cx),
                }
            });
        })
        .detach();
    }

    /// Run shared importer requests on a worker and report their combined
    /// summary, as the existing Linux import path does.
    pub(super) fn run_import_requests(
        &mut self,
        requests: Vec<ImportRequest>,
        cx: &mut Context<Self>,
    ) {
        let (Some(mounted), Some(published)) = (&self.panels.project, self.published.clone())
        else {
            self.message("Open a project before importing media", cx);
            return;
        };
        if requests.is_empty() {
            return;
        }
        if self.import_active {
            self.import_queue.push_back(requests);
            return;
        }
        if self.busy {
            return;
        }
        let runtime = mounted.runtime.clone();
        self.pause();
        self.import_active = true;
        self.busy = true;
        self.message("Importing media…", cx);
        let document = published.snapshot.doc_id;
        let profile = self.profile.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut summaries = Vec::new();
                    let mut assets = Vec::new();
                    for request in requests {
                        match runtime.import_media(document, &profile, request, &cancel) {
                            Ok(outcome) => {
                                assets.extend(outcome.assets.clone());
                                if !outcome.summary().is_empty() {
                                    summaries.push(outcome.summary());
                                }
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    Ok::<_, String>((summaries.join(" · "), assets))
                })
                .await;
            let _ = this.update(cx, |editor, cx| {
                editor.import_active = false;
                editor.busy = false;
                match result {
                    Ok((summary, assets)) => {
                        editor.pro_media.after_import(assets);
                        editor.message(summary, cx);
                    }
                    Err(error) => editor.failure("Media Import", error, cx),
                }
                editor.refresh(cx);
                // The import's publication may already be adopted: the assets
                // handed over above still owe their create-on-import pass.
                editor.sync_pro_media();
                if let Some(next) = editor.import_queue.pop_front() {
                    editor.run_import_requests(next, cx);
                }
            });
        })
        .detach();
    }

    /// The shared sequence sheet, presented through SheetHost.
    pub(super) fn choose_sequence(
        &mut self,
        paths: Vec<PathBuf>,
        picked: Option<Vec<PathBuf>>,
        required: bool,
        place: Option<(f64, Option<usize>)>,
        folder: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.sequence_sheet.is_some() || self.busy {
            return;
        }
        let owner = self.window_ref();
        if self.sheet_host.modal().active(&owner).is_some() {
            return;
        }
        let lease = system_file_drops().lease_for_paths(&paths);
        let mut choice = Choice::new(paths, required);
        if let Some(picked) = picked {
            choice = choice.picked(picked);
        }
        let fps = media_sequence::rate_text(composition_fps(self.published.as_ref()));
        let blueprint = sequence_blueprint(&choice, &fps);
        let open = match self
            .sheet_host
            .open_blueprint(&owner, blueprint, Some("fps"))
        {
            Ok(open) => open,
            Err(error) => {
                self.message(format!("The sequence sheet could not open: {error}"), cx);
                return;
            }
        };
        let sheet = open.id;
        let events = open.events.clone();
        self.sequence_sheet = Some(SequenceSheet {
            choice,
            place,
            folder,
            required,
            lease,
            sheet,
        });
        self.sheet_host.enable(
            sheet,
            "import",
            self.sequence_sheet
                .as_ref()
                .is_some_and(|s| s.choice.can_import(&fps)),
        );
        self.sheet_host.notify(cx);
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let done = this.update(cx, |editor, cx| editor.sequence_action(&event, cx));
                if !matches!(done, Ok(false)) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn close_sequence_sheet(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = self.sequence_sheet.take() {
            self.sheet_host.close(open.sheet);
            self.sheet_host.notify(cx);
        }
    }

    fn sequence_action(&mut self, event: &SheetEvent, cx: &mut Context<Self>) -> bool {
        let Some(open) = self.sequence_sheet.as_ref() else {
            return true;
        };
        let sheet = open.sheet;
        if matches!(event, SheetEvent::Cancelled)
            || matches!(event, SheetEvent::Action(id) if id == "cancel")
        {
            self.close_sequence_sheet(cx);
            return true;
        }
        if matches!(event, SheetEvent::Changed { id, .. } | SheetEvent::Committed { id, .. } if id == "fps")
        {
            let rate = self.sheet_host.text(sheet, "fps");
            self.sheet_host.describe(
                sheet,
                "fps",
                &open.choice.duration(&rate),
                pm_shell::scale().colors.text,
            );
            self.sheet_host
                .enable(sheet, "import", open.choice.can_import(&rate));
            self.sheet_host.notify(cx);
            return false;
        }
        let SheetEvent::Action(action) = event else {
            return false;
        };
        if !matches!(
            action.as_str(),
            "import" | "individual" | "reimport" | "fps"
        ) {
            return false;
        }
        let rate = self.sheet_host.text(sheet, "fps");
        if action == "fps" || (action == "import" && !open.choice.can_import(&rate)) {
            return false;
        }
        let answer = open.choice.answer(action, &rate);
        let required = open.required;
        let place = open.place;
        let folder = open.folder.clone();
        let lease = open.lease.clone();
        self.close_sequence_sheet(cx);
        match answer {
            Some(Answer::Reimport) => self.pick_sequence_again(required, place, folder, cx),
            Some(answer) => {
                if let Some(mut request) = media_sequence::request(answer, place, folder) {
                    if let Some(media) = lease.map(lease_as_media) {
                        request.received = Some(media);
                    }
                    let originals = self
                        .media
                        .clone()
                        .filter(|media| {
                            self.published.as_ref().is_some_and(|p| {
                                super::panels::viewer_media_matches(media, &p.media)
                            })
                        })
                        .map(|media| Self::viewer_original_paths(&media.paths()))
                        .unwrap_or_default();
                    request.originals = originals;
                    self.run_import_requests(vec![request], cx);
                }
            }
            None => {}
        }
        true
    }

    /// Reimport…: pick frames again, then return to the same sheet.
    fn pick_sequence_again(
        &mut self,
        required: bool,
        place: Option<(f64, Option<usize>)>,
        folder: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let kind = crate::platform::PickKind::Files {
            extensions: crate::media_sequence::ACCEPT
                .into_iter()
                .map(str::to_owned)
                .collect(),
            multiple: true,
            folders: false,
        };
        self.busy = true;
        let chosen = {
            let mut platform = crate::platform::linux::io(cx);
            platform.pick(&self.window_ref(), kind)
        };
        cx.spawn(async move |this, cx| {
            let paths = chosen.recv().await.ok().and_then(Result::ok).flatten();
            let _ = this.update(cx, |editor, cx| {
                editor.busy = false;
                if let Some(paths) = paths.filter(|paths| !paths.is_empty()) {
                    editor.choose_sequence(paths, None, required, place, folder, cx);
                }
            });
        })
        .detach();
    }

    /// Space/Preview on a Project item. Quick Look is macOS-only; Linux shows
    /// an in-app still using the same thumbnail/cache paths as the panel.
    pub(super) fn toggle_project_preview(
        &mut self,
        pressed: String,
        toggle: bool,
        cx: &mut Context<Self>,
    ) {
        if toggle && self.project_preview.is_some() {
            self.project_preview = None;
            cx.notify();
            return;
        }
        let Some(runtime) = self
            .panels
            .project
            .as_ref()
            .map(|mounted| mounted.runtime.clone())
        else {
            return;
        };
        let originals = self
            .media
            .clone()
            .filter(|media| {
                self.published
                    .as_ref()
                    .is_some_and(|p| super::panels::viewer_media_matches(media, &p.media))
            })
            .map(|media| media.paths().paths.clone())
            .unwrap_or_default();
        let selection = runtime.project_selection();
        let files = crate::project_actions::preview_files(&selection, &pressed, &originals);
        if files.is_empty() {
            self.project_preview = None;
            cx.notify();
            return;
        }
        let names = self.project_asset_names();
        let index = files.iter().position(|(id, _)| id == &pressed).unwrap_or(0);
        let (id, file) = files[index].clone();
        let (kind, image) = self.preview_picture(&id, &file);
        self.project_preview = Some(ProjectPreview {
            items: files,
            index,
            name: names.get(&id).cloned().unwrap_or_else(|| id.clone()),
            kind,
            image,
        });
        cx.notify();
    }

    fn preview_picture(&self, id: &str, file: &PathBuf) -> (String, Option<PathBuf>) {
        let Some(published) = &self.published else {
            return ("media".into(), None);
        };
        let Some(record) = published
            .snapshot
            .root()
            .and_then(|root| root.get("assets"))
            .and_then(|assets| assets.get(id))
        else {
            return ("media".into(), None);
        };
        let originals = self
            .media
            .as_ref()
            .map(|media| media.paths().paths.clone())
            .unwrap_or_default();
        let source = originals.get(id).cloned().unwrap_or_else(|| file.clone());
        let Some(item) = crate::media_thumbs::item_of(id, &record, source) else {
            return ("media".into(), None);
        };
        let image = if item.kind == "image" && file.is_file() {
            Some(file.clone())
        } else {
            crate::media_thumbs::cached(&crate::media_thumbs::cache_dir(&self.profile), &item)
                .map(|(_, path)| path)
        };
        (item.kind, image)
    }

    pub(super) fn project_preview_element(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let preview = self.project_preview.as_ref()?;
        let tokens = pm_shell::scale().clone();
        let image = preview.image.clone().map(|path| {
            img(path)
                .max_w(px(420.))
                .max_h(px(260.))
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        });
        let missing = format!("No {} preview is available yet", preview.kind);
        let close = div()
            .id("project-preview-close")
            .px(px(tokens.space.sm))
            .py(px(tokens.space.xs))
            .rounded(px(tokens.radius.sm))
            .cursor_pointer()
            .child("×")
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|editor, _, _, cx| {
                    editor.project_preview = None;
                    cx.notify();
                    cx.stop_propagation();
                }),
            );
        Some(
            div()
                .id("project-preview")
                .absolute()
                .right(px(tokens.space.xl))
                .bottom(px(56.))
                .w(px(460.))
                .p(px(tokens.space.md))
                .rounded(px(tokens.radius.lg))
                .bg(rgb(tokens.colors.floating))
                .border_1()
                .border_color(rgb(tokens.colors.hairline))
                .flex()
                .flex_col()
                .gap(px(tokens.space.sm))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(tokens.typography.body))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(preview.name.clone()),
                        )
                        .child(close),
                )
                .child(
                    div()
                        .h(px(270.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(tokens.radius.md))
                        .bg(rgb(tokens.colors.window))
                        .children(image)
                        .when(preview.image.is_none(), |d| {
                            d.child(
                                div()
                                    .text_size(px(tokens.typography.minimum))
                                    .text_color(rgb(tokens.colors.muted))
                                    .child(missing),
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(px(tokens.typography.minimum))
                        .text_color(rgb(tokens.colors.muted))
                        .child(format!(
                            "{} · item {} of {}",
                            preview.kind,
                            preview.index + 1,
                            preview.items.len()
                        )),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_blueprint_matches_choice_buttons_and_rate_validation() {
        let temp = tempfile::tempdir().unwrap();
        let frames: Vec<PathBuf> = (1..=3)
            .map(|n| temp.path().join(format!("shot.{n:04}.png")))
            .collect();
        for path in &frames {
            std::fs::write(path, b"png").unwrap();
        }
        let choice = Choice::new(frames, false);
        let sheet = sequence_blueprint(&choice, "30");
        assert_eq!(sheet.title, SEQUENCE_TITLE);
        assert_eq!(sheet.footer, ["individual", "cancel", "import"]);
        assert!(sheet.rows.iter().any(|row| matches!(
            row,
            SheetRowSpec::Number(number) if number.id == "fps" && number.value == "30"
        )));
        assert!(choice.can_import("30"));
        assert!(!choice.can_import("0"));
    }

    #[test]
    fn import_requests_for_plan_keep_folders_and_place_files_once() {
        let plan = crate::media_import::Brought {
            kept: vec!["folder".into()],
            files: vec!["a.mov".into()],
            sequence: Some((vec!["f0001.png".into(), "f0002.png".into()], vec![])),
        };
        let requests = import_requests_for_plan(
            plan,
            Some((2.5, Some(0))),
            Some("bin".into()),
            BTreeMap::new(),
            Default::default(),
            None,
        );
        assert_eq!(requests.len(), 2);
        assert!(requests[0].keep_folders);
        assert_eq!(requests[0].place_at, None);
        assert_eq!(requests[1].place_at, Some(2.5));
        assert_eq!(requests[1].place_index, Some(0));
    }
}
