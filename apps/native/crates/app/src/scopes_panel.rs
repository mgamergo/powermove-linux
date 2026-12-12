//! The Linux Scopes panel host. The plot and accessibility model are the
//! shared GPUI `pm_shell::scopes` view; this module owns only the platform
//! seams: the viewer runtime tap, Linux context-menu commands, hidden-panel
//! lifetime and background rasterization. Keeping those seams behind a small
//! controller trait lets the later shared controller mount the same panel
//! rather than reimplementing it inside the Linux editor.
use gpui::{prelude::*, *};
use pm_engine_service::runtime::ViewerRuntime;
use pm_render::scopes::{ScopeConfig, ScopeFrame, ScopeMatrix, ScopeSignal, ScopeStage};
use pm_shell::scopes::{
    Counts, INVALID_FRAME, Kind, Menu, READ_FAILED, ScopesView, raster, reading,
};
use std::{sync::Arc, time::Duration};

/// A panel that stops painting for this long stops the GPU analysis.
const HIDDEN: Duration = Duration::from_secs(1);
const WATCH: Duration = Duration::from_millis(250);

/// The Scopes panel's state on its controller.
#[derive(Default)]
pub struct State {
    pub(crate) view: Option<Entity<ScopesView>>,
    /// The viewer analyzed now, and what it was asked for.
    tapped: Option<(u64, ScopeConfig)>,
    latest: Option<Arc<ScopeFrame>>,
    /// The project's defaults were applied to this document.
    defaults: Option<u64>,
    watching: bool,
    /// Incremented for every installed tap: results an older tap's receiver
    /// still delivers are dropped with its generation.
    tap_generation: u64,
    /// Incremented whenever the displayed plot becomes invalid: raster
    /// completions carry the series they started with and apply only while
    /// they are still the newest.
    series: u64,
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

/// The host surface the shared Scopes panel needs. Implementations answer
/// from their own session/editor state; no Linux editor type is part of the
/// panel itself.
pub(crate) trait ScopesPanelController: Sized + 'static {
    fn scopes_tokens(&self) -> pm_design::Tokens;
    fn scopes_project_hdr(&self) -> bool;
    fn scopes_document(&self) -> Option<u64>;
    fn scopes_depth8(&self) -> bool;
    fn scopes_runtime(&self) -> Option<Arc<dyn ViewerRuntime>>;
    fn scopes_state(&mut self) -> &mut State;
    fn scopes_message(&mut self, message: String, cx: &mut Context<Self>);
    fn scopes_context_menu(
        &self,
        entries: &[pm_shell::MenuEntry],
        x: f32,
        y: f32,
        cx: &mut Context<Self>,
    );
    fn scopes_request_preview(&mut self, cx: &mut Context<Self>);
}

impl ScopesPanelController for crate::session::Controller {
    fn scopes_tokens(&self) -> pm_design::Tokens {
        pm_shell::scale().clone()
    }

    fn scopes_project_hdr(&self) -> bool {
        self.published
            .as_ref()
            .and_then(|published| published.snapshot.root())
            .is_some_and(|root| pm_kernel::model::project_output(root).hdr())
    }

    fn scopes_document(&self) -> Option<u64> {
        self.published
            .as_ref()
            .map(|published| published.snapshot.doc_id)
    }

    fn scopes_depth8(&self) -> bool {
        self.published
            .as_ref()
            .and_then(|published| published.snapshot.root())
            .and_then(|root| root.get("colorDepth"))
            .is_some_and(|depth| depth.to_value().as_f64() == Some(8.))
    }

    fn scopes_runtime(&self) -> Option<Arc<dyn pm_engine_service::runtime::ViewerRuntime>> {
        self.viewer.clone()
    }

    fn scopes_state(&mut self) -> &mut crate::scopes_panel::State {
        &mut self.scopes
    }

    fn scopes_message(&mut self, message: String, cx: &mut Context<Self>) {
        self.note(message, cx);
    }

    fn scopes_context_menu(
        &self,
        entries: &[pm_shell::MenuEntry],
        x: f32,
        y: f32,
        cx: &mut Context<Self>,
    ) {
        self.host.borrow().context_menu(entries, x, y);
        cx.notify();
    }

    fn scopes_request_preview(&mut self, cx: &mut Context<Self>) {
        self.viewer_surface.invalidate();
        cx.notify();
    }
}

pub(crate) fn panel<H: ScopesPanelController>(
    v: &mut H,
    id: &str,
    cx: &mut Context<H>,
) -> Option<AnyElement> {
    if id != "scopes" {
        return None;
    }
    let view = scopes_view(v, cx);
    let tokens = v.scopes_tokens();
    view.update(cx, |view, _| view.tokens = tokens);
    // An HDR project reads as Rec. 2020, on the extended range.
    if let Some(document) = v.scopes_document()
        && v.scopes_state().defaults != Some(document)
    {
        v.scopes_state().defaults = Some(document);
        let hdr = v.scopes_project_hdr();
        view.update(cx, |view, _| {
            view.rec2020 = hdr;
            view.extended = hdr;
        });
    }
    tap_scopes(v, cx);
    Some(view.into_any_element())
}

/// The panel header's Scope pop-up and More menu.
pub(crate) fn header<H: ScopesPanelController>(v: &mut H, cx: &mut Context<H>) -> AnyElement {
    let view = scopes_view(v, cx);
    view.update(cx, |view, cx| view.header(cx))
        .into_any_element()
}

fn scopes_view<H: ScopesPanelController>(v: &mut H, cx: &mut Context<H>) -> Entity<ScopesView> {
    if let Some(view) = &v.scopes_state().view {
        return view.clone();
    }
    let tokens = v.scopes_tokens();
    let controller = cx.entity().downgrade();
    let view = cx.new(|_| {
        let mut view = ScopesView::new(tokens);
        view.on_menu(move |menu, window, cx| {
            controller
                .update(cx, |v, cx| scopes_menu(v, menu, window, cx))
                .ok();
        });
        view
    });
    v.scopes_state().view = Some(view.clone());
    view
}

fn kind_entries(kind: Kind) -> Vec<pm_shell::MenuEntry> {
    Kind::ALL
        .iter()
        .enumerate()
        .map(|(index, item)| {
            pm_shell::MenuEntry::item(item.label(), format!("scopes.kind:{index}"))
                .checked(*item == kind)
        })
        .collect()
}

/// The More menu as Linux rows. Linux's menu rows do not carry AppKit
/// tooltips, so those explanatory strings are truthfully absent rather than
/// approximated; labels, checks, separators and disabled state are the same.
fn more_entries(
    rec2020: bool,
    extended: bool,
    output: bool,
    depth8: bool,
) -> Vec<pm_shell::MenuEntry> {
    let mut range = pm_shell::MenuEntry::item("Range: Extended", "scopes.more:4").checked(extended);
    if depth8 {
        range.enabled = false;
    }
    vec![
        pm_shell::MenuEntry::item("Matrix: Rec. 709", "scopes.more:0").checked(!rec2020),
        pm_shell::MenuEntry::item("Matrix: Rec. 2020", "scopes.more:1").checked(rec2020),
        pm_shell::MenuEntry::separator(),
        pm_shell::MenuEntry::item("Range: Standard", "scopes.more:3").checked(!extended),
        range,
        pm_shell::MenuEntry::separator(),
        pm_shell::MenuEntry::item("Read: Picture", "scopes.more:6").checked(!output),
        pm_shell::MenuEntry::item("Read: Output", "scopes.more:7").checked(output),
    ]
}

fn scopes_menu<H: ScopesPanelController>(
    v: &mut H,
    menu: Menu,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let Some(view) = v.scopes_state().view.clone() else {
        return;
    };
    let (kind, rec2020, extended, output) = {
        let view = view.read(cx);
        (view.kind, view.rec2020, view.extended, view.output)
    };
    let entries = match menu {
        Menu::Scope => kind_entries(kind),
        Menu::More => more_entries(rec2020, extended, output, v.scopes_depth8()),
    };
    let at = window.mouse_position();
    v.scopes_context_menu(&entries, at.x.into(), at.y.into(), cx);
}

/// Applies one Linux context-menu command. Returns whether the command was a
/// Scopes command, including one whose index is not a row that can act.
pub(crate) fn command<H: ScopesPanelController>(
    v: &mut H,
    name: &str,
    cx: &mut Context<H>,
) -> bool {
    if let Some(index) = name.strip_prefix("scopes.kind:") {
        let Some(view) = v.scopes_state().view.clone() else {
            return true;
        };
        let Some(kind) = index
            .parse::<usize>()
            .ok()
            .and_then(|index| Kind::ALL.get(index).copied())
        else {
            return true;
        };
        view.update(cx, |view, _| view.kind = kind);
        draw_scope(v, None, cx);
        return true;
    }
    if let Some(index) = name.strip_prefix("scopes.more:") {
        let Some(view) = v.scopes_state().view.clone() else {
            return true;
        };
        let (rec2020, extended, output) = {
            let view = view.read(cx);
            (view.rec2020, view.extended, view.output)
        };
        let Some(index) = index.parse::<usize>().ok() else {
            return true;
        };
        let (rec2020, extended, output) = match index {
            0 => (false, extended, output),
            1 => (true, extended, output),
            3 => (rec2020, false, output),
            4 => (rec2020, true, output),
            6 => (rec2020, extended, false),
            7 => (rec2020, extended, true),
            _ => return true,
        };
        view.update(cx, |view, _| {
            view.rec2020 = rec2020;
            view.extended = extended;
            view.output = output;
        });
        tap_scopes(v, cx);
        return true;
    }
    false
}

/// Stops analysis as soon as the shell says the panel is not on screen.
pub(crate) fn hide_scopes<H: ScopesPanelController>(v: &mut H) {
    if v.scopes_state().tapped.take().is_none() {
        return;
    }
    if let Some(runtime) = v.scopes_runtime() {
        runtime.scopes(None).ok();
    }
}

/// Keeps the engine's tap on this viewer, with the panel's settings.
fn tap_scopes<H: ScopesPanelController>(v: &mut H, cx: &mut Context<H>) {
    let (Some(view), Some(runtime)) = (v.scopes_state().view.clone(), v.scopes_runtime()) else {
        return;
    };
    if !runtime.capabilities().scopes {
        return;
    }
    let settings = view.read(cx);
    let config = scope_config(settings.rec2020, settings.extended, settings.output);
    let wanted = (runtime.id().0, config);
    if v.scopes_state().tapped == Some(wanted) {
        start_visibility_watch(v, cx);
        return;
    }
    let (frames, inbox) = async_channel::bounded(1);
    if runtime.scopes(Some((config, frames))).is_err() {
        return;
    }
    v.scopes_state().tapped = Some(wanted);
    v.scopes_state().tap_generation += 1;
    let generation = v.scopes_state().tap_generation;
    // The analysis behind any counted frame and in-flight raster no longer
    // matches what the panel asks for: neither may appear under the new scale.
    v.scopes_state().latest = None;
    v.scopes_state().series += 1;
    view.update(cx, |view, cx| view.clear(cx));
    start_visibility_watch(v, cx);
    // Linux presentation is caller-driven: installing or changing a tap must
    // explicitly ask for the real viewer frame it analyzes.
    v.scopes_request_preview(cx);
    cx.spawn(async move |this, cx| {
        while let Ok(result) = inbox.recv().await {
            let stop = this
                .update(cx, |v, cx| scope_result(v, result, generation, cx))
                .unwrap_or(true);
            if stop {
                break;
            }
        }
    })
    .detach();
}

/// A hidden panel cannot rely on another scope result arriving while paused:
/// watch painting directly and remove the tap even when no frame is due.
fn start_visibility_watch<H: ScopesPanelController>(v: &mut H, cx: &mut Context<H>) {
    if v.scopes_state().watching {
        return;
    }
    v.scopes_state().watching = true;
    cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor().timer(WATCH).await;
            let keep = this
                .update(cx, |v, cx| {
                    let Some(view) = v.scopes_state().view.clone() else {
                        v.scopes_state().watching = false;
                        return false;
                    };
                    if view.read(cx).painted().elapsed() <= HIDDEN {
                        return true;
                    }
                    if let Some(runtime) = v.scopes_runtime() {
                        runtime.scopes(None).ok();
                    }
                    v.scopes_state().tapped = None;
                    v.scopes_state().watching = false;
                    false
                })
                .unwrap_or(false);
            if !keep {
                break;
            }
        }
    })
    .detach();
}

/// Returns whether the panel stopped showing.
fn scope_result<H: ScopesPanelController>(
    v: &mut H,
    result: pm_engine_service::ScopeResult,
    generation: u64,
    cx: &mut Context<H>,
) -> bool {
    let Some(view) = v.scopes_state().view.clone() else {
        return true;
    };
    // A replaced tap's receiver can still deliver what it counted with the
    // old settings: none of it may appear under the new tap's scale.
    if v.scopes_state().tap_generation != generation {
        return true;
    }
    if view.read(cx).painted().elapsed() > HIDDEN {
        if let Some(runtime) = v.scopes_runtime() {
            runtime.scopes(None).ok();
        }
        v.scopes_state().tapped = None;
        return true;
    }
    match result {
        Ok(frame) if frame.invalid > 0 => {
            v.scopes_state().series += 1;
            v.scopes_message(
                format!("Scopes: {} pixels are not finite", frame.invalid),
                cx,
            );
            view.update(cx, |view, cx| view.fail(INVALID_FRAME, cx));
        }
        Ok(frame) => draw_scope(v, Some(Arc::new(frame)), cx),
        Err(error) => {
            v.scopes_state().series += 1;
            v.scopes_message(format!("Scopes: {error}"), cx);
            view.update(cx, |view, cx| view.fail(READ_FAILED, cx));
        }
    }
    false
}

fn draw_scope<H: ScopesPanelController>(
    v: &mut H,
    frame: Option<Arc<ScopeFrame>>,
    cx: &mut Context<H>,
) {
    if frame.is_some() {
        v.scopes_state().latest = frame;
    }
    let (Some(frame), Some(view)) = (
        v.scopes_state().latest.clone(),
        v.scopes_state().view.clone(),
    ) else {
        return;
    };
    let kind = view.read(cx).kind;
    let colors = v.scopes_tokens().colors;
    // Rasters complete out of order: only the newest may land. An older frame
    // overwriting a newer one (or a plot landing over a newer error) reads as
    // the current frame while it is not.
    v.scopes_state().series += 1;
    let series = v.scopes_state().series;
    cx.spawn(async move |this, cx| {
        let (image, values) = cx
            .background_spawn(async move {
                let counts = counts(&frame);
                (raster(&counts, kind, &colors), reading(&counts, kind))
            })
            .await;
        this.update(cx, |v, cx| {
            if v.scopes_state().series != series {
                return;
            }
            view.update(cx, |view, cx| {
                if view.kind == kind {
                    view.show(image, values, cx);
                }
            });
        })
        .ok();
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::{HIDDEN, Kind, State, WATCH, kind_entries, more_entries, panel, scope_config};
    use gpui::{AppContext as _, TestAppContext};
    use pm_engine_service::{
        MediaCatalog, Snapshot,
        policy::{self, Quality},
        runtime::{
            OverlayGeometry, ScopeTap, SettledFrame, SettledFrameRequest, TransportCommand,
            ViewerCapabilities, ViewerDraw, ViewerDrawRequest, ViewerId, ViewerRuntime,
            ViewerStatus,
        },
    };
    use pm_protocol::common::Ticks;
    use pm_render::scopes::{ScopeConfig, ScopeMatrix, ScopeSignal, ScopeStage};
    use std::sync::{Arc, Mutex};

    #[test]
    fn menu_rows_carry_the_panels_complete_state() {
        let kinds = kind_entries(Kind::Vectorscope);
        assert_eq!(kinds.len(), 4);
        assert_eq!(kinds[3].command, "scopes.kind:3");
        assert!(kinds[3].checked);
        let more = more_entries(true, true, false, true);
        assert_eq!(more[1].label, "Matrix: Rec. 2020");
        assert!(more[1].checked);
        assert!(!more[4].enabled, "an 8-bit project disables Extended");
        assert_eq!(more[6].label, "Read: Picture");
        assert!(more[6].checked);
    }

    #[test]
    fn panel_settings_map_to_the_macs_scope_configuration() {
        let config = scope_config(true, true, true);
        assert_eq!(config.matrix, ScopeMatrix::Rec2020);
        assert_eq!(config.signal, ScopeSignal::Pq);
        assert_eq!(config.stage, ScopeStage::Output);
    }

    struct FakeRuntime {
        taps: Mutex<Vec<Option<ScopeConfig>>>,
    }

    impl FakeRuntime {
        fn taps(&self) -> Vec<Option<ScopeConfig>> {
            self.taps.lock().unwrap().clone()
        }
    }

    impl ViewerRuntime for FakeRuntime {
        fn id(&self) -> ViewerId {
            ViewerId(7)
        }
        fn retire(&self) -> anyhow::Result<()> {
            Ok(())
        }
        fn publish(&self, _: &pm_kernel::Published) -> anyhow::Result<()> {
            Ok(())
        }
        fn snapshot(&self, _: Snapshot) -> anyhow::Result<()> {
            Ok(())
        }
        fn media(&self, _: MediaCatalog) -> anyhow::Result<()> {
            Ok(())
        }
        fn command(&self, _: TransportCommand) -> anyhow::Result<()> {
            Ok(())
        }
        fn skim(&self, _: Option<Ticks>, _: f64) -> anyhow::Result<()> {
            Ok(())
        }
        fn scrub(&self, _: Ticks) -> anyhow::Result<()> {
            Ok(())
        }
        fn quality(&self, _: Quality) -> anyhow::Result<()> {
            Ok(())
        }
        fn set_shown(&self, _: bool) -> anyhow::Result<()> {
            Ok(())
        }
        fn overlays(&self, _: policy::Stamp, _: Ticks, _: OverlayGeometry) -> anyhow::Result<()> {
            Ok(())
        }
        fn status(&self) -> ViewerStatus {
            ViewerStatus::default()
        }
        fn capabilities(&self) -> ViewerCapabilities {
            ViewerCapabilities {
                scopes: true,
                ..ViewerCapabilities::default()
            }
        }
        fn scopes(&self, tap: Option<ScopeTap>) -> anyhow::Result<()> {
            self.taps
                .lock()
                .unwrap()
                .push(tap.map(|(config, _)| config));
            Ok(())
        }
        fn capture_settled_frame(&self, _: SettledFrameRequest) -> anyhow::Result<SettledFrame> {
            unreachable!()
        }
        fn draw(&self, _: ViewerDrawRequest) -> anyhow::Result<ViewerDraw> {
            unreachable!()
        }
    }

    struct Harness {
        runtime: Arc<FakeRuntime>,
        state: State,
        previews: usize,
    }

    impl Harness {
        fn new(runtime: Arc<FakeRuntime>) -> Self {
            Self {
                runtime,
                state: State::default(),
                previews: 0,
            }
        }
    }

    struct HarnessRoot {
        harness: gpui::Entity<Harness>,
    }

    impl gpui::Render for HarnessRoot {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            self.harness.update(cx, |harness, cx| {
                panel(harness, "scopes", cx).expect("the scopes panel mounts")
            })
        }
    }

    impl super::ScopesPanelController for Harness {
        fn scopes_tokens(&self) -> pm_design::Tokens {
            pm_shell::scale().clone()
        }
        fn scopes_project_hdr(&self) -> bool {
            false
        }
        fn scopes_document(&self) -> Option<u64> {
            Some(1)
        }
        fn scopes_depth8(&self) -> bool {
            false
        }
        fn scopes_runtime(&self) -> Option<Arc<dyn ViewerRuntime>> {
            Some(self.runtime.clone())
        }
        fn scopes_state(&mut self) -> &mut State {
            &mut self.state
        }
        fn scopes_message(&mut self, _: String, _: &mut gpui::Context<Self>) {}
        fn scopes_context_menu(
            &self,
            _: &[pm_shell::MenuEntry],
            _: f32,
            _: f32,
            _: &mut gpui::Context<Self>,
        ) {
        }
        fn scopes_request_preview(&mut self, _: &mut gpui::Context<Self>) {
            self.previews += 1;
        }
    }

    #[gpui::test]
    fn opening_the_panel_installs_one_tap_and_asks_for_a_real_frame(cx: &mut TestAppContext) {
        let runtime = Arc::new(FakeRuntime {
            taps: Mutex::new(vec![]),
        });
        let harness = cx.new(|_| Harness::new(runtime.clone()));
        let _window = cx.add_window(|_, _| HarnessRoot {
            harness: harness.clone(),
        });
        cx.run_until_parked();
        assert_eq!(runtime.taps().len(), 1);
        assert!(runtime.taps()[0].is_some());
        harness.update(cx, |harness, _| assert_eq!(harness.previews, 1));
    }

    #[gpui::test]
    fn changing_analysis_settings_drops_the_counts_counted_with_the_old_ones(
        cx: &mut TestAppContext,
    ) {
        let runtime = Arc::new(FakeRuntime {
            taps: Mutex::new(vec![]),
        });
        let harness = cx.new(|_| Harness::new(runtime.clone()));
        let _window = cx.add_window(|_, _| HarnessRoot {
            harness: harness.clone(),
        });
        cx.run_until_parked();
        assert_eq!(runtime.taps().len(), 1);
        harness.update(cx, |harness, cx| {
            // A frame the old settings counted, and a raster in flight for it.
            harness.state.latest = Some(Arc::new(pm_render::scopes::ScopeFrame {
                config: scope_config(false, false, false),
                pixels: 1,
                waveform: vec![],
                parade: [vec![], vec![], vec![]],
                vectorscope: vec![],
                luma_histogram: vec![],
                histogram: [vec![], vec![], vec![]],
                under: 0,
                over: 0,
                outside: 0,
                invalid: 0,
            }));
            let generation = harness.state.tap_generation;
            let series = harness.state.series;
            assert!(super::command(harness, "scopes.more:1", cx));
            assert!(
                harness.state.latest.is_none(),
                "counts the old settings produced survived the change"
            );
            assert_eq!(harness.state.tap_generation, generation + 1);
            assert!(
                harness.state.series > series,
                "an in-flight raster may still land over the new scale"
            );
        });
        cx.run_until_parked();
        let taps = runtime.taps();
        assert_eq!(taps.len(), 2, "the new settings did not re-tap: {taps:?}");
        assert_eq!(
            taps[1].map(|config| config.matrix),
            Some(ScopeMatrix::Rec2020)
        );
    }

    #[gpui::test]
    fn a_hidden_panel_removes_its_tap(cx: &mut TestAppContext) {
        let runtime = Arc::new(FakeRuntime {
            taps: Mutex::new(vec![]),
        });
        let harness = cx.new(|_| Harness::new(runtime.clone()));
        let _window = cx.add_window(|_, _| HarnessRoot {
            harness: harness.clone(),
        });
        cx.run_until_parked();
        assert!(runtime.taps()[0].is_some());
        // `painted` is wall time because it records real compositor painting;
        // only the watcher's timer is executor time.
        std::thread::sleep(HIDDEN + std::time::Duration::from_millis(25));
        cx.executor()
            .advance_clock(WATCH + std::time::Duration::from_millis(1));
        cx.run_until_parked();
        let taps = runtime.taps();
        assert!(
            taps.last().is_some_and(|tap| tap.is_none()),
            "hidden scopes did not remove the engine tap: {taps:?}"
        );
    }
}
