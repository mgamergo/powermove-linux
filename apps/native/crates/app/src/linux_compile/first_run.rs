//! Linux Welcome uses the shared onboarding state machine. A normal launch
//! already has an editor behind this window. Closing it before completion
//! leaves setup pending without closing that editor.
use gpui::{App, AppContext, WindowHandle};
use pm_services::surface_backing::onboarding::{
    Agent, Begin, Choice, Completion, Onboarding, OnboardingHost, Step, Timeline, execute,
};
use pm_services::{ServiceError, ServiceErrorCode};
use pm_shell::welcome::{Button, Choice as WelcomeChoice, Frame, Outline};
use pm_shell::welcome_view::{WelcomeView, open_welcome_window};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) const ACCOUNT_UNAVAILABLE: &str =
    "Powermove account sign-in is not available on Linux yet. You can finish setup without it.";
const TRANSCRIPTION_SETUP: &str = "Open Settings › Transcription to check the local runtime and download a speech model. Setup won’t download any models.";
pub(crate) const IMPORT_UNAVAILABLE: &str =
    "After Effects workspace import is not available in this Linux build yet.";

static WORKSPACE_REQUEST: AtomicBool = AtomicBool::new(false);
static ONBOARDED_THIS_LAUNCH: AtomicBool = AtomicBool::new(false);

/// Whether this launch completed onboarding.
pub fn onboarded_this_launch() -> bool {
    ONBOARDED_THIS_LAUNCH.load(Ordering::Acquire)
}

/// Takes the one-shot request to bring a workspace into the first project.
pub fn take_workspace_request() -> bool {
    WORKSPACE_REQUEST.swap(false, Ordering::AcqRel)
}

/// The Linux non-account first-run flow. It owns no worker or window; `open`
/// presents it and actions drive the shared onboarding machine.
pub struct Flow {
    pub onboarding: Onboarding,
    profile: PathBuf,
    timeline: Timeline,
    agent: Option<Agent>,
    import_after_effects: bool,
    notice: Option<&'static str>,
    error: Option<String>,
    completion: Option<Completion>,
}

impl Default for Flow {
    fn default() -> Self {
        Self::new(PathBuf::new(), true)
    }
}

impl Flow {
    pub fn new(profile: PathBuf, first_run_pending: bool) -> Self {
        let mut onboarding = Onboarding::new(first_run_pending);
        // Linux has no first-run stage/wave yet. Starting at Welcome is the
        // truthful presentation rather than pretending the macOS intro ran.
        onboarding.welcome();
        Self {
            onboarding,
            profile,
            timeline: Timeline::Layers,
            agent: None,
            import_after_effects: false,
            notice: None,
            error: None,
            completion: None,
        }
    }

    pub fn completion(&self) -> Option<&Completion> {
        self.completion.as_ref()
    }

    fn choose(&mut self, id: &str) {
        self.error = None;
        self.notice = None;
        match self.onboarding.step {
            Step::Timeline => {
                self.timeline = match id {
                    "tracks" => Timeline::Tracks,
                    _ => Timeline::Layers,
                };
            }
            Step::Agent => {
                self.agent = match id {
                    "claude" => Some(Agent {
                        provider: "claude".into(),
                        model: "claude-sonnet".into(),
                    }),
                    "chatgpt" => Some(Agent {
                        provider: "chatgpt".into(),
                        model: "gpt-5".into(),
                    }),
                    _ => None,
                };
            }
            Step::Workspace => {
                if id == "after-effects" {
                    // The row is a truthful unavailable answer, not a choice
                    // that later fails or silently records an import it cannot run.
                    self.notice = Some(IMPORT_UNAVAILABLE);
                } else {
                    self.import_after_effects = false;
                }
            }
            _ => {}
        }
    }

    /// Handles one Welcome action. `false` means the action is not part of
    /// the flow; errors are retained for presentation instead of hidden.
    pub fn action(&mut self, id: &str) -> pm_services::Result<bool> {
        if matches!(self.onboarding.step, Step::Starting | Step::Complete) {
            return Ok(false);
        }
        self.notice = None;
        if let Some(choice) = id.strip_prefix("choose:") {
            self.choose(choice);
            return Ok(true);
        }
        let handled = match id {
            "back" => self.onboarding.back().map(|_| true),
            "continue" => self.advance().map(|_| true),
            _ => Ok(false),
        };
        if let Err(error) = &handled {
            self.error = Some(error.to_string());
            // The action was part of the flow even though its work failed:
            // its frame must redraw with that error rather than stay stale.
            return Ok(true);
        }
        handled
    }

    fn advance(&mut self) -> pm_services::Result<()> {
        self.error = None;
        match self.onboarding.step {
            Step::Workspace => {
                let begin = self.begin()?;
                let result = save(&begin, self.profile.clone(), None);
                self.settle(&begin, result)
            }
            Step::Complete => Ok(()),
            _ => self.onboarding.advance(),
        }
    }

    fn choice(&self) -> pm_services::Result<Choice> {
        let agent = self.agent.as_ref().map(|agent| {
            json!({
                "provider": agent.provider,
                "model": agent.model,
            })
        });
        Choice::parse(json!({
            "timelineMode": match self.timeline {
                Timeline::Layers => "layers",
                Timeline::Tracks => "tracks",
            },
            "agent": agent,
            "workspaceImport": if self.import_after_effects {
                Value::from("after-effects")
            } else {
                Value::Null
            },
            "speechModels": [],
            "linuxSkipped": ["account", "transcription-download"],
        }))
    }

    fn begin(&mut self) -> pm_services::Result<Begin> {
        let choice = self.choice()?;
        self.onboarding.begin(choice)
    }

    fn settle(
        &mut self,
        begin: &Begin,
        result: pm_services::Result<Completion>,
    ) -> pm_services::Result<()> {
        // A completion without its durable marker is not completion: the
        // next launch would otherwise silently repeat setup after showing
        // "complete". Keep the flow retryable at Workspace instead.
        let result = match result {
            Ok(completion) if !completion.marker_written => {
                let code = completion
                    .warnings
                    .first()
                    .copied()
                    .unwrap_or(ServiceErrorCode::Unknown);
                Err(ServiceError::message(
                    code,
                    "the setup completion marker could not be written",
                ))
            }
            result => result,
        };
        let completion = self.onboarding.settle(begin, result)?;
        if self.import_after_effects {
            WORKSPACE_REQUEST.store(true, Ordering::Release);
        }
        ONBOARDED_THIS_LAUNCH.store(true, Ordering::Release);
        self.completion = Some(completion);
        Ok(())
    }

    /// The current step as a shared Welcome frame.
    pub fn frame(&self) -> Frame {
        let mut frame = Frame {
            surface: format!("linux-first-run-{:?}", self.onboarding.step).to_lowercase(),
            top: true,
            ..Default::default()
        };
        frame.back = match self.onboarding.step {
            Step::Timeline
            | Step::Account
            | Step::Agent
            | Step::Transcription
            | Step::Workspace => Some("Back".into()),
            _ => None,
        };
        match self.onboarding.step {
            Step::Animation | Step::Welcome => {
                frame.surface = "linux-first-run-welcome".into();
                frame.centred = true;
                frame.eyebrow = Some("Welcome".into());
                frame.title = "Welcome to Powermove".into();
                frame.line = "Choose how you want to edit and work with an assistant.".into();
                frame.outline = Some(Outline {
                    steps: vec![
                        "Timeline".into(),
                        "Agent".into(),
                        "Speech".into(),
                        "Workspace".into(),
                    ],
                    notes: vec![
                        "How clips are arranged".into(),
                        "Optional assistant".into(),
                        "Local transcription".into(),
                        "Start clean".into(),
                    ],
                    current: None,
                });
                frame.buttons = vec![Button::new("continue", "Continue")];
                frame.default = Some("continue".into());
            }
            Step::Timeline => {
                frame.eyebrow = Some("Timeline".into());
                frame.title = "Choose your timeline".into();
                frame.line = "Choose a starting layout for new projects. You can switch layouts in the timeline.".into();
                frame.cards = true;
                frame.choices = vec![
                    WelcomeChoice {
                        id: "layers".into(),
                        label: "Layers".into(),
                        detail: Some("Stacked layers, keyframes and effects.".into()),
                        badge: Some("Recommended".into()),
                        ..Default::default()
                    },
                    WelcomeChoice {
                        id: "tracks".into(),
                        label: "Tracks".into(),
                        detail: Some("Video-editing tracks and clips.".into()),
                        ..Default::default()
                    },
                ];
                frame.chosen = Some(match self.timeline {
                    Timeline::Layers => "layers".into(),
                    Timeline::Tracks => "tracks".into(),
                });
                frame.buttons = vec![Button::new("continue", "Continue")];
                frame.default = Some("continue".into());
            }
            Step::Account => {
                frame.eyebrow = Some("Account".into());
                frame.title = "Account unavailable on Linux".into();
                frame.line = ACCOUNT_UNAVAILABLE.into();
                frame.note =
                    Some("No sign-in is attempted, and no cloud service is contacted.".into());
                frame.buttons = vec![Button::new("continue", "Continue without an account")];
                frame.default = Some("continue".into());
            }
            Step::Agent => {
                frame.eyebrow = Some("Agent".into());
                frame.title = "Choose an assistant".into();
                frame.line = "Choose a default assistant for new chats. Connect your account later in Settings › Providers.".into();
                frame.cards = true;
                frame.choices = vec![
                    WelcomeChoice {
                        id: "none".into(),
                        label: "Not now".into(),
                        detail: Some("Finish setup without an assistant.".into()),
                        badge: Some("Recommended".into()),
                        ..Default::default()
                    },
                    WelcomeChoice {
                        id: "chatgpt".into(),
                        label: "Codex".into(),
                        detail: Some("Use your ChatGPT account.".into()),
                        ..Default::default()
                    },
                    WelcomeChoice {
                        id: "claude".into(),
                        label: "Claude".into(),
                        detail: Some("Use your Claude account.".into()),
                        ..Default::default()
                    },
                ];
                frame.chosen = Some(
                    self.agent
                        .as_ref()
                        .map(|agent| agent.provider.clone())
                        .unwrap_or_else(|| "none".into()),
                );
                frame.buttons = vec![Button::new("continue", "Continue")];
                frame.default = Some("continue".into());
            }
            Step::Transcription => {
                frame.eyebrow = Some("Speech".into());
                frame.title = "Set up local transcription".into();
                frame.line = TRANSCRIPTION_SETUP.into();
                frame.buttons = vec![Button::new("continue", "Continue")];
                frame.default = Some("continue".into());
            }
            Step::Workspace => {
                frame.eyebrow = Some("Workspace".into());
                frame.title = "Start with a clean workspace".into();
                frame.line = "Powermove's Linux workspace is ready. After Effects import is not available in this build.".into();
                frame.cards = true;
                frame.choices = vec![
                    WelcomeChoice {
                        id: "skip".into(),
                        label: "Start clean".into(),
                        detail: Some("Use Powermove's Linux workspace.".into()),
                        badge: Some("Recommended".into()),
                        ..Default::default()
                    },
                    WelcomeChoice {
                        id: "after-effects".into(),
                        label: "After Effects workspace".into(),
                        detail: Some(IMPORT_UNAVAILABLE.into()),
                        status: Some("Unavailable".into()),
                        ..Default::default()
                    },
                ];
                frame.chosen = Some(
                    if self.import_after_effects {
                        "after-effects"
                    } else {
                        "skip"
                    }
                    .into(),
                );
                frame.buttons = vec![Button::new("continue", "Finish setup")];
                frame.default = Some("continue".into());
            }
            Step::Starting => {
                frame.title = "Finishing setup".into();
                frame.line = "Your choices are being saved.".into();
                frame.spinner = true;
            }
            Step::Complete => {
                frame.surface = "linux-first-run-complete".into();
                frame.centred = true;
                frame.title = "You're ready".into();
                frame.line = "Setup is complete.".into();
            }
        }
        if let Some(notice) = self.notice {
            frame.note = Some(match frame.note {
                Some(existing) => format!("{existing}\n{notice}"),
                None => notice.into(),
            });
        }
        frame.error = self.error.clone();
        frame
    }
}

fn save(
    begin: &Begin,
    profile: PathBuf,
    kernel: Option<pm_kernel::KernelHandle>,
) -> pm_services::Result<Completion> {
    let mut host = LinuxHost {
        profile,
        kernel,
        import_after_effects: begin.choice.import_after_effects,
    };
    execute(&mut host, begin)
}

struct LinuxHost {
    profile: PathBuf,
    kernel: Option<pm_kernel::KernelHandle>,
    import_after_effects: bool,
}

impl OnboardingHost for LinuxHost {
    fn create_editor(&mut self) -> pm_services::Result<()> {
        Ok(())
    }
    fn timeline(&mut self, _timeline: Timeline) -> pm_services::Result<()> {
        Ok(())
    }
    fn agent(&mut self, _agent: &Agent) -> pm_services::Result<()> {
        // Persist along with the marker so a failed preference write can be retried.
        Ok(())
    }
    fn import_workspace(&mut self) -> pm_services::Result<()> {
        if self.import_after_effects {
            return Err(ServiceError::message(
                ServiceErrorCode::Unavailable,
                IMPORT_UNAVAILABLE,
            ));
        }
        Ok(())
    }
    fn completed(&mut self, record: &Value) -> pm_services::Result<()> {
        if let Some(kernel) = &self.kernel
            && let Some(provider) = record["agent"]["provider"].as_str()
        {
            crate::linux::project::attachment(kernel, &self.profile)
                .wait()
                .map_err(|e| ServiceError::new(ServiceErrorCode::Unavailable, e))?;
            let saved = kernel
                .state_transaction(pm_kernel::state::StateTransaction {
                    ops: vec![pm_kernel::state::StateOp::Setting {
                        key: "agentProvider".into(),
                        value: Some(provider.into()),
                    }],
                    ..Default::default()
                })
                .wait();
            if !matches!(saved, Some(Ok(_))) {
                return Err(ServiceError::message(
                    ServiceErrorCode::Unavailable,
                    "Could not save the assistant preference",
                ));
            }
        }
        std::fs::create_dir_all(&self.profile)?;
        crate::first_run_plan::write_marker(&self.profile, record).map_err(Into::into)
    }
    fn download_transcription(&mut self, _model_id: &str) -> pm_services::Result<()> {
        Err(ServiceError::message(
            ServiceErrorCode::Unavailable,
            TRANSCRIPTION_SETUP,
        ))
    }
}

/// Seed a newly created project's layout once. Existing projects and authored
/// timeline layouts retain their own session state.
pub(crate) fn apply_timeline_default(
    kernel: &pm_kernel::KernelHandle,
    profile: &std::path::Path,
    project: &str,
    document: u64,
) {
    use pm_kernel::state::{STATE_CHANGED, StateOp, StateTransaction};
    let marker = profile.join(pm_first_launch::ONBOARDING_MARKER);
    let choice = std::fs::read(marker)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    if !choice.is_some_and(|record| record["timelineMode"] == "tracks") {
        return;
    }
    for _ in 0..8 {
        let state = kernel.state();
        let mut next = state.ui.get(project).cloned().unwrap_or_default();
        if next.timeline.get("mode").is_some() {
            return;
        }
        let mut timeline = next.timeline.as_object().cloned().unwrap_or_default();
        timeline.insert("mode", "tracks".into());
        next.timeline = pm_model::Value::Object(timeline);
        let result = kernel
            .state_transaction(StateTransaction {
                expected_revision: Some(state.revision),
                ops: vec![StateOp::UiDocument {
                    project: project.into(),
                    document,
                    next,
                }],
            })
            .wait();
        if !matches!(result, Some(Err(pm_kernel::KernelFailure::Storage(m))) if m == STATE_CHANGED)
        {
            break;
        }
    }
}

fn present(window: WindowHandle<WelcomeView>, flow: &Flow, cx: &mut App) {
    let _ = window.update(cx, |view, window, cx| {
        if flow.completion().is_some() {
            window.remove_window();
        } else {
            view.set_frame(flow.frame(), cx);
        }
    });
}

pub fn open(
    flow: Rc<RefCell<Flow>>,
    tokens: pm_design::Tokens,
    kernel: pm_kernel::KernelHandle,
    cx: &mut App,
) -> anyhow::Result<WindowHandle<WelcomeView>> {
    let slot = Rc::new(std::cell::Cell::new(None));
    let action_slot = slot.clone();
    let frame = flow.borrow().frame();
    let on_action: pm_shell::welcome_view::OnAction = Rc::new(move |id, cx| {
        let Some(window) = action_slot.get() else {
            return;
        };
        let mut state = flow.borrow_mut();
        if id == "continue" && state.onboarding.step == Step::Workspace {
            state.error = None;
            let begin = match state.begin() {
                Ok(begin) => begin,
                Err(error) => {
                    state.error = Some(error.to_string());
                    present(window, &state, cx);
                    return;
                }
            };
            present(window, &state, cx);
            let profile = state.profile.clone();
            let kernel = kernel.clone();
            let flow = flow.clone();
            cx.spawn(async move |cx| {
                let (begin, result) = cx.background_spawn(async move {
                    let result = save(&begin, profile, Some(kernel));
                    (begin, result)
                }).await;
                cx.update(|cx| {
                    let mut state = flow.borrow_mut();
                    if state.settle(&begin, result).is_err() {
                        state.error = Some("Could not save your preferences. Check that the profile is writable and try again.".into());
                    }
                    present(window, &state, cx);
                });
            }).detach();
        } else if matches!(state.action(id), Ok(true)) {
            present(window, &state, cx);
        }
    });
    let window = open_welcome_window(tokens, frame, on_action, "Welcome to Powermove", false, cx)?;
    slot.set(Some(window));
    Ok(window)
}

#[cfg(test)]
mod tests {
    use super::{ACCOUNT_UNAVAILABLE, Flow};
    use pm_services::surface_backing::onboarding::Step;

    #[test]
    fn the_non_account_flow_completes_and_writes_the_marker() {
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().join("profile");
        let mut flow = Flow::new(profile.clone(), true);
        assert_eq!(flow.onboarding.step, Step::Welcome);
        assert!(matches!(flow.action("continue"), Ok(true)));
        assert_eq!(flow.onboarding.step, Step::Timeline);
        assert!(matches!(flow.action("choose:tracks"), Ok(true)));
        assert!(matches!(flow.action("continue"), Ok(true)));
        assert_eq!(flow.onboarding.step, Step::Account);
        let account = flow.frame();
        assert!(account.sign_in.is_none());
        assert!(account.line.contains("not available on Linux"));
        assert!(matches!(flow.action("continue"), Ok(true)));
        assert_eq!(flow.onboarding.step, Step::Agent);
        assert!(flow.frame().line.contains("Settings › Providers"));
        assert!(flow.frame().sign_in.is_none());
        assert!(matches!(flow.action("choose:none"), Ok(true)));
        assert!(matches!(flow.action("continue"), Ok(true)));
        assert_eq!(flow.onboarding.step, Step::Transcription);
        assert!(flow.frame().line.contains("Settings › Transcription"));
        assert!(matches!(flow.action("continue"), Ok(true)));
        assert_eq!(flow.onboarding.step, Step::Workspace);
        assert!(matches!(flow.action("choose:skip"), Ok(true)));
        assert!(matches!(flow.action("continue"), Ok(true)));
        assert_eq!(flow.onboarding.step, Step::Complete);
        assert!(flow.completion().is_some());
        assert!(pm_first_launch::onboarding_completed(&profile));
        let marker: serde_json::Value = serde_json::from_slice(
            &std::fs::read(profile.join(pm_first_launch::ONBOARDING_MARKER)).unwrap(),
        )
        .unwrap();
        assert_eq!(marker["timelineMode"], "tracks");
        assert_eq!(marker["version"], 1);
        assert_eq!(marker["linuxSkipped"][0], "account");
    }

    #[test]
    fn a_failed_completion_marker_keeps_workspace_retryable() {
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().join("blocked-profile");
        std::fs::write(&profile, b"not a directory").unwrap();
        let mut flow = Flow::new(profile.clone(), true);
        for action in [
            "continue",
            "choose:tracks",
            "continue",
            "continue",
            "choose:none",
            "continue",
            "continue",
            "choose:skip",
        ] {
            assert!(matches!(flow.action(action), Ok(true)), "{action}");
        }
        assert_eq!(flow.onboarding.step, Step::Workspace);

        assert!(matches!(flow.action("continue"), Ok(true)));
        assert_eq!(
            flow.onboarding.step,
            Step::Workspace,
            "a missing durable marker must not complete setup"
        );
        assert!(flow.completion().is_none());
        assert!(flow.onboarding.first_run_pending);
        let frame = flow.frame();
        assert!(frame.surface.contains("workspace"));
        assert!(
            frame
                .error
                .as_deref()
                .is_some_and(|error| error.contains("completion marker")),
            "unexpected frame error: {:?}",
            frame.error
        );
        assert!(!pm_first_launch::onboarding_completed(&profile));
    }

    #[test]
    fn unavailable_workspace_import_cannot_be_chosen_as_completed_work() {
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().join("profile");
        let mut flow = Flow::new(profile.clone(), true);
        for action in [
            "continue",
            "continue",
            "continue",
            "choose:none",
            "continue",
            "continue",
        ] {
            assert!(matches!(flow.action(action), Ok(true)), "{action}");
        }
        assert_eq!(flow.onboarding.step, Step::Workspace);
        assert!(matches!(flow.action("choose:after-effects"), Ok(true)));
        assert!(!flow.import_after_effects);
        assert!(flow.frame().note.as_deref().is_some_and(|note| {
            note.contains("After Effects workspace import is not available")
        }));
        assert!(matches!(flow.action("continue"), Ok(true)));
        assert_eq!(flow.onboarding.step, Step::Complete);
        let marker: serde_json::Value = serde_json::from_slice(
            &std::fs::read(profile.join(pm_first_launch::ONBOARDING_MARKER)).unwrap(),
        )
        .unwrap();
        assert_eq!(marker["workspaceImport"], serde_json::Value::Null);
    }

    #[test]
    fn account_copy_is_truthful() {
        assert!(ACCOUNT_UNAVAILABLE.contains("not available on Linux"));
        assert!(ACCOUNT_UNAVAILABLE.contains("finish setup without"));
    }
}
