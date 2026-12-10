//! Linux compile-closure builtins host. This runs the real pm-builtins panel
//! runtime for the controller; extension hosting remains capability-gated off.
use crate::session::Controller;
use gpui::Context;
use serde_json::json;
use std::sync::Arc;

pub struct Host {
    pub export_tasks: std::sync::Arc<std::sync::Mutex<pm_promedia::tasks::BackgroundTasks>>,
    pub media_observed: bool,
    pub runtime: Option<Arc<pm_builtins::Builtins>>,
    pub publications: usize,
    pub platform_requests: usize,
    pub fact_updates: usize,
}

impl Default for Host {
    fn default() -> Self {
        Self {
            export_tasks: Default::default(),
            media_observed: false,
            runtime: None,
            publications: 0,
            platform_requests: 0,
            fact_updates: 0,
        }
    }
}

impl Controller {
    fn ensure_builtins_runtime(&mut self) -> Option<Arc<pm_builtins::Builtins>> {
        if let Some(runtime) = &self.builtins.runtime {
            return Some(runtime.clone());
        }
        let project = self.session.as_ref()?.project.clone();
        let mut runtime = match pm_builtins::Builtins::new(self.kernel.clone(), &project, || {}) {
            Ok(runtime) => runtime,
            Err(error) => {
                self.message = format!("Could not start panels: {error}");
                return None;
            }
        };
        runtime.refuse_extension_hosting(crate::seams::extensions::LINUX_UNAVAILABLE);
        if let Err(error) = runtime.mount("inspector") {
            self.message = format!("Could not mount Inspector: {error}");
        }
        let runtime = Arc::new(runtime);
        self.builtins.runtime = Some(runtime.clone());
        Some(runtime)
    }

    fn builtins_facts(&self) -> serde_json::Value {
        let status = self.viewer.as_ref().map(|viewer| viewer.status());
        let channels = crate::viewer2::CHANNELS
            .iter()
            .find(|(mode, _, _)| *mode == self.channels)
            .map_or("viewer.showRGB", |(_, _, command)| command);
        let effective = status
            .as_ref()
            .map(|status| status.effective_quality)
            .filter(|quality| *quality > 0.)
            .unwrap_or(1.);
        json!({
            "time": self.time(),
            "playing": self.playing(),
            "looping": self.playback.looping,
            "channels": channels,
            "effectiveQuality": effective,
            "stage": self.view.stage,
            "timelineShown": self.timeline_shown,
        })
    }

    /// One transport/view tick into the real builtins runtime. The compile
    /// shell mounts Inspector as its minimal coherent panel set; richer panel
    /// mounting belongs with the product workspace handoff.
    pub fn tick_builtins(&mut self, cx: &mut Context<Self>) {
        let Some(runtime) = self.ensure_builtins_runtime() else {
            return;
        };
        let facts = self.builtins_facts();
        let time = facts["time"].as_f64().unwrap_or(0.);
        let playing = facts["playing"].as_bool().unwrap_or(false);
        // Wait with a thread-local waker rather than a GPUI task waker: the
        // runtime worker can close after this window's scheduler, and waking a
        // stale scheduler then is both useless and nondeterministic.
        cx.background_executor()
            .spawn(async move {
                runtime.update_facts(facts);
                if let Some(Ok(ticket)) = runtime.follow_time("inspector", time, playing) {
                    let _ = pollster::block_on(ticket);
                }
            })
            .detach();
        self.builtins.fact_updates += 1;
    }

    /// Publishes current project facts to every mounted builtin panel.
    pub fn update_builtins(&mut self, cx: &mut Context<Self>) {
        let Some(runtime) = self.ensure_builtins_runtime() else {
            return;
        };
        let facts = self.builtins_facts();
        cx.background_executor()
            .spawn(async move {
                runtime.update_facts(facts);
                for (_, ticket) in runtime.publish() {
                    if let Ok(ticket) = ticket {
                        let _ = pollster::block_on(ticket);
                    }
                }
            })
            .detach();
        self.builtins.fact_updates += 1;
    }

    /// Drains panel publications and platform requests produced by the real
    /// runtime. UI mounting of those publications joins with the workspace
    /// panel surface; requests are counted rather than executed here so
    /// capability-gated extension behavior cannot escape through this host.
    pub fn drain_builtins(&mut self, _cx: &mut Context<Self>) {
        let Some(runtime) = self.builtins.runtime.clone() else {
            return;
        };
        self.builtins.publications += runtime.take_publications().len();
        self.builtins.platform_requests += runtime.take_platform_requests().len();
    }

    /// Zooms the portable viewer placement. Persistence of that placement
    /// through the workspace/navigation write path is still a product-shell
    /// boundary; the navigation math and controller state are real.
    pub(crate) fn step_zoom(
        &mut self,
        factor: f64,
        to: Option<f64>,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let stage = self.view.stage;
        let center = gpui::point(
            gpui::px((stage[0] / 2.) as f32),
            gpui::px((stage[1] / 2.) as f32),
        );
        let current = self.view.scale.get();
        let factor = to.map_or(factor, |to| to / current.max(f64::MIN_POSITIVE));
        let limit = 64.;
        let at = window.mouse_position();
        self.view
            .navigate(crate::gizmo::Navigate::Zoom { factor, at }, center, limit);
        cx.notify();
    }
}
