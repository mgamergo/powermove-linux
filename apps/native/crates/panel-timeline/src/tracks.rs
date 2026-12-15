//! Track projection, v1.2.0 track-layout.ts:1–209. Lanes are semantic ordinals.
//! Overlap packing uses a range index instead of the tag's quadratic scan (N2).
use crate::{RevealState, TimelineIndex};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Bound::{Excluded, Unbounded};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Area {
    Video,
    Audio,
    Captions,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: String,
    pub area: Area,
    pub lane: usize,
    pub from: f64,
    pub duration: f64,
    pub depth: usize,
    pub parent: Option<String>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Band {
    pub id: String,
    pub area: Area,
    pub lane_start: usize,
    pub lane_end: usize,
}
#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub video: usize,
    pub audio: usize,
    pub captions: usize,
    pub items: Vec<Item>,
    pub bands: Vec<Band>,
    by_id: HashMap<String, Placement>,
}
#[derive(Clone, Debug, PartialEq)]
struct Placement {
    item: usize,
    /// Packed base before adding the parent band's offset and group header.
    track: usize,
    rooted: bool,
}
impl Layout {
    pub fn item(&self, id: &str) -> Option<&Item> {
        self.by_id.get(id).map(|p| &self.items[p.item])
    }
    /// Lanes top to bottom, as v1 and Premiere stack them: captions, then
    /// video from the highest track down to V1, then audio from A1 down.
    pub fn display_order(&self) -> Vec<(Area, usize)> {
        let captions = (0..self.captions).rev().map(|l| (Area::Captions, l));
        let video = (0..self.video).rev().map(|l| (Area::Video, l));
        let audio = (0..self.audio).map(|l| (Area::Audio, l));
        captions.chain(video).chain(audio).collect()
    }
}
#[derive(Clone, Debug, Default)]
struct Unit {
    from: f64,
    end: f64,
    /// Seconds at its start and end that another clip on its track may
    /// overlap: its In and Out transitions (an audio clip's fades), where
    /// the clip before or after it runs on into it across a cut.
    lead: f64,
    tail: f64,
    height: usize,
    base: usize,
    inner: usize,
    children: Vec<usize>,
}
/// The linked audio lanes a track-based editor shows (`linkedAudio`): per
/// video lane holding video clips with their own sound, in lane order, the
/// ids of those clips. Each shows its sound as a linked clip on its own
/// audio lane (A1 under V1's), above the audio tracks. A view of the same
/// layers: selecting or moving the sound acts on its clip.
pub fn linked_audio(index: &TimelineIndex, layout: &Layout) -> Vec<(usize, Vec<String>)> {
    let mut lanes: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for item in layout.items.iter().filter(|i| i.area == Area::Video) {
        if index
            .layer(&item.id)
            .is_some_and(|l| l.kind == "video" && l.embedded_audio && l.detached_audio.is_none())
        {
            lanes.entry(item.lane).or_default().push(item.id.clone());
        }
    }
    lanes.into_iter().collect()
}
/// A linked audio lane's row id (`["track","Linked",n]`), and back.
pub fn linked_row_id(n: usize) -> String {
    serde_json::json!(["track", "Linked", n]).to_string()
}
pub fn parse_linked_row(id: &str) -> Option<usize> {
    let parts: Vec<serde_json::Value> = serde_json::from_str(id).ok()?;
    match parts.as_slice() {
        [kind, area, n] if kind == "track" && area == "Linked" => usize::try_from(n.as_u64()?).ok(),
        _ => None,
    }
}
pub fn area(kind: &str) -> Area {
    match kind {
        "audio" => Area::Audio,
        "captions" => Area::Captions,
        _ => Area::Video,
    }
}
pub fn layout(index: &TimelineIndex, reveal: &RevealState) -> Layout {
    layout_focused(index, reveal, None)
}
pub fn layout_focused(
    index: &TimelineIndex,
    reveal: &RevealState,
    focused_group: Option<&str>,
) -> Layout {
    let roots = index.siblings(focused_group);
    let mut units = vec![Unit::default(); index.layers.len()];
    let mut visited = vec![false; units.len()];
    let mut order = Vec::with_capacity(units.len());
    let mut todo = roots.to_vec();
    while let Some(i) = todo.pop() {
        if !std::mem::replace(&mut visited[i], true) {
            order.push(i);
            todo.extend(index.child_ordinals(i));
        }
    }
    for i in order.into_iter().rev() {
        let l = &index.layers[i];
        if l.kind != "group" {
            let [lead, tail] = l
                .transitions
                .each_ref()
                .map(|t| t.as_ref().map_or(0., |t| t.duration.max(0.)));
            units[i] = Unit {
                from: l.from,
                end: l.from + l.duration.max(0.),
                lead,
                tail,
                height: 1,
                ..Default::default()
            };
        } else {
            // A zero-height unit has not been built yet (a cycle).
            let kids: Vec<_> = index
                .child_ordinals(i)
                .iter()
                .copied()
                .filter(|&k| units[k].height != 0)
                .collect();
            let (from, end) = match kids.split_first() {
                Some((&first, rest)) => rest
                    .iter()
                    .fold((units[first].from, units[first].end), |(from, end), &k| {
                        (from.min(units[k].from), end.max(units[k].end))
                    }),
                None if l.duration > 0. => (l.from, l.from + l.duration),
                None => (0., index.duration),
            };
            let open = !reveal
                .layers
                .get(&l.id)
                .map(|d| d.group_collapsed)
                .unwrap_or(l.group_collapsed);
            let inner = if open {
                pack(&kids, &mut units, index, &reveal.held)
            } else {
                0
            };
            units[i] = Unit {
                from,
                end,
                height: inner.saturating_add(1),
                inner,
                children: if open { kids } else { Vec::new() },
                base: 0,
                lead: 0.,
                tail: 0.,
            };
        }
    }
    let mut out = Layout {
        items: Vec::with_capacity(roots.len()),
        by_id: HashMap::with_capacity(roots.len()),
        ..Layout::default()
    };
    for current in [Area::Video, Area::Audio, Area::Captions] {
        let roots: Vec<_> = roots
            .iter()
            .copied()
            .filter(|i| area(&index.layers[*i].kind) == current)
            .collect();
        let height = if current == Area::Captions {
            for (rank, i) in roots.iter().enumerate() {
                units[*i].base = roots.len() - 1 - rank;
            }
            roots.len()
        } else {
            pack(&roots, &mut units, index, &reveal.held)
        };
        match current {
            Area::Video => out.video = height,
            Area::Audio => out.audio = height,
            Area::Captions => out.captions = height,
        }
        let mut todo: Vec<_> = roots
            .into_iter()
            .rev()
            .map(|i| (i, 0usize, 0usize, None, index.parent_ordinal(i).is_none()))
            .collect();
        visited.fill(false);
        while let Some((i, offset, depth, parent, rooted)) = todo.pop() {
            if std::mem::replace(&mut visited[i], true) {
                continue;
            }
            let u = &units[i];
            let l = &index.layers[i];
            let base = offset.saturating_add(u.base);
            // Cyclic groups remain visible but have no editable root.
            out.by_id.insert(
                l.id.clone(),
                Placement {
                    item: out.items.len(),
                    track: u.base,
                    rooted,
                },
            );
            out.items.push(Item {
                id: l.id.clone(),
                area: current,
                lane: base.saturating_add(u.height).saturating_sub(1),
                from: u.from,
                duration: u.end - u.from,
                depth,
                parent,
            });
            if u.inner > 0 {
                out.bands.push(Band {
                    id: l.id.clone(),
                    area: current,
                    lane_start: base,
                    lane_end: base.saturating_add(u.inner),
                });
            }
            todo.extend(
                u.children
                    .iter()
                    .rev()
                    .map(|k| (*k, base, depth + 1, Some(l.id.clone()), rooted)),
            );
        }
    }
    out
}
impl Unit {
    /// The time it holds its lane alone: less what its transitions let a
    /// neighbour on its track overlap.
    fn held(&self) -> (f64, f64) {
        let (from, end) = (self.from + self.lead, self.end - self.tail);
        if from <= end {
            (from, end)
        } else {
            let mid = (self.from + self.end) / 2.;
            (mid, mid)
        }
    }
}
fn pack(
    ids: &[usize],
    units: &mut [Unit],
    index: &TimelineIndex,
    held: &HashMap<String, crate::reveal::Held>,
) -> usize {
    if held.is_empty() || ids.is_empty() {
        return pack_fresh(ids, units, index);
    }
    let held_lane = |i: usize, u: &Unit| {
        held.get(&index.layers[i].id)
            .filter(|h| (h.from - u.from).abs() < 1e-6 && (h.end - u.end).abs() < 1e-6)
            .map(|h| h.lane)
    };
    // Index by the base lane, not by all lanes a group occupies. A stored
    // track can be sparse and a nested group can be arbitrarily tall.
    let mut placed = Occupied::default();
    let mut rest = Vec::new();
    for &i in ids.iter().rev() {
        if let Some(base) = held_lane(i, &units[i])
            && placed.blocked_until(&units[i], base).is_none()
        {
            placed.insert(i, &mut units[i], base);
        } else {
            rest.push(i);
        }
    }
    if placed.lanes.is_empty() {
        return pack_fresh(ids, units, index);
    }
    for i in rest {
        let layer = &index.layers[i];
        let mut base = layer.preferred_track;
        // New clips must sit above every overlap below them in the stack.
        // Moved clips can keep their preferred lane wherever it is free.
        if !held.contains_key(&layer.id) {
            let span = units[i].held();
            for clip in placed.lanes.values().flatten() {
                if clip.ordinal > i && clip.overlaps(span) {
                    base = base.max(clip.top);
                }
            }
        }
        while let Some(top) = placed.blocked_until(&units[i], base) {
            base = top;
        }
        placed.insert(i, &mut units[i], base);
    }
    placed.height
}

struct Clip {
    span: (f64, f64),
    top: usize,
    ordinal: usize,
}

impl Clip {
    fn overlaps(&self, (from, end): (f64, f64)) -> bool {
        from < self.span.1 - 1e-5 && self.span.0 < end - 1e-5
    }
}

#[derive(Default)]
struct Occupied {
    lanes: BTreeMap<usize, Vec<Clip>>,
    tallest: usize,
    height: usize,
}

impl Occupied {
    fn blocked_until(&self, unit: &Unit, base: usize) -> Option<usize> {
        let first = base.saturating_sub(self.tallest.saturating_sub(1));
        let span = unit.held();
        self.lanes
            .range(first..base.saturating_add(unit.height))
            .flat_map(|(_, lane)| lane)
            .filter(|clip| base < clip.top && clip.overlaps(span))
            .map(|clip| clip.top)
            .max()
    }

    fn insert(&mut self, ordinal: usize, unit: &mut Unit, base: usize) {
        unit.base = base;
        let top = base.saturating_add(unit.height);
        self.lanes.entry(base).or_default().push(Clip {
            span: unit.held(),
            top,
            ordinal,
        });
        self.height = self.height.max(top);
        self.tallest = self.tallest.max(unit.height);
    }
}

fn pack_fresh(ids: &[usize], units: &mut [Unit], index: &TimelineIndex) -> usize {
    let mut starts: Vec<_> = ids.iter().map(|i| Total(units[*i].held().0)).collect();
    starts.sort();
    starts.dedup();
    let size = starts.len().max(1).next_power_of_two();
    let mut tree: Vec<BTreeMap<Total, usize>> = vec![BTreeMap::new(); 2 * size];
    let mut height = 0;
    for i in ids.iter().rev() {
        let (from, end) = units[*i].held();
        let u = &units[*i];
        let mut end_at = starts.partition_point(|v| v.0 < end - 1e-5) + size;
        let mut first = size;
        let mut base = index.layers[*i].preferred_track;
        while first < end_at {
            if first % 2 == 1 {
                if let Some((_, h)) = tree[first]
                    .range((Excluded(Total(from + 1e-5)), Unbounded))
                    .next()
                {
                    base = base.max(*h);
                }
                first += 1;
            }
            if end_at % 2 == 1 {
                end_at -= 1;
                if let Some((_, h)) = tree[end_at]
                    .range((Excluded(Total(from + 1e-5)), Unbounded))
                    .next()
                {
                    base = base.max(*h);
                }
            }
            first /= 2;
            end_at /= 2;
        }
        let top = base.saturating_add(u.height);
        let stop = Total(end);
        let mut at = starts.binary_search(&Total(from)).unwrap() + size;
        while at > 0 {
            let map = &mut tree[at];
            if map.range(stop..).next().is_none_or(|(_, h)| *h < top) {
                while let Some((&key, &h)) = map.range(..=stop).next_back() {
                    if h > top {
                        break;
                    }
                    map.remove(&key);
                }
                map.insert(stop, top);
            }
            at /= 2;
        }
        units[*i].base = base;
        height = height.max(top);
    }
    height
}
#[derive(Clone, Copy, Debug)]
struct Total(f64);
impl PartialEq for Total {
    fn eq(&self, other: &Self) -> bool {
        self.0.total_cmp(&other.0).is_eq()
    }
}
impl Eq for Total {}
impl PartialOrd for Total {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Total {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LaneDelta {
    pub video: isize,
    pub audio: isize,
    pub captions: isize,
}
impl LaneDelta {
    pub fn is_zero(self) -> bool {
        self.video == 0 && self.audio == 0 && self.captions == 0
    }
    pub fn get(self, area: Area) -> isize {
        match area {
            Area::Video => self.video,
            Area::Audio => self.audio,
            Area::Captions => self.captions,
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct MovedLayer {
    pub id: String,
    pub from: f64,
    pub track: usize,
}
/// The stack after a Tracks move: the moved layers (with their groups'
/// members) taken out as one block and put back where `planned` (the lanes'
/// order) puts them, every other layer keeping its order. `None` keeps the
/// stack as it is: when the block would end where it was, or would cross a
/// locked layer, a layer of another area (a caption composites in the same
/// stack), a layer of another group, a 3D layer or any layer when the block is
/// 3D (a 3D run's separators stay), or a track matte pair. Then only the
/// lane changes.
pub fn move_order(
    index: &TimelineIndex,
    ids: &[String],
    planned: &[String],
) -> Option<Vec<String>> {
    let moved: HashSet<String> = index.expanded_ids(ids).into_iter().collect();
    let original: Vec<&str> = index.layers.iter().map(|l| l.id.as_str()).collect();
    let block: Vec<&str> = original
        .iter()
        .copied()
        .filter(|id| moved.contains(*id))
        .collect();
    let first = *block.first()?;
    let rest: Vec<&str> = original
        .iter()
        .copied()
        .filter(|id| !moved.contains(*id))
        .collect();
    // Where the lanes put the block: before the first untouched layer that
    // follows it in `planned`, else at the end.
    let at = planned.iter().position(|id| id == first)?;
    let anchor = planned[at..].iter().find(|id| !moved.contains(*id));
    let insert = anchor
        .and_then(|a| rest.iter().position(|id| id == a))
        .unwrap_or(rest.len());
    let mut candidate = Vec::with_capacity(original.len());
    candidate.extend_from_slice(&rest[..insert]);
    candidate.extend_from_slice(&block);
    candidate.extend_from_slice(&rest[insert..]);
    if candidate == original {
        return None;
    }
    let root = index.layer(first)?;
    let nodes = index.source_layers();
    let matte = |id: &str| {
        index
            .source_ordinal(id)
            .and_then(|i| nodes.get(i))
            .and_then(|node| node.get("matteMode"))
            .is_some_and(|m| !matches!(m.kind(), pm_model::NodeKind::Null))
    };
    let three_d = block
        .iter()
        .any(|id| index.layer(id).is_some_and(|l| l.three_d));
    let block_matte = block.iter().any(|id| matte(id));
    // Exactly this slice of untouched layers changes sides of the block.
    let old = index.layer_ordinal(first)?;
    for id in &rest[old.min(insert)..old.max(insert)] {
        let x = index.layer(id)?;
        if x.effectively_locked
            || area(&x.kind) != area(&root.kind)
            || x.group != root.group
            || x.three_d
            || three_d
            || block_matte
            || matte(id)
        {
            return None;
        }
    }
    // A track matte reads the layer directly above it: the layer that now
    // sits below the block, or below where it was, must not use one.
    let last = *block.last()?;
    for order in [&original, &candidate] {
        let next = order
            .iter()
            .position(|x| *x == last)
            .and_then(|i| order.get(i + 1))
            .copied();
        if let Some(next) = next
            && !moved.contains(next)
            && matte(next)
        {
            return None;
        }
    }
    Some(candidate.into_iter().map(str::to_owned).collect())
}

/// The lanes the Tracks timeline shows now, with each clip's time, to hold
/// through the next change (`RevealState::held`).
pub fn shown(index: &TimelineIndex, reveal: &RevealState) -> HashMap<String, crate::reveal::Held> {
    let current = layout(index, reveal);
    current
        .by_id
        .into_iter()
        .map(|(id, placement)| {
            let item = &current.items[placement.item];
            let track = if placement.rooted {
                placement.track
            } else {
                index.layer(&id).unwrap().preferred_track
            };
            (
                id,
                crate::reveal::Held {
                    lane: track.min(u32::MAX as usize),
                    from: item.from,
                    end: item.from + item.duration,
                },
            )
        })
        .collect()
}

/// Every layer's lane as the Tracks timeline shows it, relative to its group
/// (a layer's stored `track`), for an edit that must keep clips on their
/// tracks (`TimingCommand::InTracks`).
pub fn relative_lanes(index: &TimelineIndex, reveal: &RevealState) -> Vec<(String, u32)> {
    layout(index, reveal).relative_lanes(index)
}

impl Layout {
    /// Preserve the stack order of a zero-distance drag without repacking tracks.
    pub fn relative_lanes(&self, index: &TimelineIndex) -> Vec<(String, u32)> {
        arrange(
            index,
            self,
            |_| false,
            LaneDelta::default(),
            |i, track| {
                (
                    index.layers[i].id.clone(),
                    u32::try_from(track).unwrap_or(u32::MAX),
                )
            },
        )
    }
}

/// Where a new layer made over `from..end` goes in Tracks (PM-512): the
/// lowest track above every clip of its area it overlaps (a new track when
/// that is past the last), and the stack place directly above the topmost of
/// those clips (with its members, for a group), so the higher track is
/// drawn on top. With nothing to overlap: V1 (or A1) at the top of the stack.
/// Returns (track, stack index).
pub fn top_place(
    index: &TimelineIndex,
    reveal: &RevealState,
    kind: &str,
    from: f64,
    end: f64,
) -> (usize, usize) {
    let area = area(kind);
    let layout = layout(index, reveal);
    let under: Vec<&Item> = layout
        .items
        .iter()
        .filter(|i| {
            i.area == area
                && i.parent.is_none()
                && i.from < end - 1e-5
                && from < i.from + i.duration - 1e-5
        })
        .collect();
    let track = under.iter().map(|i| i.lane + 1).max().unwrap_or(0);
    let ids: Vec<String> = under.iter().map(|i| i.id.clone()).collect();
    let place = index
        .expanded_ids(&ids)
        .iter()
        .filter_map(|id| index.layer_ordinal(id))
        .min()
        .unwrap_or(0);
    (track, place)
}

/// `command` as the Tracks timeline makes it: wrapped with the lanes it
/// shows, so the kernel keeps every clip on its track.
pub fn in_tracks(
    index: &TimelineIndex,
    reveal: &RevealState,
    command: pm_kernel::commands::timing::TimingCommand,
) -> pm_kernel::commands::timing::TimingCommand {
    pm_kernel::commands::timing::TimingCommand::InTracks {
        lanes: relative_lanes(index, reveal),
        command: Box::new(command),
    }
}

/// Pure track drag preview, track-layout.ts:230–304. The kernel owner must add
/// a validated atomic track/stack command before this can be committed.
pub fn plan_move(
    index: &TimelineIndex,
    reveal: &RevealState,
    ids: &[String],
    delta: f64,
    lanes: LaneDelta,
) -> Result<Vec<MovedLayer>, crate::ModelError> {
    crate::interaction::finite(delta)?;
    let selected: HashSet<_> = ids.iter().map(String::as_str).collect();
    let mut roots = vec![false; index.layers.len()];
    let mut shifted = vec![false; index.layers.len()];
    let mut todo = Vec::new();
    for id in ids {
        let i = index
            .layer_ordinal(id)
            .ok_or_else(|| crate::ModelError::UnknownId(id.clone()))?;
        let mut parent = index.parent_ordinal(i);
        let mut seen = HashSet::new();
        while let Some(p) = parent {
            if !seen.insert(p) || selected.contains(index.layers[p].id.as_str()) {
                break;
            }
            parent = index.parent_ordinal(p);
        }
        if !parent.is_some_and(|p| selected.contains(index.layers[p].id.as_str())) {
            roots[i] = true;
            todo.push(i);
        }
    }
    while let Some(i) = todo.pop() {
        if !std::mem::replace(&mut shifted[i], true) {
            if index.layers[i].effectively_locked {
                return Err(crate::ModelError::Locked(index.layers[i].id.clone()));
            }
            todo.extend(index.child_ordinals(i));
        }
    }
    let current = layout(index, reveal);
    Ok(arrange(
        index,
        &current,
        |i| roots[i],
        lanes,
        |i, track| {
            let layer = &index.layers[i];
            MovedLayer {
                id: layer.id.clone(),
                from: layer.from + if shifted[i] { delta } else { 0. },
                track,
            }
        },
    ))
}

fn arrange<T>(
    index: &TimelineIndex,
    current: &Layout,
    is_root: impl Fn(usize) -> bool,
    lanes: LaneDelta,
    emit: impl Fn(usize, usize) -> T,
) -> Vec<T> {
    let bands: HashMap<_, _> = current.bands.iter().map(|b| (b.id.as_str(), b)).collect();
    let mut desired: Vec<_> = index.layers.iter().map(|l| l.preferred_track).collect();
    let mut out = Vec::with_capacity(index.layers.len());
    // An explicit stack emits each sorted sibling followed by its members.
    // Disconnected cycles and children of non-groups keep their stored tracks.
    let mut visited = vec![false; index.layers.len()];
    let mut tasks = vec![(None, None)];
    while let Some((parent, root_area)) = tasks.pop() {
        if let Some(i) = parent {
            // A self-parent occupies a root sorting slot, but has no
            // reachable parent. Emit it with the other orphans at the end.
            if index.parent_ordinal(i) == Some(i) {
                continue;
            }
            visited[i] = true;
            out.push(emit(i, desired[i]));
            if index.layers[i].kind != "group" {
                continue;
            }
        }
        let mut siblings = match parent {
            Some(i) => index.child_ordinals(i).to_vec(),
            None => index
                .root_ordinals()
                .iter()
                .copied()
                .filter(|&i| index.parent_ordinal(i).is_none_or(|p| p == i))
                .collect(),
        };
        let band = parent.and_then(|i| bands.get(index.layers[i].id.as_str()));
        for &i in &siblings {
            let layer = &index.layers[i];
            let track = current
                .by_id
                .get(&layer.id)
                .map_or(layer.preferred_track, |p| p.track);
            desired[i] = if is_root(i) {
                let area = root_area.unwrap_or_else(|| area(&layer.kind));
                let limit = band.map_or_else(
                    || match area {
                        Area::Video => current.video,
                        Area::Audio => current.audio,
                        Area::Captions => current.captions.saturating_sub(1),
                    },
                    |b| b.lane_end - b.lane_start,
                );
                track.saturating_add_signed(lanes.get(area)).min(limit)
            } else {
                track
            };
        }
        for current_area in [Area::Video, Area::Audio, Area::Captions] {
            let in_area = |i: usize| area(&index.layers[i].kind) == current_area;
            let mut sorted: Vec<_> = siblings.iter().copied().filter(|&i| in_area(i)).collect();
            sorted.sort_by_key(|&i| std::cmp::Reverse((desired[i], is_root(i))));
            for (slot, i) in siblings.iter_mut().filter(|i| in_area(**i)).zip(sorted) {
                *slot = i;
            }
        }
        tasks.extend(siblings.into_iter().rev().map(|i| {
            (
                Some(i),
                root_area.or_else(|| Some(area(&index.layers[i].kind))),
            )
        }));
    }
    for (i, layer) in index.layers.iter().enumerate() {
        if !visited[i] {
            out.push(emit(i, layer.preferred_track));
        }
    }
    out
}
