//! Ordered, asynchronous resolution. A pending decision has no deadline.
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    sync::{Arc, OnceLock},
};
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Binding {
    pub id: String,
    pub chord: String,
    pub command: String,
    pub args: Vec<serde_json::Value>,
    pub priority: i32,
    pub in_fields: bool,
    pub repeat: bool,
    pub loose: bool,
}
pub fn shipped_bindings() -> &'static [Binding] {
    static TABLE: OnceLock<Vec<Binding>> = OnceLock::new();
    TABLE.get_or_init(|| {
        serde_json::from_str(include_str!("../data/keymap.json")).expect("frozen W1 table")
    })
}
pub fn shipped() -> Vec<Binding> {
    shipped_bindings().to_vec()
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    NeverDeclines,
    MayDecline,
}
pub fn class(command: &str) -> Class {
    if matches!(
        command,
        "settings"
            | "palette"
            | "toggleSidebar"
            | "toggleInspector"
            | "fieldMenu"
            | "newWindow"
            | "quit"
    ) {
        Class::NeverDeclines
    } else {
        Class::MayDecline
    }
}
/// The chord of a press (and the rest of its gesture) queued behind keys
/// still waiting: no binding has it, so it replays in its turn.
pub const POINTER: &str = "pointer";
#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    pub token: u64,
    pub chord: String,
    pub field: bool,
    pub repeat: bool,
    pub up: bool,
    pub compat: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Dispatch {
        token: u64,
        command: String,
        args: Vec<serde_json::Value>,
        class: Class,
    },
    Replay(u64),
    Consumed(u64),
}
#[derive(Default)]
pub struct Resolver {
    by_key: HashMap<String, Vec<Arc<Binding>>>,
    queue: VecDeque<Key>,
    pending: Option<Pending>,
    bypassed: HashMap<u64, Pending>,
}

enum Pending {
    Command {
        token: u64,
        fallbacks: std::vec::IntoIter<Arc<Binding>>,
        consume_decline: bool,
    },
    Replay(u64),
}

fn parts(chord: &str) -> (&str, &str) {
    // A literal plus is represented by a trailing + (cmd+shift++).
    let split = if chord.ends_with("++") {
        chord.len() - 1
    } else {
        chord.rfind('+').map_or(0, |i| i + 1)
    };
    chord.split_at(split)
}

fn modifiers(prefix: &str) -> impl Iterator<Item = &str> {
    prefix.split('+').filter(|m| !m.is_empty())
}

fn semantic(modifier: &str) -> &str {
    match modifier {
        "cmd" | "ctrl" => "primary",
        other => other,
    }
}

impl Resolver {
    pub fn new() -> Self {
        Self::with(shipped())
    }
    pub fn with(bindings: Vec<Binding>) -> Self {
        let mut resolver = Self::default();
        resolver.set_bindings(bindings);
        resolver
    }
    /// Keep pending decisions on their original bindings. Queued keys use
    /// the new table when their turn arrives.
    pub fn set_bindings(&mut self, bindings: impl IntoIterator<Item = Binding>) {
        self.by_key.clear();
        for binding in bindings {
            self.add_binding(binding);
        }
    }
    pub fn add_binding(&mut self, binding: Binding) {
        let (_, token) = parts(&binding.chord);
        self.by_key
            .entry(token.to_owned())
            .or_default()
            .push(Arc::new(binding));
    }
    fn candidates(&self, key: &Key) -> Vec<Arc<Binding>> {
        let (pressed, token) = parts(&key.chord);
        let mut matched: Vec<_> = self
            .by_key
            .get(token)
            .into_iter()
            .flatten()
            .filter(|b| {
                if key.field && !b.in_fields || key.repeat && !b.repeat {
                    return false;
                }
                if b.chord == key.chord {
                    return true;
                }
                if !b.loose {
                    return false;
                }
                let (required, _) = parts(&b.chord);
                modifiers(required).all(|m| modifiers(pressed).any(|p| semantic(p) == semantic(m)))
            })
            .cloned()
            .collect();
        if key.chord == "cmd+." && !key.repeat {
            matched.push(Arc::new(Binding {
                id: "shell.cancel".into(),
                chord: key.chord.clone(),
                command: "cancel".into(),
                args: vec![],
                priority: i32::MAX,
                in_fields: true,
                repeat: false,
                loose: false,
            }));
        }
        // Stable ties keep the order in the keymap. Specificity counts distinct
        // physical modifiers, even when Cmd and Ctrl matched as the same primary.
        matched.sort_by_key(|b| {
            (
                b.priority,
                b.chord != key.chord,
                std::cmp::Reverse(modifiers(parts(&b.chord).0).collect::<BTreeSet<_>>().len()),
            )
        });
        matched
    }
    pub fn submit(&mut self, key: Key) -> Vec<Effect> {
        if key.compat {
            return vec![Effect::Replay(key.token)];
        }
        // Escape typed into a text field waits behind the keys typed before
        // it: ahead of them it ended the edit (blurField) with the last keys
        // still queued, and they then reached the editor as shortcuts.
        let typed_behind = key.field && key.chord == "escape" && self.busy();
        if matches!(key.chord.as_str(), "escape" | "cmd+." | "cmd+q") && !key.up && !typed_behind {
            if key.chord == "cmd+q" {
                return vec![Effect::Dispatch {
                    token: key.token,
                    command: "quit".into(),
                    args: vec![],
                    class: Class::NeverDeclines,
                }];
            }
            return vec![self.dispatch(key.token, self.candidates(&key).into_iter(), true)];
        }
        self.queue.push_back(key);
        let mut out = vec![];
        self.drain(&mut out);
        out
    }
    fn drain(&mut self, out: &mut Vec<Effect>) {
        while self.pending.is_none() {
            let Some(key) = self.queue.pop_front() else {
                break;
            };
            let bindings = if key.up || key.chord == POINTER {
                Vec::new()
            } else {
                self.candidates(&key)
            };
            out.push(self.dispatch(key.token, bindings.into_iter(), false));
        }
    }
    fn dispatch(
        &mut self,
        token: u64,
        mut fallbacks: std::vec::IntoIter<Arc<Binding>>,
        bypass: bool,
    ) -> Effect {
        let (effect, pending) = if let Some(binding) = fallbacks.next() {
            let class = class(&binding.command);
            // A refused transition must never fall through to loose Cmd+D (Duplicate).
            let consume_decline = binding.command == "addDefaultTransition";
            let effect = Effect::Dispatch {
                token,
                command: binding.command.clone(),
                args: binding.args.clone(),
                class,
            };
            if class == Class::NeverDeclines {
                return effect;
            }
            (
                effect,
                Pending::Command {
                    token,
                    fallbacks,
                    consume_decline,
                },
            )
        } else {
            (Effect::Replay(token), Pending::Replay(token))
        };
        if bypass {
            self.bypassed.insert(token, pending);
        } else {
            self.pending = Some(pending);
        }
        effect
    }
    pub fn resolve(&mut self, token: u64, handled: bool) -> Vec<Effect> {
        let (pending, bypass) = match self.bypassed.get(&token) {
            Some(Pending::Command { .. }) => (self.bypassed.remove(&token), true),
            None if self.pending_token() == Some(token) => (self.pending.take(), false),
            _ => return vec![],
        };
        let Some(Pending::Command {
            fallbacks,
            consume_decline,
            ..
        }) = pending
        else {
            return vec![];
        };
        let mut out = vec![if handled || consume_decline {
            Effect::Consumed(token)
        } else {
            self.dispatch(token, fallbacks, bypass)
        }];
        if !bypass {
            self.drain(&mut out);
        }
        out
    }
    pub fn replayed(&mut self, token: u64) -> Vec<Effect> {
        let mut out = vec![];
        if let Some(pending) = self.bypassed.get(&token) {
            if matches!(pending, Pending::Replay(_)) {
                self.bypassed.remove(&token);
            }
        } else if self.waiting_replay() == Some(token) {
            self.pending = None;
            self.drain(&mut out);
        }
        out
    }
    /// Input still waiting its turn: keys queued, a command not yet answered,
    /// or one posted for replay. A press made now joins the queue rather
    /// than act before them (a click after ⌘T acts with the new tool).
    pub fn busy(&self) -> bool {
        !self.queue.is_empty() || self.pending.is_some()
    }
    /// A press has been delivered and may have moved the keyboard (a click
    /// that opened a text): the keys queued behind it go where it now is.
    pub fn retarget(&mut self, field: bool) {
        for key in self.queue.iter_mut().filter(|k| k.chord != POINTER) {
            key.field = field;
        }
    }
    /// The keys queued and not yet looked at, in order, taken out (a press
    /// delivered just now opens a text they were typed for).
    pub fn take_queued(&mut self) -> Vec<Key> {
        self.queue.drain(..).collect()
    }
    /// The key posted for replay that has not been reported replayed.
    pub fn waiting_replay(&self) -> Option<u64> {
        match self.pending {
            Some(Pending::Replay(token)) => Some(token),
            _ => None,
        }
    }
    pub fn pending_token(&self) -> Option<u64> {
        match self.pending {
            Some(Pending::Command { token, .. }) => Some(token),
            _ => None,
        }
    }
}

/// US physical fallback only for the shifted keys named by W1; ordinary letters
/// keep their layout/IME characters. Native function key codes are layout independent.
pub fn physical_fallback(key: String, code: u16, shift: bool) -> String {
    if let Some(f) = match code {
        122 => Some(1),
        120 => Some(2),
        99 => Some(3),
        118 => Some(4),
        96 => Some(5),
        97 => Some(6),
        98 => Some(7),
        100 => Some(8),
        101 => Some(9),
        109 => Some(10),
        103 => Some(11),
        111 => Some(12),
        _ => None,
    } {
        return format!("f{f}");
    }
    if shift {
        let fallback = match code {
            18 => Some("1"),
            19 => Some("2"),
            20 => Some("3"),
            21 => Some("4"),
            23 => Some("5"),
            22 => Some("6"),
            26 => Some("7"),
            28 => Some("8"),
            25 => Some("9"),
            29 => Some("0"),
            33 => Some("["),
            30 => Some("]"),
            44 => Some("/"),
            // Shift-comma, period, backslash, semicolon and quote name
            // their keys (cmd+shift+, Project Settings, alt+shift+. Slide):
            // AppKit hands over "<", ">", "|", ":" and "\"" otherwise.
            43 => Some(","),
            47 => Some("."),
            42 => Some("\\"),
            41 => Some(";"),
            39 => Some("'"),
            // Shift-` names its key (Fly navigation), not "~".
            50 => Some("`"),
            _ => None,
        };
        if let Some(k) = fallback {
            return k.into();
        }
    }
    key
}

#[cfg(test)]
mod vector_tests {
    use super::*;

    #[test]
    fn vector_panel_shortcuts_yield_to_existing_commands_outside_the_panels() {
        for (chord, first, fallbacks) in [
            (
                "k",
                "vector.panelKeyPath",
                &["vector.keyPath", "shuttleStop", "nextVisibleEvent"][..],
            ),
            ("tab", "vector.stepPoint", &["composition.flowchart"][..]),
            ("escape", "blurField", &["vector.escape", "deselect"][..]),
            (
                "enter",
                "text.editSelected",
                &["vector.enter", "renameLayer"][..],
            ),
            ("alt+left", "vector.jumpKey", &["nudgeKeyframes"][..]),
            ("alt+right", "vector.jumpKey", &["nudgeKeyframes"][..]),
        ] {
            let key = Key {
                token: 1,
                chord: chord.into(),
                field: false,
                repeat: false,
                up: false,
                compat: false,
            };
            for handled in [true, false] {
                let mut resolver = Resolver::new();
                assert!(matches!(resolver.submit(key.clone()).as_slice(),
                    [Effect::Dispatch { command, .. }] if command == first));
                if handled {
                    assert_eq!(
                        resolver.resolve(key.token, true),
                        vec![Effect::Consumed(key.token)]
                    );
                } else {
                    for &fallback in fallbacks {
                        assert!(matches!(resolver.resolve(key.token, false).as_slice(),
                            [Effect::Dispatch { command, .. }] if command == fallback));
                    }
                }
            }
            let field = Resolver::new().submit(Key { field: true, ..key });
            match chord {
                "tab" => assert!(matches!(field.as_slice(),
                    [Effect::Dispatch { command, .. }] if command == "composition.flowchart")),
                "escape" => assert!(matches!(field.as_slice(),
                    [Effect::Dispatch { command, .. }] if command == "blurField")),
                _ => assert_eq!(field, vec![Effect::Replay(1)]),
            }
        }
    }
}
