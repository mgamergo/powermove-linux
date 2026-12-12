#[derive(Default)]
pub(crate) struct PaneScenes {
    owner: Option<(u64, String)>,
    ready: Option<(u64, Option<PaneScene>)>,
    pending: bool,
}

impl PaneScenes {
    /// Single view never enters the scene worker, including when one is
    /// still winding down after the user closed the extra panes.
    pub(crate) fn wants_scene(&mut self, views: usize) -> bool {
        if views == 1 {
            self.ready = None;
            self.owner = None;
            return false;
        }
        true
    }
}

#[derive(Clone)]
struct PaneScene {
    bounds: [Vec3; 2],
    flat: pm_kernel::Snapshot,
}

/// What a pane looks through: the shot, or a flat view along an axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Shot,
    Axis(Axis),
}
const LOOKS: [(Look, &str); 7] = [
    (Look::Shot, "Shot Camera"),
    (Look::Axis(Axis::Top), "Top"),
    (Look::Axis(Axis::Front), "Front"),
    (Look::Axis(Axis::Right), "Right"),
    (Look::Axis(Axis::Left), "Left"),
    (Look::Axis(Axis::Back), "Back"),
    (Look::Axis(Axis::Bottom), "Bottom"),
];
/// Default looks for the extra panes: two views add Top; four add Top,
/// Front and Right (the usual product-shot set).
fn default_look(index: usize, count: usize) -> Look {
    match (count, index) {
        (2, _) => Look::Axis(Axis::Top),
        (_, 0) => Look::Axis(Axis::Top),
        (_, 1) => Look::Axis(Axis::Front),
        _ => Look::Axis(Axis::Right),
    }
}

const EMPTY_BOUNDS: [Vec3; 2] = [[-1.; 3], [1.; 3]];

fn scene_bounds(scene: &pm_panel_studio3d::viewport::Scene) -> [Vec3; 2] {
    let mut lo: Vec3 = [f64::MAX; 3];
    let mut hi: Vec3 = [f64::MIN; 3];
    for item in &scene.items {
        // Skies, terrains and lights don't set the frame.
        if item.role != pm_scene3d::schema::Role::Object {
            continue;
        }
        for a in 0..3 {
            lo[a] = lo[a].min(item.bounds.min[a]);
            hi[a] = hi[a].max(item.bounds.max[a]);
        }
    }
    if lo[0] > hi[0] {
        EMPTY_BOUNDS
    } else {
        [lo, hi]
    }
}

/// Where a flat view looks and how much it shows, with a margin.
fn ortho(axis: Axis, [lo, hi]: [Vec3; 2]) -> ViewCamera {
    let center = std::array::from_fn(|a| (lo[a] + hi[a]) / 2.);
    let size = |a: usize| (hi[a] - lo[a]).abs();
    // Vertical extent on screen: Top and Bottom look down Y, so Z is up.
    let (up, across) = match axis {
        Axis::Top | Axis::Bottom => (size(2), size(0)),
        Axis::Front | Axis::Back => (size(1), size(0)),
        Axis::Left | Axis::Right => (size(1), size(2)),
    };
    // A margin around what's there, and never closer than a few units: text
    // and shapes the bounds don't list still read in the frame.
    let span = (up.max(across * 9. / 16.) * 1.6).clamp(4., 1e5);
    ViewCamera::Orthographic { axis, center, span }
}

impl Controller {
    fn cached_studio_scene(
        &mut self,
        published: &std::sync::Arc<pm_kernel::Published>,
        requested: usize,
        cx: &mut Context<Self>,
    ) -> Option<PaneScene> {
        let cache = &mut self.studio_pane_scenes;
        if !cache.wants_scene(requested) {
            return None;
        }
        let owner = (published.snapshot.doc_id, published.snapshot.render_comp());
        if cache.owner.as_ref() != Some(&owner) {
            cache.ready = None;
            cache.owner = Some(owner.clone());
        }
        let edition = published.snapshot.document.edition();
        if !cache.pending && cache.ready.as_ref().is_none_or(|(key, _)| *key != edition) {
            cache.pending = true;
            let published = published.clone();
            cx.spawn(async move |this, cx| {
                let scene = cx
                    .background_executor()
                    .spawn(async move {
                        let scene = pm_panel_studio3d::viewport::scene(&published, 0.)
                            .ok()
                            .filter(|scene| !scene.items.is_empty())?;
                        Some(PaneScene {
                            bounds: scene_bounds(&scene),
                            flat: flat_view_snapshot(&published),
                        })
                    })
                    .await;
                let _ = this.update(cx, |v, cx| {
                    let cache = &mut v.studio_pane_scenes;
                    cache.pending = false;
                    if cache.owner.as_ref() == Some(&owner) {
                        #[cfg(target_os = "macos")]
                        if let Some(result) = &scene {
                            for pane in v.studio_panes.iter().filter(|pane| pane.look != Look::Shot)
                            {
                                if let Some(viewer) = &*pane.popout.viewer.borrow() {
                                    let _ = viewer.snapshot(result.flat.clone());
                                }
                            }
                        }
                        cache.ready = Some((edition, scene));
                    }
                    v.sync_studio_panes(cx);
                    #[cfg(target_os = "linux")]
                    cx.notify();
                });
            })
            .detach();
        }
        cache.ready.as_ref().and_then(|(_, scene)| scene.clone())
    }
}
/// What a flat (Top, Front, ...) view draws: the composition with its 2D
/// layers off, as After Effects shows 2D layers only through the shot. A
/// layer or group a 3D layer wears as a material stays, so the material
/// still shows; groups stay so 3D layers inside them do.
pub(crate) fn flat_view_snapshot(p: &pm_kernel::Published) -> pm_kernel::document::Snapshot {
    use pm_model::{Patch, PathPart};
    let snapshot = p.snapshot.clone();
    let Some(root) = snapshot.root() else {
        return snapshot;
    };
    let comp = snapshot.render_comp();
    let main = comp.is_empty()
        || root
            .get("compId")
            .map(|n| n.to_value())
            .is_none_or(|v| v.as_str().is_none_or(|id| id == comp));
    let path: Vec<PathPart> = if main {
        vec![PathPart::Key("layers".into())]
    } else {
        vec![
            PathPart::Key("comps".into()),
            PathPart::Key(comp.as_str().into()),
            PathPart::Key("layers".into()),
        ]
    };
    let Some(layers) = root.lookup(&path).map(|n| n.to_value()) else {
        return snapshot;
    };
    let Ok(layers) = pm_scene3d::from_model(&layers) else {
        return snapshot;
    };
    let Some(layers) = layers.as_array() else {
        return snapshot;
    };
    // A layer's group (or parent) chain, to find what sits inside what.
    let by_id: std::collections::HashMap<_, _> = layers
        .iter()
        .rev()
        .filter_map(|layer| Some((layer["id"].as_str()?, layer)))
        .collect();
    let up = |id: &str| by_id.get(id).and_then(|layer| layer["group"].as_str());
    let is_3d = |l: &serde_json::Value| {
        pm_scene3d::schema::role(l).is_some() || pm_scene3d::extrusion::enabled(l)
    };
    // Groups holding 3D layers stay on, so those layers do.
    let mut holds_3d: std::collections::HashSet<&str> = Default::default();
    for l in layers.iter().filter(|l| is_3d(l)) {
        let mut at = l["group"].as_str();
        let mut guard = 0;
        while let Some(g) = at {
            if !holds_3d.insert(g) || guard > 64 {
                break;
            }
            at = up(g);
            guard += 1;
        }
    }
    let hidden = |l: &serde_json::Value| {
        !is_3d(l)
            && l["on"] != false
            && !(l["type"] == "group" && holds_3d.contains(l["id"].as_str().unwrap_or("")))
    };
    // Turn off the outermost 2D layer or group only: a group's children keep
    // their own switches, so a group worn as a material still captures (a
    // capture draws its hidden root).
    let mut patches = vec![];
    for (i, l) in layers.iter().enumerate() {
        if !hidden(l) {
            continue;
        }
        let mut inside_hidden = false;
        let mut at = l["group"].as_str();
        let mut guard = 0;
        while let Some(g) = at {
            if by_id.get(g).is_some_and(|layer| hidden(layer)) || guard > 64 {
                inside_hidden = true;
                break;
            }
            at = up(g);
            guard += 1;
        }
        if !inside_hidden {
            let mut at = path.clone();
            at.push(PathPart::Index(i as f64));
            at.push(PathPart::Key("on".into()));
            patches.push(Patch::set(at, pm_model::Value::Bool(false)));
        }
    }
    if patches.is_empty() {
        return snapshot;
    }
    let mut document = (*snapshot.document).clone();
    if document.apply(&patches).is_err() {
        return snapshot;
    }
    pm_kernel::document::Snapshot {
        document: std::sync::Arc::new(document),
        ..snapshot
    }
}

/// A flat view panned and zoomed by its pane: `pan` is along the view's
/// right and up, in scene units.
fn framed(camera: ViewCamera, axis: Axis, pan: [f64; 2], zoom: f64) -> ViewCamera {
    let ViewCamera::Orthographic { center, span, .. } = camera else {
        return camera;
    };
    // Screen right and up for each flat view (Front looks down -Z).
    let (right, up): (Vec3, Vec3) = match axis {
        Axis::Front => ([1., 0., 0.], [0., 1., 0.]),
        Axis::Back => ([-1., 0., 0.], [0., 1., 0.]),
        Axis::Right => ([0., 0., -1.], [0., 1., 0.]),
        Axis::Left => ([0., 0., 1.], [0., 1., 0.]),
        Axis::Top => ([1., 0., 0.], [0., 0., -1.]),
        Axis::Bottom => ([1., 0., 0.], [0., 0., 1.]),
    };
    let center = std::array::from_fn(|a| center[a] + right[a] * pan[0] + up[a] * pan[1]);
    ViewCamera::Orthographic {
        axis,
        center,
        span: (span * zoom).clamp(1e-3, 1e5),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_view_skips_scene_work_even_with_a_pending_read() {
        let mut scenes = PaneScenes {
            owner: Some((42, String::new())),
            ready: Some((7, None)),
            pending: true,
        };
        assert!(!scenes.wants_scene(1));
        assert!(scenes.ready.is_none());
        assert!(scenes.owner.is_none());
        assert!(scenes.pending);
    }
}
