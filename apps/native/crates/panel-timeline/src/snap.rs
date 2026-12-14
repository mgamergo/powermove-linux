//! Timeline gesture snapping parity with Electron. Viewer snapping is independent.
//! Crossing latch ported from v1.2.0 directional-snap.ts:36–133.
//! Gesture profiles use Electron's screen-pixel thresholds at every zoom.

pub const DIRECTIONAL_PX: f64 = 15.;
pub const KEY_ACQUIRE_PX: f64 = 8.;
pub const KEY_RELEASE_PX: f64 = 12.;
pub fn tolerances(keys: bool, pps: f64) -> (f64, f64) {
    let scale = pps.max(1.);
    if keys {
        (KEY_ACQUIRE_PX / scale, KEY_RELEASE_PX / scale)
    } else {
        (DIRECTIONAL_PX / scale, DIRECTIONAL_PX / scale)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    In,
    Out,
}
#[derive(Clone, Copy, Debug)]
pub struct Anchor {
    pub time: f64,
    pub edge: Option<Edge>,
}
#[derive(Clone, Copy, Debug)]
pub struct Target {
    pub time: f64,
    pub edge: Option<Edge>,
    pub weight: f64,
}
impl Target {
    pub fn at(time: f64) -> Self {
        Self {
            time,
            edge: None,
            weight: 1.,
        }
    }
}
/// Immutable, unweighted targets in a gesture's starting composition. The
/// playhead stays separate because it can move between pointer samples.
#[derive(Clone, Debug, Default)]
pub(crate) struct SnapTimes(std::sync::Arc<[(f64, usize)]>);

impl SnapTimes {
    pub fn new(times: impl IntoIterator<Item = f64>) -> Self {
        // Adding zero makes +0 and -0 share the same key.
        let mut seen = std::collections::HashSet::new();
        let mut ordered: Vec<_> = times
            .into_iter()
            .enumerate()
            .filter(|(_, time)| time.is_finite() && seen.insert((time + 0.).to_bits()))
            .map(|(order, time)| (time, order))
            .collect();
        ordered.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        Self(ordered.into())
    }

    pub fn from_sorted(times: Vec<f64>) -> Self {
        Self(times.into_iter().enumerate().map(|(i, t)| (t, i)).collect())
    }

    fn contains(&self, time: f64) -> bool {
        self.0
            .get(self.0.partition_point(|t| t.0 < time))
            .is_some_and(|t| t.0 == time)
    }

    fn nearby(&self, at: f64, radius: f64) -> std::borrow::Cow<'_, [(f64, usize)]> {
        let first = self.0.partition_point(|t| t.0 < at - radius);
        let end = self.0.partition_point(|t| t.0 <= at + radius);
        // Directional ties use a tolerance and depend on original visit order.
        let candidates = &self.0[first..end];
        if candidates.is_sorted_by_key(|t| t.1) {
            return candidates.into();
        }
        let mut nearby = candidates.to_vec();
        nearby.sort_unstable_by_key(|t| t.1);
        nearby.into()
    }

    pub(crate) fn nearest(&self, at: f64) -> Option<f64> {
        let mid = self.0.partition_point(|t| t.0 < at);
        let (left, right) = self.0.split_at(mid);
        let distance = |t: &(f64, usize)| (at - t.0).abs();
        let best = left
            .last()
            .map_or(f64::INFINITY, distance)
            .min(right.first().map_or(f64::INFINITY, distance));
        // Subtraction can round distinct timestamps to the same distance.
        left.iter()
            .rev()
            .take_while(|t| distance(t) == best)
            .chain(right.iter().take_while(|t| distance(t) == best))
            .min_by_key(|t| t.1)
            .map(|t| t.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lock {
    pub anchor: usize,
    pub target: f64,
    pub direction: i8,
}
#[derive(Clone, Debug, Default)]
pub struct DirectionalSnap {
    previous: f64,
    pub lock: Option<Lock>,
    /// The catch the drag last let go of (anchor, target): a hand that
    /// overshoots and comes back toward it catches it again within range.
    recent: Option<(usize, f64)>,
}
impl DirectionalSnap {
    pub fn new(initial: f64) -> Self {
        Self {
            previous: if initial.is_finite() { initial } else { 0. },
            lock: None,
            recent: None,
        }
    }
    pub fn reset(&mut self, delta: f64) {
        if delta.is_finite() {
            self.previous = delta;
        }
        self.lock = None;
        self.recent = None;
    }
    pub fn resolve(
        &mut self,
        anchors: &[Anchor],
        raw: f64,
        targets: &[Target],
        tolerance: f64,
        enabled: bool,
    ) -> f64 {
        let empty = SnapTimes::default();
        self.resolve_indexed(anchors, raw, enabled.then_some(&empty), targets, tolerance)
    }

    pub(crate) fn resolve_indexed(
        &mut self,
        anchors: &[Anchor],
        raw: f64,
        fixed: Option<&SnapTimes>,
        targets: &[Target],
        tolerance: f64,
    ) -> f64 {
        let raw = if raw.is_finite() { raw } else { self.previous };
        let before = self.previous;
        self.previous = raw;
        let travel = raw - before;
        let direction = if travel.abs() <= 1e-9 {
            0
        } else if travel > 0. {
            1
        } else {
            -1
        };
        let radius = if tolerance.is_finite() {
            tolerance.max(0.)
        } else {
            0.
        };
        let Some(fixed) = fixed else {
            self.lock = None;
            self.recent = None;
            return raw;
        };
        let released = self.lock;
        if let Some(lock) = self.lock {
            if let Some(anchor) = anchors.get(lock.anchor) {
                let exists = fixed.contains(lock.target)
                    || targets.iter().any(|t| {
                        t.time == lock.target && (t.edge.is_none() || t.edge == anchor.edge)
                    });
                if exists
                    && (direction == 0 || direction == lock.direction)
                    && (anchor.time + raw - lock.target).abs() <= radius + 1e-9
                {
                    return lock.target - anchor.time;
                }
            }
            self.lock = None;
            self.recent = Some((lock.anchor, lock.target));
        }
        if direction == 0 {
            return raw;
        }
        let mut best_distance = f64::INFINITY;
        let mut best_weight = f64::NEG_INFINITY;
        for (index, anchor) in anchors.iter().enumerate() {
            if !anchor.time.is_finite() {
                continue;
            }
            let margin = 8. * f64::EPSILON * (anchor.time.abs() + raw.abs() + radius) + 1e-9;
            let nearby = fixed.nearby(anchor.time + raw, radius + margin);
            for target in nearby
                .iter()
                .map(|t| Target::at(t.0))
                .chain(targets.iter().copied())
            {
                if !target.time.is_finite() || (target.edge.is_some() && target.edge != anchor.edge)
                {
                    continue;
                }
                let at = target.time - anchor.time;
                // Coming back toward the catch it let go of (an overshoot
                // past 0:00 and back), within range: it may catch again.
                let returning = self.recent == Some((index, target.time))
                    && (at - raw) * direction as f64 > 1e-9;
                if !returning
                    && released.is_some_and(|l| l.anchor == index && l.target == target.time)
                {
                    continue;
                }
                let crossed = if direction > 0 {
                    at > before + 1e-9 && at <= raw + 1e-9
                } else {
                    at < before - 1e-9 && at >= raw - 1e-9
                };
                let distance = (raw - at).abs();
                if !(crossed || returning) || distance > radius + 1e-9 {
                    continue;
                }
                let weight = if target.weight.is_finite() {
                    target.weight
                } else {
                    1.
                };
                if distance < best_distance - 1e-9
                    || ((distance - best_distance).abs() <= 1e-9 && weight > best_weight)
                {
                    best_distance = distance;
                    best_weight = weight;
                    self.lock = Some(Lock {
                        anchor: index,
                        target: target.time,
                        direction,
                    });
                }
            }
        }
        if let Some(l) = self.lock
            && self.recent.is_some_and(|(a, t)| a != l.anchor || t != l.target)
        {
            self.recent = None;
        }
        self.lock.map_or(raw, |l| l.target - anchors[l.anchor].time)
    }
}

/// Keyframes use a proximity latch rather than strip crossing semantics.
/// timeline.ts:298–324. Acquire/release distances are supplied by the view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GroupLock {
    pub anchor: f64,
    pub target: f64,
}
pub fn keyframe_group(
    anchors: &[f64],
    raw: f64,
    targets: &[f64],
    acquire: f64,
    locked: Option<GroupLock>,
    release: f64,
) -> (f64, Option<GroupLock>) {
    SnapTimes::default().resolve_keys(
        anchors.iter().copied(),
        raw,
        targets,
        acquire,
        locked,
        release,
    )
}

impl SnapTimes {
    pub fn resolve_keys(
        &self,
        anchors: impl Iterator<Item = f64> + Clone,
        raw: f64,
        priority: &[f64],
        acquire: f64,
        locked: Option<GroupLock>,
        release: f64,
    ) -> (f64, Option<GroupLock>) {
        let raw = if raw.is_finite() { raw } else { 0. };
        let acquire = if acquire.is_finite() {
            acquire.max(0.)
        } else {
            0.
        };
        let release = if release.is_finite() {
            release.max(acquire)
        } else {
            acquire
        };
        if let Some(lock) = locked
            && anchors.clone().any(|t| t == lock.anchor)
            && (lock.anchor + raw - lock.target).abs() <= release
        {
            return (lock.target - lock.anchor, Some(lock));
        }
        let mut lock = None;
        let mut distance = acquire + f64::EPSILON;
        for anchor in anchors.filter(|t| t.is_finite()) {
            for target in priority
                .iter()
                .copied()
                .filter(|t| t.is_finite())
                .chain(self.nearest(anchor + raw))
            {
                let next = (anchor + raw - target).abs();
                if next < distance {
                    distance = next;
                    lock = Some(GroupLock { anchor, target });
                }
            }
        }
        (lock.map_or(raw, |l| l.target - l.anchor), lock)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexed_targets_keep_source_ties_dynamic_playhead_and_recatches() {
        let times = [2., 1., 1. + 5e-10, f64::NAN, 1., 1.5, -0., 0.];
        let index = SnapTimes::new(times);
        let anchors = [
            Anchor {
                time: 0.,
                edge: Some(Edge::Out),
            },
            Anchor {
                time: 0.25,
                edge: None,
            },
        ];
        let (mut plain, mut indexed) = (DirectionalSnap::default(), DirectionalSnap::default());
        let (mut group, mut cached) = (None, None);
        for (step, raw) in [0.1, 1.01, 1.04, 1.25, 1.10, 0.98, 1.7, 2.0, 1.5, 0.1]
            .into_iter()
            .enumerate()
        {
            let playhead = if step < 4 { 1. } else { 1.5 };
            let moving = [Target {
                time: playhead,
                edge: Some(Edge::Out),
                weight: 1.5,
            }];
            let all: Vec<_> = times.into_iter().map(Target::at).chain(moving).collect();
            let enabled = step != 6;
            assert_eq!(
                plain.resolve(&anchors, raw, &all, 0.2, enabled),
                indexed.resolve_indexed(&anchors, raw, enabled.then_some(&index), &moving, 0.2),
            );
            assert_eq!(plain.lock, indexed.lock);
            let targets: Vec<_> = std::iter::once(playhead).chain(times).collect();
            let expected = keyframe_group(&[0., 0.25], raw, &targets, 0.15, group, 0.2);
            let actual =
                index.resolve_keys([0., 0.25].into_iter(), raw, &[playhead], 0.15, cached, 0.2);
            assert_eq!(expected, actual);
            group = expected.1;
            cached = actual.1;
        }
        assert_eq!(index.nearest(1.75), Some(2.));
    }
}
