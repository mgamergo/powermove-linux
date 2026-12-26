//! Primary storyline edits and detachable source audio. Each plan is one undo step.
use crate::{Layer, ModelError, Plan, TimelineModel, interaction::finite, tracks};
use pm_kernel::{
    Command, ContentCommand, GroupCommand, LayerCommand,
    commands::{
        layers::{AddLayer, LayerPatch},
        timing::TimingCommand,
    },
};
use pm_model::{Map, Value};
use std::collections::{HashMap, HashSet};

impl TimelineModel {
    fn named_edit(&self, label: &str, commands: Vec<Command>) -> Plan {
        let mut plan = Plan::edit(commands, self.index.revision);
        if let Some(pm_kernel::Call::Transact { label: slot, .. }) = plan.calls.first_mut() {
            *slot = Some(label.into());
        }
        plan
    }

    fn primary_clips(&self) -> Vec<&Layer> {
        let layout = self.track_layout();
        let bottom_groups: HashSet<_> = layout
            .bands
            .iter()
            .filter(|b| b.area == tracks::Area::Video && b.lane_start == 0)
            .map(|b| b.id.as_str())
            .collect();
        layout
            .items
            .iter()
            .filter(|item| {
                item.area == tracks::Area::Video
                    && item.depth == 0
                    && (item.lane == 0 || bottom_groups.contains(item.id.as_str()))
            })
            .filter_map(|item| self.index.layer(&item.id))
            .collect()
    }

    pub fn on_storyline(&self, id: &str) -> bool {
        self.primary_clips().iter().any(|clip| clip.id == id)
    }

    pub fn storyline_end(&self) -> f64 {
        self.primary_clips()
            .iter()
            .map(|l| self.index.strip_span(l))
            .map(|(from, duration)| from + duration)
            .fold(0., f64::max)
    }

    fn can_move_strip(&self, layer: &Layer) -> bool {
        !layer.effectively_locked && !self.index.has_locked_descendant(&layer.id)
    }

    /// Pin the current lane assignments before changing any times. Return the
    /// relative track for the new layers so an overlap cannot reflow V1.
    pub fn storyline_room(
        &self,
        time: f64,
        duration: f64,
        insert: bool,
    ) -> Result<(Vec<Command>, u32), ModelError> {
        finite(time)?;
        finite(duration)?;
        if duration <= 0. {
            return Err(ModelError::KernelPlan(
                "Select media with a positive duration.".into(),
            ));
        }
        // AddLayer places at the composition root. Never open a gap inside
        // a focused group for media that will land outside it.
        if self.active_focused_group().is_some() {
            return Err(ModelError::KernelPlan(
                "Leave the focused group before placing media on the storyline.".into(),
            ));
        }
        let eps = 1e-9;
        let lanes = tracks::relative_lanes(&self.index, &self.reveal);
        let primary = self.primary_clips();
        let track = primary
            .first()
            .and_then(|first| lanes.iter().find(|(id, _)| id == &first.id))
            .map_or(0, |(_, lane)| *lane);
        let mut commands = vec![TimingCommand::PinTracks { lanes }.into()];
        let mut overwritten = Vec::new();
        let mut moving = Vec::new();
        for clip in primary {
            let (from, length) = self.index.strip_span(clip);
            if from + length <= time + eps || (!insert && from >= time + duration - eps) {
                continue;
            }
            if !self.can_move_strip(clip) {
                return Err(ModelError::KernelPlan(
                    "Unlock the affected storyline clips first.".into(),
                ));
            }
            if (!insert || from < time - eps)
                && self
                    .index
                    .expanded_ids(std::slice::from_ref(&clip.id))
                    .iter()
                    .filter_map(|id| self.index.layer(id))
                    .any(|member| member.detached_audio.is_some())
            {
                return Err(ModelError::KernelPlan(
                    "Relink detached audio before cutting its video.".into(),
                ));
            }
            if !insert {
                overwritten.push(clip.id.clone());
            } else if from < time - eps {
                let tail = pm_kernel::new_id("L");
                commands.push(
                    TimingCommand::Split {
                        layer_ids: vec![clip.id.clone()],
                        time,
                        new_ids: vec![tail.clone()],
                    }
                    .into(),
                );
                moving.push(tail);
            }
        }
        if insert {
            for l in &self.index.layers {
                if l.group.is_none()
                    && self.can_move_strip(l)
                    && self.index.strip_span(l).0 >= time - eps
                {
                    moving.push(l.id.clone());
                }
            }
            // A moved picture and its sound must both move, including when
            // one is inside a group or has been locked separately.
            let moved: HashSet<_> = self.index.expanded_ids(&moving).into_iter().collect();
            for l in &self.index.layers {
                if let Some(id) = &l.detached_audio
                    && moved.contains(&l.id) != moved.contains(id)
                {
                    return Err(ModelError::KernelPlan(
                        "Move the detached audio and its video together before inserting.".into(),
                    ));
                }
            }
            if !moving.is_empty() {
                commands.push(
                    TimingCommand::Move {
                        layer_ids: moving,
                        delta: duration,
                    }
                    .into(),
                );
            }
        } else if !overwritten.is_empty() {
            commands.push(
                TimingCommand::RemoveRange {
                    layer_ids: overwritten,
                    start: time,
                    end: time + duration,
                    close: false,
                }
                .into(),
            );
        }
        Ok((commands, track))
    }

    pub(crate) fn magnetic_delete(&self, ids: &[String], time: f64) -> Option<Plan> {
        let mut clips = self.primary_clips();
        clips.sort_by(|a, b| {
            self.index
                .strip_span(a)
                .0
                .total_cmp(&self.index.strip_span(b).0)
        });
        let base: HashSet<&str> = ids.iter().map(String::as_str).collect();
        // Match kernel `delete_layers`: normalize overlapping selections to
        // roots first, and keep any locked layer or group with a locked
        // descendant out of `deleted` so it acts as a barrier below.
        let mut deleted = HashSet::new();
        for l in &self.index.layers {
            if !base.contains(l.id.as_str()) {
                continue;
            }
            let mut ancestor = l.group.as_deref();
            let mut seen = HashSet::from([l.id.as_str()]);
            let mut nested = false;
            while let Some(gid) = ancestor {
                if base.contains(gid) {
                    nested = true;
                    break;
                }
                if !seen.insert(gid) {
                    break;
                }
                ancestor = self.index.layer(gid).and_then(|g| g.group.as_deref());
            }
            if !nested && self.can_move_strip(l) {
                deleted.extend(self.index.expanded_ids(std::slice::from_ref(&l.id)));
            }
        }
        let scope = self.active_focused_group();
        // Duplication can leave two clips referring to one detached track.
        // Moving that track for one picture would desynchronize the other.
        let mut owners = HashMap::new();
        for id in self
            .index
            .layers
            .iter()
            .filter_map(|l| l.detached_audio.as_deref())
        {
            *owners.entry(id).or_insert(0usize) += 1;
        }
        let mut shifts = HashMap::new();
        let mut removed: Vec<(f64, f64)> = Vec::new();
        let mut occupied_end = f64::NEG_INFINITY;
        for l in clips {
            let (from, duration) = self.index.strip_span(l);
            let to = from + duration;
            if deleted.contains(l.id.as_str()) {
                let start = from.max(occupied_end);
                if to > start {
                    // Merge into sorted disjoint intervals (a prior surviving
                    // clip may have split an interval past `start`).
                    removed.push((start, to));
                    removed.sort_by(|a, b| a.0.total_cmp(&b.0));
                    let mut merged: Vec<(f64, f64)> = Vec::with_capacity(removed.len());
                    for (s, e) in removed.drain(..) {
                        if let Some(last) = merged.last_mut()
                            && s <= last.1
                        {
                            last.1 = last.1.max(e);
                        } else {
                            merged.push((s, e));
                        }
                    }
                    removed = merged;
                }
            } else {
                // Subtract this surviving clip's occupied span from vacated
                // ranges while keeping any vacated portion after `to` for later
                // clips.
                let mut next = Vec::with_capacity(removed.len() + 1);
                for (s, e) in removed.drain(..) {
                    if e <= from || s >= to {
                        next.push((s, e));
                    } else {
                        if s < from {
                            next.push((s, from));
                        }
                        if e > to {
                            next.push((to, e));
                        }
                    }
                }
                removed = next;
                occupied_end = occupied_end.max(to);
                let shift: f64 = removed
                    .iter()
                    .map(|&(s, e)| (e.min(from) - s).max(0.))
                    .sum();
                if shift > 0. {
                    // A locked clip is a barrier. A deletion farther along may
                    // start a fresh ripple, but this one cannot cross the lock.
                    if !self.can_move_strip(l) {
                        removed.retain(|&(s, _)| s >= to);
                        continue;
                    }
                    let members = self.index.expanded_ids(std::slice::from_ref(&l.id));
                    let mut connected = Vec::new();
                    let mut blocked = false;
                    for member in members.iter().filter_map(|id| self.index.layer(id)) {
                        connected.push(member.id.as_str());
                        let Some(id) = &member.detached_audio else {
                            continue;
                        };
                        if deleted.contains(id) {
                            continue;
                        }
                        if owners[id.as_str()] > 1 {
                            blocked = true;
                            break;
                        }
                        if members.contains(id) {
                            continue;
                        }
                        let Some(audio) = self.index.layer(id).filter(|a| {
                            a.kind == "audio"
                                && a.asset == member.asset
                                && a.group.as_deref() == scope
                                && !a.effectively_locked
                        }) else {
                            blocked = true;
                            break;
                        };
                        connected.push(audio.id.as_str());
                    }
                    if blocked {
                        removed.retain(|&(s, _)| s >= to);
                    } else {
                        shifts.extend(connected.into_iter().map(|id| (id, shift)));
                    }
                }
            }
        }
        if shifts.is_empty() {
            return None;
        }
        let lanes = tracks::relative_lanes(&self.index, &self.reveal);
        let mut commands = vec![
            TimingCommand::PinTracks { lanes }.into(),
            LayerCommand::DeleteAt {
                layer_ids: ids.to_vec(),
                time,
            }
            .into(),
        ];
        for l in &self.index.layers {
            if l.group.as_deref() != scope
                || !self.can_move_strip(l)
                || deleted.contains(l.id.as_str())
            {
                continue;
            }
            if let Some(delta) = shifts
                .get(l.id.as_str())
                .or_else(|| shifts.get(l.parent.as_deref()?))
            {
                commands.push(
                    TimingCommand::Move {
                        layer_ids: vec![l.id.clone()],
                        delta: -delta,
                    }
                    .into(),
                );
            }
        }
        Some(self.named_edit("Delete", commands))
    }

    pub(crate) fn toggle_link(&self, time: f64) -> Result<Plan, ModelError> {
        let selected = self.selection.layers();
        let clips: Vec<_> = self
            .index
            .layers
            .iter()
            .filter(|l| {
                l.kind == "video"
                    && l.embedded_audio
                    && (selected.contains(&l.id)
                        || l.detached_audio
                            .as_ref()
                            .is_some_and(|id| selected.contains(id)))
            })
            .collect();
        let link = clips.iter().any(|l| l.detached_audio.is_some());
        let mut commands = Vec::new();
        for video in clips {
            if video.detached_audio.is_some() != link || video.effectively_locked {
                continue;
            }
            let Some(asset) = video.asset.as_ref() else {
                continue;
            };
            if video.has_audio_processing {
                return Err(ModelError::KernelPlan(
                    "Link Clips can’t preserve audio effects or crossfades.".into(),
                ));
            }
            if video.visibility_animated {
                return Err(ModelError::KernelPlan(
                    "Link Clips requires constant video visibility.".into(),
                ));
            }
            if video.complex_timing || (video.speed - 1.).abs() > 1e-6 || video.gain_animated {
                return Err(ModelError::KernelPlan(
                    "Link Clips requires 100% speed, no time remapping and a constant audio level."
                        .into(),
                ));
            }
            let mut patch = Map::new();
            if let Some(id) = &video.detached_audio {
                let audio = self.index.layer(id);
                if let Some(a) = audio {
                    // A project can contain a stale or unrelated layer id.
                    // Never delete another layer to satisfy such a reference.
                    if self.index.layers.iter().any(|other| {
                        other.id != video.id && other.detached_audio.as_ref() == Some(id)
                    }) {
                        return Err(ModelError::KernelPlan(
                            "Another clip uses this detached audio. Keep it separate.".into(),
                        ));
                    }
                    let close = |x: f64, y: f64| (x - y).abs() < 1e-3;
                    if a.kind != "audio"
                        || a.asset != video.asset
                        || a.effectively_locked
                        || a.complex_timing
                        || !close(a.from, video.from)
                        || !close(a.duration, video.duration)
                        || !close(a.trim, video.trim)
                        || !close(a.speed, video.speed)
                    {
                        return Err(ModelError::KernelPlan(format!(
                            "Link Clips needs unlocked, synchronized audio from the same source as {}.",
                            video.name.to_string_lossy()
                        )));
                    }
                    if a.solo != video.solo
                        || a.group != video.group
                        || (a.visible && (!video.visible || a.audio_muted))
                        || a.pitch_follows_speed != video.pitch_follows_speed
                        || a.visibility_animated
                        || a.gain_animated
                        || a.has_keyframed_channels()
                        || a.fade_in != video.fade_in
                        || a.fade_out != video.fade_out
                        || a.has_authored_transition
                        || a.has_audio_processing
                        || a.has_extension_data
                        || !a.effects.is_empty()
                        || a.gain > 4.
                    {
                        return Err(ModelError::KernelPlan(
                            "Keep the audio separate to preserve its edits.".into(),
                        ));
                    }
                    patch.insert("audioGain", Value::from(a.gain));
                    commands.push(
                        LayerCommand::Delete {
                            layer_ids: vec![id.clone()],
                        }
                        .into(),
                    );
                }
                patch.insert(
                    "audioMuted",
                    Value::Bool(audio.is_some_and(|a| !a.visible || a.audio_muted)),
                );
                patch.insert("detachedAudio", Value::Null);
            } else {
                let id = pm_kernel::new_id("L");
                let mut content = Map::new();
                content.insert("asset", Value::from(asset.as_str()));
                content.insert("trim", Value::from(video.trim));
                content.insert("gain", Value::from(video.gain));
                for (key, fade) in [("fadeIn", video.fade_in), ("fadeOut", video.fade_out)] {
                    if fade > 0. {
                        content.insert(key, Value::from(fade));
                    }
                }
                commands.push(
                    LayerCommand::Add(Box::new(AddLayer {
                        id: id.clone(),
                        layer_type: "audio".into(),
                        name: Some(video.name.to_string_lossy()),
                        comp: None,
                        from: Some(video.from),
                        duration: Some(video.duration),
                        content,
                        properties: Map::new(),
                        color: None,
                        index: None,
                        parent: None,
                        blend: None,
                        motion_blur: None,
                        visible: Some(video.visible && !video.audio_muted),
                        shy: None,
                        collapsed: None,
                        track: None,
                        time,
                    }))
                    .into(),
                );
                if video.pitch_follows_speed {
                    commands.push(
                        TimingCommand::SetSpeed {
                            layer_id: id.clone(),
                            speed: 1.,
                            ripple: false,
                            keep_pitch: Some(false),
                        }
                        .into(),
                    );
                }
                if let Some(group) = &video.group {
                    commands.push(
                        GroupCommand::MoveToGroup {
                            layer_ids: vec![id.clone()],
                            group: Some(group.clone()),
                            time,
                        }
                        .into(),
                    );
                }
                if video.solo {
                    commands.push(
                        LayerCommand::Set {
                            layer_id: id.clone(),
                            patch: LayerPatch {
                                solo: Some(true),
                                ..Default::default()
                            },
                        }
                        .into(),
                    );
                }
                patch.insert("audioMuted", Value::Bool(true));
                patch.insert("detachedAudio", Value::from(id));
            }
            commands.push(
                ContentCommand::Set {
                    layer_id: video.id.clone(),
                    patch,
                    time,
                }
                .into(),
            );
        }
        if commands.is_empty() {
            return Err(ModelError::KernelPlan(
                "Select an unlocked video with audio or its detached sound.".into(),
            ));
        }
        Ok(self.named_edit(if link { "Link Clips" } else { "Unlink Clips" }, commands))
    }
}
