//! Linux controller Settings state. The shared Settings panel owns its rows;
//! this host owns the live keymap, shortcut recording and shortcut file picks.
use crate::platform::{PickKind, PlatformIo};
use crate::seams::settings::SettingsHost as _;
use crate::session::Controller;
use crate::shortcuts::{self, Act, Recorded, SETTING};
use gpui::{Context, KeyDownEvent};
use pm_shell::keymap::{self, Keymap};
use serde_json::json;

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

impl Controller {
    /// Keys, menus and the shortcuts page follow the profile's stored keymap.
    pub(crate) fn sync_keymap(&mut self) {
        let state = self.kernel.state();
        if self.keymap_revision == Some(state.revision) && !self.shortcuts_page.is_null() {
            return;
        }
        self.keymap_revision = Some(state.revision);
        let value = state.settings.get(SETTING).cloned();
        if value == self.keymap_seen && !self.shortcuts_page.is_null() {
            return;
        }
        let map = shortcuts::stored(&state);
        if value != self.keymap_seen {
            keymap::set_user(&map.bindings);
            self.builtins
                .settings_host
                .set_keymap(keymap::effective(&map));
        }
        self.keymap_seen = value;
        self.rebuild_compile_shortcuts_page(&map);
    }

    fn rebuild_compile_shortcuts_page(&mut self, map: &Keymap) {
        let stamp = self.shortcuts_page["stamp"].as_u64().unwrap_or(0) + 1;
        let mut page = shortcuts::fact(
            map,
            self.shortcut_recording.as_deref(),
            self.shortcut_asked.as_deref(),
        );
        // Display Linux key names (Ctrl, Alt, Shift) while leaving stored
        // chords and recording untouched.
        if let Some(rows) = page["rows"].as_array_mut() {
            for row in rows {
                if let Some(chords) = row["chords"].as_array() {
                    let linux_keys: Vec<serde_json::Value> = chords
                        .iter()
                        .filter_map(|c| c.as_str())
                        .map(|c| json!(pm_shell::menu::linux_shortcut(c)))
                        .collect();
                    row["keys"] = serde_json::Value::Array(linux_keys);
                }
                if let Some(asked) = row["asked"].as_object_mut()
                    && let Some(chord) = self.shortcut_asked.as_deref()
                {
                    asked.insert("keys".into(), json!(pm_shell::menu::linux_shortcut(chord)));
                }
            }
        }
        if let Some(conflicts) = page["conflicts"].as_array_mut() {
            for clash in conflicts {
                if let Some(chord) = clash["chord"].as_str() {
                    clash["keys"] = json!(pm_shell::menu::linux_shortcut(chord));
                }
            }
        }
        page["stamp"] = json!(stamp);
        self.shortcuts_page = page;
    }

    fn store_compile_keymap(&mut self, map: Keymap, cx: &mut Context<Self>) {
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
        let waiting = cx
            .background_executor()
            .spawn(async move { pending.wait() });
        cx.spawn(async move |this, cx| {
            let landed = waiting.await;
            let _ = this.update(cx, |controller, cx| {
                match landed {
                    Some(Ok(_)) => {}
                    Some(Err(error)) => {
                        controller.message = format!("Shortcuts were not saved: {error:?}")
                    }
                    None => {
                        controller.message = "Shortcuts were not saved: the profile closed".into()
                    }
                }
                controller.sync_keymap();
                controller.update_builtins(cx);
                controller.update_application_builtins(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Settings › Shortcuts actions arrive as the panel's portable `command`
    /// platform request. The keymap itself remains profile state in the kernel.
    pub(crate) fn compile_shortcuts_action(
        &mut self,
        action: &serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        self.sync_keymap();
        let map = shortcuts::stored(&self.kernel.state());
        self.shortcut_recording = None;
        self.shortcut_asked = None;
        self.builtins.settings_host.record_next_key(false);
        match shortcuts::act(map.clone(), action) {
            Ok(Act::Store(next)) => self.store_compile_keymap(next, cx),
            Ok(Act::Record(id)) => {
                self.shortcut_recording = Some(id);
                self.builtins.settings_host.record_next_key(true);
            }
            Ok(Act::StopRecording) => {}
            Ok(Act::Import) => {
                let owner = crate::seams::window::WindowRef::new(self.shell_window_id(cx));
                let rx = crate::platform::linux::io(cx).pick(
                    &owner,
                    PickKind::Files {
                        extensions: vec!["json".into()],
                        multiple: false,
                        folders: false,
                    },
                );
                cx.spawn(async move |this, cx| {
                    let Ok(Ok(Some(paths))) = rx.recv().await else {
                        return;
                    };
                    let Some(path) = paths.first() else {
                        return;
                    };
                    let read = std::fs::read_to_string(path)
                        .map_err(|error| error.to_string())
                        .and_then(|text| shortcuts::import(&text));
                    let _ = this.update(cx, |controller, cx| match read {
                        Ok(map) => controller.store_compile_keymap(map, cx),
                        Err(error) => {
                            controller.message = error;
                            controller.update_builtins(cx);
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            Ok(Act::Export) => {
                let owner = crate::seams::window::WindowRef::new(self.shell_window_id(cx));
                let rx = crate::platform::linux::io(cx).pick(
                    &owner,
                    PickKind::Project {
                        save: true,
                        suggested_name: "Powermove Shortcuts.json".into(),
                        start: None,
                    },
                );
                let text = shortcuts::export(&map);
                cx.spawn(async move |this, cx| {
                    let Ok(Ok(Some(paths))) = rx.recv().await else {
                        return;
                    };
                    let Some(path) = paths.first() else {
                        return;
                    };
                    if let Err(error) = std::fs::write(path, text) {
                        let _ = this.update(cx, |controller, cx| {
                            controller.message =
                                format!("The shortcuts file was not written: {error}");
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            Err(error) => self.message = error,
        }
        self.rebuild_compile_shortcuts_page(&map);
        self.update_builtins(cx);
        cx.notify();
    }

    /// The key Settings › Shortcuts was waiting for.
    pub(crate) fn compile_shortcut_recorded(&mut self, chord: &str, cx: &mut Context<Self>) {
        self.sync_keymap();
        let map = shortcuts::stored(&self.kernel.state());
        self.builtins.settings_host.record_next_key(false);
        let Some(id) = self.shortcut_recording.take() else {
            return;
        };
        let asked = self.shortcut_asked.take();
        match shortcuts::recorded(map.clone(), &id, chord, asked.as_deref()) {
            Recorded::Store(next) => self.store_compile_keymap(next, cx),
            Recorded::Cancel => {}
            Recorded::Ask { chord } => {
                self.shortcut_recording = Some(id);
                self.shortcut_asked = Some(chord);
                self.builtins.settings_host.record_next_key(true);
            }
            Recorded::Error(error) => {
                self.message = error;
                self.shortcut_recording = Some(id);
                self.builtins.settings_host.record_next_key(true);
            }
        }
        self.rebuild_compile_shortcuts_page(&map);
        self.update_builtins(cx);
        cx.notify();
    }

    /// A Settings-window key press while its shortcut row listens.
    pub(crate) fn capture_compile_shortcut_key(
        &mut self,
        event: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.builtins.settings_host.recording() || self.shortcut_recording.is_none() {
            return false;
        }
        let chord = chord(event);
        self.compile_shortcut_recorded(&chord, cx);
        true
    }

    pub(crate) fn cancel_compile_shortcut_recording(&mut self, cx: &mut Context<Self>) {
        if self.shortcut_recording.is_none() {
            return;
        }
        self.shortcut_recording = None;
        self.shortcut_asked = None;
        self.builtins.settings_host.record_next_key(false);
        let map = shortcuts::stored(&self.kernel.state());
        self.rebuild_compile_shortcuts_page(&map);
        self.update_builtins(cx);
        cx.notify();
    }
}
