//! Linux first-run drive for the compile shell. The portable onboarding state
//! machine and Welcome view are shared with macOS; this adapter presents the
//! steps Linux can truthfully complete. Account sign-in, provider/cloud
//! sign-in, transcription downloads and workspace import are not silently
//! performed here: the account and download choices are marked unavailable,
//! and the flow can finish without them.
use gpui::{App, WeakEntity, WindowHandle};
use pm_services::surface_backing::onboarding::{
    Agent, Choice, Completion, Onboarding, OnboardingHost, Step, Timeline, execute,
};
use pm_services::{ServiceError, ServiceErrorCode};
use pm_shell::welcome::{Button, Choice as WelcomeChoice, Frame, Outline};
use pm_shell::welcome_view::{WelcomeView, open_welcome};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

pub use crate::first_run_plan::Plan;

pub(crate) const ACCOUNT_UNAVAILABLE: &str =
    "Powermove account sign-in is not available on Linux yet. You can finish setup without it.";
pub(crate) const DOWNLOADS_UNAVAILABLE: &str = "Transcription model downloads are not available in this Linux build yet. You can finish setup without them.";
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
            Step::Account => {
                self.notice = Some(ACCOUNT_UNAVAILABLE);
                self.onboarding.advance()
            }
            Step::Transcription => {
                self.notice = Some(DOWNLOADS_UNAVAILABLE);
                self.onboarding.advance()
            }
            Step::Workspace => self.finish(),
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

    fn finish(&mut self) -> pm_services::Result<()> {
        let choice = self.choice()?;
        let begin = self.onboarding.begin(choice)?;
        let import_after_effects = self.import_after_effects;
        let mut host = LinuxHost {
            profile: self.profile.clone(),
            import_after_effects,
        };
        let result = execute(&mut host, &begin);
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
        let completion = self.onboarding.settle(&begin, result)?;
        if import_after_effects {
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
            | Step::Workspace => Some("back".into()),
            _ => None,
        };
        match self.onboarding.step {
            Step::Animation | Step::Welcome => {
                frame.surface = "linux-first-run-welcome".into();
                frame.centred = true;
                frame.eyebrow = Some("Welcome".into());
                frame.title = "Welcome to Powermove".into();
                frame.line = "Set up the parts that work on Linux today.".into();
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
                        "Unavailable for now".into(),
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
                frame.line = "Layers are familiar to motion designers; tracks are familiar to video editors.".into();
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
                frame.line = "Provider sign-in is unavailable here, so this choice only records what you prefer for a later Linux account build.".into();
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
                        detail: Some("ChatGPT sign-in unavailable.".into()),
                        status: Some("Unavailable".into()),
                        ..Default::default()
                    },
                    WelcomeChoice {
                        id: "claude".into(),
                        label: "Claude".into(),
                        detail: Some("Claude sign-in unavailable.".into()),
                        status: Some("Unavailable".into()),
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
                frame.title = "Transcription unavailable".into();
                frame.line = DOWNLOADS_UNAVAILABLE.into();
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

struct LinuxHost {
    profile: PathBuf,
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
        std::fs::create_dir_all(&self.profile)?;
        crate::first_run_plan::write_marker(&self.profile, record).map_err(Into::into)
    }
    fn download_transcription(&mut self, _model_id: &str) -> pm_services::Result<()> {
        Err(ServiceError::message(
            ServiceErrorCode::Unavailable,
            DOWNLOADS_UNAVAILABLE,
        ))
    }
}

/// Opens the first-run Welcome in a real Linux GPUI window. Actions drive the
/// flow and replace the window's frame; no hidden network or account work runs.
pub fn open(
    flow: Rc<RefCell<Flow>>,
    tokens: pm_design::Tokens,
    cx: &mut App,
) -> anyhow::Result<WindowHandle<WelcomeView>> {
    let view_slot: Rc<RefCell<Option<WeakEntity<WelcomeView>>>> = Rc::new(RefCell::new(None));
    let action_slot = view_slot.clone();
    let action_flow = flow.clone();
    let on_action: pm_shell::welcome_view::OnAction = Rc::new(move |id, cx| {
        let handled = action_flow.borrow_mut().action(id);
        if matches!(handled, Ok(true)) {
            let frame = action_flow.borrow().frame();
            if let Some(view) = action_slot.borrow().as_ref().and_then(|v| v.upgrade()) {
                let _ = view.update(cx, |view, cx| view.set_frame(frame, cx));
            }
        }
    });
    let frame = flow.borrow().frame();
    let window = open_welcome(tokens, frame, on_action, cx)?;
    if let Ok(entity) = window.entity(cx) {
        *view_slot.borrow_mut() = Some(entity.downgrade());
    }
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
        assert!(matches!(flow.action("choose:none"), Ok(true)));
        assert!(matches!(flow.action("continue"), Ok(true)));
        assert_eq!(flow.onboarding.step, Step::Transcription);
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
