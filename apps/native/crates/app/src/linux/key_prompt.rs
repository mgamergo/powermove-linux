//! Settings › Providers' secure API-key prompt on Linux.
use gpui::{prelude::*, *};
use pm_agents::account::Accounts;
use pm_design::{Elevation, Scheme, Text};
use pm_shell::kit::{Button as KitButton, Kit, Recipes, editing_edge};
use pm_shell::motion::Motion;
use pm_shell::text_input::{Edit, TextInputKind, TextInputView};
use std::{
    sync::{Arc, mpsc},
    time::Duration,
};
const OPENAI_SAVE_TIMEOUT: Duration = Duration::from_secs(30);

fn receive_openai_key_save(
    completion: mpsc::Receiver<Result<(), String>>,
    timeout: Duration,
) -> Result<(), String> {
    match completion.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err("Saving the key timed out".into()),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err("Codex couldn’t sign in with that API key.".into())
        }
    }
}

pub(super) fn saving_openai_accounts(cx: &App) -> Vec<Arc<Accounts>> {
    let mut saving: Vec<Arc<Accounts>> = cx
        .windows()
        .into_iter()
        .filter_map(|window| {
            let window = window.downcast::<KeyPrompt>()?;
            window
                .read_with(cx, |prompt, _| {
                    (prompt.kind == Kind::OpenAi && prompt.saving).then(|| prompt.accounts.clone())
                })
                .ok()
                .flatten()
        })
        .collect();
    for controller in crate::entry::editors(cx) {
        if let Some(prompt) = controller.read(cx).key_prompt.as_ref() {
            let prompt = prompt.read(cx);
            if prompt.kind == Kind::OpenAi
                && prompt.saving
                && !saving
                    .iter()
                    .any(|existing| Arc::ptr_eq(existing, &prompt.accounts))
            {
                saving.push(prompt.accounts.clone());
            }
        }
    }
    saving
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    OpenAi,
    Anthropic,
    ElevenLabs,
}

impl Kind {
    pub(super) fn for_command(name: &str) -> Option<Self> {
        match name {
            "providerKey.openai" => Some(Self::OpenAi),
            "providerKey.anthropic" => Some(Self::Anthropic),
            "providerKey.elevenlabs" => Some(Self::ElevenLabs),
            _ => None,
        }
    }
}

enum PromptHost {
    Window(AnyWindowHandle),
    Embedded {
        controller: WeakEntity<crate::session::Controller>,
        return_focus: Option<FocusHandle>,
    },
}

pub(crate) struct KeyPrompt {
    kind: Kind,
    accounts: Arc<Accounts>,
    field: Entity<TextInputView>,
    cancel_focus: FocusHandle,
    save_focus: FocusHandle,
    error: Option<String>,
    saving: bool,
    host: PromptHost,
    tokens: pm_design::Tokens,
    motion: Motion<u64>,
}

#[cfg_attr(not(test), allow(dead_code))]
fn install_close_guard(window: &mut Window, cx: &App) {
    window.on_window_should_close(cx, |window, cx| {
        let prompt = window.root::<KeyPrompt>().and_then(|root| root);
        let Some(prompt) = prompt else { return true };
        prompt.update(cx, |prompt, cx| {
            if prompt.saving {
                false
            } else {
                prompt.wipe_field(cx);
                true
            }
        })
    });
}

impl KeyPrompt {
    #[cfg_attr(not(test), allow(dead_code))]
    fn new(
        kind: Kind,
        accounts: Arc<Accounts>,
        field: Entity<TextInputView>,
        window: &mut Window,
        tokens: pm_design::Tokens,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(
            kind,
            accounts,
            field,
            PromptHost::Window(window.window_handle()),
            window,
            tokens,
            cx,
        )
    }

    fn build(
        kind: Kind,
        accounts: Arc<Accounts>,
        field: Entity<TextInputView>,
        host: PromptHost,
        window: &mut Window,
        tokens: pm_design::Tokens,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&field, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(&field, window, |prompt, _, event: &Edit, window, cx| {
            match event {
                Edit::Enter if !prompt.saving && !prompt.is_empty(cx) => prompt.submit(window, cx),
                Edit::Cancel if !prompt.saving => prompt.dismiss(window, cx),
                _ => {}
            }
        })
        .detach();
        Self {
            kind,
            accounts,
            field,
            cancel_focus: cx.focus_handle().tab_stop(true),
            save_focus: cx.focus_handle().tab_stop(true),
            error: None,
            saving: false,
            host,
            tokens,
            motion: Motion::default(),
        }
    }

    fn is_empty(&self, cx: &App) -> bool {
        self.field.read(cx).text.trim().is_empty()
    }

    pub(crate) fn handle_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match event.keystroke.key.as_str() {
            "tab" => {
                self.focus_tab(event.keystroke.modifiers.shift, window, cx);
                true
            }
            "escape" => {
                if !self.saving {
                    self.dismiss(window, cx);
                }
                true
            }
            "enter" if !event.keystroke.modifiers.modified() => {
                if !self.saving && !self.is_empty(cx) && !self.cancel_focus.is_focused(window) {
                    self.submit(window, cx);
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn motion(&mut self) -> &mut Motion<u64> {
        &mut self.motion
    }

    fn focus_tab(&self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let mut order = vec![
            self.field.read(cx).focus.clone(),
            self.cancel_focus.clone(),
        ];
        if !self.is_empty(cx) {
            order.push(self.save_focus.clone());
        }
        let current = order
            .iter()
            .position(|focus| focus.contains_focused(window, cx));
        let len = order.len();
        let next = current.map_or(if reverse { len - 1 } else { 0 }, |index| {
            if reverse {
                (index + len - 1) % len
            } else {
                (index + 1) % len
            }
        });
        window.note_keyboard_input();
        window.focus(&order[next], cx);
        cx.notify();
    }

    fn save(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(window, cx);
    }

    fn cancel(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.saving {
            self.dismiss(window, cx);
        }
    }

    fn wipe_field(&mut self, cx: &mut Context<Self>) {
        self.field.update(cx, |field, _| field.wipe());
    }

    fn close_host(&self, window: Option<&mut Window>, cx: &mut App) {
        match &self.host {
            PromptHost::Window(handle) => {
                if let Some(window) = window {
                    window.remove_window();
                } else {
                    let _ = cx.update_window(*handle, |_, window, _| window.remove_window());
                }
            }
            PromptHost::Embedded {
                controller,
                return_focus,
            } => {
                if let Some(window) = window {
                    if let Some(focus) = return_focus {
                        window.focus(focus, cx);
                    }
                    window.refresh();
                }
                let controller = controller.clone();
                cx.defer(move |cx| {
                    let _ = controller.update(cx, |ctrl, cx| {
                        ctrl.key_prompt = None;
                        ctrl.compile_sheet_host.borrow().notify(cx);
                        cx.notify();
                    });
                    cx.refresh_windows();
                });
            }
        }
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wipe_field(cx);
        self.close_host(Some(window), cx);
    }

    fn finish_save(&mut self, result: Result<(), String>, cx: &mut Context<Self>) -> bool {
        self.saving = false;
        self.wipe_field(cx);
        match result {
            Ok(()) => true,
            Err(error) => {
                self.error = Some(error);
                cx.notify();
                false
            }
        }
    }

    fn finish_when_ready(
        &mut self,
        write: impl Future<Output = Result<(), String>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let result = write.await;
            let _ = this.update(cx, |prompt, cx| {
                if prompt.finish_save(result, cx) {
                    prompt.close_host(None, cx);
                }
            });
        })
        .detach();
    }

    fn submit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.saving || self.is_empty(cx) {
            return;
        }
        let key = self.field.read(cx).trimmed_zeroizing();
        self.wipe_field(cx);
        match self.kind {
            Kind::OpenAi => {
                // Codex saves the key in its own operating-system credential
                // store on the account worker. The job owns and wipes the key;
                // this window stays vetoed until that completion arrives.
                self.saving = true;
                self.error = None;
                cx.notify();
                let completion = self.accounts.connect_openai_key_zeroizing(key);
                let write = cx
                    .background_executor()
                    .spawn(async move { receive_openai_key_save(completion, OPENAI_SAVE_TIMEOUT) });
                self.finish_when_ready(write, cx);
            }
            kind @ (Kind::Anthropic | Kind::ElevenLabs) => {
                self.saving = true;
                self.error = None;
                cx.notify();
                let accounts = self.accounts.clone();
                let write = cx
                    .background_executor()
                    .spawn(async move {
                        if kind == Kind::ElevenLabs {
                            crate::transcription::save_cloud_key(&key)
                        } else {
                            accounts.set_anthropic_key_zeroizing(key)
                        }
                    });
                self.finish_when_ready(write, cx);
            }
        }
    }
}

fn action_button(
    kit: &Kit,
    id: &'static str,
    label: &'static str,
    kind: KitButton,
    enabled: bool,
    prompt: &KeyPrompt,
    cx: &mut Context<KeyPrompt>,
) -> Stateful<Div> {
    let primary = kind == KitButton::Primary;
    let focus = if primary {
        &prompt.save_focus
    } else {
        &prompt.cancel_focus
    };
    let (ring, ring_w, _) = kit.t.focus_ring();
    kit.button(id, label, kind, None, None)
        .min_w(px(76.))
        .when(!enabled, |d| d.opacity(0.45))
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .track_focus(focus)
                .focus_visible_style(move |s| s.border(px(ring_w)).border_color(rgb(ring)))
                .on_key_down(|event: &KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space")
                        && !event.keystroke.modifiers.modified()
                    {
                        cx.stop_propagation();
                    }
                })
                .on_click(cx.listener(move |prompt, event, window, cx| {
                    if primary {
                        prompt.save(event, window, cx);
                    } else {
                        prompt.cancel(event, window, cx);
                    }
                }))
        })
}

impl Render for KeyPrompt {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.tokens = pm_shell::scale().clone();
        self.motion.frame(window);
        let tokens = self.tokens.clone();
        let kit = Kit::new(&tokens, &self.motion, Self::motion, window, cx);
        let (title, line) = match self.kind {
            Kind::OpenAi => (
                "Add OpenAI API Key",
                "Codex saves this key in its operating-system credential store.",
            ),
            Kind::ElevenLabs => (
                "Add ElevenLabs API Key",
                "Powermove saves this key in the desktop Secret Service.",
            ),
            Kind::Anthropic => (
                "Add Anthropic API Key",
                "Powermove saves this key in the desktop Secret Service.",
            ),
        };
        let focused = self.field.read(cx).is_editing_in(window);
        let can_save = !self.saving && !self.is_empty(cx);
        let can_cancel = !self.saving;
        let recessed_bg = if tokens.scheme == Scheme::Dark {
            tokens.colors.window
        } else {
            tokens.colors.panel_secondary
        };
        let click_field = self.field.clone();
        let field_well = div()
            .w_full()
            .h(px(tokens.metrics.control))
            .px(px(tokens.space.md))
            .flex()
            .items_center()
            .rounded(px(tokens.metrics.inner_radius))
            .bg(rgb(recessed_bg))
            .when(!focused, |d| {
                d.border_1().border_color(rgb(tokens.colors.separator))
            })
            .when(focused, |d| d.shadow(editing_edge(&tokens)))
            .cursor_text()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                click_field.update(cx, |f, cx| f.focus_input(window, cx));
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .child(self.field.clone()),
            );
        let card = div()
            .id("linux-key-prompt")
            .role(Role::Dialog)
            .aria_label(title)
            .w(px(420.))
            .max_w(relative(0.9))
            .flex()
            .flex_col()
            .gap(px(tokens.space.lg))
            .p(px(tokens.metrics.sheet_inset))
            .corner(&tokens, tokens.radius.xl)
            .bg(rgb(tokens.colors.floating))
            .text_color(rgb(tokens.colors.text))
            .text_role(&tokens, Text::Body)
            .font_family(pm_design::TEXT_FONT)
            .elevated(&tokens, Elevation::Sheet)
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .on_key_down(cx.listener(|prompt, event: &KeyDownEvent, window, cx| {
                if prompt.handle_key(event, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(tokens.space.xs))
                    .child(
                        div()
                            .text_role(&tokens, Text::Heading)
                            .text_color(rgb(tokens.colors.text))
                            .child(title),
                    )
                    .child(
                        div()
                            .text_role(&tokens, Text::Reading)
                            .text_color(rgb(tokens.colors.secondary))
                            .child(line),
                    ),
            )
            .child(field_well)
            .when_some(self.error.clone(), |card, error| {
                card.child(
                    div()
                        .text_role(&tokens, Text::Body)
                        .text_color(rgb(tokens.colors.danger))
                        .child(error),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(tokens.space.md))
                    .child(action_button(
                        &kit,
                        "cancel",
                        "Cancel",
                        KitButton::Quiet,
                        can_cancel,
                        self,
                        cx,
                    ))
                    .child(action_button(
                        &kit,
                        "save",
                        if self.saving { "Saving…" } else { "Save" },
                        KitButton::Primary,
                        can_save,
                        self,
                        cx,
                    )),
            )
            .child(kit.settle());

        match &self.host {
            PromptHost::Embedded { .. } => div()
                .id("linux-key-prompt-layer")
                .size_full()
                .occlude()
                .bg(hsla(0., 0., 0., 0.48))
                .flex()
                .items_center()
                .justify_center()
                .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
                .child(card)
                .into_any_element(),
            PromptHost::Window(_) => div()
                .size_full()
                .bg(rgb(tokens.colors.floating))
                .flex()
                .items_center()
                .justify_center()
                .child(card)
                .into_any_element(),
        }
    }
}

/// Open the secure key prompt centred inside the active window (over Settings
/// when open). The action names are the macOS ones (`providerKey.openai` /
/// `providerKey.anthropic` / `providerKey.elevenlabs`); Settings does not know
/// which platform fulfilled them.
pub(super) fn open_embedded(
    kind: Kind,
    accounts: Arc<Accounts>,
    controller: WeakEntity<crate::session::Controller>,
    return_focus: Option<FocusHandle>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<KeyPrompt> {
    let tokens = pm_shell::scale().clone();
    cx.new(|cx| {
        let field = cx.new(|cx| {
            let mut field = TextInputView::with_kind(
                TextInputKind::Secure,
                "API key",
                String::new(),
                tokens.clone(),
                cx,
            );
            field.set_placeholder(placeholder(kind));
            field
        });
        let focus = field.read(cx).focus.clone();
        window.defer(cx, move |window, cx| {
            window.focus(&focus, cx);
        });
        KeyPrompt::build(
            kind,
            accounts,
            field,
            PromptHost::Embedded {
                controller,
                return_focus,
            },
            window,
            tokens,
            cx,
        )
    })
}

pub(super) fn remove_cloud_key() {
    std::thread::spawn(|| {
        if let Err(error) = crate::transcription::remove_cloud_key() {
            pm_builtins::speech::set_note(Some(error));
        }
    });
}

fn placeholder(kind: Kind) -> &'static str {
    match kind {
        Kind::OpenAi => "sk-…",
        Kind::Anthropic => "sk-ant-…",
        Kind::ElevenLabs => "Enter API key",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pm_agents::{
        edge::{MemorySecrets, Secrets},
        launch::Environment,
    };
    use std::{cell::RefCell, rc::Rc};
    use zeroize::Zeroizing;

    fn accounts() -> (Arc<Accounts>, Arc<MemorySecrets>) {
        let secrets = Arc::new(MemorySecrets::default());
        let accounts = Accounts::new(
            Environment {
                secrets: Some(secrets.clone()),
                ..Default::default()
            },
            Arc::new(|_| panic!("the key prompt test never opens a browser")),
            Arc::new(|| {}),
        );
        (accounts, secrets)
    }

    fn open_prompt(
        app: &mut TestAppContext,
        kind: Kind,
        accounts: Arc<Accounts>,
    ) -> (WindowHandle<KeyPrompt>, Entity<TextInputView>) {
        let out = Rc::new(RefCell::new(None));
        let install = out.clone();
        let tokens = pm_shell::scale().clone();
        let window = app.add_window(|window, cx| {
            let field = cx.new(|cx| {
                TextInputView::with_kind(
                    TextInputKind::Secure,
                    "API key",
                    String::new(),
                    tokens.clone(),
                    cx,
                )
            });
            *install.borrow_mut() = Some(field.clone());
            install_close_guard(window, cx);
            KeyPrompt::new(kind, accounts, field, window, tokens, cx)
        });
        (window, out.borrow_mut().take().unwrap())
    }

    fn put(
        field: &Entity<TextInputView>,
        window: &WindowHandle<KeyPrompt>,
        app: &mut TestAppContext,
        key: &str,
    ) {
        window
            .update(app, |prompt, _, cx| {
                assert!(prompt.field == *field);
                prompt.field.update(cx, |field, _| {
                    field.text = Zeroizing::new(key.to_owned());
                });
            })
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn cancel_wipes_the_key_buffer() {
        let mut app = TestAppContext::single();
        let (accounts, _) = accounts();
        let (window, field) = open_prompt(&mut app, Kind::Anthropic, accounts);
        put(&field, &window, &mut app, "sk-ant-cancel-test");
        window
            .update(&mut app, |prompt, window, cx| prompt.dismiss(window, cx))
            .unwrap();
        assert!(app.read(|cx| field.read(cx).text.is_empty()));
    }

    #[::core::prelude::v1::test]
    fn cancel_is_inert_while_a_save_is_in_flight() {
        let mut app = TestAppContext::single();
        let (accounts, _) = accounts();
        let (window, field) = open_prompt(&mut app, Kind::Anthropic, accounts);
        put(&field, &window, &mut app, "sk-ant-cancel-test");
        window
            .update(&mut app, |prompt, window, cx| {
                prompt.saving = true;
                prompt.cancel(&ClickEvent::default(), window, cx);
                assert!(!prompt.field.read(cx).text.is_empty());
                prompt.saving = false;
                prompt.dismiss(window, cx);
            })
            .unwrap();
        assert!(app.read(|cx| field.read(cx).text.is_empty()));
    }

    #[::core::prelude::v1::test]
    fn closing_is_vetoed_while_saving_and_wipes_the_idle_key() {
        let mut app = TestAppContext::single();
        let (accounts, _) = accounts();
        let (window, field) = open_prompt(&mut app, Kind::Anthropic, accounts);
        put(&field, &window, &mut app, "sk-ant-close-test");
        let visual = gpui::VisualTestContext::from_window(*window, &app).into_mut();
        window
            .update(&mut app, |prompt, _, _| prompt.saving = true)
            .unwrap();
        assert!(!visual.simulate_close());
        assert!(!app.read(|cx| field.read(cx).text.is_empty()));
        window
            .update(&mut app, |prompt, _, _| prompt.saving = false)
            .unwrap();
        assert!(visual.simulate_close());
        assert!(app.read(|cx| field.read(cx).text.is_empty()));
    }

    #[::core::prelude::v1::test]
    fn openai_timeout_is_sanitized_and_leaves_the_prompt_reusable() {
        let mut app = TestAppContext::single();
        let (accounts, _) = accounts();
        let (window, field) = open_prompt(&mut app, Kind::OpenAi, accounts);
        put(&field, &window, &mut app, "sk-openai-timeout-test");
        let (_keep_open, completion) = mpsc::channel();
        let result = receive_openai_key_save(completion, Duration::from_millis(10));
        window
            .update(&mut app, |prompt, _, cx| {
                prompt.saving = true;
                prompt.wipe_field(cx);
                let close = prompt.finish_save(result, cx);
                assert!(!close);
                assert!(!prompt.saving);
                assert_eq!(prompt.error.as_deref(), Some("Saving the key timed out"));
                assert!(prompt.field.read(cx).text.is_empty());
            })
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn openai_disconnect_is_sanitized() {
        let (sender, completion) = mpsc::channel();
        drop(sender);
        assert_eq!(
            receive_openai_key_save(completion, Duration::from_millis(1)),
            Err("Codex couldn’t sign in with that API key.".into())
        );
    }

    #[::core::prelude::v1::test]
    fn quit_planning_sees_an_openai_save_in_flight() {
        let mut app = TestAppContext::single();
        let (accounts, _) = accounts();
        let expected = accounts.clone();
        let (window, _) = open_prompt(&mut app, Kind::OpenAi, accounts);
        assert!(app.read(|cx| saving_openai_accounts(cx)).is_empty());
        window
            .update(&mut app, |prompt, _, _| prompt.saving = true)
            .unwrap();
        let saving = app.read(|cx| saving_openai_accounts(cx));
        assert_eq!(saving.len(), 1);
        assert!(std::sync::Arc::ptr_eq(&saving[0], &expected));
    }

    #[::core::prelude::v1::test]
    fn openai_failure_leaves_the_prompt_open_with_a_sanitized_error() {
        let mut app = TestAppContext::single();
        let (accounts, _) = accounts();
        let (window, field) = open_prompt(&mut app, Kind::OpenAi, accounts);
        put(&field, &window, &mut app, "sk-openai-failure-test");
        window
            .update(&mut app, |prompt, _, cx| {
                prompt.saving = true;
                prompt.wipe_field(cx);
                let close =
                    prompt.finish_save(Err("Codex couldn’t sign in with that API key.".into()), cx);
                assert!(!close);
                assert!(!prompt.saving);
                assert_eq!(
                    prompt.error.as_deref(),
                    Some("Codex couldn’t sign in with that API key.")
                );
                assert!(prompt.field.read(cx).text.is_empty());
            })
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn save_writes_off_the_ui_thread_and_wipes_the_key_buffer() {
        let mut app = TestAppContext::single();
        let (accounts, secrets) = accounts();
        let environment = Environment {
            secrets: Some(secrets.clone()),
            ..Default::default()
        };
        let service = pm_agents::keys::anthropic_service(&environment);
        let (window, field) = open_prompt(&mut app, Kind::Anthropic, accounts);
        put(&field, &window, &mut app, "sk-ant-save-test");
        window
            .update(&mut app, |prompt, window, cx| {
                prompt.submit(window, cx);
                assert!(prompt.saving);
                assert!(prompt.field.read(cx).text.is_empty());
            })
            .unwrap();
        app.run_until_parked();
        assert!(app.read(|cx| field.read(cx).text.is_empty()));
        assert_eq!(
            secrets.read(&service, "api-key").unwrap(),
            Some(b"sk-ant-save-test".to_vec())
        );
    }
}
