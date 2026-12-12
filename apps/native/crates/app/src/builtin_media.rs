// Media readiness, thumbnail publication and Project view preferences shared by both hosts.
pub(crate) type MediaProbeInputs = (
    crate::media_refresh::Inputs,
    BTreeMap<String, std::path::PathBuf>,
    BTreeMap<String, std::path::PathBuf>,
    u64,
);
/// At most one readiness read per host. New publications replace the
/// desired inputs in the controller; completion replans against the latest.
#[derive(Default)]
pub(crate) struct MediaProbeRefresh {
    settled: Option<MediaProbeInputs>,
    pending: Option<(u64, MediaProbeInputs)>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MediaProbePlan {
    Reuse,
    Waiting,
    Start(u64),
}
// A host is replaced with Default on document changes. IDs must still be
// unique so an old worker cannot finish the new host's read.
static NEXT_MEDIA_PROBE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
fn same_probe_inputs(a: &MediaProbeInputs, b: &MediaProbeInputs) -> bool {
    a.0.same(&b.0) && a.1 == b.1 && a.2 == b.2 && a.3 == b.3
}
impl MediaProbeRefresh {
    pub(crate) fn plan(&mut self, inputs: MediaProbeInputs) -> MediaProbePlan {
        if self
            .settled
            .as_ref()
            .is_some_and(|old| same_probe_inputs(old, &inputs))
        {
            return MediaProbePlan::Reuse;
        }
        if self.pending.is_some() {
            return MediaProbePlan::Waiting;
        }
        let serial = NEXT_MEDIA_PROBE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.pending = Some((serial, inputs));
        MediaProbePlan::Start(serial)
    }
    /// Settle only a current completion. The caller publishes Unknown on a
    /// current error, so it never rebinds an older observation to new inputs.
    pub(crate) fn finish(&mut self, serial: u64, latest: Option<&MediaProbeInputs>) -> bool {
        if self
            .pending
            .as_ref()
            .is_none_or(|(pending, _)| *pending != serial)
        {
            return false;
        }
        let (_, inputs) = self.pending.take().unwrap();
        if latest.is_none_or(|latest| !same_probe_inputs(&inputs, latest)) {
            return false;
        }
        self.settled = Some(inputs);
        true
    }
}

fn media_stamp(published: &pm_kernel::Published) -> pm_panel_media::Stamp {
    pm_panel_media::Stamp {
        project: published.project.clone(),
        document: published.snapshot.doc_id,
        revision: published.revision(),
    }
}

impl Host {
    fn set_media_observation_current(&mut self, current: bool) {
        if self.media_observation_current != current {
            self.media_observation_current = current;
            self.media_observed += 1;
        }
    }
}

impl Controller {
    /// The observed media runtime with each video's proxy and optimized
    /// media and Always Play Original, as the pro media service has them.
    fn rendition_runtime(&self) -> pm_panel_media::readiness::ObservedRuntime {
        use crate::pro_media::Status;
        use pm_panel_media::ProxyStatus;
        let (Some(project), Some(published)) = (
            self.session.as_ref().map(|s| s.project.clone()),
            self.published.as_ref(),
        ) else {
            return self.builtins.media_runtime.clone();
        };
        let status = |s: Status, observed: &ProxyStatus| match s {
            Status::Absent => observed.clone(),
            Status::Queued => ProxyStatus::Queued,
            Status::Creating { percent } => ProxyStatus::Generating { percent },
            Status::Ready => ProxyStatus::Ready {
                version: "generated".into(),
            },
            Status::Failed => ProxyStatus::Failed("The task couldn’t be completed.".into()),
        };
        let transcripts = crate::transcripts::get();
        let observed = if self.builtins.media_observation_current {
            self.builtins.media_runtime.clone()
        } else {
            pm_panel_media::readiness::ObservedRuntime::default()
        };
        observed
            .with_posters(
                media_stamp(published),
                self.project_assets()
                    .into_iter()
                    .filter_map(|id| self.thumbs.key(&id).map(|key| (id, key))),
            )
            .with_states(|id, state| {
                let (proxy, optimized) = self.pro_media.status(
                    &project,
                    id,
                    self.media_base
                        .originals
                        .get(id)
                        .map(std::path::PathBuf::as_path),
                );
                state.proxy = status(proxy, &state.proxy);
                state.optimized = status(optimized, &state.optimized);
                state.play_original = self.pro_media.plays_original(&project, id);
                // Transcribe Speech on Import, while it works on the clip.
                use crate::transcripts::Status as Heard;
                use pm_panel_media::TranscriptStatus;
                state.transcript = match transcripts.as_ref().and_then(|t| t.status(&project, id)) {
                    Some(Heard::Waiting) => Some(TranscriptStatus::Waiting),
                    Some(Heard::Transcribing(percent)) => {
                        Some(TranscriptStatus::Transcribing { percent })
                    }
                    _ => None,
                };
            })
    }
    /// Readiness depends only on the media inputs, so an edit that left them
    /// alone moves the observation to its revision without any worker.
    fn probe_builtin_media(&mut self, cx: &mut Context<Self>) {
        let Some(published) = self.published.clone() else {
            return;
        };
        let inputs = crate::media_refresh::Inputs::published(&published);
        if !self.media_refresh.catalog_ready(&inputs) {
            self.builtins.set_media_observation_current(false);
            return;
        }
        let originals = self.media.originals.clone();
        let proxies = self.media.proxies.clone();
        let stamp = media_stamp(&published);
        let serial = match self.builtins.media_probe_refresh.plan((
            inputs,
            originals.clone(),
            proxies.clone(),
            self.media_refresh.observation_epoch(),
        )) {
            MediaProbePlan::Reuse => {
                self.builtins.set_media_observation_current(true);
                self.builtins.media_runtime = self.builtins.media_runtime.clone().rebound(stamp);
                self.builtins.media_observed += 1;
                return;
            }
            MediaProbePlan::Waiting => {
                self.builtins.set_media_observation_current(false);
                return;
            }
            MediaProbePlan::Start(serial) => {
                self.builtins.set_media_observation_current(false);
                serial
            }
        };
        let probes = self.builtins.media_probes.clone();
        cx.spawn(async move |this, cx| {
            let observed = cx
                .background_executor()
                .spawn(async move {
                    pm_builtins::delivery::observe_media(
                        &published.project,
                        &published.snapshot,
                        &originals,
                        &proxies,
                        &probes,
                    )
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                let latest = v
                    .published
                    .as_ref()
                    .map(|p| {
                        (
                            crate::media_refresh::Inputs::published(p),
                            v.media.originals.clone(),
                            v.media.proxies.clone(),
                            v.media_refresh.observation_epoch(),
                        )
                    })
                    .filter(|inputs| v.media_refresh.catalog_ready(&inputs.0));
                if !v
                    .builtins
                    .media_probe_refresh
                    .finish(serial, latest.as_ref())
                {
                    // The one in-flight read finished against older inputs.
                    // Start only the latest read, never a backlog of imports.
                    v.update_builtins(cx);
                    return;
                }
                match observed {
                    Ok(observed) => {
                        v.builtins.media_runtime = match &v.published {
                            Some(p) => observed.rebound(media_stamp(p)),
                            None => observed,
                        };
                    }
                    Err(error) => {
                        v.message = error;
                        // A failed read is settled until the inputs change.
                        // Old readiness is not proof of these new inputs.
                        let unknown = pm_panel_media::readiness::ObservedRuntime::default();
                        v.builtins.media_runtime = match &v.published {
                            Some(p) => unknown.rebound(media_stamp(p)),
                            None => unknown,
                        };
                    }
                }
                v.builtins.media_observed += 1;
                v.update_builtins(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

/// Requests answered while their panel is still mounting: they only read
/// or measure, never edit. The Export sheet asks for its 3D estimate from its
/// first snapshot; the Project panel asks for its list/grid choice before
/// its first render (refused, its grid drew no thumbnails).
fn answers_before_ready(operation: &str) -> bool {
    // Settings telling its window's sidebar what it lists edits nothing.
    // Layer 5/6 extension capabilities (`ext.*`) must work immediately during
    // `activate()` and initial render (e.g. listing home folder or reading
    // persistent storage before first surface commit).
    operation.starts_with("ext.")
        || matches!(
            operation,
            "export.estimate" | "project.view" | "settings.sidebar"
        )
}

/// The Project panel's view for `project` in the per-project choices at
/// `path`: `set` saves one, else the saved one (a grid until chosen).
fn project_view(
    path: &std::path::Path,
    project: Option<&str>,
    set: Option<String>,
) -> Result<String, String> {
    let mut choices: serde_json::Map<String, Value> = std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let key = project.unwrap_or("");
    match set {
        Some(view) if view == "list" || view == "grid" => {
            choices.insert(key.to_owned(), Value::from(view.clone()));
            let _ = std::fs::create_dir_all(path.parent().expect("a folder"));
            std::fs::write(path, Value::Object(choices).to_string())
                .map(|()| view)
                .map_err(|e| format!("The view choice wasn't saved: {e}"))
        }
        Some(other) => Err(format!("Unknown Project view {other}")),
        None => Ok(choices
            .get(key)
            .and_then(Value::as_str)
            .filter(|v| *v == "list")
            .unwrap_or("grid")
            .to_owned()),
    }
}

#[cfg(test)]
mod project_view_tests {
    /// The Project panel's first question (its list/grid choice) is answered
    /// while it mounts; edits still wait for the panel.
    #[test]
    fn the_view_choice_is_answered_while_the_panel_mounts() {
        assert!(super::answers_before_ready("project.view"));
        assert!(super::answers_before_ready("export.estimate"));
        assert!(!super::answers_before_ready("project.effect"));
    }
    /// Each project keeps its own list/grid choice; one never chosen opens
    /// as a grid, as v1.2.0's Project panel was.
    #[test]
    fn each_project_keeps_its_own_view() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Project/view.json");
        let view = |project, set: Option<&str>| {
            super::project_view(&path, Some(project), set.map(str::to_owned)).unwrap()
        };
        assert_eq!(view("a", None), "grid");
        assert_eq!(view("a", Some("list")), "list");
        assert_eq!(view("b", None), "grid");
        assert_eq!(view("a", None), "list");
        assert_eq!(view("b", Some("grid")), "grid");
        assert_eq!(view("a", None), "list");
        assert!(super::project_view(&path, Some("a"), Some("tiles".into())).is_err());
    }
}
