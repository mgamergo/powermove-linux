//! Linux Settings host state for the shared v4 Settings panel.
//!
//! The panel and its reducer stay in `pm-builtins`; this module is the small
//! platform host that owns key recording, persistence and truthful facts.

use super::Editor;
use crate::platform::{PickKind, PlatformIo, WindowRef};
use crate::seams::alert::AlertHost;
use crate::seams::settings::{LinuxSettingsHost, SettingsHost};
use crate::shortcuts::{self, Act, Recorded, SETTING};
use gpui::{AppContext, Context, KeyDownEvent, Window};
use pm_shell::keymap::{self, Keymap};
use serde_json::{Value, json};

#[derive(Default)]
pub(super) struct SettingsState {
    host: LinuxSettingsHost,
    pub shortcuts_page: Value,
    pub shortcut_recording: Option<String>,
    pub shortcut_asked: Option<String>,
    keymap_seen: Option<pm_model::Value>,
    keymap_revision: Option<u64>,
    pub speech_revision: Option<u64>,
}

impl SettingsState {
    fn rebuild_page(&mut self, map: &Keymap) {
        let stamp = self.shortcuts_page["stamp"].as_u64().unwrap_or(0) + 1;
        let mut page = shortcuts::fact(
            map,
            self.shortcut_recording.as_deref(),
            self.shortcut_asked.as_deref(),
        );
        page["stamp"] = json!(stamp);
        self.shortcuts_page = page;
    }
}

fn chord(event: &KeyDownEvent) -> String {
    let stroke = &event.keystroke;
    let mut chord = String::new();
    for (on, modifier) in [
        (stroke.modifiers.secondary(), "cmd+"),
        (stroke.modifiers.alt, "alt+"),
        (stroke.modifiers.shift, "shift+"),
    ] {
        if on {
            chord.push_str(modifier);
        }
    }
    chord.push_str(&stroke.key);
    chord
}

/// Facts the project-scoped panel runtime publishes for Settings. Project rows
/// come from that runtime's publication; these facts carry the shell state the
/// shared backend expects.
pub(super) fn fact_bundle(editor: &Editor) -> Value {
    let mut facts = json!({
        "skimming": editor.skimming.on,
        "shortcuts": editor.settings.shortcuts_page,
        "mediaSettings": crate::pro_media::linux_settings_fact(&editor.pro_media),
        "settingsVersion": crate::version::current_version(),
    });
    if let Some(published) = &editor.published {
        let path = published.path.as_ref().map(|path| {
            let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
            match home
                .as_deref()
                .and_then(|home| path.strip_prefix(home).ok())
            {
                Some(rest) => format!("~/{}", rest.display()),
                None => path.display().to_string(),
            }
        });
        let name = published
            .snapshot
            .root()
            .and_then(|root| root.get("name"))
            .and_then(|name| name.to_value().as_str().map(str::to_owned))
            .unwrap_or_else(|| "Untitled".into());
        facts["settingsHeader"] = json!({
            "path": path,
            "revealLabel": "Reveal in File Manager",
            "poster": Value::Null,
            "projects": [{"id": published.project, "name": name}],
        });
    }
    facts
}

impl Editor {
    pub(super) fn sync_settings_keymap(&mut self) {
        let state = self.kernel.state();
        if self.settings.keymap_revision == Some(state.revision)
            && !self.settings.shortcuts_page.is_null()
        {
            return;
        }
        self.settings.keymap_revision = Some(state.revision);
        let value = state.settings.get(SETTING).cloned();
        if value == self.settings.keymap_seen && !self.settings.shortcuts_page.is_null() {
            return;
        }
        let map = shortcuts::stored(&state);
        if value != self.settings.keymap_seen {
            keymap::set_user(&map.bindings);
            self.settings.host.set_keymap(keymap::effective(&map));
        }
        self.settings.keymap_seen = value;
        self.settings.rebuild_page(&map);
    }

    fn publish_application_settings(&self, cx: &mut Context<Self>) {
        let Some(mounted) = &self.panels.application else {
            return;
        };
        let runtime = mounted.runtime.clone();
        runtime.update_facts(json!({
            "skimming": self.skimming.on,
            "shortcuts": self.settings.shortcuts_page,
            "mediaSettings": crate::pro_media::linux_settings_fact(&self.pro_media),
            "settingsHeader": Value::Null,
            "settingsVersion": crate::version::current_version(),
            "agentClients": super::agent_clients::fact(cx),
            "agentPopover": false,
        }));
        cx.background_spawn(async move {
            for (id, ticket) in runtime.publish() {
                if let Ok(ticket) = ticket
                    && let Err(error) = ticket.await
                    && error != pm_runtime_v8::Error::Superseded
                {
                    eprintln!("Panel {id} settings publish: {error}");
                }
            }
        })
        .detach();
    }

    pub(super) fn refresh_settings_facts(&mut self, cx: &mut Context<Self>) {
        self.sync_settings_keymap();
        self.publish_application_settings(cx);
        self.publish_panels();
    }

    fn store_keymap(&mut self, map: Keymap, cx: &mut Context<Self>) {
        let Ok(value) = pm_model::json::parse(&keymap::to_value(&map).to_string()) else {
            return;
        };
        let pending = self
            .kernel
            .state_transaction(pm_kernel::state::StateTransaction {
                ops: vec![pm_kernel::state::StateOp::Setting {
                    key: SETTING.into(),
                    value: Some(value),
                }],
                ..Default::default()
            });
        cx.spawn(async move |this, cx| {
            let landed = pending.await;
            let _ = this.update(cx, |editor, cx| {
                match landed {
                    Some(Ok(_)) => {}
                    Some(Err(error)) => {
                        editor.message(format!("Shortcuts were not saved: {error:?}"), cx)
                    }
                    None => editor.message("Shortcuts were not saved: the profile closed", cx),
                }
                editor.refresh_settings_facts(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn shortcuts_action(
        &mut self,
        action: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_settings_keymap();
        let map = shortcuts::stored(&self.kernel.state());
        self.settings.shortcut_recording = None;
        self.settings.shortcut_asked = None;
        self.settings.host.record_next_key(false);
        match shortcuts::act(map.clone(), action) {
            Ok(Act::Store(next)) => self.store_keymap(next, cx),
            Ok(Act::Record(id)) => {
                self.settings.shortcut_recording = Some(id);
                self.settings.host.record_next_key(true);
            }
            Ok(Act::StopRecording) => {}
            Ok(Act::Import) => {
                let owner = WindowRef::new(self.window_key);
                let rx = crate::platform::linux::io(cx).pick(
                    &owner,
                    PickKind::Files {
                        extensions: vec!["json".into()],
                        multiple: false,
                        folders: false,
                    },
                );
                cx.spawn_in(window, async move |this, cx| {
                    let Ok(Ok(Some(paths))) = rx.recv().await else {
                        return;
                    };
                    let Some(path) = paths.first() else { return };
                    let read = std::fs::read_to_string(path)
                        .map_err(|error| error.to_string())
                        .and_then(|text| shortcuts::import(&text));
                    let _ = this.update(cx, |editor, cx| match read {
                        Ok(map) => editor.store_keymap(map, cx),
                        Err(error) => {
                            editor.message(error, cx);
                            editor.refresh_settings_facts(cx);
                        }
                    });
                })
                .detach();
            }
            Ok(Act::Export) => {
                let owner = WindowRef::new(self.window_key);
                let rx = crate::platform::linux::io(cx).pick(
                    &owner,
                    PickKind::Project {
                        save: true,
                        suggested_name: "Powermove Shortcuts.json".into(),
                        start: None,
                    },
                );
                let text = shortcuts::export(&map);
                cx.spawn_in(window, async move |this, cx| {
                    let Ok(Ok(Some(paths))) = rx.recv().await else {
                        return;
                    };
                    let Some(path) = paths.first() else { return };
                    if let Err(error) = std::fs::write(path, text) {
                        let _ = this.update(cx, |editor, cx| {
                            editor.message(
                                format!("The shortcuts file was not written: {error}"),
                                cx,
                            );
                        });
                    }
                })
                .detach();
            }
            Err(error) => self.message(error, cx),
        }
        self.settings.rebuild_page(&map);
        self.publish_application_settings(cx);
        self.publish_panels();
        cx.notify();
    }

    /// A Settings › Media write or action (`media.settings`).
    pub(super) fn media_settings(&mut self, input: &Value, cx: &mut Context<Self>) {
        if let Some(id) = input["write"].as_str() {
            match self.pro_media.set_preference(id, &input["value"]) {
                Ok(()) => {
                    super::render_cache::sync_storage(&self.pro_media);
                    super::render_cache::sync_background(&self.pro_media);
                }
                Err(error) => self.message(error, cx),
            }
            self.refresh_settings_facts(cx);
            return;
        }
        match input["action"].as_str() {
            Some("media.location") => {
                let owner = WindowRef::new(self.window_key);
                let rx = crate::platform::linux::io(cx).pick(
                    &owner,
                    PickKind::Files {
                        extensions: vec![],
                        multiple: false,
                        folders: true,
                    },
                );
                let pro_media = self.pro_media.clone();
                cx.spawn(async move |this, cx| {
                    let Ok(Ok(Some(paths))) = rx.recv().await else {
                        return;
                    };
                    let Some(folder) = paths.into_iter().next() else {
                        return;
                    };
                    let result = pro_media
                        .set_location(folder)
                        .recv()
                        .await
                        .unwrap_or_else(|_| Err("The media storage could not be changed".into()));
                    let _ = this.update(cx, |editor, cx| {
                        match result {
                            Ok(()) => super::render_cache::sync_storage(&editor.pro_media),
                            Err(error) => editor.message(error, cx),
                        }
                        editor.refresh_settings_facts(cx);
                        cx.notify();
                    });
                })
                .detach();
            }
            Some("media.reveal") => {
                crate::project_actions::reveal(
                    &crate::platform::linux::io(cx),
                    &self.pro_media.location(),
                );
            }
            Some("media.clear") => {
                use crate::seams::alert::{Alert, Button};
                let alert = Alert::new(
                    "Clear generated media?",
                    "Proxies, optimized media and renders the open project doesn’t use are removed. Originals, attached proxies and this project’s media stay. Powermove can make them again.",
                    vec![
                        Button::new("Clear", true).default(),
                        Button::new("Cancel", false).cancel(),
                    ],
                );
                let answer = self.alert_host.show(&self.window_ref(), alert, cx).answer;
                let pro_media = self.pro_media.clone();
                let project = self
                    .published
                    .as_ref()
                    .map(|p| p.project.clone())
                    .unwrap_or_default();
                let pinned = self.project_asset_ids();
                cx.spawn(async move |this, cx| {
                    let accepted = answer
                        .recv()
                        .await
                        .ok()
                        .flatten()
                        .is_some_and(|outcome| outcome.action);
                    if !accepted {
                        return;
                    }
                    let freed = pro_media.clear(project, pinned).recv().await.unwrap_or(0);
                    let _ = this.update(cx, |editor, cx| {
                        super::render_cache::sync_storage(&editor.pro_media);
                        editor.message(format!("Freed {}", crate::pro_media::bytes(freed)), cx);
                        editor.refresh_settings_facts(cx);
                        cx.notify();
                    });
                })
                .detach();
            }
            Some("media.folders") => {}
            _ => {}
        }
    }

    pub(super) fn cancel_shortcut_recording(&mut self, cx: &mut Context<Self>) {
        if self.settings.shortcut_recording.is_none() {
            return;
        }
        self.settings.shortcut_recording = None;
        self.settings.shortcut_asked = None;
        self.settings.host.record_next_key(false);
        let map = shortcuts::stored(&self.kernel.state());
        self.settings.rebuild_page(&map);
        self.publish_application_settings(cx);
        self.publish_panels();
        cx.notify();
    }

    pub(super) fn shortcut_recorded(&mut self, chord: &str, cx: &mut Context<Self>) {
        self.sync_settings_keymap();
        let map = shortcuts::stored(&self.kernel.state());
        self.settings.host.record_next_key(false);
        let Some(id) = self.settings.shortcut_recording.take() else {
            return;
        };
        let asked = self.settings.shortcut_asked.take();
        match shortcuts::recorded(map.clone(), &id, chord, asked.as_deref()) {
            Recorded::Store(next) => self.store_keymap(next, cx),
            Recorded::Cancel => {}
            Recorded::Ask { chord } => {
                self.settings.shortcut_recording = Some(id);
                self.settings.shortcut_asked = Some(chord);
                self.settings.host.record_next_key(true);
            }
            Recorded::Error(error) => {
                self.message(error, cx);
                self.settings.shortcut_recording = Some(id);
                self.settings.host.record_next_key(true);
            }
        }
        self.settings.rebuild_page(&map);
        self.publish_application_settings(cx);
        self.publish_panels();
        cx.notify();
    }

    /// A key press while the shared Shortcuts page records. Returning true
    /// consumes it before menu, workspace or editor resolution.
    pub(super) fn capture_shortcut_key(
        &mut self,
        event: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let settings_active = self
            .panels
            .windows
            .get("settings")
            .is_some_and(|handle| cx.active_window() == Some(*handle));
        if !settings_active
            || !self.settings.host.recording()
            || self.settings.shortcut_recording.is_none()
        {
            return false;
        }
        let chord = chord(event);
        self.shortcut_recorded(&chord, cx);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pm_kernel::KernelActor;

    #[test]
    fn shortcut_page_rows_are_shared_model_rows() {
        let mut state = SettingsState::default();
        state.rebuild_page(&Keymap::default());
        assert!(state.shortcuts_page["rows"].as_array().unwrap().len() > 20);
        assert_eq!(state.shortcuts_page["stamp"], json!(1));
        assert!(state.shortcuts_page["presets"].as_array().unwrap().len() >= 4);
    }

    struct Fixture {
        actor: KernelActor,
        kernel: pm_kernel::KernelHandle,
        editor: gpui::Entity<Editor>,
        profile: std::path::PathBuf,
        _temporary: tempfile::TempDir,
    }

    fn fixture(cx: &mut gpui::TestAppContext) -> Fixture {
        cx.executor().allow_parking();
        let temporary = tempfile::tempdir().unwrap();
        let profile = temporary.path().join("profile");
        let actor = KernelActor::spawn(Default::default());
        let kernel = actor.handle();
        super::super::project::attachment(&kernel, &profile)
            .wait()
            .unwrap();
        let fonts = pm_render::text::host::RenderFonts::new(pm_text::host::FontBroker::new());
        let audio = pm_engine_service::linux_audio::Audio::new().unwrap();
        let editor = cx.new(|cx| Editor::new(kernel.clone(), profile.clone(), fonts, audio, cx));
        Fixture {
            actor,
            kernel,
            editor,
            profile,
            _temporary: temporary,
        }
    }

    fn wait_for_state(
        cx: &mut gpui::TestAppContext,
        kernel: &pm_kernel::KernelHandle,
        mut done: impl FnMut(pm_kernel::state::StateSnapshot) -> bool,
    ) {
        for _ in 0..200 {
            cx.run_until_parked();
            if done((*kernel.state()).clone()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("the state transaction did not land");
    }

    #[gpui::test]
    fn recording_rebinding_conflict_and_reset_persist_to_a_temp_profile(
        cx: &mut gpui::TestAppContext,
    ) {
        let fixture = fixture(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                editor.settings.shortcut_recording = Some("play".into());
                editor.settings.host.record_next_key(true);
                editor.shortcut_recorded("ctrl+shift+9", cx);
            });
        });
        wait_for_state(cx, &fixture.kernel, |state| {
            shortcuts::stored(&state)
                .bindings
                .iter()
                .any(|binding| binding.command == "play")
        });
        let stored = shortcuts::stored(&fixture.kernel.state());
        let play = stored
            .bindings
            .iter()
            .find(|binding| binding.command == "play")
            .expect("the play binding persisted");
        assert_eq!(play.keys, ["ctrl+shift+9"]);

        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                editor.settings.shortcut_recording = Some("play".into());
                editor.settings.host.record_next_key(true);
                editor.shortcut_recorded("cmd+shift+k", cx);
                assert_eq!(
                    editor.settings.shortcut_asked.as_deref(),
                    Some("cmd+shift+k")
                );
                assert_eq!(editor.settings.shortcut_recording.as_deref(), Some("play"));
                editor.shortcut_recorded("cmd+shift+k", cx);
            });
        });
        wait_for_state(cx, &fixture.kernel, |state| {
            shortcuts::stored(&state)
                .bindings
                .iter()
                .any(|binding| binding.command == "play" && binding.keys == ["cmd+shift+k"])
        });
        let stored = shortcuts::stored(&fixture.kernel.state());
        let play = stored
            .bindings
            .iter()
            .find(|binding| binding.command == "play")
            .expect("the conflicted binding persisted");
        assert_eq!(play.keys, ["cmd+shift+k"]);
        let page = shortcuts::fact(&stored, None, None);
        let conflicts = page["conflicts"].as_array().unwrap();
        assert!(
            !conflicts
                .iter()
                .any(|clash| clash["chord"] == json!("cmd+shift+k"))
        );

        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                let action = json!({"op":"reset","id":"play"});
                let map = shortcuts::stored(&editor.kernel.state());
                let Ok(Act::Store(next)) = shortcuts::act(map, &action) else {
                    panic!("reset is a store action");
                };
                editor.store_keymap(next, cx);
            });
        });
        wait_for_state(cx, &fixture.kernel, |state| {
            !shortcuts::stored(&state)
                .bindings
                .iter()
                .any(|binding| binding.command == "play")
        });
        let stored = shortcuts::stored(&fixture.kernel.state());
        assert!(
            !stored
                .bindings
                .iter()
                .any(|binding| binding.command == "play")
        );

        fixture.actor.shutdown();
        let actor = KernelActor::spawn(Default::default());
        let kernel = actor.handle();
        super::super::project::attachment(&kernel, &fixture.profile)
            .wait()
            .unwrap();
        let restored = shortcuts::stored(&kernel.state());
        assert!(
            !restored
                .bindings
                .iter()
                .any(|binding| binding.command == "play")
        );
        actor.shutdown();
    }

    #[gpui::test]
    fn cancelling_shortcut_recording_disarms_capture(cx: &mut gpui::TestAppContext) {
        let fixture = fixture(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                editor.settings.shortcut_recording = Some("play".into());
                editor.settings.shortcut_asked = Some("ctrl+shift+9".into());
                editor.settings.host.record_next_key(true);
                assert!(editor.settings.host.recording());
                let event = KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("ctrl-x").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                };
                assert!(!editor.capture_shortcut_key(&event, cx));
                editor.cancel_shortcut_recording(cx);
                assert!(!editor.settings.host.recording());
                assert_eq!(editor.settings.shortcut_recording, None);
                assert_eq!(editor.settings.shortcut_asked, None);
                assert!(
                    editor.settings.shortcuts_page["rows"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|row| row["recording"] != json!(true))
                );
            });
        });
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn media_settings_rows_dispatch_to_the_pro_media_preferences(cx: &mut gpui::TestAppContext) {
        let fixture = fixture(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                editor.media_settings(&json!({"write":"media.proxySize","value":"half"}), cx);
                assert_eq!(
                    editor.pro_media.preferences().size,
                    pm_protocol::priority::ProxySize::Half
                );
                editor.media_settings(&json!({"write":"media.proxyFormat","value":"hevc10"}), cx);
                assert_eq!(
                    editor.pro_media.preferences().format,
                    pm_protocol::priority::ProxyFormat::Hevc10
                );
                editor.media_settings(&json!({"write":"media.proxyCreate","value":"allVideo"}), cx);
                assert_eq!(
                    editor.pro_media.preferences().create,
                    crate::pro_media::Create::AllVideo
                );
                editor.media_settings(&json!({"write":"media.renderLimit","value":10}), cx);
                assert_eq!(editor.pro_media.preferences().render_limit_gb, 10);
                editor.media_settings(&json!({"write":"media.cacheLimit","value":2}), cx);
                assert_eq!(editor.pro_media.preferences().cache_limit_gb, 2);
                editor.media_settings(&json!({"write":"media.backgroundDelay","value":10}), cx);
                assert_eq!(editor.pro_media.preferences().background_delay_s, 10);
                editor.media_settings(&json!({"write":"media.backgroundRender","value":false}), cx);
                assert!(!editor.pro_media.preferences().background_render);

                let fact = crate::pro_media::linux_settings_fact(&editor.pro_media);
                let rows = fact["rows"].as_array().unwrap();
                assert_eq!(
                    rows.iter()
                        .find(|row| row["id"] == json!("media.proxySize"))
                        .unwrap()["value"],
                    json!("half")
                );
                assert_eq!(
                    rows.iter()
                        .find(|row| row["id"] == json!("media.proxyFormat"))
                        .unwrap()["value"],
                    json!("hevc10")
                );
                assert_eq!(
                    rows.iter()
                        .find(|row| row["id"] == json!("media.renderLimit"))
                        .unwrap()["value"],
                    json!(10)
                );
                assert_eq!(
                    rows.iter()
                        .find(|row| row["id"] == json!("media.cacheLimit"))
                        .unwrap()["value"],
                    json!(2)
                );
                let background = rows
                    .iter()
                    .find(|row| row["id"] == json!("media.backgroundRender"))
                    .unwrap();
                assert_eq!(background["value"], json!(false));
                assert_eq!(background["section"], json!("general"));
                assert_eq!(background["control"], json!("switch"));
                assert!(
                    rows.iter()
                        .all(|row| row["id"] != json!("media.backgroundDelay")),
                    "the delay row hides while background rendering is off"
                );
                assert!(fact["location"].as_str().is_some());

                editor.media_settings(&json!({"write":"media.proxySize","value":"not-a-size"}), cx);
                assert!(editor.status.contains("Invalid setting value"));
                assert_eq!(
                    editor.pro_media.preferences().size,
                    pm_protocol::priority::ProxySize::Half,
                    "an invalid row write leaves the preference unchanged"
                );
            });
        });
        fixture.actor.shutdown();
    }

    #[gpui::test]
    fn skimming_command_writes_the_same_temp_profile_preference(cx: &mut gpui::TestAppContext) {
        let fixture = fixture(cx);
        cx.update(|cx| {
            fixture.editor.update(cx, |editor, cx| {
                assert!(editor.skimming.on);
                editor.skimming_command("toggleSkimming", cx);
                assert!(!editor.skimming.on);
            });
        });
        assert_eq!(crate::skimming::load(&fixture.profile), Some((false, true)));
        fixture.actor.shutdown();
    }
}
