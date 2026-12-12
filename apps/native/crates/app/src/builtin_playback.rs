// Keep playback updates bounded while native panels follow the transport.
/// When panels hear about the transport: every paused time change, and only
/// the start and end of playback (S3: no GPUI repaint while playing).
#[derive(Default)]
pub struct PanelClock {
    time: f64,
    playing: bool,
    last_playing_event: Option<bool>,
    last_time_event: Option<(f64, std::time::Instant)>,
}
impl PanelClock {
    pub fn due(&mut self, time: f64, playing: bool) -> bool {
        let due = playing != self.playing || (!playing && time != self.time);
        self.time = time;
        self.playing = playing;
        due
    }
}

/// Panels with transport, evaluated values, viewer chrome or live runs.
fn follows_view(panel: &str, selected: bool) -> bool {
    match panel {
        "viewer" | "timeline" | "agent" | "export" => true,
        "inspector" | "layer-effects" | "color" => selected,
        _ => false,
    }
}

/// Whether Properties has anything to follow while playing: a selected layer's
/// values move with time. With nothing selected it shows the composition's
/// fields, which don't, and republishing them every frame repainted the window
/// for nothing; with native controls hosted that held each present behind a
/// control transaction (Fable 5.5 at 36 s: 24 fps with Properties open, 29.5
/// closed).
pub(crate) fn follows_selection(published: Option<&pm_kernel::Published>) -> bool {
    published.is_some_and(|p| !p.selection.layers().is_empty())
}

/// How often a playing Properties follows a selected layer: about ten times
/// a second, as v1's inspector did (15 Hz). Each publication repaints the
/// window, and with native controls hosted that present waits behind a
/// control transaction: following every frame held Fable 5.5 at 36 s to
/// 24 fps (drawable p95 52 ms) with an animated layer selected.
const FOLLOW_EVERY: std::time::Duration = std::time::Duration::from_millis(100);

/// Whether a playing Properties takes `frame` now: at most every
/// `FOLLOW_EVERY`, except a jump (a seek or a loop wrap) of more than half a
/// second, which shows at once. Pause, stop and selection changes publish
/// through `update_builtins`, not here, so they are never held back.
pub(crate) fn follow_due(
    last_frame: Option<i64>,
    last_at: Option<std::time::Instant>,
    frame: i64,
    now: std::time::Instant,
) -> bool {
    let jumped = last_frame
        .is_none_or(|last| (frame - last).abs() > pm_protocol::common::TICKS_PER_SECOND / 2);
    jumped || last_at.is_none_or(|at| now.duration_since(at) >= FOLLOW_EVERY)
}

fn is_locked_status(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("locked layer")
        || lower.contains("locked group")
        || lower.contains("layer is locked")
        || lower.contains("locked.")
}

impl Controller {
    /// Publish transport edges immediately and time changes at most 30 Hz
    /// while playing. A final paused frame always reaches subscribers.
    pub(crate) fn emit_transport(
        &mut self,
        seconds: f64,
        playing: bool,
        rate: pm_protocol::common::PlaybackRate,
    ) {
        let Some(runtime) = &self.builtins.runtime else {
            return;
        };
        let clock = &mut self.builtins.clock;
        if clock.last_playing_event != Some(playing) {
            clock.last_playing_event = Some(playing);
            runtime.emit_event(
                "playback",
                &json!({
                    "playing": playing,
                    "time": seconds,
                    "rate": rate.num as f64 / rate.den.max(1) as f64,
                }),
            );
        }
        if clock.last_time_event.is_none_or(|(at, when)| {
            (seconds - at).abs() > 1e-6
                && (!playing || when.elapsed() >= std::time::Duration::from_millis(33))
        }) {
            clock.last_time_event = Some((seconds, std::time::Instant::now()));
            runtime.emit_event("time", &json!({ "time": seconds, "playing": playing }));
        }
    }

    pub fn tick_builtins(&mut self, cx: &mut Context<Self>) {
        let (playing, time) = (self.playing(), self.time());
        #[cfg(target_os = "macos")]
        if let Some(host) = &self.extensions.host {
            host.publish_time(time, playing);
        }
        #[cfg(target_os = "macos")]
        self.sync_viewer_stage();
        let due = self.builtins.clock.due(time, playing) || self.builtins.runtime.is_none();
        // Scrubbing the ruler, Properties (and Timeline when it has expanded
        // property rows) follow the time as they do in playback (each new
        // frame, off the main thread); the other panels hear it once the scrub
        // ends.
        if self.builtins.scrubbing && !playing {
            if due {
                self.builtins.scrubbed = true;
                if let Some(gizmos) = &self.builtins.gizmos {
                    gizmos.update(cx, |g, cx| g.refresh(cx));
                }
            }
            self.follow_playback(time, playing, cx);
            return;
        }
        let rested = std::mem::take(&mut self.builtins.scrubbed);
        if !due && !rested {
            if playing {
                self.follow_playback(time, playing, cx);
            }
            return;
        }
        if let Some(gizmos) = &self.builtins.gizmos {
            gizmos.update(cx, |g, cx| g.refresh(cx));
        }
        self.update_view_builtins(cx);
    }
    /// Playing or scrubbing, Properties — and Timeline when it shows expanded
    /// property rows — display the evaluated values and at-playhead keyframe
    /// state of each frame (v1's inspector refreshed at 15 Hz): only those
    /// panels publish, once per new frame, one batch at a time off the main
    /// thread, skipping frames while an update is under way rather than
    /// queueing behind playback or ruler scrubs.
    fn follow_playback(&mut self, time: f64, playing: bool, cx: &mut Context<Self>) {
        let Some(frame) = crate::session::frame_start_at(self.rate, time) else {
            return;
        };
        let now = std::time::Instant::now();
        if self.builtins.updating
            || self.builtins.followed == Some(frame)
            || !follow_due(
                self.builtins.followed,
                self.builtins.followed_at,
                frame,
                now,
            )
        {
            return;
        }
        let mut panels: Vec<&'static str> = Vec::with_capacity(2);
        if self.builtins.open.contains("inspector")
            && self.builtins.ready.contains("inspector")
            && follows_selection(self.published.as_deref())
        {
            panels.push("inspector");
        }
        if self.builtins.open.contains("timeline")
            && self.builtins.ready.contains("timeline")
            && self
                .builtins
                .timeline_expanded_properties
                .as_ref()
                .is_some_and(|flag| flag.get())
        {
            panels.push("timeline");
        }
        if panels.is_empty() {
            return;
        }
        self.builtins.followed_at = Some(now);
        let Some(runtime) = self.builtins.runtime.clone() else {
            return;
        };
        self.builtins.followed = Some(frame);
        let time = frame as f64 / pm_protocol::common::TICKS_PER_SECOND as f64;
        self.builtins.updating = true;
        let check = runtime.clone();
        let started = std::time::Instant::now();
        cx.spawn(async move |this, cx| {
            let tickets = cx
                .background_executor()
                .spawn(async move {
                    panels
                        .into_iter()
                        .filter_map(|panel| {
                            runtime
                                .follow_time(panel, time, playing)
                                .map(|ticket| (panel, ticket))
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            for (panel, ticket) in tickets {
                if let Some(Err(error)) = match ticket {
                    Ok(ticket) => {
                        // A V8 owner thread must never wake the Linux GPUI scheduler directly.
                        #[cfg(target_os = "linux")]
                        let result = cx
                            .background_spawn(async move { pollster::block_on(ticket) })
                            .await;
                        #[cfg(target_os = "macos")]
                        let result = ticket.await;
                        Some(result.map(|_| ()))
                    }
                    Err(error) => Some(Err(error)),
                } && error != pm_runtime_v8::Error::Superseded
                {
                    eprintln!("Panel {panel} update: {error}");
                }
            }
            let _ = this.update(cx, |v, cx| {
                if !v
                    .builtins
                    .runtime
                    .as_ref()
                    .is_some_and(|r| Arc::ptr_eq(r, &check))
                {
                    return;
                }
                v.builtins.updating = false;
                {
                    let _span = crate::diag::span("follow.drain");
                    v.drain_builtins(cx);
                }
                crate::diag::line(
                    json!({"follow": "playback", "ms": started.elapsed().as_secs_f64() * 1000.}),
                );
                if let Some(full) = v.builtins.again.take() {
                    v.update_builtins_scoped(full, cx);
                }
            });
        })
        .detach();
    }
}
