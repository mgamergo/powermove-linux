//! cargo bench -p pm-panel-timeline --bench gestures -- 500 5000
//! Each drag includes construction, target collection and all 120 command
//! plans. Kernel writes and painting run separately in the other scale benches.
use pm_kernel::{DocumentStore, Selection, synthetic};
use pm_panel_timeline::{
    Drag, DragKind, DragSample, HostEffect, Scrub, TimelineIndex, TimelineModel, tracks,
};
use std::{hint::black_box, sync::Arc, time::Instant};

const STEPS: usize = 120;

fn measure<T>(name: &str, mut task: impl FnMut() -> T) {
    let mut times = [0; 7];
    for t in &mut times {
        let now = Instant::now();
        black_box(task());
        *t = now.elapsed().as_nanos();
    }
    if name == "Scrub" {
        println!("  {:<22} {:10.3} ms", "First scrub", times[0] as f64 / 1e6);
    }
    times.sort_unstable();
    println!("  {name:<22} {:10.3} ms", times[3] as f64 / 1e6);
}

fn run(layers: usize) {
    let store = DocumentStore::new_untitled(synthetic::project(layers));
    let mut model = TimelineModel::default();
    model.index = Arc::new(TimelineIndex::from_snapshot(&store.snapshot()));
    model.rebuild_rows();
    let ids: Vec<_> = model
        .index
        .layers
        .iter()
        .filter(|l| !l.effectively_locked && l.kind != "group")
        .take(4)
        .map(|l| l.id.clone())
        .collect();
    let keys: Vec<_> = model
        .index
        .layers
        .iter()
        .filter(|l| !l.effectively_locked)
        .flat_map(|l| &l.channels)
        .flat_map(|c| &c.keys)
        .take(128)
        .map(|k| k.id.clone())
        .collect();
    assert_eq!(keys.len(), 128);
    println!(
        "{layers} layers, {} in the open composition",
        model.index.layers.len()
    );
    measure("Scrub", || {
        let mut scrub = Scrub::begin(model.index.clone(), 0.).unwrap();
        for i in 1..=STEPS {
            let HostEffect::Seek(t) = scrub.update(i as f64 / 10., true, 0.08).unwrap() else {
                unreachable!()
            };
            black_box(t);
        }
    });
    for (name, kind) in [
        ("Move clips", DragKind::Layers { ids }),
        (
            "Move one key",
            DragKind::Keys {
                ids: keys[..1].to_vec(),
            },
        ),
        (
            "Move 32 keys",
            DragKind::Keys {
                ids: keys[..32].to_vec(),
            },
        ),
    ] {
        measure(name, || {
            let mut drag = Drag::begin(&model, kind.clone()).unwrap();
            let mut sample = DragSample {
                playhead: 7.25,
                acquire_tolerance: 0.08,
                release_tolerance: 0.12,
                ..Default::default()
            };
            sample.modifiers.shift = matches!(kind, DragKind::Keys { .. });
            for i in 1..=STEPS {
                sample.time_delta = i as f64 / 24.;
                black_box(drag.commands(sample).unwrap());
            }
        });
    }
    measure("Next key in row", || {
        for i in 0..STEPS {
            black_box(model.adjacent_key(1, i as f64 / 10., Some(("L1", "position"))));
        }
    });
    let start = Instant::now();
    assert!(black_box(model.adjacent_key(1, 0., None)).is_some());
    println!(
        "  {:<22} {:10.3} ms",
        "First unscoped jump",
        start.elapsed().as_secs_f64() * 1e3
    );
    measure("Next key anywhere", || {
        for i in 0..STEPS {
            black_box(model.adjacent_key(1, i as f64 / 10., None));
        }
    });
    model.selection = Selection::from_parts(Vec::new(), keys, None);
    assert!(model.graph_series().1);
    measure("Graph of 128 keys", || model.graph_series());
    measure("Select all", || model.select_all(None));
    model.reveal.held = tracks::shown(&model.index, &model.reveal);
    let moved = model.index.layers.last().unwrap().id.clone();
    let planned: Vec<_> = std::iter::once(moved.clone())
        .chain(
            model
                .index
                .layers
                .iter()
                .map(|layer| layer.id.clone())
                .filter(|id| *id != moved),
        )
        .collect();
    measure("Move to front", || {
        tracks::move_order(&model.index, std::slice::from_ref(&moved), &planned)
    });
    measure("Plan track move", || {
        tracks::plan_move(
            &model.index,
            &model.reveal,
            std::slice::from_ref(&moved),
            0.25,
            tracks::LaneDelta {
                video: 1,
                ..Default::default()
            },
        )
        .unwrap()
    });
    measure("Hold track lanes", || {
        tracks::shown(&model.index, &model.reveal)
    });
}

fn main() {
    let sizes: Vec<_> = std::env::args()
        .skip(1)
        .filter_map(|s| s.parse().ok())
        .collect();
    for layers in if sizes.is_empty() {
        vec![500, 5000]
    } else {
        sizes
    } {
        run(layers);
    }
}
