//! Sparse changes with a previous publication still held by the UI thread.
use pm_surface::{Commit, Op, Surface};
use serde_json::json;
use std::{hint::black_box, time::Instant};

fn main() {
    for rows in [500, 5_000, 10_000] {
        let mut surface = Surface::default();
        let mut ops = Vec::new();
        for row in 0..rows {
            let id = 2 * row + 1;
            ops.extend([
                Op::Create {
                    id,
                    r#type: "button".into(),
                },
                Op::SetProps {
                    id,
                    patch: serde_json::from_value(json!({
                        "label": format!("Layer {row}"),
                        "style": {"display":"flex","gap":{"token":"space.hair"}},
                        "metadata": {"layer":row,"visible":true}
                    }))
                    .unwrap(),
                },
                Op::Create {
                    id: id + 1,
                    r#type: "text".into(),
                },
                Op::SetText {
                    id: id + 1,
                    text: "0".into(),
                },
                Op::InsertBefore {
                    parent: id,
                    id: id + 1,
                    before: None,
                },
                Op::InsertBefore {
                    parent: 0,
                    id,
                    before: None,
                },
            ]);
        }
        let start = Instant::now();
        surface
            .apply(Commit {
                base_revision: 0,
                ops,
            })
            .unwrap();
        let mut published = surface.clone();
        let initial_ms = start.elapsed().as_secs_f64() * 1e3;
        for changed in [true, false] {
            let mut samples = Vec::new();
            for i in 1..=60 {
                let text = if changed { i } else { 60 }.to_string();
                let commit = Commit {
                    base_revision: surface.revision(),
                    ops: vec![Op::SetText { id: rows, text }],
                };
                let start = Instant::now();
                surface.apply(commit).unwrap();
                if surface.last_commit_changed() {
                    published = surface.clone();
                }
                samples.push(start.elapsed().as_secs_f64() * 1e6);
                assert_eq!(surface.last_commit_changed(), changed);
                assert_eq!(
                    published.node(rows).unwrap().text,
                    surface.node(rows).unwrap().text
                );
                black_box(&published);
            }
            let measured = &mut samples[10..];
            measured.sort_by(f64::total_cmp);
            println!(
                "{}",
                json!({
                    "nodes": rows*2, "changed": changed, "initialMs": initial_ms,
                    "samples": measured.len(), "p50Us": measured[24], "p95Us": measured[47],
                })
            );
        }
    }
}
