//! Worker-side publication adapters. Scratch stores below only plan/validate a
//! frozen snapshot; the actor remains the sole writer of live project state.
//! N1/N3: guarded Restore fences BOTH document session and revision atomically,
//! unlike Transact's revision-only guard. An open edit refuses; nothing is lost.
use super::*;
use pm_kernel::commands::comps::NewComp;
use pm_kernel::commands::keyframes::{
    EaseSide, HandleValue, Interpolation, KeyframeCommand, TemporalEase,
};
use pm_kernel::model::{comp_node, layers_of, unlocked_layers};
use pm_kernel::{
    Call, Caller, Command, CompCommand, DocumentStore, KernelHandle, Origin, Published, Request,
};
use pm_model::{Node, NodeKind, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogError {
    Stale,
    Invalid(&'static str),
    MissingBacking(&'static str),
    Kernel(String),
}
#[derive(Clone, Debug)]
pub struct Context {
    publication: Arc<Published>,
    pub composition: String,
}
impl Context {
    pub fn capture(handle: &KernelHandle, project: &str) -> Result<Self, DialogError> {
        let publication = handle.published(project).ok_or(DialogError::Stale)?;
        let composition = publication.snapshot.open_comp().ok_or(DialogError::Stale)?;
        Ok(Self {
            publication,
            composition,
        })
    }
    pub fn project(&self) -> &str {
        &self.publication.project
    }
    fn root(&self) -> Result<&Node, DialogError> {
        self.publication.snapshot.root().ok_or(DialogError::Stale)
    }
    fn comp(&self) -> Result<&Node, DialogError> {
        comp_node(self.root()?, Some(&self.composition)).ok_or(DialogError::Stale)
    }
    pub fn composition_draft(&self, settings: bool) -> Result<CompositionDraft, DialogError> {
        let c = self.comp()?;
        Ok(CompositionDraft {
            name: if settings {
                text(c, "name").to_owned()
            } else {
                unique_name("Comp", &composition_names(self.root()?))
            },
            width: number(c, "w", 1920.),
            height: number(c, "h", 1080.),
            fps: number(c, "fps", 30.),
            duration: number(c, "dur", 10.),
            background: if settings {
                text(c, "bg").to_owned()
            } else {
                "#000000".into()
            },
        })
    }
    /// Layers a shorter duration cuts off: those ending past it. Keeping or
    /// lengthening the duration cuts none, so the sheet opens without a warning.
    pub fn layers_cut_by(&self, duration: f64) -> Result<usize, DialogError> {
        let comp = self.comp()?;
        if duration.partial_cmp(&number(comp, "dur", f64::NAN)) != Some(std::cmp::Ordering::Less) {
            return Ok(0);
        }
        Ok(layers_of(comp)
            .filter(|l| number(l, "from", 0.) + number(l, "dur", 0.) > duration + 1e-9)
            .count())
    }
    pub fn composition_edit(
        &self,
        draft: &CompositionDraft,
        new_id: Option<&str>,
    ) -> Result<PreparedEdit, DialogError> {
        if let Some(error) = draft.errors().values().next() {
            return Err(DialogError::Invalid(error));
        }
        // N3/N4: unchanged controls must not rewrite an authored backgroundFill,
        // work area or opaque data merely because the user changed the name.
        let before = self.composition_draft(true)?;
        let creating = new_id.is_some();
        let settings = NewComp {
            name: (creating || draft.name != before.name).then(|| draft.name.clone()),
            width: (creating || draft.width != before.width).then_some(draft.width),
            height: (creating || draft.height != before.height).then_some(draft.height),
            fps: (creating || draft.fps != before.fps).then_some(draft.fps),
            duration: (creating || draft.duration != before.duration).then_some(draft.duration),
            background: (creating || draft.background != before.background)
                .then(|| draft.background.clone()),
        };
        let cmd = match new_id {
            Some(id) => CompCommand::Create {
                comp_id: id.into(),
                settings,
            },
            None => CompCommand::Settings {
                comp_id: self.composition.clone(),
                settings,
            },
        };
        let edit = self.prepare(
            if new_id.is_some() {
                "New Composition"
            } else {
                "Composition Settings"
            },
            vec![Command::Comp(cmd)],
        )?;
        let comp = edit
            .after
            .get("comps")
            .and_then(|c| c.get(new_id.unwrap_or(&self.composition)))
            .ok_or(DialogError::Stale)?;
        if comp.get("dur").and_then(Value::as_f64) != Some(draft.duration) {
            return Err(DialogError::MissingBacking(
                "kernel composition duration floor would change the requested duration; preserve the specified 0.1–3600 s range",
            ));
        }
        Ok(edit)
    }
    /// Snapshot-derived key selection excludes locked ancestors, not just the layer.
    pub fn keys(&self, ids: &[String]) -> Result<Vec<Key>, DialogError> {
        let comp = self.comp()?;
        let selected = ids.iter().map(String::as_str).collect();
        Ok(selected_keys(unlocked_layers(comp), &selected))
    }
    pub fn values(&self, ids: &[String], value: &MixedNumber) -> Result<PreparedEdit, DialogError> {
        let keys = self.keys(ids)?;
        if keys.is_empty() {
            return Err(DialogError::Stale);
        }
        let Some(value) = value.parsed().map_err(DialogError::Invalid)? else {
            return self.prepare("Keyframe Value", vec![]);
        };
        self.prepare(
            "Keyframe Value",
            keys.iter()
                .map(|k| {
                    Command::Keyframe(KeyframeCommand::Edit {
                        key_id: k.id.clone(),
                        time: None,
                        value: Some(Value::Number(value)),
                    })
                })
                .collect(),
        )
    }
    /// The existing value-edit planner adopts temporal handles. Reapply each
    /// unchanged value on a frozen scratch tree to read exact legacy/native
    /// ease without changing times, values or the live document.
    pub fn velocity_keys(&self, ids: &[String]) -> Result<Vec<Key>, DialogError> {
        let keys = self.keys(ids)?;
        if keys.is_empty() {
            return Ok(keys);
        }
        let normalized = self.plan(
            "Keyframe Velocity",
            keys.iter()
                .map(|key| {
                    Command::Keyframe(KeyframeCommand::Edit {
                        key_id: key.id.clone(),
                        time: None,
                        value: Some(key.value.clone()),
                    })
                })
                .collect(),
        )?;
        let comp = normalized
            .root()
            .and_then(|r| comp_node(r, Some(&self.composition)))
            .ok_or(DialogError::Stale)?;
        let selected = keys.iter().map(|key| key.id.as_str()).collect();
        Ok(selected_keys(layers_of(comp), &selected))
    }
    pub fn velocity(
        &self,
        ids: &[String],
        draft: &VelocityDraft,
    ) -> Result<PreparedEdit, DialogError> {
        if !draft.valid() {
            return Err(DialogError::Invalid(VELOCITY_ERROR));
        }
        let keys = self.velocity_keys(ids)?;
        if keys.is_empty() {
            return Err(DialogError::Stale);
        }
        let parsed = |n: &MixedNumber| n.parsed().map_err(DialogError::Invalid);
        let incoming = (
            parsed(&draft.incoming_speed)?,
            parsed(&draft.incoming_influence)?,
        );
        let outgoing = (
            parsed(&draft.outgoing_speed)?,
            parsed(&draft.outgoing_influence)?,
        );
        let mut commands = Vec::with_capacity(1 + keys.len() * 2);
        commands.push(Command::Keyframe(KeyframeCommand::SetInterpolation {
            key_ids: keys.iter().map(|k| k.id.clone()).collect(),
            side: EaseSide::Both,
            interpolation: Interpolation::Bezier,
        }));
        for key in keys {
            for (side, (speed, influence), old) in [
                (EaseSide::In, incoming, key.incoming),
                (EaseSide::Out, outgoing, key.outgoing),
            ] {
                // Blank fields keep the original ease of each key.
                commands.push(Command::Keyframe(KeyframeCommand::SetHandle {
                    key_id: key.id.clone(),
                    side,
                    value: HandleValue::Ease(TemporalEase {
                        speed: speed.unwrap_or(old.speed),
                        influence: influence.unwrap_or(old.influence),
                    }),
                    split: true,
                }));
            }
        }
        self.prepare("Keyframe Velocity", commands)
    }
    pub fn scale(&self, ids: &[String], draft: &ScaleDraft) -> Result<PreparedEdit, DialogError> {
        if !draft.valid() {
            return Err(DialogError::Invalid(if draft.collision {
                COLLISION_ERROR
            } else {
                ""
            }));
        }
        let keys = self.keys(ids)?;
        if keys.is_empty() {
            return Err(DialogError::Stale);
        }
        let anchor = keys
            .iter()
            .map(|k| k.time + k.from)
            .min_by(f64::total_cmp)
            .ok_or(DialogError::Stale)?;
        let comp = self.comp()?;
        let fps = number(comp, "fps", 30.);
        let time_scale = draft.time_percent / 100.;
        let numeric = keys.iter().any(|k| k.value.as_f64().is_some());
        let frame = |t: f64| (t * fps).round();
        let at = |time: f64, from: f64| {
            if time_scale == 1. {
                time
            } else {
                frame(anchor - from + (time + from - anchor) * time_scale) / fps
            }
        };
        let selected: HashSet<_> = keys.iter().map(|k| k.id.as_str()).collect();
        // Only frames targeted by a selected key can create a new collision.
        // Normalize -0.0 so frame equality is identical to the numeric check.
        let slot = |time: f64| (frame(time) + 0.).to_bits();
        let mut targets = HashMap::with_capacity(keys.len());
        for k in &keys {
            let t = at(k.time, k.from);
            if !t.is_finite() || t < 0. || t > k.duration {
                return Err(DialogError::Invalid(COLLISION_ERROR));
            }
            let key = (k.layer.as_str(), k.track.as_str(), slot(t));
            if targets
                .insert(key, k.id.as_str())
                .is_some_and(|other| other != k.id)
            {
                return Err(DialogError::Invalid(COLLISION_ERROR));
            }
        }
        let targeted: HashSet<_> = keys.iter().map(|k| k.layer.as_str()).collect();
        for layer in layers_of(comp) {
            let id = text(layer, "id");
            if !targeted.contains(id) {
                continue;
            }
            let from = number(layer, "from", 0.);
            let mut collision = false;
            visit_keys(layer, &mut String::new(), &mut |track, key, other| {
                let time = number(key, "t", 0.);
                let t = if selected.contains(other) {
                    at(time, from)
                } else {
                    time
                };
                collision |= targets
                    .get(&(id, track, slot(t)))
                    .is_some_and(|&k| k != other);
            });
            if collision {
                return Err(DialogError::Invalid(COLLISION_ERROR));
            }
        }
        let edit = self.prepare(
            "Scale Keyframes",
            vec![Command::Keyframe(KeyframeCommand::Transform {
                key_ids: keys.iter().map(|k| k.id.clone()).collect(),
                anchor_time: anchor,
                time_scale,
                anchor_value: 0.,
                value_scale: if numeric {
                    draft.value_percent / 100.
                } else {
                    1.
                },
            })],
        )?;
        // Existing graph kernel may additionally clamp to comp bounds/neighbours.
        // Refuse any silent clamping: authored scale must be exact (N3).
        let mut times = HashMap::with_capacity(selected.len());
        find_key_times(&edit.after, &selected, &mut times);
        for k in &keys {
            let actual = times.get(k.id.as_str()).ok_or(DialogError::Stale)?;
            if (actual - at(k.time, k.from)).abs() > 1e-8 {
                return Err(DialogError::Invalid(COLLISION_ERROR));
            }
        }
        Ok(edit)
    }
    /// Pure frozen preflight. Call on a worker; never publish the scratch store.
    fn plan(
        &self,
        label: &str,
        commands: Vec<Command>,
    ) -> Result<pm_kernel::Snapshot, DialogError> {
        self.root()?;
        let mut scratch = DocumentStore::scratch(&self.publication.snapshot);
        scratch
            .transact(label, Origin::Interface, &commands)
            .map_err(|e| DialogError::Kernel(e.to_string()))?;
        Ok(scratch.snapshot())
    }
    fn prepare(&self, label: &str, commands: Vec<Command>) -> Result<PreparedEdit, DialogError> {
        let after = self
            .plan(label, commands)?
            .root()
            .ok_or(DialogError::Stale)?
            .to_value();
        Ok(PreparedEdit {
            project: self.project().into(),
            document: self.publication.snapshot.doc_id,
            revision: self.publication.revision(),
            label: label.into(),
            after,
        })
    }
}
#[derive(Clone, Debug)]
pub struct PreparedEdit {
    project: String,
    document: u64,
    revision: u64,
    pub label: String,
    after: Value,
}
impl PreparedEdit {
    pub fn document(&self) -> u64 {
        self.document
    }
    pub fn submit(
        self,
        handle: &KernelHandle,
        txid: u64,
    ) -> pm_kernel::Pending<Result<pm_kernel::Ack, pm_kernel::kernel::KernelFailure>> {
        handle.call(
            &self.project,
            Request::new(
                Caller::native(),
                Call::Restore {
                    project: self.after,
                    label: self.label,
                    expected_revision: self.revision,
                    expected_document: self.document,
                },
            )
            .with_txid(txid),
        )
    }
}
#[derive(Clone, Debug)]
pub struct Key {
    pub id: String,
    pub layer: String,
    pub track: String,
    pub time: f64,
    pub from: f64,
    pub duration: f64,
    pub value: Value,
    pub incoming: TemporalEase,
    pub outgoing: TemporalEase,
}
fn selected_keys<'a>(layers: impl Iterator<Item = &'a Node>, selected: &HashSet<&str>) -> Vec<Key> {
    let mut out = Vec::new();
    if selected.is_empty() {
        return out;
    }
    let mut path = String::new();
    for layer in layers {
        visit_keys(layer, &mut path, &mut |track, k, id| {
            if !selected.contains(id) {
                return;
            }
            let ease = |name: &str| {
                let e = k.get(name);
                TemporalEase {
                    speed: e.map_or(0., |e| number(e, "speed", 0.)),
                    influence: e.map_or(100. / 3., |e| number(e, "influence", 100. / 3.)),
                }
            };
            out.push(Key {
                id: id.into(),
                layer: text(layer, "id").into(),
                track: track.into(),
                time: number(k, "t", 0.),
                from: number(layer, "from", 0.),
                duration: number(layer, "dur", 0.),
                value: k.get("v").map_or(Value::Null, Node::to_value),
                incoming: ease("inEase"),
                outgoing: ease("outEase"),
            });
        });
    }
    out
}

fn visit_keys(node: &Node, path: &mut String, visit: &mut impl FnMut(&str, &Node, &str)) {
    use std::fmt::Write;
    let len = path.len();
    match node.kind() {
        NodeKind::Object(m) => {
            for key in node.get("kf").and_then(Node::as_array).unwrap_or_default() {
                let id = text(key, "i");
                if !id.is_empty() {
                    visit(path, key, id);
                }
            }
            for (field, child) in m.iter() {
                if field.as_str() == Some("kf")
                    || !matches!(child.kind(), NodeKind::Object(_) | NodeKind::Array(_))
                {
                    continue;
                }
                path.push('.');
                match field.as_str() {
                    Some(name) => path.push_str(name),
                    None => path.push_str(&field.to_string_lossy()),
                }
                visit_keys(child, path, visit);
                path.truncate(len);
            }
        }
        NodeKind::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                write!(path, ".{i}").unwrap();
                visit_keys(item, path, visit);
                path.truncate(len);
            }
        }
        _ => {}
    }
}

// Keep the first occurrence, matching the planner's id lookup, and stop
// walking as soon as the selected keys have all been accounted for.
fn find_key_times<'a>(v: &'a Value, ids: &HashSet<&str>, times: &mut HashMap<&'a str, f64>) {
    if times.len() == ids.len() {
        return;
    }
    match v {
        Value::Object(m) => {
            if let Some(id) = v
                .get("i")
                .and_then(Value::as_str)
                .filter(|id| ids.contains(id))
            {
                times
                    .entry(id)
                    .or_insert_with(|| v.get("t").and_then(Value::as_f64).unwrap_or(f64::NAN));
            }
            for (_, child) in m {
                find_key_times(child, ids, times);
            }
        }
        Value::Array(items) => {
            for item in items {
                find_key_times(item, ids, times);
            }
        }
        _ => {}
    }
}
fn composition_names(root: &Node) -> Vec<String> {
    root.get("comps")
        .and_then(Node::as_object)
        .map_or_else(Vec::new, |m| {
            m.iter().map(|(_, c)| text(c, "name").into()).collect()
        })
}
fn number(v: &Node, key: &str, default: f64) -> f64 {
    v.get(key).and_then(Node::as_f64).unwrap_or(default)
}
fn text<'a>(v: &'a Node, key: &str) -> &'a str {
    v.get(key).and_then(Node::as_str).unwrap_or("")
}
