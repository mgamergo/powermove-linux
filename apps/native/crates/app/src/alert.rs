//! macOS alert presentation behind the portable `AlertHost` seam. Closing or
//! aborting a sheet answers `None`, so a dismissed alert never chooses anything.
pub use crate::seams::alert::{Alert, Button, Key};
use crate::seams::alert::{AlertHandle, AlertHost, AlertOutcome, AlertStyle, keyed};
use crate::seams::window::WindowRef;
use objc2::{MainThreadMarker, rc::Retained};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertStyle, NSButtonCell, NSControlStateValueOff,
    NSControlStateValueOn, NSEventModifierFlags, NSModalResponse, NSWindow,
};
use objc2_foundation::NSString;
use std::sync::atomic::{AtomicU64, Ordering};

impl<A: Clone + 'static> Alert<A> {
    /// Shows the alert as a sheet on `window`. Main thread only.
    pub fn sheet(&self, window: &NSWindow) -> async_channel::Receiver<Option<A>> {
        self.sheet_with(window, |_| {})
    }
    /// A background event can ask only after its editor is in front.
    pub fn background_sheet(
        self,
        window: &NSWindow,
        cx: &gpui::App,
    ) -> async_channel::Receiver<Option<A>> {
        if can_attach_background_sheet(window) || gpui_macos::child_window::would_hold() {
            return self.sheet(window);
        }
        let window = objc2::rc::Weak::from(window);
        let (tx, rx) = async_channel::bounded(1);
        cx.spawn(async move |cx| {
            while !tx.is_closed() {
                let Some(window) = window.load() else { break };
                if can_attach_background_sheet(&window) {
                    let answer = self.sheet(&window);
                    drop(window);
                    let answer = answer.recv().await.ok().flatten();
                    let _ = tx.try_send(answer);
                    break;
                }
                drop(window);
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(250))
                    .await;
            }
        })
        .detach();
        rx
    }
    /// As `sheet`, after `configure` adds to the alert (an accessory view).
    pub fn sheet_with(
        &self,
        window: &NSWindow,
        configure: impl FnOnce(&NSAlert),
    ) -> async_channel::Receiver<Option<A>> {
        begin_sheet(self, window, configure, |outcome| {
            outcome.map(|outcome| outcome.action)
        })
    }
}

/// The portable macOS presenter. The AppKit presentation below is the moved
/// implementation of the legacy sheet methods; those methods now delegate to
/// the same `begin_sheet` path rather than owning a second copy.
#[derive(Default)]
pub struct MacAlertHost;

static NEXT_MODAL: AtomicU64 = AtomicU64::new(1);

fn next_modal() -> crate::seams::modal::ModalId {
    crate::seams::modal::ModalId(NEXT_MODAL.fetch_add(1, Ordering::Relaxed))
}

impl AlertHost for MacAlertHost {
    fn show<A2: Clone + 'static>(
        &mut self,
        owner: &WindowRef,
        alert: Alert<A2>,
        _cx: &mut gpui::App,
    ) -> AlertHandle<A2> {
        let answer = begin_sheet(&alert, owner.ns_window(), |_| {}, |outcome| outcome);
        AlertHandle {
            modal: next_modal(),
            answer,
        }
    }

    fn show_when_front<A2: Clone + 'static>(
        &mut self,
        owner: &WindowRef,
        alert: Alert<A2>,
        cx: &mut gpui::App,
    ) -> AlertHandle<A2> {
        let modal = next_modal();
        let window = owner.ns_window();
        if can_attach_background_sheet(window) || gpui_macos::child_window::would_hold() {
            let answer = begin_sheet(&alert, window, |_| {}, |outcome| outcome);
            return AlertHandle { modal, answer };
        }
        let window = objc2::rc::Weak::from(window);
        let (tx, rx) = async_channel::bounded(1);
        cx.spawn(async move |cx| {
            while !tx.is_closed() {
                let Some(window) = window.load() else { break };
                if can_attach_background_sheet(&window) {
                    let answer = begin_sheet(&alert, &window, |_| {}, |outcome| outcome);
                    drop(window);
                    let answer = answer.recv().await.ok().flatten();
                    let _ = tx.try_send(answer);
                    break;
                }
                drop(window);
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(250))
                    .await;
            }
        })
        .detach();
        AlertHandle { modal, answer: rx }
    }

    fn dismiss_notices(&mut self, owner: &WindowRef) -> bool {
        dismiss_notice(owner.ns_window())
    }

    fn free_of_sheets(&self, owner: &WindowRef) -> bool {
        owner.ns_window().attachedSheet().is_none()
    }
}

/// Presents `alert` and maps its outcome before sending it. This is the
/// move-only NSAlert implementation shared by the compatibility methods and
/// the seam adapter.
fn begin_sheet<A: Clone + 'static, T: 'static>(
    alert: &Alert<A>,
    window: &NSWindow,
    configure: impl FnOnce(&NSAlert),
    map: impl FnOnce(Option<AlertOutcome<A>>) -> Option<T> + 'static,
) -> async_channel::Receiver<Option<T>> {
    // A development lane launch in the background: a question nobody can
    // see takes its Escape choice at once (none: dismissed), so nothing,
    // a quit least of all, waits on it. A normal launch always asks.
    let buttons = keyed(&alert.buttons);
    if gpui_macos::child_window::would_hold() {
        let (tx, rx) = async_channel::bounded(1);
        let escape = buttons.iter().find(|b| b.key == Key::Escape);
        let suppressed = alert.suppression.as_ref().map(|s| s.checked);
        let outcome = escape.map(|button| AlertOutcome {
            action: button.action.clone(),
            suppressed,
        });
        let _ = tx.try_send(map(outcome));
        eprintln!("powermove: a question in the background answered itself (lane launch)");
        return rx;
    }
    let mtm = MainThreadMarker::new().expect("NSAlert must be presented on main");
    let native = NSAlert::new(mtm);
    native.setMessageText(&NSString::from_str(&alert.message));
    native.setInformativeText(&NSString::from_str(&alert.informative));
    if alert.style == AlertStyle::Critical {
        native.setAlertStyle(NSAlertStyle::Critical);
    }
    let mut default_cell = None;
    for b in &buttons {
        let button = native.addButtonWithTitle(&NSString::from_str(&b.label));
        // Explicit for every button: NSAlert gives the first one Return.
        let (key, modifiers) = match b.key {
            Key::Escape => ("\u{1b}", NSEventModifierFlags::empty()),
            Key::CommandD => ("d", NSEventModifierFlags::Command),
            Key::None if b.default => ("\r", NSEventModifierFlags::empty()),
            Key::None => ("", NSEventModifierFlags::empty()),
        };
        button.setKeyEquivalent(&NSString::from_str(key));
        button.setKeyEquivalentModifierMask(modifiers);
        button.setHasDestructiveAction(b.destructive);
        // A default with its own key (a Cancel that is the default) takes
        // Return as the window's default cell.
        if b.default && b.key != Key::None {
            default_cell = button
                .cell()
                .and_then(|cell| cell.downcast::<NSButtonCell>().ok());
        }
    }
    if default_cell.is_some() {
        native
            .window()
            .setDefaultButtonCell(default_cell.as_deref());
    }
    if let Some(suppression) = &alert.suppression {
        native.setShowsSuppressionButton(true);
        if let Some(button) = native.suppressionButton() {
            button.setTitle(&NSString::from_str(&suppression.label));
            button.setState(if suppression.checked {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }
    }
    configure(&native);
    let suppression = native.suppressionButton();
    let (tx, rx) = async_channel::bounded(1);
    let actions: Vec<A> = buttons.iter().map(|b| b.action.clone()).collect();
    let retained: Retained<NSAlert> = native.clone();
    let sheet = native.window();
    if alert.notice {
        NOTICES.with(|n| n.borrow_mut().push(sheet.clone()));
    }
    let map = std::cell::RefCell::new(Some(map));
    let done = block2::RcBlock::new(move |response: NSModalResponse| {
        let _keep_alive = &retained;
        NOTICES.with(|n| n.borrow_mut().retain(|w| !std::ptr::eq(&**w, &*sheet)));
        let outcome = chosen(&actions, response).map(|action| AlertOutcome {
            action,
            suppressed: suppression
                .as_ref()
                .map(|button| button.state() == NSControlStateValueOn),
        });
        if let Some(map) = map.borrow_mut().take() {
            let _ = tx.try_send(map(outcome));
        }
    });
    native.beginSheetModalForWindow_completionHandler(window, Some(&done));
    rx
}

/// AppKit orders the sheet's parent forward. The editor must already be
/// key, visible and the selected project tab before a background sheet starts.
pub fn can_attach_background_sheet(window: &NSWindow) -> bool {
    let app_active = MainThreadMarker::new()
        .is_some_and(|mtm| objc2_app_kit::NSApplication::sharedApplication(mtm).isActive());
    background_sheet_allowed(
        app_active,
        window.isKeyWindow(),
        pm_shell::window_shown(window),
        window.attachedSheet().is_some(),
    )
}

fn background_sheet_allowed(app_active: bool, key: bool, shown: bool, attached: bool) -> bool {
    app_active && key && shown && !attached
}

#[cfg(test)]
#[test]
fn window_jumps_only_the_front_window_and_selected_tab_can_show_a_sheet() {
    assert!(background_sheet_allowed(true, true, true, false));
    assert!(!background_sheet_allowed(false, true, true, false));
    assert!(!background_sheet_allowed(true, false, true, false));
    assert!(!background_sheet_allowed(true, true, false, false));
    assert!(!background_sheet_allowed(true, true, true, true));
}

thread_local! {
    /// Sheet windows of alerts that ask nothing (`Alert::notice`).
    static NOTICES: std::cell::RefCell<Vec<Retained<objc2_app_kit::NSWindow>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Ends `window`'s sheet when it is an alert that asks nothing, as if
/// dismissed; returns whether the window is now free of sheets.
pub fn dismiss_notice(window: &NSWindow) -> bool {
    let Some(sheet) = window.attachedSheet() else {
        return true;
    };
    let notice = NOTICES.with(|n| n.borrow().iter().any(|w| std::ptr::eq(&**w, &*sheet)));
    if notice {
        window.endSheet_returnCode(&sheet, objc2_app_kit::NSModalResponseAbort);
    }
    window.attachedSheet().is_none()
}

/// A one-button alert as a sheet on the key window.
pub fn note(message: &str, informative: &str) {
    let mtm = MainThreadMarker::new().unwrap();
    let Some(window) = objc2_app_kit::NSApplication::sharedApplication(mtm).keyWindow() else {
        return;
    };
    let _ = Alert::new(message, informative, vec![Button::new("OK", ()).default()])
        .notice()
        .sheet(&window);
}

fn chosen<A: Clone>(actions: &[A], response: NSModalResponse) -> Option<A> {
    let index = usize::try_from(response - NSAlertFirstButtonReturn).ok()?;
    actions.get(index).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_app_kit::{
        NSAlertSecondButtonReturn, NSAlertThirdButtonReturn, NSModalResponseAbort,
        NSModalResponseCancel,
    };

    #[test]
    fn buttons_keep_their_order_and_dismissed_sheets_choose_nothing() {
        let actions = ["save", "cancel", "discard"];
        assert_eq!(chosen(&actions, NSAlertFirstButtonReturn), Some("save"));
        assert_eq!(chosen(&actions, NSAlertSecondButtonReturn), Some("cancel"));
        assert_eq!(chosen(&actions, NSAlertThirdButtonReturn), Some("discard"));
        assert_eq!(chosen(&actions, NSModalResponseAbort), None);
        assert_eq!(chosen(&actions, NSModalResponseCancel), None);
        assert_eq!(chosen(&actions[..2], NSAlertThirdButtonReturn), None);
    }
}

#[cfg(test)]
#[test]
fn window_jumps_background_watchdog_requests_cannot_attach_a_sheet_directly() {
    let source = include_str!("extensions.rs");
    let watchdog = source
        .split_once("fn extension_request(")
        .unwrap()
        .1
        .split_once("Some(\"unresponsive\") =>")
        .unwrap()
        .1
        .split_once("Some(\"import\") =>")
        .unwrap()
        .0;
    assert!(
        !watchdog.contains(".sheet("),
        "a background request must not attach an AppKit sheet directly"
    );
}
