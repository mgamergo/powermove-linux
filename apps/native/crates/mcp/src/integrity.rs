//! The timeline's integrity, checked around every agent edit (w258).
//!
//! An edit may only break a join or overlap two clips of one media when it
//! places those clips on purpose (a move, a trim that is not a ripple, a
//! sequence, a delete, raw commands naming them). A cut, a ripple trim, a
//! restore, a split or any other edit that closes up behind itself must
//! leave every join it found meeting exactly, and must never start two
//! copies of one recording playing at once. A ripple that left one clip
//! behind (a 1.32 s gap, and 1.36 s of the speech doubled) committed as a
//! success once; this check refuses that edit with what broke, before it is
//! kept.
//!
//! Only what the edit changed is judged: a gap or overlap the composition
//! already had is the person's, and stays.
//!
//! Clips that meet meet exactly (w261): two pieces a fraction of a frame
//! apart (0.2 µs, from times summed in seconds) let a frame fall between
//! them, a black frame in the export. A join the edit leaves under a frame
//! apart but not touching is broken too.
use pm_model::{Node, NodeKind, canonical::realized_comp_field};
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

/// A clip on the programme: a video or audio layer with media, outside any
/// group, in composition seconds.
#[derive(Debug, PartialEq)]
struct Clip<'a> {
    id: Cow<'a, str>,
    kind: Cow<'a, str>,
    asset: Cow<'a, str>,
    from: f64,
    end: f64,
    audible: bool,
    /// The seconds an edge may overlap its neighbour on purpose: a
    /// transition or a blended join.
    overlap_in: f64,
    overlap_out: f64,
}

// The public JSON checker and the live snapshot checker use the same field
// rules. A document string with a lone surrogate reads as U+FFFD in the API.
trait Field<'a>: Copy {
    fn field(self, key: &str) -> Self;
    fn text(self) -> Option<Cow<'a, str>>;
    fn flag(self) -> Option<bool>;
    fn number(self) -> Option<f64>;
    fn scalar(self) -> Option<f64> {
        self.number().or_else(|| self.field("v").number())
    }
}

impl<'a> Field<'a> for &'a Value {
    fn field(self, key: &str) -> Self {
        &self[key]
    }
    fn text(self) -> Option<Cow<'a, str>> {
        self.as_str().map(Cow::Borrowed)
    }
    fn flag(self) -> Option<bool> {
        self.as_bool()
    }
    fn number(self) -> Option<f64> {
        self.as_f64()
    }
}

impl<'a> Field<'a> for Option<&'a Node> {
    fn field(self, key: &str) -> Self {
        self?.get(key)
    }
    fn text(self) -> Option<Cow<'a, str>> {
        let s = self?.as_js_string()?;
        Some(
            s.as_str()
                .map_or_else(|| Cow::Owned(s.to_string_lossy()), Cow::Borrowed),
        )
    }
    fn flag(self) -> Option<bool> {
        self?.as_bool()
    }
    fn number(self) -> Option<f64> {
        self?.as_f64().filter(|n| n.is_finite())
    }
}

fn read_clip<'a>(layer: impl Field<'a>) -> Option<Clip<'a>> {
    let kind = layer.field("type").text()?;
    if !matches!(&*kind, "video" | "audio") || layer.field("group").text().is_some() {
        return None;
    }
    // A muted backdrop follows its owner. It is not a programme clip.
    let data = layer.field("d");
    if data.field("backdrop").text().is_some() {
        return None;
    }
    let asset = data.field("asset").text().filter(|a| !a.is_empty())?;
    let from = layer.field("from").number()?;
    let end = from + layer.field("dur").number()?;
    let muted = ["mute", "audioMuted", "muted"]
        .iter()
        .any(|field| data.field(field).flag() == Some(true))
        || layer.field("mute").flag() == Some(true)
        || layer.field("audio").flag() == Some(false);
    let audible = !muted && (kind == "audio" || data.field("embeddedAudio").flag() == Some(true));
    let edge = |transition: &str, keys: [&str; 2]| {
        let duration = layer.field(transition).field("dur").scalar().unwrap_or(0.);
        keys.iter()
            .filter_map(|k| data.field(k).scalar())
            .fold(duration, f64::max)
    };
    Some(Clip {
        id: layer.field("id").text()?,
        kind,
        asset,
        from,
        end,
        audible,
        overlap_in: edge("transitionIn", ["overlapIn", "audioOverlapIn"]),
        overlap_out: edge("transitionOut", ["overlapOut", "audioOverlapOut"]),
    })
}

pub(crate) fn layers(snapshot: &pm_kernel::Snapshot) -> crate::Result<&[Node]> {
    let root = snapshot
        .root()
        .ok_or_else(|| crate::Error::invalid("Missing document"))?;
    if !matches!(root.kind(), NodeKind::Object(_)) {
        return Err(crate::Error::invalid("Invalid project"));
    }
    Ok(realized_comp_field(root, "layers")
        .and_then(Node::as_array)
        .unwrap_or_default())
}

pub(crate) fn layer_ids(layers: &[Node]) -> impl Iterator<Item = Cow<'_, str>> {
    layers.iter().filter_map(|l| l.get("id").text())
}

/// Only programme clips can break a join or double audio. Read them from
/// the two immutable snapshots and keep the full document for rollback.
pub(crate) fn check_edit(
    tool: &str,
    args: &Value,
    before: &pm_kernel::Snapshot,
    after: &pm_kernel::Snapshot,
) -> crate::Result<Vec<String>> {
    let old = layers(before)?;
    let new = layers(after)?;
    fn clips(layers: &[Node]) -> Vec<Clip<'_>> {
        layers.iter().filter_map(|l| read_clip(Some(l))).collect()
    }
    let was = clips(old);
    let now = clips(new);
    if was.is_empty() && now.is_empty() {
        return Ok(Vec::new());
    }
    let fps =
        |snapshot: &pm_kernel::Snapshot| realized_comp_field(snapshot.root()?, "fps").number();
    let placed = placed_ids(tool, args, layer_ids(old), layer_ids(new));
    Ok(broken_clips(
        &was,
        &now,
        &placed,
        fps(after).or_else(|| fps(before)).unwrap_or(30.),
    ))
}

fn json_layers(doc: &Value) -> impl Iterator<Item = &Value> {
    doc["layers"].as_array().into_iter().flatten()
}

/// Float noise in sums of frames.
const SAME_TIME: f64 = 1e-9;

/// Broken joins or newly doubled recordings, in layer order. Intentional
/// placements are exempt. A join's tolerance is half a frame.
pub fn broken(before: &Value, after: &Value, placed: &HashSet<String>, fps: f64) -> Vec<String> {
    let was: Vec<_> = json_layers(before).filter_map(read_clip).collect();
    let now: Vec<_> = json_layers(after).filter_map(read_clip).collect();
    broken_clips(&was, &now, placed, fps)
}

/// Clips sorted by their left edge, with the furthest right edge through
/// each position. Even long clips that start well before an edit must count
/// as covering it. Keep the original ordinals for diagnostics and id ties.
struct ClipIndex<'a> {
    clips: &'a [Clip<'a>],
    by_id: HashMap<&'a str, usize>,
    order: Vec<usize>,
    furthest: Vec<f64>,
}

impl<'a> ClipIndex<'a> {
    fn new(clips: &'a [Clip<'a>]) -> Self {
        let mut by_id = HashMap::with_capacity(clips.len());
        for (i, clip) in clips.iter().enumerate() {
            by_id.entry(clip.id.as_ref()).or_insert(i);
        }
        let mut order: Vec<_> = (0..clips.len()).collect();
        let left = |c: &Clip| c.from.min(c.end);
        order.sort_unstable_by(|&i, &j| left(&clips[i]).total_cmp(&left(&clips[j])));
        let mut end = f64::NEG_INFINITY;
        let furthest = order
            .iter()
            .map(|&i| {
                end = end.max(clips[i].from).max(clips[i].end);
                end
            })
            .collect();
        Self {
            clips,
            by_id,
            order,
            furthest,
        }
    }

    fn get(&self, id: &str) -> Option<&'a Clip<'a>> {
        self.by_id.get(id).map(|&i| &self.clips[i])
    }

    fn near(&self, from: f64, end: f64, tol: f64) -> &[usize] {
        // The join checks use both a - b <= tol and a - tol <= b. Include
        // the boundary for either rounding, then check the exact predicate.
        let lo = self
            .furthest
            .partition_point(|&t| t < from - tol && from - t > tol);
        let hi = self.order.partition_point(|&i| {
            let c = &self.clips[i];
            let t = c.from.min(c.end);
            t - tol <= end || t - end <= tol
        });
        &self.order[lo.min(hi)..hi]
    }

    // Restore layer order for all public diagnostics.
    fn ordered<'b>(
        &self,
        from: f64,
        end: f64,
        tol: f64,
        scratch: &'b mut Vec<usize>,
    ) -> &'b [usize] {
        scratch.clear();
        scratch.extend_from_slice(self.near(from, end, tol));
        scratch.sort_unstable();
        scratch
    }

    fn at(&self, t: f64, tol: f64) -> impl Iterator<Item = &'a Clip<'a>> + '_ {
        self.near(t, t, tol).iter().map(|&i| &self.clips[i])
    }
}

fn broken_clips(was: &[Clip], now: &[Clip], placed: &HashSet<String>, fps: f64) -> Vec<String> {
    let tol = 0.5 / fps.max(1.) + 1e-4;
    let old = ClipIndex::new(was);
    let new = ClipIndex::new(now);
    let mut candidates = Vec::new();
    let r = |t: f64| (t * 1000.).round() / 1000.;
    let mut out = vec![];
    // A clip's start is met when another clip of its kind ends there (or
    // plays across it), or nothing of its kind comes before it.
    let start_met = |c: &Clip| {
        new.at(c.from, tol).any(|o| {
            o.id != c.id
                && o.kind == c.kind
                && ((o.end - c.from).abs() <= tol
                    || (o.from < c.from - tol && o.end > c.from + tol))
        }) || !now
            .iter()
            .any(|o| o.id != c.id && o.kind == c.kind && o.from < c.from - tol)
    };
    let end_met = |c: &Clip| {
        new.at(c.end, tol).any(|o| {
            o.id != c.id
                && o.kind == c.kind
                && ((o.from - c.end).abs() <= tol || (o.from < c.end - tol && o.end > c.end + tol))
        }) || !now
            .iter()
            .any(|o| o.id != c.id && o.kind == c.kind && o.end > c.end + tol)
    };
    // Joins: two clips of one kind where one runs on into the next before
    // the edit, meeting or overlapping it (a frame's overlap left by an
    // earlier edit is still a join).
    let mut reported = HashSet::new();
    for a in was {
        for &i in old.ordered(a.end, a.end, tol, &mut candidates) {
            let b = &was[i];
            let joined = a.from < b.from - tol && a.end >= b.from - tol && a.end < b.end - tol;
            if a.id == b.id || a.kind != b.kind || !joined {
                continue;
            }
            if placed.contains(a.id.as_ref()) || placed.contains(b.id.as_ref()) {
                continue;
            }
            // The join's sides now: a side the edit took away whole leaves
            // its neighbour to meet whatever closes up onto it.
            let (na, nb) = (new.get(&a.id), new.get(&b.id));
            if (na.is_some_and(|c| !end_met(c)) || nb.is_some_and(|c| !start_met(c)))
                && reported.insert((&a.id, &b.id))
            {
                let at = na
                    .map(|c| c.end)
                    .or_else(|| nb.map(|c| c.from))
                    .unwrap_or(a.end);
                let next = nb.map(|c| c.from);
                out.push(match (na, next) {
                    (Some(_), Some(n)) if n > at + tol => format!(
                        "a {} s gap opened between {} and {} at {} s (they met at {} s before the edit)",
                        r(n - at),
                        a.id,
                        b.id,
                        r(at),
                        r(a.end)
                    ),
                    _ => format!(
                        "the join of {} and {} at {} s no longer meets (now at {} s)",
                        a.id,
                        b.id,
                        r(a.end),
                        r(at)
                    ),
                });
            }
        }
    }
    // Sub-frame gaps: two clips of one kind that end and start within half a
    // frame of each other but don't touch, with nothing of their kind
    // playing between, unless the composition had that gap already.
    let gap_between = |list: &ClipIndex, a: &Clip, b: &Clip| -> Option<f64> {
        let gap = b.from - a.end;
        if a.kind != b.kind || !(gap > SAME_TIME && gap <= tol) {
            return None;
        }
        let covered = list.at(a.end, 0.).any(|o| {
            o.id != a.id && o.id != b.id && o.kind == a.kind && o.from <= a.end && o.end >= b.from
        });
        (!covered).then_some(gap)
    };
    for a in now {
        for &i in new.ordered(a.end, a.end, tol, &mut candidates) {
            let b = &now[i];
            if a.id == b.id || placed.contains(a.id.as_ref()) || placed.contains(b.id.as_ref()) {
                continue;
            }
            let Some(gap) = gap_between(&new, a, b) else {
                continue;
            };
            let had = match (old.get(&a.id), old.get(&b.id)) {
                (Some(i), Some(j)) => {
                    gap_between(&old, i, j).is_some_and(|g| (g - gap).abs() <= SAME_TIME)
                }
                _ => false,
            };
            if !had && reported.insert((&a.id, &b.id)) {
                out.push(format!(
                    "{} ends {} µs before {} starts at {} s: a frame can fall between them (clips that meet start where the other ends, on the frame)",
                    a.id,
                    (gap * 1e6 * 1000.).round() / 1000.,
                    b.id,
                    r(b.from)
                ));
            }
        }
    }
    // Overlaps: two clips of one recording playing at once that did not
    // before, beyond any transition or blended join their edges declare.
    let overlap = |x: &Clip, y: &Clip| (x.end.min(y.end) - x.from.max(y.from)).max(0.);
    // How far a clip ran into the clip after it (or the one before ran into
    // it) before the edit: an overlap a ripple carries over to the clip that
    // closes up is the composition's own, not the edit's.
    let ran_on = |id: &str, out: bool| -> f64 {
        let Some(c) = old.get(id) else {
            return 0.;
        };
        old.near(c.from, c.end, 0.)
            .iter()
            .map(|&i| &was[i])
            .filter(|o| {
                o.id != c.id
                    && o.kind == c.kind
                    && if out {
                        o.from > c.from
                    } else {
                        o.from < c.from
                    }
            })
            .map(|o| overlap(c, o))
            .fold(0., f64::max)
    };
    let allowed = |x: &Clip, y: &Clip| {
        let (first, second) = if x.from <= y.from { (x, y) } else { (y, x) };
        first
            .overlap_out
            .max(second.overlap_in)
            .max(ran_on(&first.id, true))
            .max(ran_on(&second.id, false))
            + tol
    };
    for (i, x) in now.iter().enumerate() {
        for &j in new.ordered(x.from, x.end, 0., &mut candidates) {
            if j <= i {
                continue;
            }
            let y = &now[j];
            if x.asset != y.asset
                || placed.contains(x.id.as_ref())
                || placed.contains(y.id.as_ref())
            {
                continue;
            }
            let same_kind = x.kind == y.kind;
            let doubled_sound = x.audible && y.audible;
            if !same_kind && !doubled_sound {
                continue;
            }
            let o = overlap(x, y);
            if o <= tol {
                continue;
            }
            let before = match (old.get(&x.id), old.get(&y.id)) {
                (Some(a), Some(b)) => overlap(a, b),
                _ => 0.,
            };
            if o <= before + tol || o <= allowed(x, y) {
                continue;
            }
            let at = x.from.max(y.from);
            out.push(if doubled_sound {
                format!(
                    "{} and {} now play the same recording at once for {} s from {} s (doubled audio)",
                    x.id,
                    y.id,
                    r(o),
                    r(at)
                )
            } else {
                format!(
                    "{} and {} now overlap by {} s from {} s",
                    x.id,
                    y.id,
                    r(o),
                    r(at)
                )
            });
        }
    }
    out
}

/// The layers an agent edit places on purpose: every layer raw commands or
/// a strip edit name or add, and the clip of a move, trim, retime, remove,
/// insert or audio split (with any layer it adds). A cut, restore, split or
/// slip places nothing: it must close up, pieces it makes included.
pub fn placed(tool: &str, args: &Value, before: &Value, after: &Value) -> HashSet<String> {
    fn ids(doc: &Value) -> impl Iterator<Item = Cow<'_, str>> {
        json_layers(doc).filter_map(|l| l["id"].text())
    }
    placed_ids(tool, args, ids(before), ids(after))
}

fn placed_ids<'a>(
    tool: &str,
    args: &Value,
    before: impl Iterator<Item = Cow<'a, str>>,
    after: impl Iterator<Item = Cow<'a, str>>,
) -> HashSet<String> {
    let named = match tool {
        "apply_commands" | "edit_layer_strips" => args,
        "edit_video"
            if matches!(
                args["operation"].as_str(),
                Some("move" | "trim" | "speed" | "remove" | "separate_audio" | "insert")
            ) =>
        {
            &args["layerId"]
        }
        _ => return HashSet::new(),
    };
    fn walk(v: &Value, ids: &HashSet<Cow<'_, str>>, out: &mut HashSet<String>) {
        match v {
            Value::String(s) if ids.contains(s.as_str()) => {
                out.insert(s.clone());
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, ids, out)),
            Value::Object(o) => o.values().for_each(|x| walk(x, ids, out)),
            _ => {}
        }
    }
    let ids = before.collect();
    let mut out = HashSet::new();
    walk(named, &ids, &mut out);
    out.extend(after.filter(|id| !ids.contains(id)).map(Cow::into_owned));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn clip(id: &str, from: f64, dur: f64) -> Value {
        json!({"id": id, "type": "video", "from": from, "dur": dur, "d": {"asset": "a", "embeddedAudio": true}})
    }

    #[test]
    fn live_checks_follow_the_targeted_composition_and_match_json() {
        let snapshot = |start: f64| {
            let mut audio = clip("voice", start, 2.);
            audio["type"] = json!("audio");
            let value = json!({
                "compId":"open", "layers":[], "fps": 12,
                "comps":{
                    "open":{"layers":[]},
                    "target":{"fps":60, "layers":[
                        clip("a",0.,2.), clip("b",start,2.), audio,
                        {"id":"opaque","type":"text","d":{"asset":"unused"}}
                    ]}
                }
            });
            pm_kernel::Snapshot {
                doc_id: 7,
                revision: 0,
                document: std::sync::Arc::new(pm_model::Document::new(
                    Some(crate::model(&value)),
                    0,
                )),
                extension_bundle: Default::default(),
            }
        };
        let project =
            |s: &pm_kernel::Snapshot| crate::automation::composition_snapshot(s, "target").unwrap();
        let before = snapshot(2.);
        let after = snapshot(1.98);
        assert!(
            check_edit("edit_video", &json!({}), &before, &after)
                .unwrap()
                .is_empty()
        );
        let (a, b) = (project(&before), project(&after));
        let from = crate::automation::document_json(&a).unwrap();
        let to = crate::automation::document_json(&b).unwrap();
        for (tool, args) in [
            ("edit_video", json!({"operation":"cut","layerId":"a"})),
            ("edit_video", json!({"operation":"move","layerId":"a"})),
            ("apply_commands", json!({"commands":[{"target":"a"}]})),
        ] {
            let expected = broken(&from, &to, &placed(tool, &args, &from, &to), 60.);
            assert_eq!(check_edit(tool, &args, &a, &b).unwrap(), expected);
            assert_eq!(expected.is_empty(), args["operation"] != "cut");
        }
    }

    #[test]
    fn long_clips_cover_gaps_even_when_layers_are_out_of_time_order() {
        let a = clip("a", 3., 1.);
        let mut b = clip("b", 4., 1.);
        let mut cover = clip("cover", 0., 10.);
        cover["d"]["asset"] = json!("bg");
        let before = json!({"layers":[b,cover,a]});
        b["from"] = json!(4.000002);
        let after = json!({"layers":[b,cover,a]});
        assert!(broken(&before, &after, &HashSet::new(), 30.).is_empty());
        let uncovered = json!({"layers":[b,a]});
        assert!(
            broken(&before, &uncovered, &HashSet::new(), 30.)
                .iter()
                .any(|s| s.contains("µs"))
        );
    }

    #[test]
    fn a_ripple_that_leaves_a_clip_behind_is_a_gap_and_doubled_sound() {
        // The iskander cut: Lb should have closed up onto La.
        // Before Lgb01289's tail cut: it ran a frame into the clip after it.
        let before = json!({"layers": [clip("La", 7.16, 5.76), clip("Lb", 12.88, 3.84), clip("Lc", 16.72, 5.)]});
        let ok = json!({"layers": [clip("La", 7.16, 4.4), clip("Lb", 11.52, 3.84), clip("Lc", 15.36, 5.)]});
        assert!(broken(&before, &ok, &HashSet::new(), 25.).is_empty());
        let bad = json!({"layers": [clip("La", 7.16, 4.4), clip("Lb", 12.88, 3.84), clip("Lc", 15.36, 5.)]});
        let found = broken(&before, &bad, &HashSet::new(), 25.);
        assert!(found.iter().any(|f| f.contains("gap")), "{found:?}");
        assert!(
            found.iter().any(|f| f.contains("doubled audio")),
            "{found:?}"
        );
    }

    #[test]
    fn a_placed_clip_may_open_a_gap_and_old_gaps_stay() {
        let before =
            json!({"layers": [clip("La", 0., 2.), clip("Lb", 2., 2.), clip("Lc", 5., 2.)]});
        let moved =
            json!({"layers": [clip("La", 0., 2.), clip("Lb", 2.5, 2.), clip("Lc", 5., 2.)]});
        let placed: HashSet<String> = ["Lb".to_owned()].into();
        assert!(broken(&before, &moved, &placed, 30.).is_empty());
        assert!(!broken(&before, &moved, &HashSet::new(), 30.).is_empty());
    }

    #[test]
    fn a_sub_frame_gap_the_edit_leaves_is_broken_and_an_old_one_stays() {
        // The ayers pieces: 2e-7 s apart after a ripple.
        let before = json!({"layers": [clip("La", 0., 26.62662662662663), clip("Lb", 26.62662662662663, 2.)]});
        let drift = json!({"layers": [clip("La", 0., 26.62662662662663), clip("Lb", 26.62662682749416, 2.)]});
        let found = broken(&before, &drift, &HashSet::new(), 29.97);
        assert!(
            found.iter().any(|f| f.contains("µs before Lb")),
            "{found:?}"
        );
        assert!(broken(&drift, &drift, &HashSet::new(), 29.97).is_empty());
        // Frames summed in seconds meet within float noise: not a gap.
        let exact = json!({"layers": [clip("La", 0., 1001. / 30000. * 798.), clip("Lb", 798. * 1001. / 30000. + 1e-13, 2.)]});
        assert!(broken(&before, &exact, &HashSet::new(), 29.97).is_empty());
    }

    #[test]
    fn a_backdrop_under_its_clip_is_not_a_programme_clip() {
        // A restore lengthens Lb and moves Lc on; Lb's blurred fill follows
        // only after the edit (w263: refused as an overlap with Lc).
        let fill = |from: f64, dur: f64| json!({"id": "Lf", "type": "video", "from": from, "dur": dur, "d": {"asset": "a", "backdrop": "Lb"}});
        let before = json!({"layers": [clip("La", 0., 2.), clip("Lb", 2., 2.), fill(2., 2.), clip("Lc", 4., 2.)]});
        let after = json!({"layers": [clip("La", 0., 2.), clip("Lb", 2., 3.), fill(2., 4.), clip("Lc", 5., 2.)]});
        assert!(broken(&before, &after, &HashSet::new(), 30.).is_empty());
        let unmarked = |v: &Value| json!({"layers": v["layers"].as_array().unwrap().iter().map(|l| { let mut l = l.clone(); l["d"].as_object_mut().unwrap().remove("backdrop"); l }).collect::<Vec<_>>()});
        assert!(!broken(&unmarked(&before), &unmarked(&after), &HashSet::new(), 30.).is_empty());
    }

    #[test]
    fn a_middle_cut_and_a_whole_clip_cut_keep_every_join() {
        let before =
            json!({"layers": [clip("La", 0., 4.), clip("Lb", 4., 2.), clip("Lc", 6., 2.)]});
        // La cut 1–2 into La and a new piece; Lb taken whole.
        let after = json!({"layers": [clip("La", 0., 1.), clip("Lp", 1., 2.), clip("Lc", 3., 2.)]});
        assert!(broken(&before, &after, &HashSet::new(), 30.).is_empty());
    }
}
