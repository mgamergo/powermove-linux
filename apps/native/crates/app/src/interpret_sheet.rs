//! Interpret Footage… presenter on macOS. The portable model lives in
//! `surfaces::interpret_model`; this file owns only the AppKit sheet flow.
pub(crate) use crate::surfaces::interpret_model::*;
use crate::{
    session::Controller,
    sheets::{OpenSheet, from_surface},
    surfaces::dialog_model::{DialogId, WindowId},
};
use gpui::{AppContext, Context};
use pm_model::Map;
use std::rc::Rc;

impl Controller {
    /// `Interpret Footage…` on the selected clip's asset.
    pub fn interpret_footage_sheet(&mut self, cx: &mut Context<Self>) {
        let asset = self
            .published
            .as_ref()
            .zip(self.selected.as_ref())
            .and_then(|(p, layer)| crate::colour::layer_asset(p, layer));
        match asset {
            Some(asset) => self.interpret_asset_sheet(asset, cx),
            None => {
                self.message = "Select a video or image clip to interpret".into();
                cx.notify();
            }
        }
    }
    /// `Interpret Footage…` on media `asset` (a Project panel item, or the
    /// selected clip's): its colour, alpha, frame rate, fields and pixel
    /// aspect, as one Undo step.
    pub fn interpret_asset_sheet(&mut self, asset: String, cx: &mut Context<Self>) {
        const SELECT: &str = "Only video and images can be interpreted";
        let (Some(p), Some(session)) = (self.published.clone(), self.session.clone()) else {
            return;
        };
        let record = Some(asset).and_then(|asset| {
            let record = p.snapshot.root()?.get("assets")?.get(&asset)?;
            let kind = record.get("kind")?.as_str()?.to_owned();
            matches!(kind.as_str(), "video" | "image").then(|| {
                let name = record
                    .get("name")
                    .and_then(pm_model::Node::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| asset.clone());
                let chosen = pm_render::footage::interpretation(record).unwrap_or_default();
                let sequence = pm_render::footage::is_sequence(record);
                (asset, kind == "video", name, chosen, sequence)
            })
        });
        let Some((asset, video, name, chosen, sequence)) = record else {
            self.message = SELECT.into();
            cx.notify();
            return;
        };
        let path = self.media.originals.get(&asset).cloned();
        cx.spawn(async move |this, cx| {
            // The file is read off the main thread; an offline or still file
            // opens the sheet without what "Automatic" resolves to.
            let (reading, gain_map) = cx
                .background_spawn({
                    let chosen = chosen.clone();
                    async move {
                        let reading = path
                            .clone()
                            .filter(|_| video)
                            .and_then(|p| video_reading(&p, &chosen, sequence));
                        let gain_map = path
                            .filter(|_| !video && !sequence)
                            .is_some_and(|p| pm_media::image::has_gain_map(&p).unwrap_or(false));
                        (reading, gain_map)
                    }
                })
                .await;
            let surface = surface(
                DialogId(format!("interpret:{}", session.project)),
                WindowId(session.project.clone()),
                &name,
                video,
                &chosen,
                reading.as_ref(),
                gain_map,
            );
            let opened = Chosen::shown(&surface);
            let Ok(open) = this.update(cx, |v, _| {
                let host = v.host.borrow();
                Rc::new(OpenSheet::present(
                    from_surface(&surface, &host.tokens),
                    &host.window,
                    None,
                ))
            }) else {
                return;
            };
            let actions = open.actions.clone();
            while let Ok(action) = actions.recv().await {
                match action.as_str() {
                    "cancel" => break,
                    "apply" => {
                        let chosen =
                            Chosen::read(|id| open.popup(id), open.changed_colour("alphaMatte"));
                        // Nothing changed: nothing is written, and Undo gains
                        // no step.
                        if chosen.write(&opened, &mut Map::new()) {
                            let _ = this.update(cx, |v, cx| {
                                v.change_interpretation(
                                    |p, _| {
                                        crate::colour::edit_asset_interpretation(
                                            p,
                                            &asset,
                                            |interpret| {
                                                chosen.write(&opened, interpret);
                                            },
                                        )
                                    },
                                    cx,
                                )
                            });
                        }
                        break;
                    }
                    _ => {}
                }
            }
            open.close();
        })
        .detach();
    }
}
