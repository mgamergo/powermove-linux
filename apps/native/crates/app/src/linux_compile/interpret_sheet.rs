//! Interpret Footage on the Linux controller. The portable form model lives
//! in `surfaces::interpret_model`; this file owns only GPUI sheet presentation,
//! metadata probing and the single history write.
use crate::seams::modal::ModalHost;
use crate::seams::sheet::{SheetEvent, SheetHost, surface_blueprint};
use crate::session::Controller;
use crate::surfaces::dialog_model::{DialogId, WindowId};
use crate::surfaces::interpret_model::{Chosen, surface, video_reading};
use gpui::Context;
use pm_model::Map;

fn interpret_asset_command(
    published: &pm_kernel::Published,
    asset_id: &str,
    edit: impl FnOnce(&mut Map),
) -> Result<pm_kernel::Command, String> {
    let root = published.snapshot.root().ok_or("Project closed")?;
    let saved = root
        .get("assets")
        .and_then(|assets| assets.get(asset_id))
        .and_then(|asset| asset.get("interpret"))
        .map(pm_model::Node::to_value);
    let mut interpret = saved
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_else(Map::new);
    edit(&mut interpret);
    Ok(pm_kernel::MediaCommand::SetInterpretation {
        asset_id: asset_id.into(),
        interpret: (!interpret.is_empty()).then_some(pm_model::Value::Object(interpret)),
    }
    .into())
}

impl Controller {
    /// `Interpret Footage…` on media `asset`. File metadata is read off the
    /// main thread; Apply writes one Interpret Footage history step.
    pub(crate) fn interpret_asset_sheet(
        &mut self,
        asset: String,
        cx: &mut Context<Self>,
    ) {
        const SELECT: &str = "Only video and images can be interpreted";
        if self.interpret_opening {
            return;
        }
        let Some(published) = self.published.clone() else {
            return;
        };
        let record = published.snapshot.root().and_then(|root| {
            let record = root.get("assets")?.get(&asset)?;
            let kind = record.get("kind")?.as_str()?.to_owned();
            matches!(kind.as_str(), "video" | "image").then(|| {
                let name = record
                    .get("name")
                    .and_then(pm_model::Node::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| asset.clone());
                let chosen = pm_render::footage::interpretation(record).unwrap_or_default();
                let sequence = pm_render::footage::is_sequence(record);
                (kind == "video", name, chosen, sequence)
            })
        });
        let Some((video, name, chosen, sequence)) = record else {
            self.message = SELECT.into();
            cx.notify();
            return;
        };
        let entry = published.media.get(&asset).cloned();
        let project = published.project.clone();
        let owner_key = self.shell_window_id(cx);
        self.interpret_opening = true;
        cx.spawn(async move |this, cx| {
            let (reading, gain_map) = cx
                .background_executor()
                .spawn({
                    let chosen = chosen.clone();
                    async move {
                        let media = entry.and_then(|entry| {
                            if let pm_kernel::project_io::MediaSource::File { path, .. } =
                                &entry.source
                            {
                                return Some((path.clone(), None));
                            }
                            let temporary = tempfile::Builder::new()
                                .prefix("powermove-interpret-")
                                .tempdir()
                                .ok()?;
                            let path = temporary.path().join("media");
                            entry.copy_to(&path).ok()?;
                            Some((path, Some(temporary)))
                        });
                        let path = media.as_ref().map(|(path, _)| path.clone());
                        let reading = path.clone().filter(|_| video).and_then(|path| {
                            video_reading(&path, &chosen, sequence)
                        });
                        let gain_map = path.filter(|_| !video && !sequence).is_some_and(|path| {
                            pm_media::image::has_gain_map(&path).unwrap_or(false)
                        });
                        drop(media);
                        (reading, gain_map)
                    }
                })
                .await;
            let _ = this.update(cx, |controller, cx| {
                controller.interpret_opening = false;
                controller.open_interpret_sheet(
                    owner_key, project, asset, name, video, chosen, reading, gain_map, cx,
                );
            });
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn open_interpret_sheet(
        &mut self,
        owner_key: u64,
        project: String,
        asset: String,
        name: String,
        video: bool,
        chosen: pm_media::interpret::Interpretation,
        reading: Option<pm_media::interpret::VideoReading>,
        gain_map: bool,
        cx: &mut Context<Self>,
    ) {
        let owner = crate::seams::window::WindowRef::new(owner_key);
        if self
            .compile_sheet_host
            .borrow()
            .modal()
            .active(&owner)
            .is_some()
        {
            return;
        }
        let dialog = surface(
            DialogId(format!("interpret:{project}")),
            WindowId(project),
            &name,
            video,
            &chosen,
            reading.as_ref(),
            gain_map,
        );
        let opened = Chosen::shown(&dialog);
        let open = match self.compile_sheet_host.borrow_mut().open_blueprint(
            &owner,
            surface_blueprint(&dialog),
            None,
        ) {
            Ok(open) => open,
            Err(error) => {
                self.message = format!("The Interpret Footage sheet could not open: {error}");
                cx.notify();
                return;
            }
        };
        let sheet = open.id;
        let events = open.events.clone();
        self.compile_sheet_host.borrow().notify(cx);
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let close = matches!(event, SheetEvent::Cancelled)
                    || matches!(&event, SheetEvent::Action(id) if id == "cancel" || id == "apply");
                let apply = matches!(&event, SheetEvent::Action(id) if id == "apply");
                let _ = this.update(cx, |controller, cx| {
                    if apply {
                        let chosen = Chosen::read(
                            |id| controller.compile_sheet_host.borrow().popup(sheet, id),
                            controller
                                .compile_sheet_host
                                .borrow()
                                .changed_colour(sheet, "alphaMatte"),
                        );
                        if chosen.write(&opened, &mut Map::new())
                            && let Some(published) = controller.published.clone()
                        {
                            match interpret_asset_command(&published, &asset, |interpret| {
                                chosen.write(&opened, interpret);
                            }) {
                                Ok(command) => {
                                    let expected_revision = Some(published.revision());
                                    controller.compile_kernel_call(
                                        pm_kernel::Call::Transact {
                                            label: Some("Interpret Footage".into()),
                                            body: vec![command].into(),
                                            expected_revision,
                                        },
                                        cx,
                                    );
                                }
                                Err(message) => controller.message = message,
                            }
                        }
                    }
                    if close {
                        controller.compile_sheet_host.borrow_mut().close(sheet);
                        controller.compile_sheet_host.borrow().notify(cx);
                        cx.notify();
                    }
                });
                if close {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }
}
