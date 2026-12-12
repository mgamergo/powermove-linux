//! Colour tools for pros: camera log readings, `.cube` LUTs on a layer or
//! adjustment layer, and the Scopes panel. Commands go through the kernel;
//! file reads and rasterizing run on background threads.
use crate::session::Controller;
use gpui::{AppContext, Context, Entity, prelude::*};
use pm_kernel::{Command, Published};
#[cfg(test)]
use pm_model::{Map, Value};
use pm_render::scopes::{ScopeConfig, ScopeFrame, ScopeMatrix, ScopeSignal, ScopeStage};
use pm_shell::scopes::{
    Counts, INVALID_FRAME, Kind, Menu, READ_FAILED, ScopesView, raster, reading,
};
use std::{path::PathBuf, sync::Arc, time::Duration};

pub(crate) use crate::colour_ops::*;

/// The Scopes panel's state on the controller.
#[derive(Default)]
pub struct Scopes {
    view: Option<Entity<ScopesView>>,
    /// The viewer analyzed now, and what it was asked for.
    tapped: Option<(u64, ScopeConfig)>,
    latest: Option<Arc<ScopeFrame>>,
    /// The project's defaults were applied to this document.
    defaults: Option<u64>,
    /// A frame counted for an agent's request (`count_scopes_once`).
    pub(crate) requested: Option<Result<Arc<ScopeFrame>, String>>,
}

/// What the panel's settings ask the engine to count.
fn scope_config(rec2020: bool, extended: bool, output: bool) -> ScopeConfig {
    ScopeConfig {
        stage: if output {
            ScopeStage::Output
        } else {
            ScopeStage::Picture
        },
        signal: if extended {
            ScopeSignal::Pq
        } else {
            ScopeSignal::Display
        },
        matrix: if rec2020 {
            ScopeMatrix::Rec2020
        } else {
            ScopeMatrix::Rec709
        },
        ..ScopeConfig::PANEL
    }
}

/// The More menu, as AppKit rows.
fn more_menu(rec2020: bool, extended: bool, output: bool, depth8: bool) -> Vec<serde_json::Value> {
    use serde_json::json;
    let mut range = json!({ "label": "Range: Extended", "checked": extended });
    if depth8 {
        range["disabled"] = true.into();
        range["tooltip"] = "This project has no values above SDR.".into();
    }
    vec![
        json!({ "label": "Matrix: Rec. 709", "checked": !rec2020 }),
        json!({ "label": "Matrix: Rec. 2020", "checked": rec2020 }),
        json!({ "separator": true }),
        json!({ "label": "Range: Standard", "checked": !extended }),
        range,
        json!({ "separator": true }),
        json!({ "label": "Read: Picture", "checked": !output,
            "tooltip": "The graded picture, before delivery: light above white is counted as Over." }),
        json!({ "label": "Read: Output", "checked": output,
            "tooltip": "What a delivered file holds: the project’s output tone, then the range’s limits." }),
    ]
}

/// What the Scopes panel counted, for an agent judging a grade
/// (`get_panel_state` on the Scopes panel): the stage and signal read, the
/// share of pixels Under, Over and Outside, the luma and R, G, B histograms
/// in 32 bands with their lowest and highest lit level, the waveform's range
/// in 16 vertical bands, and the vectorscope's centre, spread and hue.
/// Levels are percent of the signal range; shares are percent of pixels.
pub(crate) fn scope_summary(frame: &ScopeFrame) -> serde_json::Value {
    use serde_json::json;
    let pixels = frame.pixels.max(1) as f64;
    let share = |n: u64| (n as f64 / pixels * 1000.).round() / 10.;
    let levels = frame.config.levels.max(2) as usize;
    let level = |bin: usize| (bin as f64 / (levels - 1) as f64 * 1000.).round() / 10.;
    // On PQ a level is absolute light: its cd/m² (ST 2084) beside it.
    let pq = frame.config.signal == ScopeSignal::Pq;
    let nits = |bin: usize| {
        pq.then(|| {
            (pm_color::tonemap::pq_eotf(bin as f64 / (levels - 1) as f64) * 10.).round() / 10.
        })
    };
    let histogram = |bins: &[u32]| {
        let band = bins.len().div_ceil(32).max(1);
        let lit = |i: &usize| bins[*i] > 0;
        json!({
            "bands": bins.chunks(band)
                .map(|c| share(c.iter().map(|v| u64::from(*v)).sum()))
                .collect::<Vec<_>>(),
            "lowest": (0..bins.len()).find(lit).map(level),
            "highest": (0..bins.len()).rev().find(lit).map(level),
            "lowestNits": (0..bins.len()).find(lit).and_then(nits),
            "highestNits": (0..bins.len()).rev().find(lit).and_then(nits),
        })
    };
    // Waveform rows are levels (bottom first), columns the frame's width.
    let columns = frame.config.columns.max(1) as usize;
    let column_band = columns.div_ceil(16).max(1);
    let waveform: Vec<serde_json::Value> = (0..columns)
        .step_by(column_band)
        .map(|start| {
            let end = (start + column_band).min(columns);
            let mut lit = (0..levels).filter(|row| {
                (start..end).any(|col| {
                    frame
                        .waveform
                        .get(row * columns + col)
                        .is_some_and(|n| *n > 0)
                })
            });
            let low = lit.next();
            let high = lit.last().or(low);
            json!({"low": low.map(level), "high": high.map(level),
                "lowNits": low.and_then(nits), "highNits": high.and_then(nits)})
        })
        .collect();
    // Vectorscope: rows of Cr, columns of Cb, each -0.5..0.5 across the bins.
    let bins = frame.config.vector_bins.max(2) as usize;
    let at = |i: usize| i as f64 / (bins - 1) as f64 - 0.5;
    let (mut count, mut cb, mut cr, mut far) = (0f64, 0f64, 0f64, 0f64);
    for (i, n) in frame.vectorscope.iter().enumerate() {
        let n = f64::from(*n);
        if n == 0. {
            continue;
        }
        let (b, r) = (at(i % bins), at(i / bins));
        count += n;
        cb += b * n;
        cr += r * n;
        far = far.max((b * b + r * r).sqrt());
    }
    let (cb, cr) = if count > 0. {
        (cb / count, cr / count)
    } else {
        (0., 0.)
    };
    let round = |v: f64| (v * 1000.).round() / 1000.;
    let chroma = (cb * cb + cr * cr).sqrt();
    json!({
        "stage": if frame.config.stage == ScopeStage::Output { "Output" } else { "Picture" },
        "signal": if frame.config.signal == ScopeSignal::Pq { "PQ (absolute light)" } else { "Display" },
        "matrix": if frame.config.matrix == ScopeMatrix::Rec2020 { "Rec. 2020" } else { "Rec. 709" },
        "pixels": frame.pixels,
        "underPercent": share(u64::from(frame.under)),
        "overPercent": share(u64::from(frame.over)),
        "outsidePercent": share(u64::from(frame.outside)),
        "notFinitePercent": share(u64::from(frame.invalid)),
        "luma": histogram(&frame.luma_histogram),
        "red": histogram(&frame.histogram[0]),
        "green": histogram(&frame.histogram[1]),
        "blue": histogram(&frame.histogram[2]),
        "waveformBands": waveform,
        "vectorscope": {
            "meanCb": round(cb),
            "meanCr": round(cr),
            "meanChroma": round(chroma),
            // Degrees from +Cb toward +Cr; the skin-tone line is at 123°.
            "meanHueDegrees": (chroma > 1e-4).then(|| (cr.atan2(cb).to_degrees().rem_euclid(360.) * 10.).round() / 10.),
            "maxChroma": round(far),
        },
        "note": "Levels are percent of the signal range (on PQ also in cd/m², the *Nits members), shares percent of pixels; bands run dark to light (histograms) and left to right (waveform).",
    })
}

fn counts(frame: &ScopeFrame) -> Counts<'_> {
    Counts {
        extended: frame.config.signal == ScopeSignal::Pq,
        rec2020: frame.config.matrix == ScopeMatrix::Rec2020,
        output: frame.config.stage == ScopeStage::Output,
        columns: frame.config.columns as usize,
        levels: frame.config.levels as usize,
        vector_bins: frame.config.vector_bins as usize,
        pixels: frame.pixels,
        waveform: &frame.waveform,
        parade: [&frame.parade[0], &frame.parade[1], &frame.parade[2]],
        vectorscope: &frame.vectorscope,
        luma_histogram: &frame.luma_histogram,
        histogram: [
            &frame.histogram[0],
            &frame.histogram[1],
            &frame.histogram[2],
        ],
        under: frame.under,
        over: frame.over,
        outside: frame.outside,
    }
}

/// A panel that stops painting for this long stops the GPU analysis.
const HIDDEN: Duration = Duration::from_secs(1);

impl Controller {
    /// `Interpret Selection As`: the selected clip's camera log.
    pub fn interpret_selection(&mut self, log: Option<CameraLog>, cx: &mut Context<Self>) {
        self.change_interpretation(|p, layer| interpret_command(p, layer, log), cx);
    }

    /// `Crop to Clean Aperture`, on and off.
    pub fn crop_selection(&mut self, cx: &mut Context<Self>) {
        self.change_interpretation(clean_aperture_command, cx);
    }

    pub(crate) fn change_interpretation(
        &mut self,
        change: impl FnOnce(&Published, &str) -> Result<Command, String>,
        cx: &mut Context<Self>,
    ) {
        let (Some(p), Some(layer)) = (self.published.clone(), self.selected.clone()) else {
            self.message = "Select a video clip to interpret".into();
            cx.notify();
            return;
        };
        let command = match change(&p, &layer) {
            Ok(command) => command,
            Err(message) => {
                self.message = message;
                cx.notify();
                return;
            }
        };
        let pending = self
            .kernel
            .call(&p.project, transact(&p, "Interpret Footage", vec![command]));
        cx.spawn(async move |this, cx| {
            let result = pending.await;
            this.update(cx, |v, cx| {
                if let Some(Err(e)) = result {
                    v.message = e.to_string();
                }
                v.refresh(cx);
            })
            .ok();
        })
        .detach();
    }

    /// `Apply LUT…`: asks for a `.cube` or `.3dl` file and adds it to the
    /// selected layer, or relinks the layer's LUT whose file is missing.
    pub fn apply_lut(&mut self, cx: &mut Context<Self>) {
        let Some(layer) = self.selected.clone() else {
            self.message = "Select a layer to apply a LUT".into();
            cx.notify();
            return;
        };
        let picked = crate::platform::lut_file(&self.host.borrow().window);
        let profile = self.profile.clone();
        cx.spawn(async move |this, cx| {
            let Ok(Some(path)) = picked.recv().await else {
                return;
            };
            let name = path
                .file_name()
                .map_or_else(|| "LUT".into(), |n| n.to_string_lossy().into_owned());
            let source = path.clone();
            let retained = cx
                .background_spawn(async move { retain_lut(&profile, &source) })
                .await;
            let start = this.update(cx, |v, cx| match retained {
                Ok(retained) => {
                    let p = v.published.clone()?;
                    let asset_id = pm_kernel::new_id("lut");
                    let missing = v.offline_media();
                    match lut_commands(&p, &layer, &asset_id, &name, &retained, &missing) {
                        // The media refresh resolves the new asset's sourcePath.
                        Ok(commands) => Some(
                            v.kernel
                                .call(&p.project, transact(&p, "Apply LUT", commands)),
                        ),
                        Err(message) => {
                            v.message = message;
                            cx.notify();
                            None
                        }
                    }
                }
                Err(message) => {
                    v.message = message;
                    cx.notify();
                    None
                }
            });
            if let Ok(Some(pending)) = start {
                let result = pending.await;
                this.update(cx, |v, cx| {
                    if let Some(Err(e)) = result {
                        v.message = e.to_string();
                    }
                    v.refresh(cx);
                })
                .ok();
            }
        })
        .detach();
    }

    /// Import CDL…: a `.cc`, `.cdl` or `.ccc` onto the selected layer's
    /// Color Wheels. `path` is the agent's file; a person picks one.
    pub fn import_cdl(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some(layer) = self.selected.clone() else {
            self.message = "Select a layer to import a CDL onto".into();
            cx.notify();
            return;
        };
        let picked = match path {
            Some(path) => {
                let (tx, rx) = async_channel::bounded(1);
                let _ = tx.try_send(Some(path));
                rx
            }
            None => crate::platform::cdl_file(&self.host.borrow().window),
        };
        cx.spawn(async move |this, cx| {
            let Ok(Some(path)) = picked.recv().await else {
                return;
            };
            let read = cx
                .background_spawn(async move {
                    let text = std::fs::read_to_string(&path)
                        .map_err(|e| format!("The CDL can’t be read: {e}."))?;
                    pm_color::cdl::parse(&text)
                })
                .await;
            let start = this.update(cx, |v, cx| {
                let p = v.published.clone()?;
                match read.and_then(|cdl| cdl_commands(&p, &layer, &cdl, v.time())) {
                    Ok(commands) => {
                        v.message = String::new();
                        Some(
                            v.kernel
                                .call(&p.project, transact(&p, "Import CDL", commands)),
                        )
                    }
                    Err(message) => {
                        v.message = message;
                        cx.notify();
                        None
                    }
                }
            });
            if let Ok(Some(pending)) = start {
                let result = pending.await;
                this.update(cx, |v, cx| {
                    if let Some(Err(e)) = result {
                        v.message = e.to_string();
                    }
                    v.refresh(cx);
                })
                .ok();
            }
        })
        .detach();
    }

    /// Export CDL…: the selected layer's Color Wheels at the playhead as a
    /// `.cc` (or `.cdl` by its name). `path` is the agent's file, which must
    /// not exist yet; a person names one in a save panel.
    pub fn export_cdl(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        let (Some(layer), Some(p)) = (self.selected.clone(), self.published.clone()) else {
            self.message = "Select a layer to export its CDL".into();
            cx.notify();
            return;
        };
        let cdl = match layer_cdl(&p, &layer, self.time()) {
            Ok(cdl) => cdl,
            Err(message) => {
                self.message = message;
                cx.notify();
                return;
            }
        };
        let agent = path.is_some();
        let picked = match path {
            Some(path) => {
                let (tx, rx) = async_channel::bounded(1);
                let _ = tx.try_send(Some(path));
                rx
            }
            None => {
                let name = format!("{}.cc", cdl.id.as_deref().unwrap_or("Grade"));
                crate::platform::paths_named(&self.host.borrow().window, true, &name)
            }
        };
        cx.spawn(async move |this, cx| {
            let Ok(Some(path)) = picked.recv().await else {
                return;
            };
            let written = cx
                .background_spawn(async move {
                    if agent && path.exists() {
                        return Err("A file is already there; choose another name.".to_owned());
                    }
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let text = pm_color::cdl::write(&cdl, pm_color::cdl::Layout::of(&name));
                    std::fs::write(&path, text)
                        .map_err(|e| format!("The CDL can’t be written: {e}."))
                })
                .await;
            this.update(cx, |v, cx| {
                v.message = written.err().unwrap_or_default();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Counts the viewer's current frame once for an agent, whether or not
    /// the Scopes panel shows: with the panel's settings when it has them,
    /// the project's defaults otherwise (an HDR project on Rec. 2020 PQ).
    /// The answer lands in `scopes.requested`; the panel's own tap is taken
    /// again at its next paint. `false` when no viewer draws.
    pub(crate) fn count_scopes_once(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(viewer) = &self.viewer else {
            return false;
        };
        let config = match &self.scopes.view {
            Some(view) => {
                let s = view.read(cx);
                scope_config(s.rec2020, s.extended, s.output)
            }
            None => {
                let hdr = self.project_output.hdr();
                scope_config(hdr, hdr, false)
            }
        };
        let (frames, inbox) = async_channel::bounded(1);
        if viewer.scopes(Some((config, frames))).is_err() || viewer.capture_next().is_err() {
            return false;
        }
        self.scopes.tapped = None;
        self.scopes.requested = None;
        cx.spawn(async move |this, cx| {
            let result = inbox
                .recv()
                .await
                .unwrap_or_else(|_| Err("no frame".into()));
            this.update(cx, |v, cx| {
                v.scopes.requested = Some(result.map(Arc::new));
                // The panel takes its own tap again; with no panel, none stays.
                if let Some(viewer) = &v.viewer {
                    viewer.scopes(None).ok();
                }
                v.tap_scopes(cx);
            })
            .ok();
        })
        .detach();
        true
    }

    /// The Scopes panel's content, and its tap on the viewer.
    pub fn scopes_panel(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let view = self.scopes_view(cx);
        let tokens = self.host.borrow().tokens.clone();
        view.update(cx, |view, _| view.tokens = tokens);
        // An HDR project reads as Rec. 2020, on the extended range.
        if let Some(p) = self.published.clone()
            && self.scopes.defaults != Some(p.snapshot.doc_id)
        {
            self.scopes.defaults = Some(p.snapshot.doc_id);
            let hdr = self.project_output.hdr();
            view.update(cx, |view, _| {
                view.rec2020 = hdr;
                view.extended = hdr;
            });
        }
        self.tap_scopes(cx);
        view.into_any_element()
    }

    /// The panel header's Scope pop-up and More menu.
    pub fn scopes_header(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let view = self.scopes_view(cx);
        view.update(cx, |view, cx| view.header(cx))
            .into_any_element()
    }

    fn scopes_view(&mut self, cx: &mut Context<Self>) -> Entity<ScopesView> {
        if let Some(view) = &self.scopes.view {
            return view.clone();
        }
        let tokens = self.host.borrow().tokens.clone();
        let controller = cx.entity().downgrade();
        let view = cx.new(|_| {
            let mut view = ScopesView::new(tokens);
            view.on_menu(move |menu, window, cx| {
                controller
                    .update(cx, |v, cx| v.scopes_menu(menu, window, cx))
                    .ok();
            });
            view
        });
        self.scopes.view = Some(view.clone());
        view
    }

    fn scopes_menu(&mut self, menu: Menu, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let Some(view) = self.scopes.view.clone() else {
            return;
        };
        let (kind, rec2020, extended, output) = {
            let view = view.read(cx);
            (view.kind, view.rec2020, view.extended, view.output)
        };
        let this = cx.entity().downgrade();
        match menu {
            Menu::Scope => {
                let options: Vec<_> = Kind::ALL
                    .iter()
                    .map(|k| serde_json::json!({ "label": k.label(), "checked": *k == kind }))
                    .collect();
                crate::v4_native::menu(window, &options, cx, move |chosen, cx| {
                    let Some(kind) = chosen.and_then(|i| Kind::ALL.get(i).copied()) else {
                        return;
                    };
                    this.update(cx, |v, cx| {
                        view.update(cx, |view, _| view.kind = kind);
                        v.draw_scope(None, cx);
                    })
                    .ok();
                });
            }
            Menu::More => {
                let depth8 = self
                    .published
                    .as_ref()
                    .and_then(|p| p.snapshot.root())
                    .and_then(|root| root.get("colorDepth"))
                    .is_some_and(|d| d.to_value().as_f64() == Some(8.));
                let options = more_menu(rec2020, extended, output, depth8);
                crate::v4_native::menu(window, &options, cx, move |chosen, cx| {
                    let (rec2020, extended, output) = match chosen {
                        Some(0) => (false, extended, output),
                        Some(1) => (true, extended, output),
                        Some(3) => (rec2020, false, output),
                        Some(4) => (rec2020, true, output),
                        Some(6) => (rec2020, extended, false),
                        Some(7) => (rec2020, extended, true),
                        _ => return,
                    };
                    this.update(cx, |v, cx| {
                        view.update(cx, |view, _| {
                            view.rec2020 = rec2020;
                            view.extended = extended;
                            view.output = output;
                        });
                        v.tap_scopes(cx);
                    })
                    .ok();
                });
            }
        }
    }

    /// Keeps the engine's tap on this viewer, with the panel's settings.
    fn tap_scopes(&mut self, cx: &mut Context<Self>) {
        let (Some(view), Some(viewer)) = (&self.scopes.view, &self.viewer) else {
            return;
        };
        let settings = view.read(cx);
        let config = scope_config(settings.rec2020, settings.extended, settings.output);
        let wanted = (viewer.identity(), config);
        if self.scopes.tapped == Some(wanted) {
            return;
        }
        let (frames, inbox) = async_channel::bounded(1);
        if viewer.scopes(Some((config, frames))).is_err() {
            return;
        }
        self.scopes.tapped = Some(wanted);
        cx.spawn(async move |this, cx| {
            while let Ok(result) = inbox.recv().await {
                let stop = this
                    .update(cx, |v, cx| v.scope_result(result, cx))
                    .unwrap_or(true);
                if stop {
                    break;
                }
            }
        })
        .detach();
    }

    /// Returns whether the panel stopped showing.
    fn scope_result(
        &mut self,
        result: pm_engine_service::ScopeResult,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(view) = self.scopes.view.clone() else {
            return true;
        };
        if view.read(cx).painted().elapsed() > HIDDEN {
            if let Some(viewer) = &self.viewer {
                viewer.scopes(None).ok();
            }
            self.scopes.tapped = None;
            return true;
        }
        match result {
            Ok(frame) if frame.invalid > 0 => {
                self.message = format!("Scopes: {} pixels are not finite", frame.invalid);
                view.update(cx, |view, cx| view.fail(INVALID_FRAME, cx));
            }
            Ok(frame) => self.draw_scope(Some(Arc::new(frame)), cx),
            Err(error) => {
                self.message = format!("Scopes: {error}");
                view.update(cx, |view, cx| view.fail(READ_FAILED, cx));
            }
        }
        false
    }

    fn draw_scope(&mut self, frame: Option<Arc<ScopeFrame>>, cx: &mut Context<Self>) {
        if frame.is_some() {
            self.scopes.latest = frame;
        }
        let (Some(frame), Some(view)) = (self.scopes.latest.clone(), self.scopes.view.clone())
        else {
            return;
        };
        let kind = view.read(cx).kind;
        let colors = self.host.borrow().tokens.colors.clone();
        cx.spawn(async move |_, cx| {
            let (image, values) = cx
                .background_spawn(async move {
                    let counts = counts(&frame);
                    (raster(&counts, kind, &colors), reading(&counts, kind))
                })
                .await;
            view.update(cx, |view, cx| {
                if view.kind == kind {
                    view.show(image, values, cx);
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
#[path = "colour_tests.rs"]
mod tests;
