//! Primary storyline edits and detachable source audio. Each plan is one undo step.
use crate::{Layer, ModelError, Plan, TimelineModel, interaction::finite, tracks};
use pm_kernel::{
    Command, ContentCommand, LayerCommand,
    commands::{layers::AddLayer, timing::TimingCommand},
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
        self.track_layout()
            .items
            .iter()
            .filter(|item| item.area == tracks::Area::Video && item.lane == 0 && item.depth == 0)
            .filter_map(|item| self.index.layer(&item.id))
            .collect()
    }

    pub fn storyline_end(&self) -> f64 {
        self.primary_clips()
            .iter()
            .map(|l| self.index.strip_span(l))
            .map(|(from, duration)| from + duration)
            .fold(0., f64::max)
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
        let eps = 0.25 / self.index.fps.max(1.);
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
            if clip.effectively_locked {
                return Err(ModelError::KernelPlan(
                    "Unlock the affected storyline clips first.".into(),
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
                    && !l.effectively_locked
                    && self.index.strip_span(l).0 >= time - eps
                {
                    moving.push(l.id.clone());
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
        let deleted: HashSet<_> = ids.iter().map(String::as_str).collect();
        let mut shifts = HashMap::new();
        let mut shift = 0.;
        for l in clips {
            if deleted.contains(l.id.as_str()) {
                shift += self.index.strip_span(l).1;
            } else if shift > 0. && !l.effectively_locked {
                shifts.insert(l.id.as_str(), shift);
                if let Some(audio) = l.detached_audio.as_deref()
                    && self
                        .index
                        .layer(audio)
                        .is_some_and(|a| a.kind == "audio" && a.asset == l.asset)
                {
                    shifts.insert(audio, shift);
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
            if l.group.is_some() || l.effectively_locked || deleted.contains(l.id.as_str()) {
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
                    if a.solo
                        || a.visibility_animated
                        || a.gain_animated
                        || a.has_keyframed_channels()
                        || a.fade_in > 0.
                        || a.fade_out > 0.
                        || a.has_authored_transition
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
                        visible: Some(!video.audio_muted),
                        shy: None,
                        collapsed: None,
                        track: None,
                        time,
                    }))
                    .into(),
                );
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
