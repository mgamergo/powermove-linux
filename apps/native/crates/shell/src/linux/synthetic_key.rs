//! Synthetic input stays inside the target editor window.
use gpui::{App, KeyUpEvent, Keystroke, Modifiers, PlatformInput, Window};

fn press(window: &mut Window, cx: &mut App, keystroke: Keystroke) -> bool {
    let taken = window.dispatch_keystroke(keystroke.clone(), cx);
    window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
    taken
}

pub fn send(window: &mut Window, cx: &mut App, chord: &str) -> Option<bool> {
    let normalized = crate::keymap::normalize(chord)?;
    let chord = crate::keymap::platform_chord(&normalized);
    let mut rest = chord.as_str();
    let mut modifiers = Modifiers::none();
    for (prefix, flag) in [
        ("cmd+", &mut modifiers.control),
        ("alt+", &mut modifiers.alt),
        ("shift+", &mut modifiers.shift),
    ] {
        if let Some(key) = rest.strip_prefix(prefix) {
            *flag = true;
            rest = key;
        }
    }
    let key = if rest == "+" { "=" } else { rest };
    Some(press(
        window,
        cx,
        Keystroke {
            modifiers,
            key: key.to_owned(),
            key_char: None,
        },
    ))
}

pub fn type_text(window: &mut Window, cx: &mut App, text: &str) {
    for ch in text.chars() {
        let key = match ch {
            '\n' | '\r' => "enter".into(),
            '\t' => "tab".into(),
            ' ' => "space".into(),
            _ => ch.to_lowercase().to_string(),
        };
        press(
            window,
            cx,
            Keystroke {
                modifiers: Modifiers::none(),
                key,
                key_char: Some(ch.to_string()),
            },
        );
    }
}
