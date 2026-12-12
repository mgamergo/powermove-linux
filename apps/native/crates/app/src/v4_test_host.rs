use crate::v4_view::{Natives, SurfaceView};
use gpui::{AppContext, Bounds, Entity, Pixels, TestAppContext, VisualTestContext, px, size};
use pm_surface::{Commit, Op, Surface};
use serde_json::{Value, json};
use pm_builtins::{Builtins, Publication};
use pm_kernel::{KernelActor, KernelConfig, KernelHandle, OpenSource};
use std::{sync::Arc, time::Duration, time::Instant};

pub(crate) const PROJECT: &str = "host";
pub(crate) fn project_json(layers: usize) -> String {
    let rows = (0..layers)
        .map(|i| {
            format!(
                r##"{{"id":"l{i}","type":"shape","name":"Layer {i}","solo":{solo},"from":{from},"dur":2,"on":true,"p":{{"opacity":{{"v":100,"kf":[]}},"x":{{"v":10,"kf":[]}},"y":{{"v":20,"kf":[]}},"sx":{{"v":100,"kf":[]}},"sy":{{"v":100,"kf":[]}},"r":{{"v":0,"kf":[]}}}},"d":{{"w":100,"h":100}},"fx":[]}}"##,
                from = i as f64 * 0.5,
                solo = i == 0
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r##"{{"id":"integration","name":"Synthetic Film","compId":"c","w":640,"h":360,"fps":30,"dur":10,"bg":"#000000","assets":{{}},"comps":{{}},"layers":[{rows}]}}"##
    )
}
pub(crate) struct Rig {
    pub kernel: KernelHandle,
    pub runtime: Arc<Builtins>,
    _actor: KernelActor,
}
/// A test's window outlives the test (GPUI's test app keeps it), and with it
/// the panel's runtime: its isolates are closed when the test ends, or every
/// test kept one and the process's heap account filled over the suite.
impl Drop for Rig {
    fn drop(&mut self) {
        self.runtime.close();
    }
}
/// Three adjacent static strips on one lane, with handles: pro-edit material.
pub(crate) fn strips_json() -> String {
    let strip = |id: &str, from: f64| {
        format!(
            r##"{{"id":"{id}","type":"video","name":"{id}","from":{from},"dur":2,"track":0,"on":true,"d":{{"asset":"source","trim":{{"v":{trim},"kf":[],"expr":null}},"speed":1}},"p":{{}},"fx":[]}}"##,
            trim = from + 2.
        )
    };
    format!(
        r##"{{"id":"integration","name":"Strips","compId":"c","w":640,"h":360,"fps":30,"dur":10,"bg":"#000000","assets":{{"source":{{"id":"source","kind":"video","dur":100}}}},"comps":{{}},"layers":[{},{},{}]}}"##,
        strip("a", 0.),
        strip("b", 2.),
        strip("c", 4.)
    )
}
pub(crate) fn rig(panel: &str, layers: usize) -> Rig {
    rig_project(panel, &project_json(layers))
}
pub(crate) fn rig_project(panel: &str, project: &str) -> Rig {
    rig_source(
        panel,
        OpenSource::Untitled(pm_model::json::parse(project).unwrap()),
    )
}
pub(crate) fn rig_source(panel: &str, source: OpenSource) -> Rig {
    let actor = KernelActor::spawn(KernelConfig::default());
    let kernel = actor.handle();
    kernel.open(PROJECT, source).wait().unwrap().unwrap();
    if let Ok(comp_id) = std::env::var("PM_PANEL_CAPTURE_COMP") {
        let document = kernel.published(PROJECT).unwrap().snapshot.doc_id;
        kernel
            .call(
                PROJECT,
                pm_kernel::Request::new(
                    pm_kernel::Caller::native(),
                    pm_kernel::Call::OpenComposition { comp_id, document },
                ),
            )
            .wait()
            .unwrap()
            .unwrap();
    }
    rig_opened(panel, actor)
}
pub(crate) fn rig_opened(panel: &str, actor: KernelActor) -> Rig {
    let kernel = actor.handle();
    let mut runtime = Builtins::new(kernel.clone(), PROJECT, || {}).unwrap();
    let ticket = runtime.mount(panel).unwrap();
    // A mount waits its turn in the process's shared heap account while
    // other tests' isolates hold it (the whole suite runs in parallel), then
    // runs: the time in line counts here too.
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        if let Some(result) = ticket.try_take() {
            result.expect("built-in mount");
            break;
        }
        assert!(Instant::now() < deadline, "panel did not mount");
        std::thread::sleep(Duration::from_millis(1));
    }
    Rig {
        kernel,
        runtime: Arc::new(runtime),
        _actor: actor,
    }
}
pub(crate) fn publication(rig: &Rig) -> Publication {
    rig.runtime
        .take_publications()
        .pop()
        .expect("accepted surface")
}
/// Lets real worker threads and the deterministic GPUI queue make progress.
pub(crate) fn settle(cx: &mut TestAppContext, until: impl Fn(&mut TestAppContext) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if until(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "input did not settle");
        std::thread::sleep(Duration::from_millis(1));
    }
}
pub(crate) fn tokens() -> pm_design::Tokens {
    pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default())
}
pub(crate) fn window(
    cx: &mut TestAppContext,
    rig: &Rig,
    first: Publication,
    natives: Natives,
) -> (Entity<SurfaceView>, VisualTestContext) {
    // Kernel and V8 workers are real threads: their wakeups are expected here.
    cx.executor().allow_parking();
    let runtime = rig.runtime.clone();
    let (view, vcx) = cx.add_window_view(|window, cx| {
        SurfaceView::new(runtime, first, tokens(), natives, window, cx)
    });
    let mut owned = vcx.clone();
    owned.update(|window, _| window.activate());
    owned.simulate_resize(size(px(1000.), px(600.)));
    (view, owned)
}

pub(crate) fn bounds(vcx: &mut VisualTestContext, name: &str) -> Bounds<Pixels> {
    vcx.debug_bounds(Box::leak(name.to_owned().into_boxed_str()))
        .unwrap_or_else(|| panic!("{name} was not painted"))
}
pub(crate) fn node_ops(id: u64, parent: u64, kind: &str, props: Value, events: &[&str]) -> Vec<Op> {
    vec![
        Op::Create {
            id,
            r#type: kind.into(),
        },
        Op::InsertBefore {
            parent,
            id,
            before: None,
        },
        Op::SetProps {
            id,
            patch: props.as_object().unwrap().clone(),
        },
        Op::SetListeners {
            id,
            flags: events
                .iter()
                .map(|e| {
                    (
                        (*e).to_owned(),
                        pm_surface::Listener {
                            bubble: true,
                            ..Default::default()
                        },
                    )
                })
                .collect(),
        },
    ]
}
/// Host-only publication: exercises delivery without a panel's JS opinion.
pub(crate) fn synthetic(_: &Rig, ops: Vec<Op>) -> Publication {
    let mut surface = Surface::default();
    surface
        .apply(Commit {
            base_revision: 0,
            ops,
        })
        .unwrap();
    Publication {
        panel: "timeline".into(),
        generation: 1,
        surface: Arc::new(surface),
    }
}

#[gpui::test]
fn reply_folder_follows_the_bottom_but_keeps_a_reader_in_history(cx: &mut TestAppContext) {
    let rig = rig("agent", 1);
    let _ = publication(&rig);
    let page = |open: bool| {
        let mut ops = node_ops(
            1,
            0,
            "div",
            json!({
                "id":"agent-conversation", "metadata":{"scrollAnchor":"end","scrollToken":"same"},
                "style":{"display":"flex","flexDirection":"column","overflow":"scroll"}
            }),
            &[],
        );
        ops.extend(node_ops(
            2,
            1,
            "div",
            json!({
                "id":"earlier","style":{"height":900,"flexShrink":0}
            }),
            &[],
        ));
        ops.extend(node_ops(
            3,
            1,
            "div",
            json!({
                "id":"reply","style":{"height":56,"flexShrink":0}
            }),
            &[],
        ));
        ops.extend(node_ops(4, 1, "div", json!({
            "id":"folder","metadata":{"pmKit":{"agentFolder":open,"rows":3}},
            "style":{"display":"flex","flexDirection":"column","flexShrink":0,"overflow":"hidden"}
        }), &[]));
        let mut page = synthetic(&rig, ops);
        page.panel = "agent".into();
        page
    };
    let (view, mut vcx) = window(cx, &rig, page(false), Default::default());
    vcx.run_until_parked();
    let before = bounds(&mut vcx, "reply").top();
    let max_scroll = |vcx: &VisualTestContext| {
        view.read_with(vcx, |v, _| f32::from(v.test_scroll_state(1).unwrap().2.y))
    };
    let collapsed = max_scroll(&vcx);
    let height = 3. * tokens().metrics.agent_attachment;
    let change = |vcx: &mut VisualTestContext, open| {
        view.update(vcx, |v, cx| v.publish(page(open), cx));
        let deadline = Instant::now() + Duration::from_secs(10);
        let target = if open { height } else { 0. };
        loop {
            vcx.update(|window, _| window.refresh());
            vcx.run_until_parked();
            let delta = max_scroll(vcx) - collapsed;
            if !view.read_with(vcx, |v, _| v.compiling()) && (delta - target).abs() < 0.5 {
                return;
            }
            assert!(Instant::now() < deadline, "folder grew by {delta}, expected {target}");
            std::thread::sleep(Duration::from_millis(8));
        }
    };
    change(&mut vcx, true);
    let rise = f32::from(before - bounds(&mut vcx, "reply").top());
    assert!((rise - height).abs() < 1., "rise: {rise}");
    view.update(&mut vcx, |v, cx| v.review_scroll_to(240., cx));
    vcx.run_until_parked();
    for open in [false, true] {
        change(&mut vcx, open);
        assert_eq!(
            view.read_with(&vcx, |v, _| v.test_scroll_offset(1).unwrap().y),
            px(-240.)
        );
    }
}
