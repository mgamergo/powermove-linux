//! Portable alert blueprints and their platform presenter boundary.
//!
//! Product modules own copy, button order and the meaning of each action. The
//! platform host owns presentation, key equivalents, focus and dismissal. The
//! first button remains the rightmost button on macOS; Linux keeps the same
//! logical order so answers never depend on the presenter.

use crate::seams::modal::ModalId;
use crate::seams::window::WindowRef;
use std::borrow::Cow;

/// The key that presses a button, besides Return on the default one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    None,
    Escape,
    CommandD,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Button<A> {
    pub label: Cow<'static, str>,
    pub action: A,
    /// Return presses it.
    pub default: bool,
    pub key: Key,
    pub destructive: bool,
}

impl<A> Button<A> {
    pub fn new(label: impl Into<Cow<'static, str>>, action: A) -> Self {
        Self {
            label: label.into(),
            action,
            default: false,
            key: Key::None,
            destructive: false,
        }
    }
    pub fn default(mut self) -> Self {
        self.default = true;
        self
    }
    pub fn cancel(mut self) -> Self {
        self.key = Key::Escape;
        self
    }
    pub fn key(mut self, key: Key) -> Self {
        self.key = key;
        self
    }
    pub fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }
}

/// The platform alert style. `Critical` preserves NSAlert's critical styling;
/// Linux renders the same severity truthfully in its own GPUI presenter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AlertStyle {
    #[default]
    Informational,
    Critical,
}

/// A checkbox committed with the alert answer, used for suppression choices
/// such as "download automatically next time".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuppressionCheckbox {
    pub label: Cow<'static, str>,
    pub checked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alert<A> {
    pub message: String,
    pub informative: String,
    /// Logical order. On macOS the first is rightmost.
    pub buttons: Vec<Button<A>>,
    pub style: AlertStyle,
    /// Asks nothing (OK, Show in Finder): closing its window or quitting
    /// dismisses it instead of being refused (`dismiss_notices`).
    pub notice: bool,
    pub suppression: Option<SuppressionCheckbox>,
}

impl<A> Alert<A> {
    pub fn new(
        message: impl Into<String>,
        informative: impl Into<String>,
        buttons: Vec<Button<A>>,
    ) -> Self {
        Self {
            message: message.into(),
            informative: informative.into(),
            buttons,
            style: AlertStyle::Informational,
            notice: false,
            suppression: None,
        }
    }
    pub fn notice(mut self) -> Self {
        self.notice = true;
        self
    }
    pub fn critical(mut self) -> Self {
        self.style = AlertStyle::Critical;
        self
    }
    pub fn suppression(mut self, label: impl Into<Cow<'static, str>>, checked: bool) -> Self {
        self.suppression = Some(SuppressionCheckbox {
            label: label.into(),
            checked,
        });
        self
    }
    pub fn critical_style(&self) -> bool {
        self.style == AlertStyle::Critical
    }
    #[cfg(test)]
    pub fn labels(&self) -> Vec<&str> {
        self.buttons.iter().map(|b| b.label.as_ref()).collect()
    }
}

/// The chosen action plus accessory state committed when the answer was made.
/// Aborting or closing the alert answers `None` on the receiver instead.
#[derive(Clone, Debug, PartialEq)]
pub struct AlertOutcome<A> {
    pub action: A,
    pub suppressed: Option<bool>,
}

pub struct AlertHandle<A> {
    pub modal: ModalId,
    pub answer: async_channel::Receiver<Option<AlertOutcome<A>>>,
}

/// Platform presenter for alert blueprints. `show_when_front` preserves the
/// background-question rule: a development lane launch in the background takes
/// its Escape answer immediately, while an ordinary background question waits
/// until its owning window can host a sheet.
pub trait AlertHost {
    fn show<A: Clone + 'static>(
        &mut self,
        owner: &WindowRef,
        alert: Alert<A>,
        cx: &mut gpui::App,
    ) -> AlertHandle<A>;

    fn show_when_front<A: Clone + 'static>(
        &mut self,
        owner: &WindowRef,
        alert: Alert<A>,
        cx: &mut gpui::App,
    ) -> AlertHandle<A>;

    /// End notice-only sheets. Returns true only when the owner is now free
    /// of sheets, because quit/close logic waits on any remaining sheet.
    fn dismiss_notices(&mut self, owner: &WindowRef) -> bool;

    /// Whether the owner has no sheet or alert attached. This is a query only;
    /// it never dismisses anything.
    fn free_of_sheets(&self, owner: &WindowRef) -> bool;
}

/// The buttons with their keys as every alert answers them (HIG): Return
/// presses the default (the first when none is marked), and Escape the choice
/// that changes nothing: the button marked so, else a lone button, else one
/// titled Cancel (NSAlert's own rule, which setting every key would lose).
pub(crate) fn keyed<A: Clone>(buttons: &[Button<A>]) -> Vec<Button<A>> {
    let mut out = buttons.to_vec();
    if !out.iter().any(|b| b.default)
        && let Some(first) = out.first_mut()
    {
        first.default = true;
    }
    if !out.iter().any(|b| b.key == Key::Escape) {
        let lone = out.len() == 1;
        if let Some(b) = out
            .iter_mut()
            .find(|b| b.key == Key::None && (lone || b.label == "Cancel"))
        {
            b.key = Key::Escape;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// E3: every alert answers Return and Escape.
    #[test]
    fn every_alert_answers_return_and_escape() {
        fn escape(b: &[Button<&'static str>]) -> Vec<&'static str> {
            keyed(b)
                .iter()
                .filter(|b| b.key == Key::Escape)
                .map(|b| b.action)
                .collect()
        }
        fn default(b: &[Button<&'static str>]) -> Vec<&'static str> {
            keyed(b)
                .iter()
                .filter(|b| b.default)
                .map(|b| b.action)
                .collect()
        }
        // A lone OK answers both.
        let ok = [Button::new("OK", "ok")];
        assert_eq!((default(&ok), escape(&ok)), (vec!["ok"], vec!["ok"]));
        // A Cancel nobody marked still answers Escape, as NSAlert's would.
        let pair = [
            Button::new("Quit Anyway", "quit"),
            Button::new("Cancel", "cancel"),
        ];
        assert_eq!(
            (default(&pair), escape(&pair)),
            (vec!["quit"], vec!["cancel"])
        );
        // What an alert marks wins; a Cancel that is the default keeps both.
        let marked = [
            Button::new("Cancel", "cancel").default().cancel(),
            Button::new("Delete", "delete").destructive(),
        ];
        assert_eq!(
            (default(&marked), escape(&marked)),
            (vec!["cancel"], vec!["cancel"])
        );
        // Never two Escapes or two defaults.
        let both = [
            Button::new("Later", "later").cancel(),
            Button::new("Cancel", "c"),
        ];
        assert_eq!(escape(&both), vec!["later"]);
    }
}
