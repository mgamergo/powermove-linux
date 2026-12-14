//! Placement and transform ownership shared by keyboard commands and canvas tools.
use pm_kernel::{Published, model::LayerInfo};
use pm_model::Value;
use std::collections::{HashMap, HashSet};

/// The selection with everything inside its groups (`PM.expandGroups`).
pub(crate) fn expanded_layer_selection<'a>(
    layers: &'a [LayerInfo],
    selected: impl IntoIterator<Item = &'a str>,
) -> HashSet<&'a str> {
    let mut members: HashMap<&str, Vec<&str>> = HashMap::new();
    for layer in layers {
        if let Some(group) = layer.group.as_deref() {
            members.entry(group).or_default().push(&layer.id);
        }
    }
    let mut pending: Vec<&str> = selected.into_iter().collect();
    let mut ids = HashSet::new();
    while let Some(id) = pending.pop() {
        if ids.insert(id)
            && let Some(children) = members.get(id)
        {
            pending.extend(children);
        }
    }
    ids
}

/// Where a layer made in the viewer goes while the timeline shows tracks,
/// over `time` for `duration` (the kernel's default when unset): the lowest
/// track above every clip it overlaps, and the stack place directly above
/// the topmost of them, so the higher track is drawn on top (PM-512). As
/// (track, stack index); None in Layers mode.
pub(crate) fn place_on_top(
    published: &Published,
    kind: &str,
    time: f64,
    duration: Option<f64>,
) -> Option<(u32, usize)> {
    let reveal = track_reveal(published)?;
    let fps = comp_number(published, "fps")
        .filter(|f| *f > 0.)
        .unwrap_or(30.);
    let from = (time * fps).round() / fps;
    let comp_end = comp_number(published, "dur").unwrap_or(0.);
    let end = from + duration.unwrap_or_else(|| (comp_end - from).max(0.1));
    let index = pm_panel_timeline::TimelineIndex::for_snapshot(&published.snapshot);
    let (track, at) = pm_panel_timeline::tracks::top_place(&index, &reveal, kind, from, end);
    Some((u32::try_from(track).ok()?, at))
}

/// Whether the timeline shows tracks (its published view).
pub(crate) fn shows_tracks(published: &Published) -> bool {
    track_reveal(published).is_some()
}

pub(crate) fn track_reveal(published: &Published) -> Option<pm_panel_timeline::RevealState> {
    let mut view = pm_panel_timeline::TimelineModel::default();
    view.restore_ui(&published.ui_state);
    (view.mode == pm_panel_timeline::TimelineMode::Tracks).then_some(view.reveal)
}

/// A number of the open composition (`w`, `h`, `fps`, `dur`): the one being
/// edited, which is not the project's own while a pre-comp is open.
pub(crate) fn comp_number(published: &Published, key: &str) -> Option<f64> {
    let root = published.snapshot.root()?;
    let open = pm_kernel::model::open_comp_id(root);
    pm_kernel::model::comp_node(root, open.as_deref())
        .or_else(|| pm_kernel::model::comp_node(root, None))?
        .get(key)?
        .as_f64()
}
/// The Text tool follows v1 in Layers; Tracks titles use five seconds.
/// New Text also uses this in Tracks, keeping its v1 menu rule in Layers.
pub(crate) fn text_layer_duration(published: &Published, time: f64) -> Option<f64> {
    let fps = comp_number(published, "fps").unwrap_or(30.).max(1.);
    let from = (time * fps).round() / fps;
    let remaining = (comp_number(published, "dur")? - from).max(1. / fps);
    Some(
        if published
            .ui_state
            .timeline
            .get("mode")
            .and_then(Value::as_str)
            == Some("tracks")
        {
            remaining.min(5.)
        } else {
            remaining
        },
    )
}
/// The selected layers that own their transform. A selected group or parent
/// above carries the rest, which must not receive the same move twice
/// (viewer.ts selectionTransformRoots).
pub(crate) fn transform_roots<'a>(
    layers: &'a [LayerInfo],
    selected: &[String],
) -> HashSet<&'a str> {
    type Link = fn(&LayerInfo) -> Option<&String>;
    let chosen: HashSet<&str> = selected.iter().map(String::as_str).collect();
    let info: HashMap<&str, &LayerInfo> = layers.iter().map(|l| (l.id.as_str(), l)).collect();
    let carried = |layer: &LayerInfo, next: Link| {
        let mut at = next(layer);
        for _ in 0..256 {
            let Some(id) = at else { return false };
            if chosen.contains(id.as_str()) {
                return true;
            }
            at = info.get(id.as_str()).and_then(|l| next(l));
        }
        false
    };
    layers
        .iter()
        .filter(|l| chosen.contains(l.id.as_str()))
        .filter(|l| !carried(l, |l| l.group.as_ref()) && !carried(l, |l| l.parent.as_ref()))
        .map(|l| l.id.as_str())
        .collect()
}
