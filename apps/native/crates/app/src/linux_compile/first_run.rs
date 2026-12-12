//! Linux Welcome uses the shared onboarding state machine. A normal launch
//! already has an editor behind this window. Closing it before completion
//! leaves setup pending without closing that editor.
use crate::first_run_mash as mash;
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

/// The Linux first-run flow. It owns no worker or window; `open`
/// presents it and actions drive the shared onboarding machine.
pub struct Flow {
    pub onboarding: Onboarding,
    profile: PathBuf,
    timeline: Timeline,
    mash: mash::Mash,
    speech: Option<String>,
    sign_in: bool,
    cloud_available: bool,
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
            mash: Default::default(),
            speech: None,
            sign_in: false,
            cloud_available: false,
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

    fn aero_available(&self) -> bool {
        self.cloud_available && pm_agents::aero::available()
    }

    fn choose(&mut self, id: &str) {
        self.error = None;
        self.notice = None;
        match self.onboarding.step {
            Step::Account => self.sign_in = self.cloud_available && id == "sign-in",
            Step::Mashup if mash::MODELS.iter().any(|m| m.id == id) => {
                if id == "aero:" && !self.aero_available() {
                    return;
                }
                self.mash.model = Some(id.to_owned())
            }
            Step::Purpose => self.mash.toggle_purpose(id),
            Step::Expertise if self.mash.asking_control => self.mash.set_control(id),
            Step::Expertise => self.mash.set_level(id),
            Step::SwitchFrom => self.mash.pick(id),
            Step::Transcription => {
                self.speech = pm_transcribe::store::catalog()
                    .into_iter()
                    .find(|m| m.id == id && crate::transcription::runtime_available())
                    .map(|m| m.id);
            }
            Step::Mashup => {
                self.timeline = match id {
                    "tracks" => Timeline::Tracks,
                    _ => Timeline::Layers,
                };
            }
            Step::Agent => {
                let model = match id {
                    "aero" if self.aero_available() => Some("auto"),
                    "claude" => Some("claude-sonnet"),
                    "chatgpt" => Some("gpt-5"),
                    _ => None,
                };
                self.agent = model.map(|model| Agent { provider: id.into(), model: model.into() });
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
        if self.onboarding.step == Step::Mashup && self.agent.is_some() {
            if let Some(text) = id.strip_prefix("field:request:") {
                self.mash.edited = Some(text.to_owned());
                return Ok(false);
            }
            if let Some(id) = id.strip_prefix("chip:") {
                self.mash.toggle_chip(id);
                return Ok(true);
            }
            if let Some(level) = id.strip_prefix("effort:") {
                self.mash.effort = Some(level.to_owned());
                return Ok(true);
            }
            self.mash.sent = id == "send" && self.mash.has_answers();
            if self.mash.sent {
                self.advance()?;
                return Ok(true);
            }
        }
        let handled = match id {
            "skip"
                if matches!(
                    self.onboarding.step,
                    Step::InterfaceIntro
                        | Step::Purpose
                        | Step::Expertise
                        | Step::SwitchFrom
                        | Step::Mashup
                ) =>
            {
                self.mash.sent = false;
                self.mash.skipped = Some(self.onboarding.step);
                self.mash.asking_control = false;
                while self.onboarding.step != Step::Transcription {
                    self.onboarding.advance()?;
                }
                Ok(true)
            }
            "back"
                if self.onboarding.step == Step::Transcription && self.mash.skipped.is_some() =>
            {
                if let Some(step) = self.mash.skipped.take() {
                    while self.onboarding.step != step {
                        self.onboarding.back()?;
                    }
                }
                Ok(true)
            }
            "back" if self.onboarding.step == Step::Expertise && self.mash.asking_control => {
                self.mash.asking_control = false;
                Ok(true)
            }
            "back" => self.onboarding.back().map(|_| true),
            "continue"
                if self.onboarding.step == Step::Expertise
                    && self.mash.edits_for_real()
                    && !self.mash.asking_control =>
            {
                self.mash.asking_control = true;
                Ok(true)
            }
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
            Step::Expertise => {
                self.mash.asking_control = false;
                self.onboarding.advance()?;
                if self.mash.new_to_editing() {
                    self.onboarding.advance()?;
                }
                Ok(())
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
            "speechModels": self.speech.as_slice(),
            "speechSource": self.speech.as_ref().map(|_| "local"),
            "interface": {"purposes":self.mash.purposes,"editors":self.mash.editors,"level":self.mash.level,"control":self.mash.control},
            "linuxSkipped": if self.sign_in {json!([])} else {json!(["account"])},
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
            Step::Mashup | Step::Account | Step::Agent | Step::Transcription | Step::Workspace => {
                Some("Back".into())
            }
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
                        "Agent".into(),
                        "Interface".into(),
                        "Speech".into(),
                        "Workspace".into(),
                    ],
                    notes: vec![
                        "Optional assistant".into(),
                        "How you edit".into(),
                        "Local transcription".into(),
                        "Start clean".into(),
                    ],
                    current: None,
                });
                frame.buttons = vec![Button::new("continue", "Continue")];
                frame.default = Some("continue".into());
            }
            Step::InterfaceIntro => return mash::intro_frame(Outline::default()),
            Step::Purpose => return mash::purpose_frame(&self.mash, Outline::default()),
            Step::Expertise => return mash::expertise_frame(&self.mash, Outline::default()),
            Step::SwitchFrom => return mash::switch_frame(&self.mash, Outline::default()),
            Step::Mashup if self.agent.is_some() => {
                let agent = self.agent.as_ref().unwrap();
                let mut draft = self.mash.clone();
                draft.sent = false;
                let mut editor = mash::mashup_frame(
                    &draft,
                    &agent.provider,
                    &Default::default(),
                    false,
                    Outline::default(),
                );
                editor.line = "Send this request when your first project opens. If the provider needs sign-in, the request will wait in the Agent panel.".into();
                editor.buttons = vec![Button::new("skip", "Skip")];
                if draft.has_answers() {
                    editor.buttons.insert(0, Button::new("send", "Send when project opens"));
                }
                editor.default = None;
                if let Some(request) = &mut editor.request {
                    if !self.aero_available() {
                        request.models.retain(|row| row.action != "choose:aero:");
                    }
                    request.can_send = draft.has_answers();
                }
                return editor;
            }
            Step::Mashup => {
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
            Step::Account if !self.cloud_available => {
                frame.title = "Continue without an account".into();
                frame.line = "This build is offline. You can edit and export on this computer.".into();
                frame.buttons = vec![Button::new("continue", "Continue")];
                frame.default = Some("continue".into());
            }
            Step::Account => {
                frame.eyebrow = Some("Account".into());
                frame.title = "Use a Powermove account?".into();
                frame.line = "You can edit without an account. To use cloud services, sign in with an email code after setup.".into();
                frame.choices = vec![
                    WelcomeChoice {
                        id: "skip".into(),
                        label: "Continue without an account".into(),
                        ..Default::default()
                    },
                    WelcomeChoice {
                        id: "sign-in".into(),
                        label: "Sign in after setup".into(),
                        ..Default::default()
                    },
                ];
                frame.chosen = Some(if self.sign_in { "sign-in" } else { "skip" }.into());
                frame.buttons = vec![Button::new("continue", "Continue")];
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
                if self.aero_available() {
                    frame.choices.push(WelcomeChoice {
                        id: "aero".into(),
                        label: "Aero".into(),
                        detail: Some("Use your Powermove plan.".into()),
                        ..Default::default()
                    });
                }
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
                if crate::transcription::runtime_available() {
                    frame.line = "Choose a model to download after setup, or choose one later in Settings › Transcription.".into();
                    frame.choices.push(WelcomeChoice {
                        id: "none".into(),
                        label: "Later".into(),
                        ..Default::default()
                    });
                    for model in pm_transcribe::store::catalog()
                        .into_iter()
                        .filter(|m| m.featured || m.recommended)
                    {
                        frame.choices.push(WelcomeChoice {
                            detail: Some(format!(
                                "{} · {} MB",
                                model.languages,
                                model.size() / 1_000_000
                            )),
                            label: model.name,
                            id: model.id,
                            ..Default::default()
                        });
                    }
                    frame.chosen = Some(self.speech.clone().unwrap_or_else(|| "none".into()));
                }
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
    let mut completion = execute(&mut host, begin)?;
    if completion.marker_written
        && let Some(model) = begin.choice.raw["speechModels"][0].as_str()
        && let Err(error) = host.download_transcription(model)
    {
        completion.warnings.push(error.code);
    }
    Ok(completion)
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
    fn download_transcription(&mut self, model_id: &str) -> pm_services::Result<()> {
        let store = crate::transcription::store().ok_or_else(|| {
            ServiceError::message(ServiceErrorCode::Unavailable, TRANSCRIPTION_SETUP)
        })?;
        store
            .set_source(pm_transcribe::store::Source::Local)
            .and_then(|_| store.download(model_id))
            .map_err(|e| ServiceError::message(ServiceErrorCode::Unavailable, e))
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
    flow.borrow_mut().cloud_available = crate::cloud::available(cx);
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
                    if state.completion().is_some() {
                        if let Some(agent) = &state.agent {
                            mash::note_request(mash::record(&state.mash, &agent.provider));
                        }
                        if state.sign_in {
                            cx.defer(crate::cloud::sign_in);
                        }
                    }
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
    use super::Flow;
    use pm_services::surface_backing::onboarding::Step;

    #[test]
    fn the_non_account_flow_completes_and_writes_the_marker() {
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().join("profile");
        let mut flow = Flow::new(profile.clone(), true);
        assert_eq!(flow.onboarding.step, Step::Welcome);
        assert!(matches!(flow.action("continue"), Ok(true)));
        assert_eq!(flow.onboarding.step, Step::Account);
        let account = flow.frame();
        assert!(account.sign_in.is_none());
        assert!(account.choices.is_empty());
        assert!(matches!(flow.action("continue"), Ok(true)));
        assert_eq!(flow.onboarding.step, Step::Agent);
        assert!(flow.frame().line.contains("Settings › Providers"));
        assert!(flow.frame().sign_in.is_none());
        assert!(matches!(flow.action("choose:none"), Ok(true)));
        assert!(matches!(flow.action("continue"), Ok(true)));
        assert_eq!(flow.onboarding.step, Step::InterfaceIntro);
        assert!(flow.action("skip").unwrap());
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
        assert_eq!(marker["timelineMode"], "layers");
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
            "continue",
            "choose:none",
            "continue",
            "skip",
            "continue",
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
            "choose:none",
            "continue",
            "skip",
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
}
