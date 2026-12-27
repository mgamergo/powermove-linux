//! Window ▸ Panels ▸ Performance (S115) over pm-services
//! `maintenance::Performance`. It only observes: sampling runs at most twice a
//! second and stops while the panel isn't painted, so the panel never costs
//! what it measures. Counters the native engine doesn't report read `—`.
use gpui::{prelude::*, *};
use pm_services::{
    ServiceErrorCode,
    surface_backing::{
        copy::PERFORMANCE_LABELS,
        maintenance::{Metric, Performance, PerformanceSample},
    },
};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

const SAMPLE: Duration = Duration::from_millis(500);
/// A panel that stops painting for this long stops sampling.
const HIDDEN: Duration = Duration::from_secs(1);
#[cfg(target_os = "macos")]
const NOT_REPORTED: &str = "Not available on this Mac.";
#[cfg(target_os = "linux")]
const NOT_REPORTED: &str = "Not available on Linux.";

/// What the host can measure for one sample. `None` is rendered as unavailable,
/// never as an invented value.
pub(crate) struct PerfFacts {
    pub playing: bool,
    pub presented: u64,
    pub frame_ms: Option<f64>,
    pub layers: u64,
    pub keyframes: Option<u64>,
}

/// The host surface the Performance panel samples. The sampler and reducer are
/// shared by the macOS session controller and the Linux editor.
pub(crate) trait PerfPanelController: Sized + 'static {
    fn perf_tokens(&self) -> pm_design::Tokens;
    fn perf_project_open(&self) -> bool;
    fn perf_state(&mut self) -> &mut State;
    fn perf_facts(&self) -> PerfFacts;
}

#[cfg(any(
    target_os = "macos",
    target_os = "linux"
))]
impl PerfPanelController for crate::session::Controller {
    fn perf_tokens(&self) -> pm_design::Tokens {
        self.host.borrow().tokens.clone()
    }

    fn perf_project_open(&self) -> bool {
        self.session.is_some()
    }

    fn perf_state(&mut self) -> &mut State {
        &mut self.perf
    }

    fn perf_facts(&self) -> PerfFacts {
        let status = self.viewer.as_ref().map(|viewer| viewer.status());
        #[cfg(target_os = "macos")]
        let (playing, frame_ms) = (
            status.as_ref().is_some_and(|s| {
                s.clock
                    .is_some_and(|c| c.state == pm_protocol::clock::TransportState::Playing)
            }),
            status
                .as_ref()
                .and_then(|s| s.frame.as_ref())
                .and_then(|f| f.worker_to_completion_ms),
        );
        #[cfg(target_os = "linux")]
        let (playing, frame_ms) = (status.as_ref().is_some_and(|s| s.playing), None);
        PerfFacts {
            playing,
            presented: status.as_ref().map_or(0, |s| s.presented),
            frame_ms,
            layers: self.layers().len() as u64,
            keyframes: Some(self.keyframes as u64),
        }
    }
}

#[derive(Default)]
pub struct State {
    perf: Performance,
    painted: Option<Instant>,
    /// Presented-frame count and when it was read, for the frame rate.
    last: Option<(Instant, u64)>,
    started: Option<Instant>,
}

pub(crate) fn panel<H: PerfPanelController>(
    v: &mut H,
    id: &str,
    cx: &mut Context<H>,
) -> Option<AnyElement> {
    (id == "perf").then(|| render(v, cx))
}

fn render<H: PerfPanelController>(v: &mut H, cx: &mut Context<H>) -> AnyElement {
    let t = v.perf_tokens();
    if !v.perf_project_open() {
        v.perf_state().perf.visible = false;
        return pm_shell::kit::empty_state(
            &t,
            "speed",
            "No Project Open",
            "Open a project to see its performance.",
        )
        .size_full()
        .justify_center()
        .p(px(t.metrics.inset))
        .into_any_element();
    }
    v.perf_state().painted = Some(Instant::now());
    if !v.perf_state().perf.visible {
        v.perf_state().perf.visible = true;
        start(cx);
    }
    let (c, m) = (&t.colors, &t.metrics);
    let sample = v.perf_state().perf.sample.as_ref();
    let mut card = div()
        .flex_none()
        .flex()
        .flex_col()
        .rounded(px(t.radius.lg))
        .bg(rgb(c.fill))
        .border_1()
        .border_color(rgb(c.hairline))
        .overflow_hidden();
    for (idx, (key, label)) in PERFORMANCE_LABELS.iter().enumerate() {
        let metric = sample.and_then(|s| s.metrics.get(*key));
        let value = metric.and_then(text);
        let spoken = format!(
            "{label}, {}",
            value.clone().unwrap_or("not available".into())
        );
        if idx > 0 {
            card = card.child(
                div()
                    .h(px(m.border))
                    .mx(px(m.inset))
                    .bg(rgb(c.hairline)),
            );
        }
        card = card.child(
            div()
                .id(*key)
                .role(Role::Row)
                .aria_label(spoken)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(t.space.md))
                .h(px(m.row))
                .px(px(m.inset))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(c.secondary))
                        .child(*label),
                )
                .child({
                    let unreported = matches!(metric, Some(Metric::Unavailable(_)));
                    div()
                        .id(SharedString::from(format!("{key}-value")))
                        .flex_none()
                        .font_features(pm_shell::kit::tabular())
                        .when_some(value.clone(), |d, value| d.text_color(rgb(c.text)).child(value))
                        .when(value.is_none(), |d| d.text_color(rgb(c.muted)).child("—"))
                        .when(unreported, |d| {
                            d.tooltip(pm_shell::view::tooltip(&t, NOT_REPORTED))
                        })
                }),
        );
    }
    div()
        .id("performance")
        .role(Role::Table)
        .aria_label("Performance")
        .size_full()
        .flex()
        .flex_col()
        .overflow_y_scroll()
        .p(px(m.inset))
        .text_size(px(t.typography.body))
        .child(card)
        .into_any_element()
}

fn text(metric: &Metric) -> Option<String> {
    match metric {
        Metric::Count(n) => Some(n.to_string()),
        Metric::PerSecond(n) => Some(format!("{} fps", n.round())),
        Metric::Milliseconds(n) => Some(format!("{n:.2} ms")),
        Metric::Unavailable(_) => None,
    }
}

/// Samples while the panel is painted; ends itself once it isn't.
fn start<H: PerfPanelController>(cx: &mut Context<H>) {
    cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor().timer(SAMPLE).await;
            let alive = this.update(cx, |v, cx| {
                if v.perf_state().painted.is_none_or(|p| p.elapsed() > HIDDEN) {
                    v.perf_state().perf.visible = false;
                    v.perf_state().last = None;
                    return false;
                }
                let sample = sample(v);
                if v.perf_state().perf.observe(sample).unwrap_or(false) {
                    cx.notify();
                }
                true
            });
            if !matches!(alive, Ok(true)) {
                break;
            }
        }
    })
    .detach();
}

fn sample<H: PerfPanelController>(v: &mut H) -> PerformanceSample {
    let now = Instant::now();
    let started = *v.perf_state().started.get_or_insert(now);
    let facts = v.perf_facts();
    let mut metrics = BTreeMap::new();
    if facts.playing {
        if let Some((at, before)) = v.perf_state().last {
            let seconds = now.duration_since(at).as_secs_f64();
            if seconds > 0. {
                let rate = facts.presented.saturating_sub(before) as f64 / seconds;
                metrics.insert("frame_rate".into(), Metric::PerSecond(rate));
            }
        }
        if let Some(ms) = facts.frame_ms.filter(|ms| ms.is_finite() && *ms >= 0.) {
            metrics.insert("frame_time".into(), Metric::Milliseconds(ms));
        }
    }
    v.perf_state().last = Some((now, facts.presented));
    for key in [
        "draw_calls",
        "effect_passes",
        "gpu_programs",
        "raster_cache",
    ] {
        metrics.insert(
            key.into(),
            Metric::Unavailable(ServiceErrorCode::Unavailable),
        );
    }
    metrics.insert("layers".into(), Metric::Count(facts.layers));
    metrics.insert(
        "keyframes".into(),
        facts
            .keyframes
            .map(Metric::Count)
            .unwrap_or(Metric::Unavailable(ServiceErrorCode::Unavailable)),
    );
    PerformanceSample {
        at_ms: now.duration_since(started).as_millis() as u64 + SAMPLE.as_millis() as u64,
        metrics,
    }
}

#[cfg(test)]
mod tests {
    use super::{Metric, PerfFacts, text};

    #[test]
    fn values_read_as_the_spec_writes_them() {
        assert_eq!(text(&Metric::PerSecond(59.6)).as_deref(), Some("60 fps"));
        assert_eq!(text(&Metric::Milliseconds(4.0)).as_deref(), Some("4.00 ms"));
        assert_eq!(text(&Metric::Count(12)).as_deref(), Some("12"));
        assert_eq!(
            text(&Metric::Unavailable(
                pm_services::ServiceErrorCode::Unavailable
            )),
            None
        );
    }

    struct Host {
        state: super::State,
        facts: PerfFacts,
    }

    impl super::PerfPanelController for Host {
        fn perf_tokens(&self) -> pm_design::Tokens {
            pm_shell::scale().clone()
        }

        fn perf_project_open(&self) -> bool {
            true
        }

        fn perf_state(&mut self) -> &mut super::State {
            &mut self.state
        }

        fn perf_facts(&self) -> PerfFacts {
            PerfFacts {
                playing: self.facts.playing,
                presented: self.facts.presented,
                frame_ms: self.facts.frame_ms,
                layers: self.facts.layers,
                keyframes: self.facts.keyframes,
            }
        }
    }

    #[test]
    fn samples_report_measured_facts_and_mark_the_rest_unavailable() {
        let mut host = Host {
            state: super::State::default(),
            facts: PerfFacts {
                playing: true,
                presented: 30,
                frame_ms: Some(8.5),
                layers: 3,
                keyframes: None,
            },
        };
        host.state.last = Some((
            std::time::Instant::now() - std::time::Duration::from_secs(1),
            0,
        ));
        let sample = super::sample(&mut host);
        assert_eq!(sample.metrics["layers"], Metric::Count(3));
        assert_eq!(sample.metrics["frame_time"], Metric::Milliseconds(8.5));
        assert!(matches!(
            sample.metrics["frame_rate"],
            Metric::PerSecond(rate) if rate > 29. && rate < 31.
        ));
        assert!(matches!(
            sample.metrics["keyframes"],
            Metric::Unavailable(_)
        ));
        assert!(matches!(
            sample.metrics["gpu_programs"],
            Metric::Unavailable(_)
        ));
    }
}
