//! Every Aero-eval fixture layer carries the transform block, and planning a
//! fixture leaves no layer failure.
//!
//! A layer's channels are read as `L.p[key]` (`PM.ev`), and [`crate::plan`] mirrors
//! it: [`Evaluator::ev_key`](pm_eval::Evaluator::ev_key) throws
//! `TypeError: Cannot read properties of undefined (reading 'opacity')` for a
//! layer without `p`, and the layer never draws. The fixtures once left `p` out
//! on the belief that the kernel filled it in on open; nothing does, so every
//! fixture reported that failure — `chart-plate.pmv` included, whose only layer
//! is the plate. These tests pin the data and the frame that read it.
use crate::plan::{BuildOptions, build_reusing};
use pm_model::container::{ReadOptions, read_container_bytes};
use pm_model::{Document, NodeKind};
use std::path::{Path, PathBuf};

/// `baseLayer`'s planar channels at their defaults, centred in the 1280 × 720
/// composition the fixture generator draws.
fn planar(w: f64, h: f64) -> [(&'static str, f64); 9] {
    [
        ("anchor.x", 0.),
        ("anchor.y", 0.),
        ("position.x", w / 2.),
        ("position.y", h / 2.),
        ("scale.x", 100.),
        ("scale.y", 100.),
        ("rotation", 0.),
        ("opacity", 100.),
        ("skew", 0.),
    ]
}

fn three_d() -> [(&'static str, f64); 11] {
    [
        ("anchor.z", 0.),
        ("dofBlur", 0.),
        ("dofFocus", 0.),
        ("orientation.x", 0.),
        ("orientation.y", 0.),
        ("orientation.z", 0.),
        ("perspective", 50.),
        ("position.z", 0.),
        ("rotation.x", 0.),
        ("rotation.y", 0.),
        ("scale.z", 100.),
    ]
}

fn fixtures() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../apps/native/crates/aero-eval/data/fixtures/projects");
    let mut paths: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "pmv"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "{paths:?}");
    paths
}

/// The project of a fixture and its embedded media, written where the plan's
/// asset resolver can read them.
struct Fixture {
    name: String,
    document: Document,
    comp: String,
    size: (u32, u32),
    duration: f64,
    media: crate::MapResolver,
    /// Holds the written media files for as long as the fixture is planned.
    #[allow(dead_code)]
    scratch: tempfile::TempDir,
}

fn fixture(path: &Path) -> Fixture {
    fixture_where(path, |_| {})
}

/// [`fixture`] with its project edited first, for the tests that need a
/// document the committed fixtures do not contain.
fn fixture_where(path: &Path, edit: impl FnOnce(&mut pm_model::Value)) -> Fixture {
    let bytes = std::fs::read(path).unwrap();
    let container = read_container_bytes(
        &bytes,
        ReadOptions {
            verify_media: false,
        },
    )
    .unwrap();
    let mut project = container
        .project()
        .get("proj")
        .cloned()
        .unwrap_or_else(|| container.project().clone());
    edit(&mut project);
    let scratch = tempfile::tempdir().unwrap();
    let mut media = crate::MapResolver::default();
    for record in &container.media {
        let Some(data) = container.media_bytes(&bytes, record) else {
            continue;
        };
        let id = record.id.to_string_lossy();
        let file = scratch.path().join(
            id.chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect::<String>(),
        );
        std::fs::write(&file, data).unwrap();
        media.paths.insert(id, file);
    }
    let number = |key: &str| {
        project
            .get(key)
            .and_then(|v| v.as_f64())
            .unwrap_or_else(|| panic!("{} has no `{key}`", path.display()))
    };
    let comp = project
        .get("compId")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let size = (number("w") as u32, number("h") as u32);
    let duration = number("dur");
    let document = Document::new(Some(project), 1);
    Fixture {
        name: path.file_name().unwrap().to_string_lossy().into_owned(),
        document,
        comp,
        size,
        duration,
        media,
        scratch,
    }
}

#[test]
fn every_fixture_layer_carries_its_transform_channels() {
    for path in fixtures() {
        let f = fixture(&path);
        let comp = pm_eval::Comp::resolve(&f.document, &f.comp).unwrap();
        let (w, h) = (f64::from(f.size.0), f64::from(f.size.1));
        let layers = comp.layers();
        assert!(!layers.is_empty(), "{} has no layers", f.name);
        for layer in layers {
            check_transform_block(layer, w, h, &f.name);
        }
    }
}

/// The transform block `baseLayer` writes: an audio layer has none of the
/// channels (`TYPE_META[type].transform` is false for audio) but keeps the block,
/// empty.
fn check_transform_block(layer: &pm_model::Node, w: f64, h: f64, name: &str) {
    let id = crate::js::layer_id(layer);
    let p =
        pm_eval::node::member(Some(layer), "p").filter(|p| matches!(p.kind(), NodeKind::Object(_)));
    if crate::js::layer_type(layer) == "audio" {
        let Some(p) = p else {
            panic!("{name} layer {id}: no `p`; the app writes an empty block");
        };
        assert_eq!(
            pm_eval::node::for_in_keys(Some(p)).len(),
            0,
            "{name} layer {id}: an audio layer carries no transform channels"
        );
        return;
    }
    let Some(p) = p else {
        panic!("{name} layer {id}: no `p`; reading any channel throws");
    };
    for (key, expected) in planar(w, h).into_iter().chain(three_d()) {
        let channel = pm_eval::node::member(Some(p), key)
            .unwrap_or_else(|| panic!("{name} layer {id}: no `p.{key}`"));
        let v = pm_eval::node::get(channel, b"v").to_js().to_number();
        assert_eq!(v, expected, "{name} layer {id}: `p.{key}` v");
        let keys = pm_eval::node::array(pm_eval::node::member(Some(channel), "kf"));
        assert!(
            keys.is_some_and(|keys| keys.is_empty()),
            "{name} layer {id}: `p.{key}` is static"
        );
        assert!(
            pm_eval::node::member(Some(channel), "expr")
                .is_some_and(|e| pm_eval::node::is_nullish(Some(e))),
            "{name} layer {id}: `p.{key}` carries no expression"
        );
    }
    assert_eq!(
        pm_eval::node::for_in_keys(Some(p)).len(),
        20,
        "{name} layer {id}: channel count"
    );
}

/// The times the planning test samples: the start, the middle, and one inside
/// each enabled layer's visible interval, so no layer's channels go unread.
/// `interview.pmv` is why: its six layers cover 0–10 s, and the start and
/// middle alone would plan only Takes 1 and 2.
fn sample_times(f: &Fixture) -> Vec<f64> {
    let mut times = vec![0., f.duration / 2.];
    let comp = pm_eval::Comp::resolve(&f.document, &f.comp).unwrap();
    for layer in comp.layers() {
        let enabled = pm_eval::node::member(Some(layer), "on")
            .is_none_or(|on| !matches!(on.kind(), NodeKind::Bool(false)));
        let from = pm_eval::node::get(layer, b"from").to_js().to_number();
        let dur = pm_eval::node::get(layer, b"dur").to_js().to_number();
        if !enabled || !from.is_finite() || !dur.is_finite() || dur <= 0. {
            continue;
        }
        // One time inside the layer's own interval and inside the composition:
        // a layer that starts at or after the composition ends is never on
        // screen, and one that starts before it but runs past the end is
        // visible up to the end.
        if from < f.duration && from + dur > 0. {
            let mid = (from + dur / 2.).min(from + dur - 1e-3).max(from);
            times.push(mid.min(f.duration - 1e-3).max(from.max(0.)));
        }
    }
    times.sort_by(f64::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
    times
}

/// Plans `f` at every sampled time and asserts the rules that make a plan
/// trustworthy: no layer failure, no routing except the harness's own two, and
/// every layer on screen drawn or routed. Returns the draws the plan built.
fn plan_fixture(f: &Fixture) -> usize {
    let comp = pm_eval::Comp::resolve(&f.document, &f.comp).unwrap();
    let mut evaluator = pm_eval::Evaluator::new();
    let mut draws = 0;
    for time in sample_times(f) {
        let (plan, build) = build_reusing(
            &mut evaluator,
            &comp,
            &comp,
            time,
            f.size.0,
            f.size.1,
            (1., 1.),
            &f.media,
            None,
            crate::scene3d::Options3d::default(),
            None,
            BuildOptions::default(),
            None,
            None,
        );
        assert!(
            build.failures.is_empty(),
            "{} at {time}s: {:#?}",
            f.name,
            build.failures
        );
        // Two routings are this harness's own doing and are expected: text
        // content needs the host's font context (`Feature::Text`), and the
        // effects of a fixture are prepared by a host this build is not given
        // (`Feature::Effects`). Any other routing is a layer this test exists
        // to plan, so it fails here.
        for unsupported in &build.unsupported {
            let id = unsupported.layer.clone().unwrap_or_default();
            let layer = comp
                .layers()
                .iter()
                .find(|layer| crate::js::layer_id(layer) == id);
            let expected = match &unsupported.feature {
                crate::Feature::Text(_) => {
                    layer.is_some_and(|layer| crate::js::layer_type(layer) == "text")
                }
                crate::Feature::Effects => layer.is_some_and(|layer| {
                    pm_eval::node::array(pm_eval::node::member(Some(layer), "fx"))
                        .is_some_and(|fx| !fx.is_empty())
                }),
                _ => false,
            };
            assert!(
                expected,
                "{} at {time}s routes {:?} of layer {:?}",
                f.name, unsupported.feature, unsupported.layer
            );
        }
        // Every layer that is on screen at this time must be accounted for:
        // drawn, or routed as one of the two above. A layer that is active and
        // neither is the silent skip this test exists to catch.
        let drawn: Vec<String> = plan.draws.iter().map(|draw| draw.layer.clone()).collect();
        let routed: Vec<String> = build
            .unsupported
            .iter()
            .filter_map(|unsupported| unsupported.layer.clone())
            .collect();
        draws += plan.draws.len();
        for layer in comp.layers() {
            if crate::js::layer_type(layer) == "audio" {
                continue;
            }
            let id = crate::js::layer_id(layer);
            // An error here is a layer this test cannot account for, not a
            // layer that is off screen.
            if !evaluator
                .active(&comp, Some(layer), time)
                .expect("layer activity")
            {
                continue;
            }
            assert!(
                drawn.contains(&id) || routed.contains(&id),
                "{} at {time}s leaves layer {id} neither drawn nor routed",
                f.name
            );
        }
    }
    draws
}

/// Whether `f` has a layer this harness can draw at all. Audio is never
/// drawable, text needs the host's font context, and a layer with effects is
/// refused without an effect host — `chart-mono.pmv` is the fixture left with
/// none of those, so its empty frame is expected rather than a gap.
fn drawable(f: &Fixture) -> bool {
    let comp = pm_eval::Comp::resolve(&f.document, &f.comp).unwrap();
    comp.layers().iter().any(|layer| {
        let ty = crate::js::layer_type(layer);
        ty != "audio"
            && ty != "text"
            && pm_eval::node::array(pm_eval::node::member(Some(layer), "fx"))
                .is_none_or(|fx| fx.is_empty())
    })
}

/// A fixture with a drawable layer must draw something, or the test has been
/// planning an empty frame and calling it green.
fn check_draw_total(name: &str, drawable: bool, draws: usize) -> Result<(), String> {
    if drawable && draws == 0 {
        return Err(format!("{name} planned no draw at any sampled time"));
    }
    Ok(())
}

/// The read that failed on the plate, before anything else about a layer is
/// read: the frame's plan reports no layer failure at the sampled times, and
/// every fixture that can draw draws.
#[test]
fn every_fixture_plans_without_a_layer_failure() {
    for path in fixtures() {
        let f = fixture(&path);
        let draws = plan_fixture(&f);
        let can = drawable(&f);
        check_draw_total(&f.name, can, draws).unwrap_or_else(|e| panic!("{e}"));
        println!("{:<18} draws={draws} drawable={can}", f.name);
    }
}

/// An audio layer's block is present and empty, and the check says so when it
/// is absent. The shape is what `generate.py` writes (`p: {}`, the reference
/// `baseLayer`'s empty block for a layer that is not transformable); no
/// committed fixture has an audio layer, so this is the check a future one
/// meets first.
#[test]
fn an_audio_layer_carries_an_empty_transform_block() {
    fn node(json: &str) -> pm_model::Node {
        pm_model::Node::from_value(pm_model::json::parse(json).unwrap(), 0)
    }
    check_transform_block(
        &node(r#"{"id":"A1","type":"audio","from":0,"dur":2,"p":{}}"#),
        1280.,
        720.,
        "synthetic",
    );
    let bare = node(r#"{"id":"A1","type":"audio","from":0,"dur":2}"#);
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        check_transform_block(&bare, 1280., 720., "synthetic");
    }))
    .expect_err("an audio layer without `p` passed the check");
    let message = failed
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| failed.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_default();
    assert!(message.contains("no `p`"), "{message}");
}

/// A layer that starts on screen and runs past the composition end is sampled
/// inside the composition, so its channels are read before it is cut off. The
/// rule this pins is the one that plans the layer at all: a layer whose midpoint
/// falls after the end used to be dropped from the sample list entirely.
#[test]
fn a_layer_running_past_the_composition_end_is_still_sampled() {
    let path = fixtures()
        .into_iter()
        .find(|path| path.ends_with("chart-plate.pmv"))
        .expect("chart-plate.pmv");
    let f = fixture_where(&path, |project| {
        let layer = project
            .as_object_mut()
            .and_then(|project| project.get_mut("layers"))
            .and_then(|layers| layers.as_array_mut())
            .and_then(|layers| layers.first_mut());
        if let Some(layer) = layer.and_then(|layer| layer.as_object_mut()) {
            layer.insert("from", pm_model::Value::Number(3.));
            layer.insert("dur", pm_model::Value::Number(30.));
        }
    });
    let times = sample_times(&f);
    assert!(
        times.iter().any(|t| *t >= 3. && *t < f.duration),
        "{}: no sample inside the layer's visible 3..{}s, {times:?}",
        f.name,
        f.duration
    );
    assert!(
        times.iter().all(|t| *t >= 0. && *t < f.duration),
        "{}: a sample outside the composition, {times:?}",
        f.name
    );
    // A layer that starts at or after the composition ends is never on screen
    // and contributes no sample: the `from < f.duration` half of the guard.
    let late = fixture_where(&path, |project| {
        let layer = project
            .as_object_mut()
            .and_then(|project| project.get_mut("layers"))
            .and_then(|layers| layers.as_array_mut())
            .and_then(|layers| layers.first_mut());
        if let Some(layer) = layer.and_then(|layer| layer.as_object_mut()) {
            layer.insert("from", pm_model::Value::Number(100.));
            layer.insert("dur", pm_model::Value::Number(1.));
        }
    });
    let times = sample_times(&late);
    assert!(
        times.iter().all(|t| *t >= 0. && *t < late.duration),
        "{}: a layer after the end was sampled at {times:?}",
        late.name
    );
}

/// The draw rule fires on a fixture that would otherwise pass: moving the
/// plate past the end of its composition leaves every sampled time with no
/// active layer, so nothing is drawn and nothing is routed — the empty frame
/// the rule exists to catch.
#[test]
fn a_drawable_fixture_that_plans_nothing_fails_the_draw_rule() {
    let path = fixtures()
        .into_iter()
        .find(|path| path.ends_with("chart-plate.pmv"))
        .expect("chart-plate.pmv");
    let f = fixture_where(&path, |project| {
        let layer = project
            .as_object_mut()
            .and_then(|project| project.get_mut("layers"))
            .and_then(|layers| layers.as_array_mut())
            .and_then(|layers| layers.first_mut());
        if let Some(layer) = layer.and_then(|layer| layer.as_object_mut()) {
            layer.insert("from", pm_model::Value::Number(100.));
            layer.insert("dur", pm_model::Value::Number(1.));
        }
    });
    let draws = plan_fixture(&f);
    assert_eq!(draws, 0, "{} still drew", f.name);
    let error =
        check_draw_total(&f.name, drawable(&f), draws).expect_err("the draw rule did not fire");
    assert!(error.contains("planned no draw"), "{error}");
}
