//! The interface's words, as a mod renames them (`pm.chrome.strings`): whole
//! words and phrases the app shows (menus, panel tabs, panel text, the
//! status bar) replaced as they are drawn, so an editor's people read their
//! own names ("Project" for "Composition", "Clip" for "Layer"). Display only:
//! commands, ids and the project keep their own.
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::RwLock;

static WORDS: RwLock<Vec<(String, String)>> = RwLock::new(Vec::new());

/// Replaces the renames (longest phrase first, so "New Composition" wins
/// over "Composition"). Answers whether anything changed.
pub fn set(map: &BTreeMap<String, String>) -> bool {
    let mut next: Vec<(String, String)> = map
        .iter()
        .filter(|(from, _)| !from.trim().is_empty())
        .map(|(a, b)| (a.clone(), b.clone()))
        .collect();
    next.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
    let Ok(mut words) = WORDS.write() else { return false };
    if *words == next {
        return false;
    }
    *words = next;
    true
}
fn boundary(text: &str, at: usize) -> bool {
    text[..at].chars().next_back().is_none_or(|c| !c.is_alphanumeric())
}
fn boundary_after(text: &str, at: usize) -> bool {
    text[at..].chars().next().is_none_or(|c| !c.is_alphanumeric())
}
/// `text` with its key glyphs written as this keyboard names them: panels
/// write `⇧⌘Y`, which Linux shows as `Ctrl+Shift+Y`.
#[cfg(target_os = "linux")]
pub fn key_names(text: &str) -> Cow<'_, str> {
    const MODIFIERS: [char; 4] = ['⌃', '⌥', '⇧', '⌘'];
    if !text.contains(MODIFIERS) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if !MODIFIERS.contains(&ch) {
            out.push(ch);
            continue;
        }
        let mut held = vec![ch];
        while let Some(next) = chars.next_if(|c| MODIFIERS.contains(c)) {
            held.push(next);
        }
        let mut names = Vec::new();
        if held.contains(&'⌘') || held.contains(&'⌃') {
            names.push("Ctrl");
        }
        if held.contains(&'⌥') {
            names.push("Alt");
        }
        if held.contains(&'⇧') {
            names.push("Shift");
        }
        out.push_str(&names.join("+"));
        // A key follows, or the modifiers stand alone ("⇧ faster", "⌘-drag").
        let mut rest = chars.clone();
        let key = rest.next();
        let alone = match key {
            None => true,
            Some('-') => rest.next().is_some_and(char::is_alphabetic),
            Some(c) => c.is_whitespace() || c == ')',
        };
        if !alone {
            out.push('+');
            if chars.clone().take(6).eq("Return".chars()) {
                for _ in 0..6 {
                    chars.next();
                }
                out.push_str("Enter");
                continue;
            }
            let named = match key {
                Some('↩') => "Enter",
                Some('⌫') => "Backspace",
                Some('⌦') => "Delete",
                Some('⎋') => "Escape",
                Some('⇥') => "Tab",
                Some('←') => "Left",
                Some('→') => "Right",
                Some('↑') => "Up",
                Some('↓') => "Down",
                _ => continue,
            };
            chars.next();
            out.push_str(named);
        }
    }
    Cow::Owned(out)
}
#[cfg(not(target_os = "linux"))]
pub fn key_names(text: &str) -> Cow<'_, str> {
    Cow::Borrowed(text)
}

/// Rewrites macOS-specific nouns ("Finder", "this Mac") to Linux wording.
#[cfg(target_os = "linux")]
pub fn linux_copy(text: &str) -> Cow<'_, str> {
    if !text.contains("Finder") && !text.contains("this Mac") {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        text.replace("Show in Finder", "Show in Files")
            .replace("in Finder", "in Files")
            .replace("Finder", "Files")
            .replace("on this Mac", "on this computer")
            .replace("this Mac", "this computer"),
    )
}
#[cfg(not(target_os = "linux"))]
pub fn linux_copy(text: &str) -> Cow<'_, str> {
    Cow::Borrowed(text)
}

/// `text` with the renames applied at word boundaries, case as given (a
/// plural takes its own entry: "Layers" → "Clips"), in one pass: at each
/// place the longest phrase that starts there is replaced, and what a rename
/// writes is never renamed again ("Composition" → "Project" stays "Project"
/// though "Project" → "Media" is a rename too).
pub fn apply(text: &str) -> Cow<'_, str> {
    let Ok(words) = WORDS.read() else { return Cow::Borrowed(text) };
    if words.is_empty() || text.is_empty() || !words.iter().any(|(from, _)| text.contains(from.as_str())) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    let mut changed = false;
    while at < text.len() {
        let rest = &text[at..];
        // `words` is longest first: the first that fits wins.
        let hit = boundary(text, at)
            .then(|| {
                words.iter().find(|(from, _)| {
                    rest.starts_with(from.as_str()) && boundary_after(text, at + from.len())
                })
            })
            .flatten();
        if let Some((from, to)) = hit {
            out.push_str(to);
            at += from.len();
            changed = true;
        } else {
            let ch = rest.chars().next().expect("not at the end");
            out.push(ch);
            at += ch.len_utf8();
        }
    }
    if changed { Cow::Owned(out) } else { Cow::Borrowed(text) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    #[test]
    fn key_glyphs_are_named_as_on_a_linux_keyboard() {
        for (glyphs, named) in [
            ("⌘I", "Ctrl+I"),
            ("⌥⇧⌘Y", "Ctrl+Alt+Shift+Y"),
            ("Export (⌘E)", "Export (Ctrl+E)"),
            ("Cite selection · ⌘⇧.", "Cite selection · Ctrl+Shift+."),
            ("Show Graph Editor (⇧F3)", "Show Graph Editor (Shift+F3)"),
            ("⇧ faster · ⌥ slower", "Shift faster · Alt slower"),
            ("Click to insert · ⌘-drag to bend", "Click to insert · Ctrl-drag to bend"),
            ("⌘-", "Ctrl+-"),
            ("⌘↩", "Ctrl+Enter"),
        ] {
            assert_eq!(key_names(glyphs), named);
        }
        assert!(matches!(key_names("Layer 1"), Cow::Borrowed(_)));
    }
    #[test]
    fn whole_words_and_phrases_are_renamed_longest_first() {
        let map: BTreeMap<String, String> = [
            ("Composition", "Project"),
            ("New Composition", "New Project"),
            ("Layer", "Clip"),
            ("layers", "clips"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
        .collect();
        set(&map);
        assert_eq!(apply("New Composition…"), "New Project…");
        assert_eq!(apply("Composition Settings"), "Project Settings");
        assert_eq!(apply("Layer"), "Clip");
        assert_eq!(apply("Layered"), "Layered", "words only");
        assert_eq!(apply("11 layers · 0 keyframes"), "11 clips · 0 keyframes");
        assert!(matches!(apply("Viewer"), Cow::Borrowed(_)));
        // A rename's result is not renamed again.
        let chain: BTreeMap<String, String> = [("Composition", "Project"), ("Project", "Media")]
            .into_iter()
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
            .collect();
        set(&chain);
        assert_eq!(apply("Composition and Project"), "Project and Media");
        set(&BTreeMap::new());
        assert_eq!(apply("Layer"), "Layer");
    }
}
